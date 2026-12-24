//! Integer-keyed properties of objects that have too few of them, too far
//! apart, for a vector.
//!
//! The entries are in the order they came in, which nearly always is that of
//! their keys, with a hash index beside them once there are more than a few. So
//! listing the keys in order seldom has to sort.

use crate::shape::attr;
use crate::value::Value;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Entry {
    pub key: u32,
    pub attrs: u8,
    /// `EMPTY` once removed. The key stays, so that `sorted` stays true.
    pub value: Value,
}

/// Tables longer than this get an index.
const UNINDEXED: usize = 8;

#[repr(C)]
pub struct SparseMap {
    entries: Vec<Entry>,
    /// Open addressing over `entry + 1`; the length is a power of two. Empty
    /// while the table is short.
    index: Vec<u32>,
    live: usize,
    /// The keys in `entries` ascend.
    sorted: bool,
    /// No entry has ever been anything but a plain data property.
    plain: bool,
    /// No key is larger.
    max: u32,
}

impl Default for SparseMap {
    fn default() -> Self {
        SparseMap {
            entries: Vec::new(),
            index: Vec::new(),
            live: 0,
            sorted: true,
            plain: true,
            max: 0,
        }
    }
}

impl SparseMap {
    pub fn with_capacity(count: usize) -> SparseMap {
        SparseMap {
            entries: Vec::with_capacity(count),
            ..Default::default()
        }
    }

    pub fn len(&self) -> usize {
        self.live
    }
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }
    /// Memory outside the heap.
    pub fn bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>() + self.index.capacity() * size_of::<u32>()
    }

    /// Where in the index to look first. The high bits of the product depend
    /// on all of the key: keys are often multiples of a power of two.
    #[inline(always)]
    fn home(&self, key: u32) -> usize {
        let bits = self.index.len().trailing_zeros();
        (key.wrapping_mul(0x9E37_79B1) >> (32 - bits)) as usize
    }

    #[inline]
    fn find(&self, key: u32) -> Option<usize> {
        if self.index.is_empty() {
            let is_it = |e: &Entry| e.key == key && !e.value.is_empty();
            return self.entries.iter().position(is_it);
        }
        let mask = self.index.len() - 1;
        let mut i = self.home(key);
        loop {
            match self.index[i] {
                0 => return None,
                n if self.entries[n as usize - 1].key == key => return Some(n as usize - 1),
                _ => i = (i + 1) & mask,
            }
        }
    }

    #[inline]
    pub fn get(&self, key: u32) -> Option<(Value, u8)> {
        let e = &self.entries[self.find(key)?];
        Some((e.value, e.attrs))
    }
    #[inline]
    pub fn contains(&self, key: u32) -> bool {
        self.find(key).is_some()
    }

    /// Adds or replaces an entry. Returns whether the table had to grow, a good
    /// moment to think about another representation.
    #[inline]
    pub fn insert(&mut self, key: u32, value: Value, attrs: u8) -> bool {
        debug_assert!(!value.is_empty());
        self.plain &= attrs == attr::ALL;
        if let Some(i) = self.find(key) {
            self.entries[i].value = value;
            self.entries[i].attrs = attrs;
            return false;
        }
        let grows = self.entries.len() == self.entries.capacity();
        if grows {
            self.make_room();
        }
        self.sorted &= self.entries.last().is_none_or(|e| e.key < key);
        self.max = self.max.max(key);
        self.live += 1;
        self.entries.push(Entry { key, attrs, value });
        let n = self.entries.len();
        if n > UNINDEXED || !self.index.is_empty() {
            if n * 4 > self.index.len() * 3 {
                self.build_index();
            } else {
                self.index_entry(n - 1);
            }
        }
        grows
    }

    #[cold]
    #[inline(never)]
    fn make_room(&mut self) {
        // Many removed ones: their room will do.
        if self.live * 4 < self.entries.len() * 3 {
            self.entries.retain(|e| !e.value.is_empty());
            self.build_index();
        } else {
            self.entries.reserve_exact(self.entries.len().max(4));
        }
    }

    fn build_index(&mut self) {
        let n = self.entries.len();
        if n <= UNINDEXED {
            self.index.clear();
            return;
        }
        let size = (self.entries.capacity().max(n) * 4 / 3 + 1).next_power_of_two();
        self.index.clear();
        self.index.resize(size, 0);
        (0..n).for_each(|i| self.index_entry(i));
    }

    #[inline]
    fn index_entry(&mut self, i: usize) {
        if self.entries[i].value.is_empty() {
            return;
        }
        let mask = self.index.len() - 1;
        let mut at = self.home(self.entries[i].key);
        while self.index[at] != 0 {
            at = (at + 1) & mask;
        }
        self.index[at] = i as u32 + 1;
    }

    pub fn remove(&mut self, key: u32) {
        let Some(at) = self.find(key) else { return };
        if !self.index.is_empty() {
            self.unindex(key, at);
        }
        self.live -= 1;
        self.entries[at].value = Value::EMPTY;
        // So that a table used as a stack stays short.
        while self.entries.last().is_some_and(|e| e.value.is_empty()) {
            self.entries.pop();
        }
    }

    /// Takes an entry out of the index and moves back those that it kept from
    /// their places.
    fn unindex(&mut self, key: u32, at: usize) {
        let mask = self.index.len() - 1;
        let mut hole = self.home(key);
        while self.index[hole] as usize != at + 1 {
            hole = (hole + 1) & mask;
        }
        let mut i = hole;
        loop {
            i = (i + 1) & mask;
            let n = self.index[i];
            if n == 0 {
                break;
            }
            let home = self.home(self.entries[n as usize - 1].key);
            // Unless its place lies after the hole.
            if (i.wrapping_sub(home) & mask) >= (i.wrapping_sub(hole) & mask) {
                self.index[hole] = n;
                hole = i;
            }
        }
        self.index[hole] = 0;
    }

    /// The entries, in no order.
    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| !e.value.is_empty())
    }

    /// The entries by ascending key.
    pub fn sorted(&mut self) -> impl DoubleEndedIterator<Item = &Entry> {
        self.sort();
        self.entries.iter().filter(|e| !e.value.is_empty())
    }

    fn sort(&mut self) {
        if !self.sorted {
            self.entries.retain(|e| !e.value.is_empty());
            // Quick for what is nearly sorted already.
            self.entries.sort_by_key(|e| e.key);
            self.sorted = true;
            self.build_index();
        }
    }

    /// The first key from `key` on.
    pub fn next_from(&mut self, key: u32) -> Option<u32> {
        self.sort();
        let at = self.entries.partition_point(|e| e.key < key);
        let next = self.entries[at..].iter().find(|e| !e.value.is_empty());
        next.map(|e| e.key)
    }
    /// The last key before `end`.
    pub fn last_before(&mut self, end: u64) -> Option<u32> {
        self.sort();
        let at = self.entries.partition_point(|e| (e.key as u64) < end);
        let mut before = self.entries[..at].iter().rev();
        before.find(|e| !e.value.is_empty()).map(|e| e.key)
    }

    /// Gives every entry another key: `change` reverses their order.
    pub fn reverse_keys(&mut self, change: impl Fn(u32) -> u32) {
        self.sort();
        self.entries.retain(|e| !e.value.is_empty());
        self.entries.reverse();
        self.entries.iter_mut().for_each(|e| e.key = change(e.key));
        self.max = self.entries.last().map_or(0, |e| e.key);
        self.build_index();
    }

    /// Whether every entry is a plain data property.
    pub fn is_plain(&self) -> bool {
        self.plain
    }

    /// The length of a vector for these entries, if that would be smaller.
    pub fn fits_vector(&self) -> Option<usize> {
        let len = self.max as usize + 1;
        (self.plain && len <= self.live * 2).then_some(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Against a map of the standard library, with keys that collide.
    #[test]
    fn like_a_map() {
        let mut x = 7u32;
        let mut random = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        for (range, scale) in [(6, 1), (40, 1 << 20), (3000, 1000), (100_000, 1)] {
            let (mut map, mut want) = (SparseMap::default(), BTreeMap::new());
            for step in 0..20_000i32 {
                let key = random() % range * scale;
                if random() % 5 < 2 + (step as u32 / 5000) % 2 {
                    map.remove(key);
                    want.remove(&key);
                } else {
                    let attrs = (random() % 8) as u8;
                    map.insert(key, Value::int(step), attrs);
                    want.insert(key, (Value::int(step), attrs));
                }
                assert_eq!(map.len(), want.len());
                let key = random() % range * scale;
                assert_eq!(
                    map.get(key).map(|(v, a)| (v.0, a)),
                    want.get(&key).map(|&(v, a)| (v.0, a))
                );
                if step % 97 == 0 {
                    assert_eq!(map.next_from(key), want.range(key..).next().map(|e| *e.0));
                    let end = key as u64;
                    let last = want.range(..key).next_back().map(|e| *e.0);
                    assert_eq!(map.last_before(end), last);
                    assert!(map.sorted().map(|e| e.key).eq(want.keys().copied()));
                }
            }
        }
    }

    #[test]
    fn reversed() {
        let mut map = SparseMap::default();
        (0..100).for_each(|i| _ = map.insert(i * 50, Value::int(i as i32), attr::ALL));
        map.remove(50);
        map.reverse_keys(|k| 9999 - k);
        assert_eq!(map.next_from(0), Some(9999 - 4950));
        assert_eq!(map.get(9999).unwrap().0.0, Value::int(0).0);
        assert!(!map.contains(9949));
        assert_eq!(map.len(), 99);
    }
}
