//! Places of properties by shape and key, for all code together: what a place
//! falls back on that sees more shapes, or keys, than its own cache holds.
//! Machine code looks here itself (see `opon-jit`'s `stubs`), so the table is
//! made when something is first compiled, or when the interpreter has missed it
//! often enough.
//!
//! An entry is as good as an inline cache: a shape says where its properties
//! are, and what was found on a prototype, or not at all, holds for as long as
//! the prototype epoch does. A collection takes out what it frees
//! something of: a shape, a key or a holder.

use crate::code::{Code, IcKind};
use crate::object::Internal;
use crate::shape::SHAPE_STRING;
use crate::symbol::PropertyKey;
use crate::value::Value;
use std::alloc::Layout;

/// How to get from an entry to the value.
pub mod how {
    /// In the object or holder, `offset` bytes from its start.
    pub const INLINE: u32 = 0;
    /// In its slots cell.
    pub const FAR: u32 = 1;
    pub const STRING_LENGTH: u32 = 2;
    pub const ARRAY_LENGTH: u32 = 3;
    pub const ABSENT: u32 = 4;
    /// For writes: `holder` is the id of the shape after adding the property
    /// inline.
    pub const ADD: u32 = 5;
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    /// `PropertyKey`, plus `WRITE` for a property that may be written.
    pub key: u64,
    pub shape: u32,
    /// Of what was found on a prototype.
    pub epoch: u32,
    /// The prototype, or 0 for the object itself. If there is no such property,
    /// something else than 0.
    pub holder: u64,
    pub offset: u32,
    pub how: u32,
}

/// Keys are addresses, or have a tag, so the lowest bit is free.
pub const WRITE: u64 = 1;
/// Entries, a power of two.
pub const SIZE: usize = 4096;
/// Spreads shapes, whose ids are small numbers.
pub const SPREAD: u32 = 0x9E37_79B1;

/// How many places an entry can be in: `place`, and those that differ from it in
/// the last bits. Machine code looks in the first two only and asks Rust then.
///
/// Two were too few. Reading and writing a property already takes both, as the
/// two have the same place, and with a third the three evict each other for ever.
const WAYS: usize = 4;

/// Where a shape and key have their first place.
#[inline(always)]
fn place(shape: u32, key: u64) -> usize {
    shape.wrapping_mul(SPREAD).wrapping_add((key >> 4) as u32) as usize & (SIZE - 1)
}

/// Which function a call ends up with that goes through `call`, `apply`, a
/// bound function or a list of arguments: its own feedback has only the first.
/// By the address of the instruction. What is here is a guess: machine code
/// that relies on it checks.
#[derive(Default)]
pub(crate) struct Forwarded {
    /// Empty until there is machine code.
    entries: Vec<(usize, Option<Internal<Code>>)>,
}
impl Forwarded {
    const SIZE: usize = 256;
    fn place(pc: usize) -> usize {
        // Instructions have 8 bytes.
        (pc >> 3 ^ pc >> 11) % Forwarded::SIZE
    }
    pub fn note(&mut self, pc: usize, code: Internal<Code>) {
        if self.entries.is_empty() {
            self.entries = vec![(0, None); Forwarded::SIZE];
        }
        let entry = &mut self.entries[Forwarded::place(pc)];
        if entry.0 != pc {
            *entry = (pc, Some(code));
        } else if entry.1.is_some_and(|old| old != code) {
            // Different ones: not worth a guess.
            entry.1 = None;
        }
    }
    pub fn at(&self, pc: usize) -> Option<Internal<Code>> {
        let entry = self.entries.get(Forwarded::place(pc))?;
        entry.1.filter(|_| entry.0 == pc)
    }
    /// Forgets code that is no more.
    pub fn sweep(&mut self, is_live: impl Fn(Internal<Code>) -> bool) {
        for entry in &mut self.entries {
            if entry.1.is_some_and(|code| !is_live(code)) {
                *entry = (0, None);
            }
        }
    }
}

/// What `o[key]` has seen, by the address of the instruction, if it was one
/// shape and one name only. Also a guess that code checks.
#[derive(Default)]
pub(crate) struct Keyed {
    entries: Vec<(usize, u32, u64)>,
}
impl Keyed {
    pub fn note(&mut self, pc: usize, shape: u32, key: u64) {
        if self.entries.is_empty() {
            self.entries = vec![(0, 0, 0); Forwarded::SIZE];
        }
        let entry = &mut self.entries[Forwarded::place(pc)];
        if entry.0 != pc {
            *entry = (pc, shape, key);
        } else if (entry.1, entry.2) != (shape, key) {
            entry.2 = 0;
        }
    }
    pub fn at(&self, pc: usize) -> Option<(u32, u64)> {
        let &(at, shape, key) = self.entries.get(Forwarded::place(pc))?;
        (at == pc && key != 0).then_some((shape, key))
    }
    pub fn sweep(&mut self, is_live: impl Fn(u32, u64) -> bool) {
        for entry in &mut self.entries {
            if entry.2 != 0 && !is_live(entry.1, entry.2) {
                *entry = (0, 0, 0);
            }
        }
    }
}

/// The shapes that `instanceof`, `in` and the like have been asked about, by the
/// address of the instruction, and what they were asked: the constructor or the
/// name, 0 if it was not always the same. A guess as well.
#[derive(Default)]
pub(crate) struct Asked {
    entries: Vec<Question>,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Question {
    pc: usize,
    pub what: u64,
    /// The ones that are not 0. `TOO_MANY` in the first place if there were more.
    shapes: [u32; 4],
}
impl Question {
    const TOO_MANY: u32 = u32::MAX;
    pub fn shapes(&self) -> impl Iterator<Item = u32> {
        let seen = self.shapes.into_iter().filter(|&s| s != 0);
        seen.take_while(|&s| s != Question::TOO_MANY)
    }
}
impl Asked {
    /// `shape` is 0 if it was no object.
    pub fn note(&mut self, pc: usize, what: u64, shape: u32) {
        if self.entries.is_empty() {
            self.entries = vec![Question::default(); Forwarded::SIZE];
        }
        let entry = &mut self.entries[Forwarded::place(pc)];
        if entry.pc != pc {
            *entry = Question {
                pc,
                what,
                shapes: [shape, 0, 0, 0],
            };
            return;
        }
        if entry.what != what {
            entry.what = 0;
        }
        if shape == 0 || entry.shapes[0] == Question::TOO_MANY || entry.shapes.contains(&shape) {
            return;
        }
        match entry.shapes.iter_mut().find(|s| **s == 0) {
            Some(free) => *free = shape,
            None => entry.shapes[0] = Question::TOO_MANY,
        }
    }
    pub fn at(&self, pc: usize) -> Option<Question> {
        let entry = self.entries.get(Forwarded::place(pc))?;
        (entry.pc == pc && entry.what != 0).then_some(*entry)
    }
    /// Forgets what is no more: ids of shapes get used again.
    pub fn sweep(&mut self, is_dead: impl Fn(u32) -> bool, is_live: impl Fn(u64) -> bool) {
        for entry in self.entries.iter_mut().filter(|e| e.pc != 0) {
            let dead = |&s: &u32| s != 0 && s != Question::TOO_MANY && is_dead(s);
            if entry.what != 0 && !is_live(entry.what) || entry.shapes.iter().any(dead) {
                *entry = Question::default();
            }
        }
    }
}

/// Machine code finds the table's address at the start.
#[repr(C)]
pub struct Shared {
    /// Null until it is worth having.
    entries: *mut Entry,
    /// Which pages have entries, a bit for each: the others need no look in a
    /// collection, which would also be their first use.
    used: u32,
    /// Accesses that would have looked here.
    missed: u32,
    /// Whether there is, or was, more than one realm. All strings have one shape,
    /// but each realm has methods of its own for them.
    many_realms: bool,
}
const PAGE: usize = SIZE / u32::BITS as usize;
/// This many make the table.
const WORTH_IT: u32 = 400;
const LAYOUT: Layout = match Layout::array::<Entry>(SIZE) {
    Ok(layout) => layout,
    Err(_) => unreachable!(),
};

impl Default for Shared {
    fn default() -> Shared {
        Shared {
            entries: std::ptr::null_mut(),
            used: 0,
            missed: 0,
            many_realms: false,
        }
    }
}
impl Drop for Shared {
    fn drop(&mut self) {
        if !self.entries.is_null() {
            // SAFETY: made by `turn_on`.
            unsafe { std::alloc::dealloc(self.entries.cast(), LAYOUT) };
        }
    }
}

impl Shared {
    /// Makes the table. The system hands out its pages when they are used.
    pub fn turn_on(&mut self) {
        if self.entries.is_null() {
            // SAFETY: the layout has a size, and zeros are an entry that
            // matches nothing, as no key is zero.
            self.entries = unsafe { std::alloc::alloc_zeroed(LAYOUT).cast() };
            if self.entries.is_null() {
                std::alloc::handle_alloc_error(LAYOUT);
            }
        }
    }
    #[inline(always)]
    pub fn is_on(&self) -> bool {
        !self.entries.is_null()
    }
    /// `is_on`, for an access that no other cache can help.
    #[inline(always)]
    pub fn is_wanted(&mut self) -> bool {
        self.is_on() || self.miss()
    }
    #[cold]
    fn miss(&mut self) -> bool {
        self.missed += 1;
        if self.missed >= WORTH_IT {
            self.turn_on();
        }
        self.is_on()
    }
    /// Forgets what strings have by way of the prototype of the realms there
    /// are, before there is another, and learns no more of it if one is left.
    pub(crate) fn realm_added(&mut self, is_first: bool) {
        self.many_realms |= !is_first;
        self.sweep(|entry| entry.shape != SHAPE_STRING || entry.how == how::STRING_LENGTH);
    }
    /// Functions of a realm may live on that the runtime does not know any more:
    /// the next one is not alone, even if it seems to be the first.
    pub(crate) fn realm_lost(&mut self) {
        self.many_realms = true;
    }
    /// Takes out the entries that are not to be kept.
    pub(crate) fn sweep(&mut self, keep: impl Fn(&Entry) -> bool) {
        let mut pages = self.used;
        while pages != 0 {
            let page = pages.trailing_zeros() as usize;
            pages &= pages - 1;
            // SAFETY: inside the table, which only this looks at now.
            let entries =
                unsafe { std::slice::from_raw_parts_mut(self.entries.add(page * PAGE), PAGE) };
            let mut any = false;
            for entry in entries.iter_mut().filter(|e| e.key != 0) {
                if keep(entry) {
                    any = true;
                } else {
                    // SAFETY: zeros are an entry that matches nothing.
                    *entry = unsafe { std::mem::zeroed() };
                }
            }
            if !any {
                self.used &= !(1 << page);
            }
        }
    }

    /// The entry for a property of objects of a shape, if it is still good.
    #[inline(always)]
    pub fn find(&self, shape: u32, key: u64, epoch: u32) -> Option<&Entry> {
        if !self.is_on() {
            return None;
        }
        let first = place(shape, key);
        for way in 0..WAYS {
            // SAFETY: the table has a multiple of `WAYS` entries.
            let entry = unsafe { &*self.entries.add(first ^ way) };
            if entry.key == key && entry.shape == shape {
                return (entry.holder == 0 || entry.epoch == epoch).then_some(entry);
            }
        }
        None
    }

    pub fn insert(&mut self, entry: Entry) {
        if self.is_on() {
            let first = place(entry.shape, entry.key);
            self.used |= 1 << (first / PAGE);
            // SAFETY: the table has a multiple of `WAYS` entries.
            let at = |way: usize| unsafe { &mut *self.entries.add(first ^ way) };
            // In the place of what it replaces, else in a free one, else in the
            // first: what is there moves on, and what was in the last goes.
            let same = |way: &usize| at(*way).key == entry.key && at(*way).shape == entry.shape;
            let free = |way: &usize| at(*way).key == 0;
            let found = (0..WAYS).find(same).or_else(|| (0..WAYS).find(free));
            if found.is_none() {
                (1..WAYS).rev().for_each(|way| *at(way) = *at(way - 1));
            }
            *at(found.unwrap_or(0)) = entry;
        }
    }

    /// Keeps what an inline cache is told. `key` has `WRITE` if it was a write.
    pub fn learn(
        &mut self,
        shape: u32,
        key: u64,
        kind: IcKind,
        offset: u32,
        holder: Value,
        epoch: u32,
    ) {
        if shape == SHAPE_STRING && self.many_realms {
            return;
        }
        let (how, holder) = match kind {
            IcKind::Inline => (how::INLINE, 0),
            IcKind::Slots => (how::FAR, 0),
            IcKind::HolderInline => (how::INLINE, holder.0),
            IcKind::HolderSlots => (how::FAR, holder.0),
            IcKind::Absent => (how::ABSENT, u64::MAX),
            IcKind::ArrayLength => (how::ARRAY_LENGTH, 0),
            _ => return,
        };
        self.insert(Entry {
            key,
            shape,
            epoch,
            holder,
            offset,
            how,
        });
    }
    /// The length of strings, under the key for `length`.
    pub fn learn_string_length(&mut self, key: PropertyKey) {
        self.insert(Entry {
            key: key.0,
            shape: SHAPE_STRING,
            epoch: 0,
            holder: 0,
            offset: 0,
            how: how::STRING_LENGTH,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(shape: u32, key: u64) -> Entry {
        Entry {
            key,
            shape,
            epoch: 1,
            holder: 0,
            offset: shape,
            how: how::INLINE,
        }
    }

    /// Reads and writes of properties that share a place stay side by side.
    #[test]
    fn four_with_the_same_place() {
        let mut table = Shared::default();
        table.turn_on();
        // Keys that differ above the bits that matter.
        let keys = [
            0x1000,
            0x1000 | WRITE,
            0x1000 + (16 << 12),
            0x1000 + (32 << 12),
        ];
        assert!(keys.iter().all(|&k| place(9, k) == place(9, 0x1000)));
        for round in 0..3 {
            for &key in &keys {
                if round == 0 {
                    table.insert(entry(9, key));
                }
                assert!(table.find(9, key, 1).is_some());
            }
        }
        // A fifth takes the first place, and only one of the others goes.
        let fifth = 0x1000 + (48 << 12);
        table.insert(entry(9, fifth));
        assert!(table.find(9, fifth, 1).is_some());
        let left = keys.iter().filter(|&&k| table.find(9, k, 1).is_some());
        assert_eq!(left.count(), 3);
        // Again with something else to say: no second entry for it.
        table.insert(Entry {
            offset: 77,
            ..entry(9, fifth)
        });
        assert_eq!(table.find(9, fifth, 1).unwrap().offset, 77);
        // What a prototype had counts for one epoch only.
        table.insert(Entry {
            holder: 16,
            ..entry(9, fifth)
        });
        assert!(table.find(9, fifth, 1).is_some() && table.find(9, fifth, 2).is_none());
        assert!(table.find(8, fifth, 1).is_none());
    }
}
