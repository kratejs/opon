//! What `replace` with a text, `split` and `match` with `g` gave the last few
//! times. Programs often do the same to the same string: names of properties,
//! templates, paths. The strings, the expression and the text alone decide the
//! result, so doing it again is not needed.
//!
//! Keys are cells, compared by their addresses. That is quick, and enough for
//! strings that a program keeps. The collector empties all of it before it frees
//! anything, so that no address can be used for something else, and nothing is
//! kept alive by it.

use super::regexp::Compiled;
use crate::object::Internal;
use crate::string::JsString;
use crate::value::Value;

const ENTRIES: usize = 32;
/// The most values that are remembered.
pub const MAX_VALUES: usize = 256;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    subject: Value,
    expression: usize,
    what: Value,
}

struct Entry {
    key: Key,
    /// Whether the rest is there. The first time only the key is noted.
    is_full: bool,
    values: Vec<Value>,
    /// The slots of the last match, if there was one.
    last: Vec<u32>,
}

/// What to do about something.
pub enum Found {
    /// Use entry `n`.
    Known(usize),
    /// It has been done before: do it and `store` it as entry `n`.
    Again(usize),
    /// Do it.
    New,
}

#[derive(Default)]
pub struct Memo(Vec<Entry>);

impl Memo {
    /// Forgets everything.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// `what` is the text to put in, or stands for the method.
    #[inline]
    pub fn find(&mut self, s: JsString, compiled: Internal<Compiled>, what: Value) -> Found {
        let key = Key {
            subject: s.into(),
            expression: compiled.as_cell().as_ptr() as usize,
            what,
        };
        if self.0.is_empty() {
            let empty = || Entry {
                key: Key {
                    subject: Value::UNDEFINED,
                    expression: 0,
                    what,
                },
                is_full: false,
                values: Vec::new(),
                last: Vec::new(),
            };
            self.0.resize_with(ENTRIES, empty);
        }
        // Cells are 16 bytes apart at least.
        let mixed = (key.subject.0 >> 4)
            .wrapping_add(key.expression as u64 >> 3)
            .wrapping_add(key.what.0 >> 2)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let index = (mixed >> 59) as usize;
        const { assert!(ENTRIES == 1 << (64 - 59)) };
        let entry = &mut self.0[index];
        if entry.key == key {
            return if entry.is_full {
                Found::Known(index)
            } else {
                Found::Again(index)
            };
        }
        entry.key = key;
        entry.is_full = false;
        Found::New
    }

    /// The values and the last match's slots of a full entry.
    pub fn get(&self, index: usize) -> (&[Value], &[u32]) {
        let entry = &self.0[index];
        (&entry.values, &entry.last)
    }

    /// Fills the entry that `find` has just named, unless a collection has emptied
    /// it since, or there is too much.
    pub fn store(
        &mut self,
        index: usize,
        s: JsString,
        compiled: Internal<Compiled>,
        what: Value,
        values: &[Value],
        last: &[u32],
    ) {
        let key = Key {
            subject: s.into(),
            expression: compiled.as_cell().as_ptr() as usize,
            what,
        };
        let Some(entry) = self.0.get_mut(index).filter(|e| e.key == key) else {
            return;
        };
        if values.len() > MAX_VALUES {
            return;
        }
        entry.values.clear();
        entry.values.extend_from_slice(values);
        entry.last.clear();
        entry.last.extend_from_slice(last);
        entry.is_full = true;
    }
}
