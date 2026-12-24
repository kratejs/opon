//! The insertion-ordered hash table behind `Map` and `Set`.
//!
//! Entries stand in one vector in the order they were added. A power-of-two
//! index of `u32`s, probed linearly and at most half full, finds them: each
//! holds an entry's position and, in the bits that leaves, part of its hash.
//! A removed entry stays as a gap until the table is rebuilt. A table of up to
//! `UNINDEXED` entries has no index and is searched from the start.
//!
//! Every entry has a serial number that only grows. A cursor remembers the
//! next one it wants, so it finds its place again whatever happened to the
//! table in the meantime.

use crate::bigint;
use crate::cell::Kind;
use crate::convert::strict_equals;
use crate::value::Value;

/// Machine code relies on the layout of this and what follows.
#[repr(C)]
pub(crate) struct Entry<V> {
    /// Empty when removed.
    pub key: Value,
    pub value: V,
    serial: u64,
}

#[repr(C)]
pub(crate) struct Table<V> {
    /// Where the entries are, and how many, for machine code: a copy of what
    /// `entries` knows, made anew whenever that changes.
    data: *const Entry<V>,
    count: usize,
    /// All entries before this one are removed.
    first: usize,
    /// Changes when entries move.
    epoch: u32,
    entries: Vec<Entry<V>>,
    /// Entries that fit until the next `rebuild`.
    room: usize,
    index: Box<[u32]>,
    /// Entries that are not removed.
    live: usize,
    next_serial: u64,
}

/// Offsets for machine code.
pub(crate) mod layout {
    use super::*;
    use std::mem::offset_of;
    pub const DATA: usize = offset_of!(Table<u64>, data);
    pub const COUNT: usize = offset_of!(Table<u64>, count);
    pub const FIRST: usize = offset_of!(Table<u64>, first);
    pub const EPOCH: usize = offset_of!(Table<u64>, epoch);
    pub const CURSOR_AT: usize = offset_of!(Cursor, at);
    pub const CURSOR_SERIAL: usize = offset_of!(Cursor, serial);
    pub const CURSOR_EPOCH: usize = offset_of!(Cursor, epoch);
    pub const SERIAL_IN_MAP: usize = offset_of!(Entry<u64>, serial);
    pub const SERIAL_IN_SET: usize = offset_of!(Entry<()>, serial);
    // The value comes after the key.
    const _: () = assert!(offset_of!(Entry<u64>, value) == 8 && offset_of!(Entry<u64>, key) == 0);
}

const FREE: u32 = u32::MAX;
/// A slot whose entry is gone, in the middle of a probe sequence.
const GONE: u32 = u32::MAX - 1;
const MIN_ENTRIES: usize = 4;
const UNINDEXED: usize = 8;

/// The one representation of a key that the table uses: integral doubles are
/// int32s, and there is no -0.
#[inline(always)]
pub(crate) fn normalize(key: Value) -> Value {
    if key.is_double() {
        let n = key.as_double();
        return if n == 0.0 {
            Value::ZERO
        } else {
            Value::number(n)
        };
    }
    key
}

/// The hash of a normalized key.
#[inline(always)]
fn hash(key: Value) -> u32 {
    let mix = |n: u64| (n.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as u32;
    if !key.is_cell() {
        return mix(key.0);
    }
    match key.kind() {
        Some(Kind::String) => mix(key.as_string().expect("a string").hash() as u64),
        Some(Kind::BigInt) => mix(bigint::int(key).to_u64_wrapping()),
        // Cells are aligned and do not move.
        _ => mix(key.0 >> 4),
    }
}

/// `SameValue` of normalized keys.
#[inline(always)]
fn same(a: Value, b: Value) -> bool {
    a == b || a.is_cell() && b.is_cell() && strict_equals(a, b)
}

impl<V: Copy> Table<V> {
    pub fn new() -> Table<V> {
        Table {
            data: std::ptr::null(),
            count: 0,
            first: 0,
            epoch: 0,
            entries: Vec::new(),
            room: 0,
            index: Box::new([]),
            live: 0,
            next_serial: 0,
        }
    }
    /// The entries have another place or number.
    #[inline(always)]
    fn note_entries(&mut self) {
        (self.data, self.count) = (self.entries.as_ptr(), self.entries.len());
    }
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.live
    }
    /// Entries in order.
    pub fn iter(&self) -> impl Iterator<Item = &Entry<V>> {
        self.entries.iter().filter(|e| !e.key.is_empty())
    }
    /// All of them with those that were removed, whose key is empty and whose
    /// value the default: for marking.
    pub fn all(&self) -> &[Entry<V>] {
        &self.entries
    }
    /// The memory it owns.
    pub fn bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry<V>>() + self.index.len() * 4
    }

    /// The bits of a slot that hold the position of an entry. There is one
    /// more than positions need, so that no slot in use looks like `GONE`.
    #[inline(always)]
    fn mask(&self) -> u32 {
        self.index.len() as u32 - 1
    }

    /// The slot, if there are any, and the position of a normalized key.
    #[inline(always)]
    fn find(&self, key: Value) -> Option<(usize, usize)> {
        if self.index.is_empty() {
            return self.find_in_list(key).map(|at| (usize::MAX, at));
        }
        self.find_hashed(key, hash(key))
    }
    /// The position of a normalized key without an index. The key of a removed
    /// entry is like no other.
    #[inline(always)]
    fn find_in_list(&self, key: Value) -> Option<usize> {
        for (at, e) in self.entries.iter().enumerate() {
            if e.key == key {
                return Some(at);
            }
        }
        // Only these can be the same without being the same word.
        if !(key.is_string() || key.is_bigint()) {
            return None;
        }
        for (at, e) in self.entries.iter().enumerate() {
            if e.key.is_cell() && strict_equals(e.key, key) {
                return Some(at);
            }
        }
        None
    }
    /// Likewise, with an index, for a key with this hash.
    #[inline(always)]
    fn find_hashed(&self, key: Value, hash: u32) -> Option<(usize, usize)> {
        if self.live == 0 {
            return None;
        }
        let mask = self.mask();
        let mut slot = hash & mask;
        loop {
            // SAFETY: masked by the length less one. The index is not empty,
            // as the table is not.
            let found = unsafe { *self.index.get_unchecked(slot as usize) };
            if found == FREE {
                return None;
            }
            if (found ^ hash) & !mask == 0 && found != GONE {
                let at = (found & mask) as usize;
                if same(self.entries[at].key, key) {
                    return Some((slot as usize, at));
                }
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    pub fn has(&self, key: Value) -> bool {
        self.find(normalize(key)).is_some()
    }
    #[inline]
    pub fn get(&self, key: Value) -> Option<V> {
        self.find(normalize(key))
            .map(|(_, at)| self.entries[at].value)
    }

    /// Adds or replaces. Returns how much more memory the table now owns.
    #[inline]
    pub fn set(&mut self, key: Value, value: V) -> usize {
        let key = normalize(key);
        if let Some((_, at)) = self.find(key) {
            self.entries[at].value = value;
            return 0;
        }
        self.add(key, value)
    }

    /// Adds a normalized key that is not there.
    #[inline]
    pub fn add(&mut self, key: Value, value: V) -> usize {
        let mut grown = 0;
        if self.entries.len() == self.room {
            let before = self.bytes();
            self.rebuild();
            grown = self.bytes().saturating_sub(before);
        }
        if !self.index.is_empty() {
            self.insert_index(hash(key), self.entries.len());
        }
        self.entries.push(Entry {
            key,
            value,
            serial: self.next_serial,
        });
        self.note_entries();
        self.next_serial += 1;
        self.live += 1;
        grown
    }

    #[inline(always)]
    fn insert_index(&mut self, hash: u32, at: usize) {
        let mask = self.mask();
        let mut slot = hash & mask;
        while self.index[slot as usize] < GONE {
            slot = (slot + 1) & mask;
        }
        self.index[slot as usize] = hash & !mask | at as u32;
    }

    /// Drops removed entries and makes the table the right size.
    #[cold]
    #[inline(never)]
    fn rebuild(&mut self) {
        if self.live < self.entries.len() {
            self.entries.retain(|e| !e.key.is_empty());
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.first = 0;
        // Room to grow by a third at least, or adding and removing in turn
        // would rebuild all the time.
        let capacity = (self.live + self.live / 3 + 1)
            .next_power_of_two()
            .max(MIN_ENTRIES);
        assert!(capacity <= 1 << 30, "a collection has too many entries");
        if self.entries.capacity() > capacity {
            self.entries.shrink_to(capacity);
        } else {
            self.entries.reserve_exact(capacity - self.entries.len());
        }
        self.room = capacity;
        if capacity <= UNINDEXED {
            self.index = Box::new([]);
        } else {
            self.index = vec![FREE; capacity * 2].into_boxed_slice();
            for at in 0..self.entries.len() {
                self.insert_index(hash(self.entries[at].key), at);
            }
        }
        self.note_entries();
    }

    #[inline]
    pub fn remove(&mut self, key: Value) -> bool
    where
        V: Default,
    {
        let key = normalize(key);
        let Some((slot, at)) = self.find(key) else {
            return false;
        };
        if let Some(slot) = self.index.get_mut(slot) {
            *slot = GONE;
        }
        self.entries[at].key = Value::EMPTY;
        self.entries[at].value = V::default();
        self.live -= 1;
        if at == self.first {
            // So that a queue finds its oldest entry at once.
            while self
                .entries
                .get(self.first)
                .is_some_and(|e| e.key.is_empty())
            {
                self.first += 1;
            }
        }
        if self.entries.len() > 32 && self.live < self.entries.len() / 4 {
            self.rebuild();
        }
        true
    }

    pub fn clear(&mut self) {
        self.entries = Vec::new();
        self.note_entries();
        self.room = 0;
        self.index = Box::new([]);
        self.live = 0;
        self.first = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }
}

/// A place in a table that stays right when the table changes.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct Cursor {
    at: usize,
    /// The number of the entry wanted next, or a lower one.
    serial: u64,
    epoch: u32,
}

impl Cursor {
    pub fn new<V>(table: &Table<V>) -> Cursor {
        Cursor {
            at: table.first,
            serial: 0,
            epoch: table.epoch,
        }
    }
    /// The next entry, which may have been added since the last call.
    #[inline(always)]
    pub fn next<V: Copy>(&mut self, table: &Table<V>) -> Option<(Value, V)> {
        if self.epoch != table.epoch {
            self.at = table.entries.partition_point(|e| e.serial < self.serial);
            self.epoch = table.epoch;
        }
        self.at = self.at.max(table.first);
        while let Some(entry) = table.entries.get(self.at) {
            self.at += 1;
            if !entry.key.is_empty() {
                self.serial = entry.serial + 1;
                return Some((entry.key, entry.value));
            }
        }
        self.serial = table.next_serial;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_survive_changes() {
        let mut table: Table<i32> = Table::new();
        for i in 0..100 {
            table.set(Value::int(i), i);
        }
        let mut cursor = Cursor::new(&table);
        for i in 0..50 {
            assert_eq!(cursor.next(&table), Some((Value::int(i), i)));
        }
        // Enough to compact the table under the cursor.
        for i in (0..95).filter(|i| *i != 70) {
            assert!(table.remove(Value::int(i)));
        }
        assert!(table.entries.len() < 32);
        table.set(Value::int(3), 3);
        let rest: Vec<i32> = std::iter::from_fn(|| cursor.next(&table))
            .map(|e| e.1)
            .collect();
        assert_eq!(rest, [70, 95, 96, 97, 98, 99, 3]);
        table.clear();
        assert_eq!(cursor.next(&table), None);
        table.set(Value::int(8), 8);
        assert_eq!(cursor.next(&table), Some((Value::int(8), 8)));
    }

    #[test]
    fn keys_are_normalized() {
        let mut table: Table<()> = Table::new();
        table.set(Value::double(-0.0), ());
        table.set(Value::double(7.0), ());
        table.set(Value::NAN, ());
        assert!(table.has(Value::int(0)) && table.has(Value::int(7)));
        assert!(table.has(Value::double(f64::NAN)) && !table.has(Value::int(8)));
    }

    /// Around the size from which there is an index, against a plain list.
    #[test]
    fn like_a_list() {
        let (mut table, mut want) = (Table::<i32>::new(), Vec::<(i32, i32)>::new());
        let mut x = 5u32;
        for step in 0..30_000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let key = (x >> 16) as i32 % if step / 1000 % 3 == 0 { 40 } else { 11 };
            let known = want.iter().position(|w| w.0 == key);
            match x >> 8 & 3 {
                0 => {
                    assert_eq!(table.remove(Value::int(key)), known.is_some());
                    known.map(|at| want.remove(at));
                }
                1 if step % 500 == 0 => {
                    table.clear();
                    want.clear();
                }
                _ => {
                    table.set(Value::int(key), step);
                    match known {
                        Some(at) => want[at].1 = step,
                        None => want.push((key, step)),
                    }
                }
            }
            let all: Vec<_> = table.iter().map(|e| (e.key.as_int(), e.value)).collect();
            assert_eq!(all, want);
            assert_eq!(table.len(), want.len());
            let get = want.iter().find(|w| w.0 == key).map(|w| w.1);
            assert_eq!(table.get(Value::int(key)), get);
        }
    }

    #[test]
    fn adding_and_removing_in_turn_stays_small() {
        let mut table: Table<()> = Table::new();
        for i in 0..100_000 {
            table.set(Value::int(i), ());
            assert!(i < 10 || table.remove(Value::int(i - 10)));
            let oldest = Cursor::new(&table).next(&table).unwrap().0;
            assert_eq!(oldest, Value::int((i - 9).max(0)));
        }
        assert!(table.bytes() < 4096);
    }
}
