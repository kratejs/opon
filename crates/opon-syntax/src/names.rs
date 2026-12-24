//! Interned names and strings.
//!
//! Identifiers and string literals share one table. Text is stored as WTF-8
//! (UTF-8 that may also hold lone surrogates as three-byte sequences), because
//! a JavaScript string literal can contain any sequence of 16-bit units. A
//! surrogate *pair* is always stored as one four-byte scalar.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// An index into a [`Names`] table.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Name(pub u32);

#[derive(Default)]
pub struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word) ^ chunk.len() as u64);
        }
    }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.write_u64(n as u64);
    }
    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
}

pub type FxBuild = BuildHasherDefault<FxHasher>;
pub type FxHashMap<K, V> = HashMap<K, V, FxBuild>;

macro_rules! well_known {
    ($($id:ident = $text:expr),* $(,)?) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[repr(u32)]
        enum WellKnown { $($id),* }
        /// Names with fixed indexes in every table.
        #[allow(non_upper_case_globals)]
        pub mod known {
            use super::{Name, WellKnown};
            $(pub const $id: Name = Name(WellKnown::$id as u32);)*
        }
        const WELL_KNOWN: &[&str] = &[$($text),*];
    };
}

well_known! {
    empty = "", star_default = "*default*", default = "default", arguments = "arguments",
    eval = "eval", constructor = "constructor", prototype = "prototype", proto = "__proto__",
    undefined = "undefined", this = "this", new_target = "new.target", length = "length",
    name = "name", get = "get", set = "set", async_ = "async", await_ = "await", of = "of",
    let_ = "let", static_ = "static", yield_ = "yield", as_ = "as", from = "from",
    target = "target", meta = "meta", accessor = "accessor", using = "using", type_ = "type",
    use_strict = "use strict", source = "source", defer = "defer", with = "with",
    // Reserved words, so that a token's kind follows from its name.
    break_ = "break", case = "case", catch = "catch", class = "class", const_ = "const",
    continue_ = "continue", debugger = "debugger", delete = "delete", do_ = "do", else_ = "else",
    enum_ = "enum", export = "export", extends = "extends", false_ = "false", finally = "finally",
    for_ = "for", function = "function", if_ = "if", import = "import", in_ = "in",
    instanceof = "instanceof", new = "new", null = "null", return_ = "return", super_ = "super",
    switch = "switch", throw = "throw", true_ = "true", try_ = "try", typeof_ = "typeof",
    var = "var", void = "void", while_ = "while",
    // Reserved in strict mode only.
    implements = "implements", interface = "interface", package = "package", private = "private",
    protected = "protected", public = "public",
    // Contextual keywords of TypeScript.
    abstract_ = "abstract", asserts = "asserts", declare = "declare", global = "global",
    infer = "infer", is = "is", keyof = "keyof", module = "module", namespace = "namespace",
    out = "out", override_ = "override", readonly = "readonly", require = "require",
    satisfies = "satisfies", unique = "unique",
    anonymous = "anonymous",
}

/// How many names are in every table, in the same places.
pub const KNOWN_COUNT: usize = WELL_KNOWN.len();
/// The text of one of them.
pub fn known_text(name: Name) -> &'static [u8] {
    WELL_KNOWN[name.0 as usize].as_bytes()
}

/// The text of all names lies in one buffer, and the hash table holds only
/// indexes, so a new name costs no allocation of its own.
#[derive(Clone, Debug)]
pub struct Names {
    text: Vec<u8>,
    entries: Vec<Entry>,
    /// Open addressing with linear probing; a power of two in size.
    table: Vec<u32>,
    /// Lists of the parser, for their memory.
    pub(crate) scopes: crate::parser::scope::Scopes,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    start: usize,
    length: u32,
    hash: u32,
}

const VACANT: u32 = u32::MAX;

/// The WTF-8 text of a sequence of names. `list[i]` is that of `Name(i)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameList {
    text: Box<[u8]>,
    ends: Box<[u32]>,
}

impl NameList {
    /// Names whose texts lie one after the other in `text`. `ends` says where
    /// each ends, in ascending order.
    pub fn from_parts(text: Box<[u8]>, ends: Box<[u32]>) -> NameList {
        assert!(ends.is_sorted() && ends.last().is_none_or(|&end| end as usize <= text.len()));
        NameList { text, ends }
    }
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        (0..self.len()).map(|i| &self[i])
    }
}
impl std::ops::Index<usize> for NameList {
    type Output = [u8];
    fn index(&self, i: usize) -> &[u8] {
        let start = i.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.text[start as usize..self.ends[i] as usize]
    }
}
/// Mixes eight bytes at a time; most identifiers fit in one or two rounds.
#[inline]
fn hash_text(text: &[u8]) -> u32 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mix = |hash: u64, word: u64| {
        let product = (hash ^ word) as u128 * K as u128;
        product as u64 ^ (product >> 64) as u64
    };
    let mut hash = text.len() as u64 ^ K;
    let (words, tail) = text.as_chunks::<8>();
    for word in words {
        hash = mix(hash, u64::from_le_bytes(*word));
    }
    let mut last = 0;
    for &b in tail {
        last = last << 8 | b as u64;
    }
    mix(hash, last) as u32
}

impl Default for Names {
    fn default() -> Self {
        Names::new()
    }
}

impl Names {
    pub fn new() -> Names {
        // Every parse starts with the same names; copying the finished table
        // is much cheaper than filling one.
        static KNOWN: std::sync::OnceLock<Names> = std::sync::OnceLock::new();
        KNOWN
            .get_or_init(|| {
                let mut names = Names {
                    text: Vec::new(),
                    entries: Vec::new(),
                    table: vec![VACANT; 512],
                    scopes: Default::default(),
                };
                for text in WELL_KNOWN {
                    names.intern(text);
                }
                names
            })
            .clone()
    }

    /// Takes back all names but those that every table has, to use it again.
    /// False if it has become too large to be worth keeping.
    pub fn recycle(&mut self) -> bool {
        if self.table.len() > 512 || self.text.capacity() > 32 << 10 || self.scopes.is_large() {
            return false;
        }
        let mask = self.table.len() - 1;
        // The newest first, so that none is missed for a vacant slot before it.
        while self.entries.len() > KNOWN_COUNT {
            let index = self.entries.len() as u32 - 1;
            let entry = self.entries.pop().expect("there are more");
            let mut slot = entry.hash as usize & mask;
            while self.table[slot] != index {
                slot = (slot + 1) & mask;
            }
            self.table[slot] = VACANT;
            self.text.truncate(entry.start);
        }
        true
    }

    /// The text of all names but the `skipped` first, for code that outlives
    /// the table.
    pub fn to_list(&self, skipped: usize) -> NameList {
        let start = self
            .entries
            .get(skipped)
            .map_or(self.text.len(), |e| e.start);
        let ends = self.entries[skipped..].iter();
        NameList {
            text: self.text[start..].into(),
            ends: ends
                .map(|e| (e.start + e.length as usize - start) as u32)
                .collect(),
        }
    }

    pub fn intern(&mut self, text: &str) -> Name {
        self.intern_wtf8(text.as_bytes())
    }

    /// Interns WTF-8 text. Surrogate pairs must already be joined.
    pub fn intern_wtf8(&mut self, text: &[u8]) -> Name {
        let hash = hash_text(text);
        let mask = self.table.len() - 1;
        let mut slot = hash as usize & mask;
        loop {
            let index = self.table[slot];
            if index == VACANT {
                break;
            }
            let entry = self.entries[index as usize];
            if entry.hash == hash && self.wtf8(Name(index)) == text {
                return Name(index);
            }
            slot = (slot + 1) & mask;
        }
        let name = Name(self.entries.len() as u32);
        self.table[slot] = name.0;
        self.entries.push(Entry {
            start: self.text.len(),
            length: text.len() as u32,
            hash,
        });
        self.text.extend_from_slice(text);
        if self.entries.len() * 2 > self.table.len() {
            self.grow();
        }
        name
    }

    #[cold]
    fn grow(&mut self) {
        let size = self.table.len() * 2;
        self.table.clear();
        self.table.resize(size, VACANT);
        for (index, entry) in self.entries.iter().enumerate() {
            let mut slot = entry.hash as usize & (size - 1);
            while self.table[slot] != VACANT {
                slot = (slot + 1) & (size - 1);
            }
            self.table[slot] = index as u32;
        }
    }

    pub fn intern_utf16(&mut self, units: &[u16]) -> Name {
        let mut text = Vec::with_capacity(units.len());
        for unit in char::decode_utf16(units.iter().copied()) {
            match unit {
                Ok(c) => push_code_point(&mut text, c as u32),
                Err(e) => push_code_point(&mut text, e.unpaired_surrogate() as u32),
            }
        }
        self.intern_wtf8(&text)
    }

    pub fn wtf8(&self, name: Name) -> &[u8] {
        let entry = self.entries[name.0 as usize];
        &self.text[entry.start..entry.start + entry.length as usize]
    }

    /// The text when it holds no lone surrogate.
    pub fn str(&self, name: Name) -> Option<&str> {
        std::str::from_utf8(self.wtf8(name)).ok()
    }

    /// The text with lone surrogates replaced, for messages.
    pub fn display(&self, name: Name) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(self.wtf8(name))
    }

    pub fn utf16(&self, name: Name) -> Vec<u16> {
        wtf8_to_utf16(self.wtf8(name))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Appends a code point (which may be a surrogate) as WTF-8. A low surrogate
/// that follows a high one already in `text` is joined with it.
pub fn push_code_point(text: &mut Vec<u8>, c: u32) {
    if (0xDC00..0xE000).contains(&c)
        && let [.., 0xED, b1 @ 0xA0..=0xAF, b2] = text[..]
    {
        let high = 0xD000 | ((b1 as u32 & 0x3F) << 6) | (b2 as u32 & 0x3F);
        text.truncate(text.len() - 3);
        return push_code_point(text, 0x10000 + ((high - 0xD800) << 10) + (c - 0xDC00));
    }
    match c {
        0..0x80 => text.push(c as u8),
        0x80..0x800 => text.extend([0xC0 | (c >> 6) as u8, 0x80 | (c & 0x3F) as u8]),
        0x800..0x10000 => text.extend([
            0xE0 | (c >> 12) as u8,
            0x80 | (c >> 6 & 0x3F) as u8,
            0x80 | (c & 0x3F) as u8,
        ]),
        _ => text.extend([
            0xF0 | (c >> 18) as u8,
            0x80 | (c >> 12 & 0x3F) as u8,
            0x80 | (c >> 6 & 0x3F) as u8,
            0x80 | (c & 0x3F) as u8,
        ]),
    }
}

pub fn wtf8_to_utf16(text: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let b = text[i] as u32;
        let at = |k: usize| text[i + k] as u32 & 0x3F;
        let (c, n) = match b {
            0..0x80 => (b, 1),
            0x80..0xE0 => ((b & 0x1F) << 6 | at(1), 2),
            0xE0..0xF0 => ((b & 0x0F) << 12 | at(1) << 6 | at(2), 3),
            _ => ((b & 0x07) << 18 | at(1) << 12 | at(2) << 6 | at(3), 4),
        };
        if c >= 0x10000 {
            out.push((0xD800 + ((c - 0x10000) >> 10)) as u16);
            out.push((0xDC00 + ((c - 0x10000) & 0x3FF)) as u16);
        } else {
            out.push(c as u16);
        }
        i += n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surrogates_round_trip_and_join() {
        let mut names = Names::new();
        let units = [0x61, 0xD800, 0x62, 0xD83D, 0xDE00, 0xDC00];
        let name = names.intern_utf16(&units);
        assert_eq!(names.utf16(name), units);
        let mut text = Vec::new();
        push_code_point(&mut text, 0xD83D);
        push_code_point(&mut text, 0xDE00);
        assert_eq!(text, "😀".as_bytes());
        assert_eq!(names.str(known::use_strict), Some("use strict"));
    }

    /// A table that is used again gives the same numbers as a new one.
    #[test]
    fn recycling() {
        let mut used = Names::new();
        for round in 0..20 {
            let mut new = Names::new();
            for i in 0..150 {
                let text = format!("name{}", i * (round + 1) % 97);
                assert_eq!(used.intern(&text), new.intern(&text));
            }
            assert_eq!(used.to_list(KNOWN_COUNT), new.to_list(KNOWN_COUNT));
            assert_eq!(used.intern("await"), known::await_);
            if round < 19 {
                assert!(used.recycle() && used.len() == KNOWN_COUNT);
            }
        }
        (0..1000).for_each(|i| {
            used.intern(&format!("another{i}"));
        });
        assert!(!used.recycle(), "it has grown");
    }
}
