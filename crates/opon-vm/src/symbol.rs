//! Symbols, private names and property keys.

use crate::cell::{Cell, Kind};
use crate::runtime::Runtime;
use crate::string::{JsString, Text};
use crate::value::{NUMBER_TAG, Value};
use std::ptr::NonNull;

pub mod sym_flag {
    /// A `#name`. Never visible to user code; proxies and `ownKeys` skip it.
    pub const PRIVATE: u16 = 1;
    /// Made by `Symbol.for`.
    pub const REGISTERED: u16 = 2;
}

#[repr(C)]
pub struct SymbolCell {
    pub header: Cell,
    /// A string or undefined.
    pub description: Value,
    pub hash: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Symbol(NonNull<SymbolCell>);

impl Symbol {
    /// # Safety
    /// `addr` is the address of a live symbol cell.
    #[inline(always)]
    pub unsafe fn from_cell(addr: u64) -> Symbol {
        // SAFETY: by the contract.
        Symbol(unsafe { NonNull::new_unchecked(addr as *mut SymbolCell) })
    }
    #[inline(always)]
    pub fn addr(self) -> u64 {
        self.0.as_ptr() as u64
    }
    fn cell(&self) -> &SymbolCell {
        // SAFETY: a `Symbol` always points at a live symbol cell.
        unsafe { self.0.as_ref() }
    }
    pub fn description(self) -> Value {
        self.cell().description
    }
    pub fn is_private(self) -> bool {
        self.cell().header.flags & sym_flag::PRIVATE != 0
    }
    pub fn is_registered(self) -> bool {
        self.cell().header.flags & sym_flag::REGISTERED != 0
    }
    pub fn hash(self) -> u32 {
        self.cell().hash
    }
}

impl Runtime {
    pub fn new_symbol(&mut self, description: Option<JsString>, flags: u16) -> Symbol {
        let header = Cell {
            shape: 0,
            kind: Kind::Symbol,
            gc: 0,
            flags,
        };
        let cell = self
            .alloc_cell(size_of::<SymbolCell>(), header)
            .cast::<SymbolCell>();
        self.symbol_count = self.symbol_count.wrapping_add(1);
        let hash = self.symbol_count.wrapping_mul(0x9E37_79B1) | 1;
        // SAFETY: fresh cell of sufficient size; the header is already there.
        unsafe {
            (*cell.as_ptr()).description = description.map_or(Value::UNDEFINED, Value::from);
            (*cell.as_ptr()).hash = hash;
        }
        Symbol(cell)
    }
}

/// A property key: an interned string, a symbol, or an array index.
///
/// A string that spells an array index ("0" to "4294967294") is always held as
/// the index. Equality is a compare of words. The encoding is that of a
/// `Value`, except that an index covers all 32 bits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct PropertyKey(pub u64);

/// A key, taken apart.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Index(u32),
    String(JsString),
    Symbol(Symbol),
}

impl PropertyKey {
    /// No key. Marks deleted entries.
    pub const NONE: PropertyKey = PropertyKey(0);
    /// One past the largest array index.
    pub const INDEX_END: u32 = u32::MAX;

    #[inline(always)]
    pub fn index(n: u32) -> PropertyKey {
        debug_assert!(n != u32::MAX);
        PropertyKey(NUMBER_TAG | n as u64)
    }
    #[inline(always)]
    pub fn symbol(s: Symbol) -> PropertyKey {
        PropertyKey(s.addr())
    }
    #[inline(always)]
    pub fn as_index(self) -> Option<u32> {
        if self.0 >= NUMBER_TAG {
            Some(self.0 as u32)
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn is_index(self) -> bool {
        self.0 >= NUMBER_TAG
    }
    #[inline]
    pub fn get(self) -> Key {
        match self.as_index() {
            Some(n) => Key::Index(n),
            // SAFETY: a key that is not an index points at a live cell.
            None => unsafe {
                if (*(self.0 as *const Cell)).kind == Kind::Symbol {
                    Key::Symbol(Symbol::from_cell(self.0))
                } else {
                    Key::String(JsString::from_cell(self.0))
                }
            },
        }
    }
    pub fn as_symbol(self) -> Option<Symbol> {
        match self.get() {
            Key::Symbol(s) => Some(s),
            _ => None,
        }
    }
    pub fn is_symbol(self) -> bool {
        self.as_symbol().is_some()
    }
    pub fn is_private(self) -> bool {
        self.as_symbol().is_some_and(Symbol::is_private)
    }
    #[inline]
    pub fn hash(self) -> u32 {
        match self.get() {
            Key::Index(n) => n.wrapping_mul(0x9E37_79B1),
            Key::String(s) => s.hash(),
            Key::Symbol(s) => s.hash(),
        }
    }
    /// What the collector marks for this key.
    pub(crate) fn cell(self) -> Option<NonNull<Cell>> {
        if self.is_index() {
            None
        } else {
            NonNull::new(self.0 as *mut Cell)
        }
    }
    /// The string or symbol that user code sees.
    pub fn to_value(self, rt: &mut Runtime) -> Value {
        match self.get() {
            Key::Index(n) => rt.index_string(n).into(),
            Key::String(s) => s.into(),
            Key::Symbol(s) => s.into(),
        }
    }
    /// For messages: `foo`, `0` or `Symbol(foo)`.
    pub fn display(self) -> String {
        match self.get() {
            Key::Index(n) => n.to_string(),
            Key::String(s) => s.to_rust_string(),
            Key::Symbol(s) => {
                let text = s.description().as_string().map(|d| d.to_rust_string());
                let text = text.unwrap_or_default();
                if s.is_private() {
                    format!("#{text}")
                } else {
                    format!("Symbol({text})")
                }
            }
        }
    }
}

impl std::fmt::Debug for PropertyKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 {
            f.write_str("<none>")
        } else {
            f.write_str(&self.display())
        }
    }
}

/// Parses "0" to "4294967294" without leading zeros.
#[inline]
pub fn parse_index(text: Text) -> Option<u32> {
    let len = text.len();
    if len == 0 || len > 10 {
        return None;
    }
    let first = text.at(0);
    if !(b'0' as u16..=b'9' as u16).contains(&first) || first == b'0' as u16 && len > 1 {
        return None;
    }
    let mut n: u64 = 0;
    for unit in text.units() {
        let digit = unit.wrapping_sub(b'0' as u16);
        if digit > 9 {
            return None;
        }
        n = n * 10 + digit as u64;
    }
    (n < u32::MAX as u64).then_some(n as u32)
}

/// The interned strings of a runtime, but for the empty one and those of one
/// Latin-1 unit, which `Runtime::shared_string` knows. Entries are weak: a
/// collection drops those that nothing else refers to.
#[derive(Default)]
pub struct InternTable {
    /// Open addressing; the length is a power of two. Zero is a free entry.
    slots: Vec<u64>,
    count: usize,
}

impl InternTable {
    /// Enough for what every realm has.
    const SIZE: usize = 512;

    fn find(&self, hash: u32, text: Text) -> Result<JsString, usize> {
        if self.slots.is_empty() {
            return Err(0);
        }
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let word = self.slots[i];
            if word == 0 {
                return Err(i);
            }
            // SAFETY: entries are live strings: dead ones are removed by the
            // collection that finds them dead.
            let s = unsafe { JsString::from_cell(word) };
            if s.hash() == hash && s.text() == text {
                return Ok(s);
            }
            i = (i + 1) & mask;
        }
    }

    /// Adds a string that `find` has not found.
    fn insert(&mut self, s: JsString) {
        if (self.count + 1) * 4 > self.slots.len() * 3 {
            let size = (self.slots.len() * 2).max(Self::SIZE);
            self.rebuild(size, |_| true);
        }
        debug_assert!(self.find(s.hash(), s.text()).is_err(), "interned twice");
        let mask = self.slots.len() - 1;
        let mut i = s.hash() as usize & mask;
        while self.slots[i] != 0 {
            i = (i + 1) & mask;
        }
        self.slots[i] = s.addr();
        self.count += 1;
    }

    fn rebuild(&mut self, size: usize, keep: impl Fn(JsString) -> bool) {
        let old = std::mem::replace(&mut self.slots, vec![0; size]);
        self.count = 0;
        for word in old.into_iter().filter(|&w| w != 0) {
            // SAFETY: called before dead strings are freed.
            let s = unsafe { JsString::from_cell(word) };
            if keep(s) {
                let mask = size - 1;
                let mut i = s.hash() as usize & mask;
                while self.slots[i] != 0 {
                    i = (i + 1) & mask;
                }
                self.slots[i] = word;
                self.count += 1;
            }
        }
    }

    /// Drops dead entries. Runs after marking, before anything is freed.
    pub(crate) fn sweep(&mut self, is_live: impl Fn(JsString) -> bool) {
        // Mostly there is none.
        // SAFETY: called before dead strings are freed.
        let dead = |&word: &u64| word != 0 && !is_live(unsafe { JsString::from_cell(word) });
        if self.slots.iter().any(dead) {
            self.rebuild(self.slots.len(), is_live);
        }
    }
}

impl Runtime {
    /// The unique interned string with this text.
    pub fn intern(&mut self, s: JsString) -> JsString {
        if let Some(interned) = s.known_interned() {
            return interned;
        }
        if let Some(shared) = self.shared_string(s.text()) {
            return shared;
        }
        match self.interned.find(s.hash(), s.text()) {
            Ok(interned) => {
                s.redirect_to(interned);
                interned
            }
            Err(_) => {
                use crate::string::str_flag::{ROPE, SLICE};
                // Only a flat string can be the interned one.
                let flat = if s.flags() & (ROPE | SLICE) != 0 {
                    self.copy_flat(s.text())
                } else {
                    s
                };
                flat.hash();
                self.interned.insert(flat);
                flat.set_interned();
                if flat != s {
                    s.redirect_to(flat);
                }
                flat
            }
        }
    }

    /// The property key with this text. Makes no string if there is one.
    pub fn text_key(&mut self, text: Text) -> PropertyKey {
        if let Some(n) = parse_index(text) {
            return PropertyKey::index(n);
        }
        PropertyKey(self.intern_text(text).addr())
    }

    /// The unique interned string with this text.
    pub fn intern_text(&mut self, text: Text) -> JsString {
        if let Some(shared) = self.shared_string(text) {
            return shared;
        }
        let hash = text.hash();
        if let Ok(interned) = self.interned.find(hash, text) {
            return interned;
        }
        let s = self.copy_flat(text);
        s.set_hash(hash);
        self.interned.insert(s);
        s.set_interned();
        s
    }

    /// The string with this text if there is one from the start. It counts as
    /// interned.
    #[inline]
    fn shared_string(&self, text: Text) -> Option<JsString> {
        match text.len() {
            0 => Some(self.empty),
            1 => self.char_strings.get(text.at(0) as usize).copied(),
            _ => None,
        }
    }

    pub fn intern_str(&mut self, text: &str) -> JsString {
        if text.is_ascii() {
            return self.intern_text(Text::Latin1(text.as_bytes()));
        }
        let s = self.new_string(text);
        self.intern(s)
    }

    /// The key for a string that is interned already and no index, as names in
    /// programs are.
    #[inline(always)]
    pub(crate) fn known_name(&self, s: JsString) -> Option<PropertyKey> {
        let interned = s.known_interned()?;
        (interned.flags() & crate::string::str_flag::IS_INDEX == 0)
            .then(|| PropertyKey(interned.addr()))
    }

    #[inline]
    pub fn string_key(&mut self, s: JsString) -> PropertyKey {
        if let Some(interned) = s.known_interned() {
            if interned.flags() & crate::string::str_flag::IS_INDEX != 0
                && let Some(n) = parse_index(interned.text())
            {
                return PropertyKey::index(n);
            }
            return PropertyKey(interned.addr());
        }
        if let Some(n) = parse_index(s.text()) {
            return PropertyKey::index(n);
        }
        PropertyKey(self.intern(s).addr())
    }

    pub fn key(&mut self, text: &str) -> PropertyKey {
        if text.is_ascii() {
            return self.text_key(Text::Latin1(text.as_bytes()));
        }
        let s = self.new_string(text);
        self.string_key(s)
    }

    pub fn index_string(&mut self, n: u32) -> JsString {
        let mut buffer = [0u8; 10];
        let mut at = buffer.len();
        let mut rest = n;
        loop {
            at -= 1;
            buffer[at] = b'0' + (rest % 10) as u8;
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        self.new_latin1(&buffer[at..])
    }
}
