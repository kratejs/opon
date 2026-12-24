//! JavaScript strings: Latin-1 or UTF-16 text, flat, sliced or as a rope.
//!
//! A string never changes, but its representation may: reading a rope's text
//! flattens it in place, as does a collection that finds more rope than text,
//! and interning an equal copy turns it into a slice of
//! the interned string, which makes the next interning of it a pointer read.

use crate::cell::{Cell, Kind};
use crate::heap::{Heap, Marker};
use crate::runtime::{Result, Runtime};
use crate::shape::SHAPE_STRING;
use crate::value::Value;
use std::ptr::NonNull;

pub mod str_flag {
    /// Text is UTF-16. Otherwise Latin-1.
    pub const TWO_BYTE: u16 = 1;
    pub const ROPE: u16 = 2;
    pub const SLICE: u16 = 4;
    /// This is the unique interned copy of its text. Always flat.
    pub const INTERNED: u16 = 8;
    /// Interned, and spells an array index, so it is no property key itself.
    pub const IS_INDEX: u16 = 16;
    /// Flat, with room for more text after its end. Nobody but slices refers to
    /// such a cell, so text can be added to it: they do not see it. `hash` is
    /// how many units fit.
    pub const BUFFER: u16 = 32;
    /// Flat, and slices refer to it: its text must stay where it is.
    pub const BASE: u16 = 64;
}
use str_flag::*;

#[repr(C)]
pub struct StringCell {
    pub header: Cell,
    pub len: u32,
    /// Zero until computed.
    pub hash: u32,
}

/// Follows `StringCell` in a slice.
#[repr(C)]
struct SliceData {
    /// Flat.
    base: JsString,
    offset: u32,
}

/// Follows `StringCell` in a rope.
#[repr(C)]
struct RopeData {
    left: JsString,
    right: JsString,
}

pub const STRING_DATA: usize = size_of::<StringCell>();
pub const MAX_LENGTH: usize = (1 << 29) - 24;
/// Shorter concatenations are copied: a rope would be no smaller.
pub const ROPE_MIN: usize = 24;
/// As `ROPE_MIN`, where no machine code has a part in it: a copy of so few bytes
/// takes no longer than a rope, and a rope is made flat later.
const LONG: usize = 48;
const _: () = assert!(ROPE_MIN <= LONG && LONG <= SHORT);
/// Shorter substrings are copied, so they do not keep a big string alive.
const SLICE_MIN: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct JsString(NonNull<StringCell>);

/// A string's text.
#[derive(Clone, Copy, Debug)]
pub enum Text<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

impl<'a> Text<'a> {
    #[inline]
    pub fn len(self) -> usize {
        match self {
            Text::Latin1(s) => s.len(),
            Text::Utf16(s) => s.len(),
        }
    }
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }
    #[inline(always)]
    pub fn at(self, i: usize) -> u16 {
        match self {
            Text::Latin1(s) => s[i] as u16,
            Text::Utf16(s) => s[i],
        }
    }
    #[inline]
    pub fn get(self, i: usize) -> Option<u16> {
        (i < self.len()).then(|| self.at(i))
    }
    pub fn slice(self, start: usize, end: usize) -> Text<'a> {
        match self {
            Text::Latin1(s) => Text::Latin1(&s[start..end]),
            Text::Utf16(s) => Text::Utf16(&s[start..end]),
        }
    }
    pub fn units(self) -> impl DoubleEndedIterator<Item = u16> + ExactSizeIterator + 'a {
        (0..self.len()).map(move |i| self.at(i))
    }
    pub fn to_vec(self) -> Vec<u16> {
        match self {
            Text::Latin1(s) => s.iter().map(|&b| b as u16).collect(),
            Text::Utf16(s) => s.to_vec(),
        }
    }
    /// The code point at `i` and how many units it takes. A lone surrogate is
    /// returned as it is.
    pub fn code_point_at(self, i: usize) -> (u32, usize) {
        let first = self.at(i) as u32;
        if first & 0xFC00 == 0xD800
            && let Some(second) = self.get(i + 1)
            && second & 0xFC00 == 0xDC00
        {
            return (
                0x10000 + ((first - 0xD800) << 10) + (second as u32 - 0xDC00),
                2,
            );
        }
        (first, 1)
    }
    pub fn code_points(self) -> impl Iterator<Item = u32> + 'a {
        let mut i = 0;
        std::iter::from_fn(move || {
            (i < self.len()).then(|| {
                let (c, n) = self.code_point_at(i);
                i += n;
                c
            })
        })
    }
    /// The position of `needle` at or after `from`.
    pub fn find(self, needle: Text, from: usize) -> Option<usize> {
        let (n, m) = (self.len(), needle.len());
        if m == 0 {
            return (from <= n).then_some(from);
        }
        if from + m > n {
            return None;
        }
        let first = needle.at(0);
        // Where the first unit of a match can be.
        let last = n - m;
        let mut i = from;
        let mut misses = 0;
        while i <= last {
            i += match self {
                Text::Latin1(s) => memchr::memchr(u8::try_from(first).ok()?, &s[i..=last])?,
                Text::Utf16(s) => find_unit(&s[i..=last], first)?,
            };
            if m == 1 || self.slice(i + 1, i + m) == needle.slice(1, m) {
                return Some(i);
            }
            i += 1;
            misses += 1;
            if let (Text::Latin1(s), Text::Latin1(needle), 8) = (self, needle, misses) {
                // The first unit is a common one. This looks for rare ones,
                // which takes some preparation.
                return memchr::memmem::find(&s[i..], needle).map(|found| i + found);
            }
        }
        None
    }
    /// The last position of `needle` at or before `from`.
    pub fn rfind(self, needle: Text, from: usize) -> Option<usize> {
        let last = self.len().checked_sub(needle.len())?.min(from);
        if needle.is_empty() {
            return Some(last);
        }
        let first = needle.at(0);
        (0..=last)
            .rev()
            .find(|&i| self.at(i) == first && self.slice(i, i + needle.len()) == needle)
    }
    pub fn to_rust_string(self) -> String {
        match self {
            Text::Latin1(s) => s.iter().map(|&b| b as char).collect(),
            Text::Utf16(s) => String::from_utf16_lossy(s),
        }
    }
    pub fn hash(self) -> u32 {
        // Both encodings of one text must hash alike.
        match self {
            Text::Latin1(s) => hash_latin1(s),
            Text::Utf16(s) => {
                let h = s.iter().fold(HASH_START, |h, &u| hash_step(h, u as u32));
                hash_end(h)
            }
        }
    }
}

const HASH_START: u32 = 0x811C_9DC5;
#[inline(always)]
const fn hash_step(h: u32, unit: u32) -> u32 {
    (h.rotate_left(5) ^ unit).wrapping_mul(0x9E37_79B1)
}
/// Zero means "not computed".
#[inline(always)]
const fn hash_end(h: u32) -> u32 {
    let h = h ^ h >> 15;
    if h == 0 { 1 } else { h }
}
const fn hash_latin1(text: &[u8]) -> u32 {
    let (mut h, mut i) = (HASH_START, 0);
    while i < text.len() {
        h = hash_step(h, text[i] as u32);
        i += 1;
    }
    hash_end(h)
}

/// `position` in blocks that the compiler turns into vector compares.
fn find_unit(s: &[u16], unit: u16) -> Option<usize> {
    let mut at = 0;
    for block in s.as_chunks::<16>().0 {
        if block.iter().fold(false, |hit, &u| hit | (u == unit)) {
            break;
        }
        at += 16;
    }
    s[at..].iter().position(|&u| u == unit).map(|i| at + i)
}

/// `a == b`. Most strings that are compared are short, and a call to compare
/// memory takes longer than two loads that overlap.
#[inline]
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    let n = a.len();
    if n != b.len() {
        return false;
    }
    let (a, b) = (a.as_ptr(), b.as_ptr());
    // SAFETY: every read ends at or before the `n` bytes that both have.
    unsafe {
        if n > 16 {
            return std::slice::from_raw_parts(a, n) == std::slice::from_raw_parts(b, n);
        }
        if n >= 8 {
            let at = |p: *const u8, i: usize| p.add(i).cast::<u64>().read_unaligned();
            return (at(a, 0) ^ at(b, 0)) | (at(a, n - 8) ^ at(b, n - 8)) == 0;
        }
        if n >= 4 {
            let at = |p: *const u8, i: usize| p.add(i).cast::<u32>().read_unaligned();
            return (at(a, 0) ^ at(b, 0)) | (at(a, n - 4) ^ at(b, n - 4)) == 0;
        }
        (0..n).all(|i| *a.add(i) == *b.add(i))
    }
}

/// `a.cmp(b)`. Most differ in the first bytes, or are short, so this goes by
/// words, and only what is still the same after a few of them is worth a call.
#[inline(always)]
fn order_bytes(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let n = a.len().min(b.len());
    let (p, q) = (a.as_ptr(), b.as_ptr());
    // The first byte counts most.
    macro_rules! words {
        ($type:ty, $at:expr) => {{
            let at = $at;
            // SAFETY: every use ends at or before the `n` bytes that both have.
            let (x, y) = unsafe {
                let read =
                    |p: *const u8| <$type>::from_be(p.add(at).cast::<$type>().read_unaligned());
                (read(p), read(q))
            };
            if x != y {
                return x.cmp(&y);
            }
        }};
    }
    if n >= 8 {
        words!(u64, 0);
        if n > 24 {
            return a[8..].cmp(&b[8..]);
        }
        if n > 16 {
            words!(u64, 8);
        }
        // This looks at some bytes again, which are known to be equal.
        words!(u64, n - 8);
    } else if n >= 4 {
        words!(u32, 0);
        words!(u32, n - 4);
    } else {
        for i in 0..n {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
    }
    a.len().cmp(&b.len())
}

impl PartialEq for Text<'_> {
    #[inline]
    fn eq(&self, other: &Text) -> bool {
        match (*self, *other) {
            (Text::Latin1(a), Text::Latin1(b)) => same_bytes(a, b),
            (Text::Utf16(a), Text::Utf16(b)) => a == b,
            (Text::Latin1(a), Text::Utf16(b)) | (Text::Utf16(b), Text::Latin1(a)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x as u16 == y)
            }
        }
    }
}
impl Eq for Text<'_> {}

impl PartialOrd for Text<'_> {
    fn partial_cmp(&self, other: &Text) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Text<'_> {
    fn cmp(&self, other: &Text) -> std::cmp::Ordering {
        self.order(*other)
    }
}
impl Text<'_> {
    /// By code units, as `<` compares strings. For places that do little else;
    /// `cmp` is the same as a function.
    #[inline(always)]
    pub fn order(self, other: Text) -> std::cmp::Ordering {
        match (self, other) {
            (Text::Latin1(a), Text::Latin1(b)) => order_bytes(a, b),
            (Text::Utf16(a), Text::Utf16(b)) => a.cmp(b),
            (a, b) => a.units().cmp(b.units()),
        }
    }
}

impl PartialEq<str> for Text<'_> {
    fn eq(&self, other: &str) -> bool {
        self.units().eq(other.encode_utf16())
    }
}

impl<'a> From<&'a [u8]> for Text<'a> {
    fn from(s: &'a [u8]) -> Self {
        Text::Latin1(s)
    }
}
impl<'a> From<&'a [u16]> for Text<'a> {
    fn from(s: &'a [u16]) -> Self {
        Text::Utf16(s)
    }
}

impl JsString {
    /// # Safety
    /// `addr` is the address of a live string cell.
    #[inline(always)]
    pub unsafe fn from_cell(addr: u64) -> JsString {
        // SAFETY: by the contract.
        JsString(unsafe { NonNull::new_unchecked(addr as *mut StringCell) })
    }
    #[inline(always)]
    pub fn addr(self) -> u64 {
        self.0.as_ptr() as u64
    }
    #[inline(always)]
    pub fn as_cell(self) -> NonNull<Cell> {
        self.0.cast()
    }
    #[inline(always)]
    fn cell(&self) -> &StringCell {
        // SAFETY: a `JsString` always points at a live string cell.
        unsafe { self.0.as_ref() }
    }
    #[inline(always)]
    pub fn flags(self) -> u16 {
        self.cell().header.flags
    }
    #[inline(always)]
    pub fn len(self) -> usize {
        self.cell().len as usize
    }
    #[inline(always)]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }
    #[inline(always)]
    pub fn is_interned(self) -> bool {
        self.flags() & INTERNED != 0
    }

    #[inline(always)]
    fn data<T>(self) -> *mut T {
        // SAFETY: every string cell has data after its header.
        unsafe { self.0.as_ptr().add(1) as *mut T }
    }

    /// The text. Flattens a rope, which is why there is no way to look at a
    /// string without this call.
    ///
    /// The result borrows from the heap: it is valid while the string is
    /// reachable, and a string in a local variable is.
    #[inline]
    pub fn text<'a>(self) -> Text<'a> {
        if self.flags() & (ROPE | SLICE) != 0 {
            return self.text_slow();
        }
        // SAFETY: a flat string holds `len` units after its header.
        unsafe { self.flat_text(0, self.len()) }
    }

    #[inline(always)]
    unsafe fn flat_text<'a>(self, offset: usize, len: usize) -> Text<'a> {
        // SAFETY: the caller keeps the range inside the string.
        unsafe {
            if self.flags() & TWO_BYTE != 0 {
                Text::Utf16(std::slice::from_raw_parts(
                    self.data::<u16>().add(offset),
                    len,
                ))
            } else {
                Text::Latin1(std::slice::from_raw_parts(
                    self.data::<u8>().add(offset),
                    len,
                ))
            }
        }
    }

    fn text_slow<'a>(self) -> Text<'a> {
        if self.flags() & ROPE != 0 {
            self.flatten(false);
        }
        // SAFETY: flattening leaves a slice, whose base is flat.
        unsafe {
            let slice = &*self.data::<SliceData>();
            slice.base.flat_text(slice.offset as usize, self.len())
        }
    }

    /// Turns a rope, and every rope in it, into a slice of one flat string. A
    /// text that keeps growing is copied only now and then: its flat string gets
    /// room for more, where the next pieces go.
    #[cold]
    fn flatten(self, growing: bool) {
        let two_byte = self.flags() & TWO_BYTE != 0;
        // The allocation must not collect: callers hold `Text` borrows of
        // other strings, and expect reading a string to be harmless.
        // SAFETY: a rope is a small cell of a live heap.
        let heap = unsafe { &mut *Heap::of_small_cell(self.as_cell()) };
        let (len, first) = (self.len(), self.first_piece());
        let place = first.room_after(self);
        let (flat, start) = match place {
            Some((buffer, start)) => {
                // SAFETY: there is room, and nobody sees the buffer's length.
                unsafe { (*buffer.0.as_ptr()).len = (start + len) as u32 };
                heap.use_room(buffer.as_cell(), buffer.byte_size());
                (buffer, start)
            }
            None if growing || first.is_end_of_slice() => (alloc_buffer(heap, len, two_byte), 0),
            None => (alloc_flat(heap, len, two_byte), 0),
        };
        // SAFETY: `flat` has room for `len` units from `start` on. The walk
        // writes every one but those that are there already.
        unsafe {
            let (narrow, wide) = (flat.data::<u8>(), flat.data::<u16>());
            let write = |s: JsString, at: usize| match s.text() {
                Text::Latin1(t) if two_byte => t
                    .iter()
                    .enumerate()
                    .for_each(|(i, &b)| wide.add(at + i).write(b as u16)),
                Text::Latin1(t) => t.as_ptr().copy_to_nonoverlapping(narrow.add(at), t.len()),
                Text::Utf16(t) if two_byte => {
                    t.as_ptr().copy_to_nonoverlapping(wide.add(at), t.len());
                }
                // Narrow text that has become part of a wide string since the
                // rope was made.
                Text::Utf16(t) => t
                    .iter()
                    .enumerate()
                    .for_each(|(i, &u)| narrow.add(at + i).write(u as u8)),
            };
            // A rope is done before anything pushed earlier is looked at, so one
            // that occurs twice is a finished slice the second time.
            let mut stack = vec![(self, start)];
            while let Some((s, at)) = stack.pop() {
                if s.flags() & ROPE == 0 {
                    write(s, at);
                    continue;
                }
                let RopeData { left, right } = s.data::<RopeData>().read();
                (*s.0.as_ptr()).header.flags =
                    s.flags() & !(ROPE | TWO_BYTE) | SLICE | flat.flags() & TWO_BYTE;
                s.data::<SliceData>().write(SliceData {
                    base: flat,
                    offset: at as u32,
                });
                // Pieces at once, so that long ropes need little stack.
                if left.flags() & ROPE != 0 {
                    stack.push((left, at));
                } else if place.is_none() || at != start || left != first {
                    write(left, at);
                }
                let at = at + left.len();
                if right.flags() & ROPE != 0 {
                    stack.push((right, at));
                } else {
                    write(right, at);
                }
            }
        }
    }

    /// What a rope starts with: a string that is no rope.
    fn first_piece(self) -> JsString {
        let mut s = self;
        while s.flags() & ROPE != 0 {
            // SAFETY: the flag says the data is a rope.
            s = unsafe { (*s.data::<RopeData>()).left };
        }
        s
    }

    /// Whether this is a slice up to the end of what it is taken from: somebody
    /// has added to a text, read it, and adds again.
    fn is_end_of_slice(self) -> bool {
        // SAFETY: the flag says the data is a slice.
        self.flags() & SLICE != 0 && {
            let slice = unsafe { &*self.data::<SliceData>() };
            slice.offset as usize + self.len() == slice.base.len() && !slice.base.is_interned()
        }
    }

    /// If this is the end of a buffer that has room for the rest of `whole`,
    /// which starts with it: the buffer, and where in it that starts.
    fn room_after(self, whole: JsString) -> Option<(JsString, usize)> {
        if !self.is_end_of_slice() {
            return None;
        }
        // SAFETY: just checked.
        let slice = unsafe { &*self.data::<SliceData>() };
        let (buffer, start) = (slice.base, slice.offset as usize);
        let fits = buffer.flags() & BUFFER != 0
            && (buffer.flags() ^ whole.flags()) & TWO_BYTE == 0
            && start + whole.len() <= buffer.cell().hash as usize;
        fits.then_some((buffer, start))
    }

    #[inline]
    pub fn hash(self) -> u32 {
        let hash = self.cell().hash;
        if hash != 0 {
            return hash;
        }
        let hash = self.text().hash();
        // SAFETY: a cache write; no reference to the field is held anywhere.
        unsafe { (*self.0.as_ptr()).hash = hash };
        hash
    }

    pub fn to_rust_string(self) -> String {
        self.text().to_rust_string()
    }

    /// The interned string this one is known to equal.
    #[inline(always)]
    pub fn known_interned(self) -> Option<JsString> {
        if self.is_interned() {
            return Some(self);
        }
        if self.flags() & SLICE != 0 {
            // SAFETY: the flag says the data is a slice.
            let slice = unsafe { &*self.data::<SliceData>() };
            if slice.base.is_interned() && slice.base.len() == self.len() {
                return Some(slice.base);
            }
        }
        None
    }

    /// Whether this, an interned string, spells an array index.
    pub fn is_index_name(self) -> bool {
        self.flags() & IS_INDEX != 0
    }

    /// Records that `interned` has this string's text.
    pub(crate) fn redirect_to(self, interned: JsString) {
        debug_assert!(!self.is_interned() && interned.is_interned());
        // A flat cell can be too small for a slice's data, or its text in use.
        // What was asked for is rounded up, so only the empty string is too small.
        let room = self.byte_size().next_multiple_of(crate::heap::GRANULE);
        let may_go = self.flags() & BASE == 0 && room >= SLICE_BYTES;
        if self.flags() & (SLICE | ROPE) != 0 || may_go {
            // SAFETY: the cell has room, and its text stays the same.
            unsafe {
                let header = &mut (*self.0.as_ptr()).header;
                header.flags = SLICE | interned.flags() & TWO_BYTE;
                self.data::<SliceData>().write(SliceData {
                    base: interned,
                    offset: 0,
                });
            }
        }
    }

    fn byte_size(self) -> usize {
        STRING_DATA + self.len() * if self.flags() & TWO_BYTE != 0 { 2 } else { 1 }
    }

    /// Records the hash of the text, for one who has it already.
    pub(crate) fn set_hash(self, hash: u32) {
        debug_assert_eq!(hash, self.text().hash());
        // SAFETY: a cache write; no reference to the field is held anywhere.
        unsafe { (*self.0.as_ptr()).hash = hash };
    }

    pub(crate) fn set_interned(self) {
        debug_assert!(self.flags() & (ROPE | SLICE) == 0);
        let index = if crate::symbol::parse_index(self.text()).is_some() {
            IS_INDEX
        } else {
            0
        };
        // SAFETY: a flag write; no reference to the field is held anywhere.
        unsafe { (*self.0.as_ptr()).header.flags |= INTERNED | index };
    }

    /// Marks the strings this one is made of.
    pub(crate) fn trace(self, marker: &mut Marker) {
        // SAFETY: the flags say which data follows.
        unsafe {
            if self.flags() & ROPE != 0 {
                self.trace_rope(marker);
            }
            if self.flags() & SLICE != 0 {
                let base = (*self.data::<SliceData>()).base;
                if base.byte_size() >= WORTH && self.len() < base.len() / 4 {
                    marker.slices.push(self);
                } else {
                    marker.mark(base.as_cell());
                }
            }
        }
    }

    /// Looks at small parts of large texts once everything else is marked. If
    /// they are all that is left of a text, they get copies of their own, so
    /// that a line does not keep the whole file.
    ///
    /// The text of a string in a local variable stays where it is, as
    /// `Marker::guess` marks it. A `Text` kept elsewhere must not be used after
    /// something was allocated.
    pub(crate) fn settle_slices(marker: &mut Marker) {
        let mut slices = std::mem::take(&mut marker.slices);
        // SAFETY: only slices are in the list, and nothing changes them before
        // this does.
        let data = |s: JsString| unsafe { s.data::<SliceData>().read() };
        slices.sort_unstable_by_key(|&s| data(s).base.addr());
        for group in slices.chunk_by(|&a, &b| data(a).base == data(b).base) {
            let base = data(group[0]).base;
            let need: usize = group.iter().map(|s| s.len() + 2 * STRING_DATA).sum();
            if marker.is_marked(base.as_cell()) || need > base.len() / 2 {
                marker.mark(base.as_cell());
                continue;
            }
            for &s in group {
                // SAFETY: slices are small cells of a live heap. The copy has
                // room for the text, which is in the base's encoding.
                unsafe {
                    let heap = &mut *Heap::of_small_cell(s.as_cell());
                    let copy = alloc_flat(heap, s.len(), base.flags() & TWO_BYTE != 0);
                    match s.text() {
                        Text::Latin1(t) => {
                            t.as_ptr().copy_to_nonoverlapping(copy.data(), t.len());
                        }
                        Text::Utf16(t) => t.as_ptr().copy_to_nonoverlapping(copy.data(), t.len()),
                    }
                    s.data::<SliceData>().write(SliceData {
                        base: copy,
                        offset: 0,
                    });
                    marker.mark(copy.as_cell());
                }
            }
        }
    }

    /// Marks what a rope is made of, or makes it flat if that is smaller: a text
    /// put together from many short pieces would take many times its size.
    ///
    /// This follows a rope down one side, however long, and leaves the rest to
    /// the marker.
    fn trace_rope(self, marker: &mut Marker) {
        // SAFETY: only asked of ropes.
        let parts = |s: JsString| unsafe { s.data::<RopeData>().read() };
        let next = |s: JsString| {
            let RopeData { left, right } = parts(s);
            [left, right].into_iter().find(|s| s.flags() & ROPE != 0)
        };
        let (mut ropes, mut last) = (1usize, self);
        let mut start = None;
        while let Some(s) = next(last) {
            if marker.is_marked(s.as_cell()) {
                break; // The rest has been looked at.
            }
            ropes += 1;
            last = s;
            if ropes == MANY {
                start = crate::heap::time();
            }
        }
        let short = self.len() <= ropes * SHORT_PIECES && ropes > 1;
        if ropes >= LOOSE || short {
            let first = self.first_piece();
            let there = first.room_after(self).map_or(0, |_| first.len());
            let unit = if self.flags() & TWO_BYTE != 0 { 2 } else { 1 };
            // Never much more to copy than these ropes take. That also limits how
            // much there is to visit, as every rope adds to the length.
            if short || (self.len() - there) * unit <= ropes * ROPE_BYTES * 4 {
                self.flatten(!short);
                return marker.not_marking_since(start);
            }
        }
        let mut at = Some(self);
        while let Some(s) = at {
            let RopeData { left, right } = parts(s);
            at = next(s).filter(|&next| {
                let other = if next == left { right } else { left };
                marker.mark_common(other.as_cell());
                marker.reach(next.as_cell())
            });
            if at.is_none() {
                marker.mark(left.as_cell());
                marker.mark(right.as_cell());
            }
        }
    }
}

/// Ropes of fewer parts are left as they are, unless the pieces are this short:
/// then the text takes less than their cells.
const LOOSE: usize = 16;
/// Ropes of so many are worth looking at the clock for.
const MANY: usize = 256;
const SHORT_PIECES: usize = 24;
/// Texts of fewer bytes are not worth looking for what refers to them.
const WORTH: usize = 1024;
const ROPE_BYTES: usize = STRING_DATA + size_of::<RopeData>();
/// The cell with the text of a slice, if this live cell is one.
pub(crate) fn base_of(cell: NonNull<Cell>) -> Option<NonNull<Cell>> {
    // SAFETY: the kind and the flag prove the layout.
    unsafe {
        let header = cell.as_ref();
        (header.kind == Kind::String && header.flags & SLICE != 0)
            .then(|| (*JsString(cell.cast()).data::<SliceData>()).base.as_cell())
    }
}

const SLICE_BYTES: usize = STRING_DATA + size_of::<SliceData>();

impl PartialEq<str> for JsString {
    fn eq(&self, other: &str) -> bool {
        self.text() == *other
    }
}

impl JsString {
    /// Whether two strings have the same text.
    #[inline(always)]
    pub fn equals(self, other: JsString) -> bool {
        self == other
            || self.len() == other.len()
                // Two of these with the same text are the same cell.
                && !(self.is_interned() && other.is_interned())
                && self.has_text_of(other)
    }
    #[inline(never)]
    fn has_text_of(self, other: JsString) -> bool {
        self.text() == other.text()
    }
}

const fn string_header(flags: u16) -> Cell {
    Cell {
        shape: SHAPE_STRING,
        kind: Kind::String,
        gc: 0,
        flags,
    }
}

/// Copies text that is mostly short, for which a call takes too long.
///
/// # Safety
/// As for `copy_to_nonoverlapping`.
#[inline(always)]
pub(crate) unsafe fn copy_bytes(from: *const u8, to: *mut u8, len: usize) {
    // SAFETY: by the contract.
    unsafe {
        if len <= SHORT {
            copy_short(from, to, len);
        } else {
            from.copy_to_nonoverlapping(to, len);
        }
    }
}

/// The first word of a string's cell, for machine code that makes one.
pub fn string_header_bits(flags: u16) -> u64 {
    // SAFETY: a cell header is one word without padding.
    unsafe { std::mem::transmute::<Cell, u64>(string_header(flags)) }
}

/// Longest text that `concat_short` makes.
const SHORT: usize = 64;

/// How many characters an int has, its sign included.
#[inline]
fn int_length(n: i32) -> usize {
    let digits = n.unsigned_abs().checked_ilog10().unwrap_or(0) as usize + 1;
    digits + (n < 0) as usize
}
/// Writes the `len` characters of an int.
///
/// # Safety
/// `len` is its `int_length`, and `to` has room for that.
#[inline]
unsafe fn write_int(n: i32, to: *mut u8, len: usize) {
    const PAIRS: [[u8; 2]; 100] = {
        let mut pairs = [[0; 2]; 100];
        let mut i = 0;
        while i < 100 {
            pairs[i] = [b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
            i += 1;
        }
        pairs
    };
    let (mut rest, mut end) = (n.unsigned_abs(), len);
    // SAFETY: by the contract, every write is inside the text.
    unsafe {
        while rest >= 10 {
            end -= 2;
            let pair = PAIRS[rest as usize % 100];
            (to.add(end) as *mut [u8; 2]).write_unaligned(pair);
            rest /= 100;
        }
        if rest > 0 || n == 0 {
            end -= 1;
            to.add(end).write(b'0' + rest as u8);
        }
        if n < 0 {
            to.write(b'-');
        }
    }
}
/// Copies up to `SHORT` bytes without calling anything: the ends overlap.
///
/// # Safety
/// Both are good for `n` bytes and lie apart.
#[inline(always)]
unsafe fn copy_short(from: *const u8, to: *mut u8, n: usize) {
    // SAFETY: by the contract; no access goes past `n`.
    unsafe {
        if n >= 8 {
            let word = |at: usize| {
                (to.add(at) as *mut u64)
                    .write_unaligned((from.add(at) as *const u64).read_unaligned());
            };
            let mut at = 0;
            while at + 8 < n {
                word(at);
                at += 8;
            }
            word(n - 8);
        } else if n >= 4 {
            for at in [0, n - 4] {
                (to.add(at) as *mut u32)
                    .write_unaligned((from.add(at) as *const u32).read_unaligned());
            }
        } else {
            for at in 0..n {
                to.add(at).write(from.add(at).read());
            }
        }
    }
}

/// An uninitialised flat string for the caller to fill at once.
fn alloc_flat(heap: &mut Heap, len: usize, two_byte: bool) -> JsString {
    let (bytes, header) = flat_cell(len, two_byte);
    flat(heap.alloc_no_gc(bytes, header), len)
}
/// Size and header of a flat string.
#[inline(always)]
fn flat_cell(len: usize, two_byte: bool) -> (usize, Cell) {
    let bytes = STRING_DATA + len * if two_byte { 2 } else { 1 };
    (bytes, string_header(if two_byte { TWO_BYTE } else { 0 }))
}
/// Makes a new cell of such a size a string, whose text is still to be written.
#[inline(always)]
fn flat(cell: NonNull<Cell>, len: usize) -> JsString {
    let cell = cell.cast::<StringCell>();
    // SAFETY: fresh cell of sufficient size.
    unsafe {
        (*cell.as_ptr()).len = len as u32;
        (*cell.as_ptr()).hash = 0;
    }
    JsString(cell)
}

/// An uninitialised flat string of `len` units with room for more.
fn alloc_buffer(heap: &mut Heap, len: usize, two_byte: bool) -> JsString {
    // Memory that nobody has touched is only an address, if there is enough of it.
    // So a text that goes on growing moves once or twice until it is large.
    // Windows counts what is reserved, too.
    let much = if cfg!(windows) { 1 << 20 } else { 4 << 20 };
    let room = match len {
        0..0x1000 => (len * 2).max(64),
        0x1000..0x4000 => len * 4,
        0x4000..0x10_0000 => much.max(len * 8),
        0x10_0000..0x400_0000 => len * 4,
        _ => (len + len / 4).min(MAX_LENGTH),
    };
    alloc_with_room(heap, len, room, two_byte)
}
/// An uninitialised flat string of `len` units with room for `room`.
fn alloc_with_room(heap: &mut Heap, len: usize, room: usize, two_byte: bool) -> JsString {
    let size = |units: usize| STRING_DATA + units * if two_byte { 2 } else { 1 };
    let header = string_header(BUFFER | if two_byte { TWO_BYTE } else { 0 });
    let (cell, bytes) = heap.alloc_with_room(size(len), size(room), header);
    let cell = cell.cast::<StringCell>();
    let room = if bytes < size(room) { len } else { room };
    // SAFETY: fresh cell of sufficient size.
    unsafe {
        (*cell.as_ptr()).len = len as u32;
        (*cell.as_ptr()).hash = room as u32;
    }
    JsString(cell)
}

impl Runtime {
    /// As every cell: only when the free list has none is it time to think of a
    /// collection.
    #[inline]
    fn alloc_flat(&mut self, len: usize, two_byte: bool) -> JsString {
        let (bytes, header) = flat_cell(len, two_byte);
        flat(self.alloc_cell(bytes, header), len)
    }

    /// A flat copy, even of text for which a shared string exists.
    pub(crate) fn copy_flat(&mut self, text: Text) -> JsString {
        let s = self.alloc_flat(text.len(), matches!(text, Text::Utf16(_)));
        // SAFETY: room for the text in its own encoding.
        unsafe {
            match text {
                Text::Latin1(t) => t.as_ptr().copy_to_nonoverlapping(s.data::<u8>(), t.len()),
                Text::Utf16(t) => t.as_ptr().copy_to_nonoverlapping(s.data::<u16>(), t.len()),
            }
        }
        s
    }

    pub fn new_latin1(&mut self, text: &[u8]) -> JsString {
        match *text {
            [] => return self.empty_string(),
            [b] => return self.char_string(b as u16),
            _ => {}
        }
        let s = self.alloc_flat(text.len(), false);
        // SAFETY: room for `len` bytes.
        unsafe { copy_bytes(text.as_ptr(), s.data::<u8>(), text.len()) };
        s
    }

    /// A Latin-1 string whose `len` bytes `fill` writes.
    pub fn new_latin1_with(&mut self, len: usize, fill: impl FnOnce(&mut [u8])) -> JsString {
        if len == 0 {
            return self.empty_string();
        }
        let s = self.alloc_flat(len, false);
        // SAFETY: room for `len` bytes, zeroed before they are lent.
        unsafe {
            s.data::<u8>().write_bytes(0, len);
            fill(std::slice::from_raw_parts_mut(s.data::<u8>(), len));
        }
        s
    }

    /// As `new_latin1_with`, for text that something is often added to. If it is
    /// long there is some room after it, so that this does not copy all of it.
    pub(crate) fn new_latin1_to_extend(
        &mut self,
        len: usize,
        fill: impl FnOnce(&mut [u8]),
    ) -> JsString {
        const LONG: usize = 4096;
        if len < LONG {
            return self.new_latin1_with(len, fill);
        }
        let room = (len + len / 64).min(MAX_LENGTH);
        self.maybe_collect_for(STRING_DATA + room);
        let base = alloc_with_room(&mut self.heap, len, room, false);
        // SAFETY: room for `len` bytes, zeroed before they are lent.
        unsafe {
            base.data::<u8>().write_bytes(0, len);
            fill(std::slice::from_raw_parts_mut(base.data::<u8>(), len));
        }
        // Only slices refer to a string with room.
        let cell = self.heap.alloc_no_gc(SLICE_BYTES, string_header(SLICE));
        let whole = flat(cell, len);
        // SAFETY: a fresh cell with room for this.
        unsafe {
            whole
                .data::<SliceData>()
                .write(SliceData { base, offset: 0 })
        };
        whole
    }

    /// A copy of Latin-1 text that `change` edits in place.
    pub fn new_latin1_edited(&mut self, text: &[u8], change: impl FnOnce(&mut [u8])) -> JsString {
        let s = self.copy_flat(Text::Latin1(text));
        // SAFETY: a fresh string of this length that nobody else has seen.
        change(unsafe { std::slice::from_raw_parts_mut(s.data::<u8>(), text.len()) });
        s
    }

    /// The concatenation of `parts`, copied once. RangeError if too long.
    pub fn concat_texts(&mut self, parts: &[Text]) -> Result<JsString> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        if len > MAX_LENGTH {
            return self.throw_string_length();
        }
        if len == 0 {
            return Ok(self.empty_string());
        }
        let wide = parts
            .iter()
            .any(|p| matches!(p, Text::Utf16(t) if !t.is_empty()));
        let s = self.alloc_flat(len, wide);
        let mut at = 0;
        for part in parts {
            // SAFETY: the parts' lengths add up to `len`.
            unsafe {
                match part {
                    Text::Latin1(t) if !wide => {
                        t.as_ptr()
                            .copy_to_nonoverlapping(s.data::<u8>().add(at), t.len());
                    }
                    Text::Latin1(t) => {
                        let to = s.data::<u16>().add(at);
                        t.iter()
                            .enumerate()
                            .for_each(|(i, &b)| to.add(i).write(b as u16));
                    }
                    Text::Utf16(t) => {
                        t.as_ptr()
                            .copy_to_nonoverlapping(s.data::<u16>().add(at), t.len());
                    }
                }
            }
            at += part.len();
        }
        Ok(s)
    }

    #[cold]
    pub fn throw_string_length<T>(&mut self) -> Result<T> {
        self.throw_range("Invalid string length")
    }

    /// Makes a string from UTF-16, in Latin-1 when it fits.
    pub fn new_utf16(&mut self, text: &[u16]) -> JsString {
        if text.iter().fold(0, |acc, &u| acc | u) < 0x100 {
            match *text {
                [] => return self.empty_string(),
                [u] => return self.char_string(u),
                _ => {}
            }
            let s = self.alloc_flat(text.len(), false);
            for (i, &u) in text.iter().enumerate() {
                // SAFETY: room for `len` bytes.
                unsafe { s.data::<u8>().add(i).write(u as u8) };
            }
            return s;
        }
        let s = self.alloc_flat(text.len(), true);
        // SAFETY: room for `len` units.
        unsafe {
            text.as_ptr()
                .copy_to_nonoverlapping(s.data::<u16>(), text.len())
        };
        s
    }

    pub fn new_text(&mut self, text: Text) -> JsString {
        match text {
            Text::Latin1(t) => self.new_latin1(t),
            Text::Utf16(t) => self.new_utf16(t),
        }
    }

    pub fn new_string(&mut self, text: &str) -> JsString {
        if text.is_ascii() {
            self.new_latin1(text.as_bytes())
        } else {
            self.new_utf16(&text.encode_utf16().collect::<Vec<_>>())
        }
    }

    /// Puts ints and Latin-1 strings together that make a short text. `None` for
    /// anything else.
    #[inline]
    pub(crate) fn concat_short(&mut self, values: &[Value]) -> Option<JsString> {
        // First how long it gets, so that the parts are written where they stay.
        let mut len = 0;
        for &value in values {
            len += if value.is_int() {
                int_length(value.as_int())
            } else {
                let s = value.as_string()?;
                if s.flags() & (TWO_BYTE | ROPE) != 0 {
                    return None;
                }
                s.len()
            };
            if len > SHORT {
                return None;
            }
        }
        if len < 2 {
            return None; // There are shared strings.
        }
        let result = self.alloc_flat(len, false);
        let mut to = result.data::<u8>();
        for &value in values {
            // SAFETY: the string has room for the sum of these lengths. A collection
            // has not changed what the strings are.
            unsafe {
                let length = if value.is_int() {
                    let length = int_length(value.as_int());
                    write_int(value.as_int(), to, length);
                    length
                } else if let Some(Text::Latin1(from)) = value.as_string().map(|s| s.text()) {
                    copy_short(from.as_ptr(), to, from.len());
                    from.len()
                } else {
                    unreachable!("looked at above")
                };
                to = to.add(length);
            }
        }
        Some(result)
    }

    /// The decimal digits of an int.
    pub fn int_string(&mut self, n: i32) -> JsString {
        let len = int_length(n);
        if len == 1 {
            return self.char_string(b'0' as u16 + n as u16);
        }
        let s = self.alloc_flat(len, false);
        // SAFETY: there is room for the digits.
        unsafe { write_int(n, s.data::<u8>(), len) };
        s
    }

    /// The one-unit string. Latin-1 units have a preallocated one.
    #[inline]
    pub fn char_string(&mut self, unit: u16) -> JsString {
        if unit < 0x100 {
            return self.char_strings[unit as usize];
        }
        let s = self.alloc_flat(1, true);
        // SAFETY: room for one unit.
        unsafe { s.data::<u16>().write(unit) };
        s
    }

    #[inline]
    pub fn empty_string(&self) -> JsString {
        self.empty
    }

    /// `left + right`. The caller has checked the total against `MAX_LENGTH`.
    pub fn concat_strings(&mut self, left: JsString, right: JsString) -> JsString {
        let (n, m) = (left.len(), right.len());
        if n == 0 {
            return right;
        }
        if m == 0 {
            return left;
        }
        let two_byte = (left.flags() | right.flags()) & TWO_BYTE;
        let len = n + m;
        debug_assert!(len <= MAX_LENGTH);
        if len < LONG {
            let s = self.alloc_flat(len, two_byte != 0);
            // A string this short is no rope.
            if two_byte == 0
                && let (Text::Latin1(a), Text::Latin1(b)) = (left.text(), right.text())
            {
                // SAFETY: room for `len` bytes, which are no more than `SHORT`.
                unsafe {
                    copy_short(a.as_ptr(), s.data::<u8>(), n);
                    copy_short(b.as_ptr(), s.data::<u8>().add(n), m);
                }
                return s;
            }
            // SAFETY: room for `len` units; both halves are written.
            unsafe {
                for (text, at) in [(left.text(), 0), (right.text(), n)] {
                    match text {
                        Text::Utf16(t) => t
                            .as_ptr()
                            .copy_to_nonoverlapping(s.data::<u16>().add(at), t.len()),
                        Text::Latin1(t) if two_byte != 0 => {
                            for (i, &b) in t.iter().enumerate() {
                                s.data::<u16>().add(at + i).write(b as u16);
                            }
                        }
                        Text::Latin1(t) => t
                            .as_ptr()
                            .copy_to_nonoverlapping(s.data::<u8>().add(at), t.len()),
                    }
                }
            }
            return s;
        }
        let bytes = STRING_DATA + size_of::<RopeData>();
        let cell = self
            .alloc_cell(bytes, string_header(ROPE | two_byte))
            .cast::<StringCell>();
        // SAFETY: fresh cell of sufficient size.
        unsafe {
            (*cell.as_ptr()).len = len as u32;
            (*cell.as_ptr()).hash = 0;
            JsString(cell)
                .data::<RopeData>()
                .write(RopeData { left, right });
        }
        JsString(cell)
    }

    /// The parts of `s` with these starts and ends, or undefined for a start of
    /// `u32::MAX`. `out` has to be on the stack, where the collector looks.
    pub(crate) fn substrings(&mut self, s: JsString, bounds: &[u32], out: &mut [Value]) {
        if let Text::Latin1(text) = s.text() {
            // Once is enough for a few small cells.
            self.maybe_collect_for(0);
            for (bounds, out) in bounds.as_chunks::<2>().0.iter().zip(out) {
                let (start, end) = (bounds[0] as usize, bounds[1] as usize);
                if bounds[0] == u32::MAX {
                    *out = Value::UNDEFINED;
                    continue;
                }
                let part = &text[start..end];
                *out = match *part {
                    [] => self.empty_string(),
                    [b] => self.char_string(b.into()),
                    _ if part.len() < SLICE_MIN => {
                        let made = alloc_flat(&mut self.heap, part.len(), false);
                        // SAFETY: room for the part.
                        unsafe { copy_short(part.as_ptr(), made.data::<u8>(), part.len()) };
                        made
                    }
                    _ => self.substring(s, start, end),
                }
                .into();
            }
            return;
        }
        for (bounds, out) in bounds.as_chunks::<2>().0.iter().zip(out) {
            *out = if bounds[0] == u32::MAX {
                Value::UNDEFINED
            } else {
                self.substring(s, bounds[0] as usize, bounds[1] as usize)
                    .into()
            };
        }
    }

    pub fn substring(&mut self, s: JsString, start: usize, end: usize) -> JsString {
        let len = end - start;
        if len == s.len() {
            return s;
        }
        let text = s.text().slice(start, end);
        if len < SLICE_MIN {
            if len > 1
                && let Text::Latin1(t) = text
            {
                let short = self.alloc_flat(len, false);
                // SAFETY: room for `len` bytes, which are fewer than `SHORT`.
                unsafe { copy_short(t.as_ptr(), short.data::<u8>(), len) };
                return short;
            }
            return self.new_text(text);
        }
        let mut base = s;
        let mut offset = start;
        if s.flags() & SLICE != 0 {
            // SAFETY: the flag says the data is a slice.
            let slice = unsafe { &*s.data::<SliceData>() };
            base = slice.base;
            offset += slice.offset as usize;
        }
        // SAFETY: a flag write; no reference to the field is held anywhere.
        unsafe { (*base.0.as_ptr()).header.flags |= BASE };
        let flags = SLICE | base.flags() & TWO_BYTE;
        let cell = self
            .alloc_cell(SLICE_BYTES, string_header(flags))
            .cast::<StringCell>();
        // SAFETY: fresh cell of sufficient size.
        unsafe {
            (*cell.as_ptr()).len = len as u32;
            (*cell.as_ptr()).hash = 0;
            JsString(cell).data::<SliceData>().write(SliceData {
                base,
                offset: offset as u32,
            });
        }
        JsString(cell)
    }
}

/// Builds a string piece by piece, in Latin-1 until something needs more.
#[derive(Default)]
pub struct StringBuilder {
    narrow: Vec<u8>,
    wide: Vec<u16>,
    is_wide: bool,
}

impl StringBuilder {
    pub fn new() -> StringBuilder {
        StringBuilder::default()
    }
    pub fn len(&self) -> usize {
        if self.is_wide {
            self.wide.len()
        } else {
            self.narrow.len()
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn widen(&mut self) {
        if !self.is_wide {
            self.wide = Vec::with_capacity(self.narrow.capacity());
            self.wide.extend(self.narrow.iter().map(|&b| b as u16));
            self.narrow = Vec::new();
            self.is_wide = true;
        }
    }
    #[inline]
    pub fn push_unit(&mut self, unit: u16) {
        if !self.is_wide {
            if unit < 0x100 {
                return self.narrow.push(unit as u8);
            }
            self.widen();
        }
        self.wide.push(unit);
    }
    pub fn push_code_point(&mut self, c: u32) {
        if c < 0x10000 {
            self.push_unit(c as u16);
        } else {
            self.push_unit((0xD800 + ((c - 0x10000) >> 10)) as u16);
            self.push_unit((0xDC00 + ((c - 0x10000) & 0x3FF)) as u16);
        }
    }
    pub fn push_text(&mut self, text: Text) {
        match text {
            Text::Latin1(t) if !self.is_wide => self.narrow.extend_from_slice(t),
            Text::Latin1(t) => self.wide.extend(t.iter().map(|&b| b as u16)),
            Text::Utf16(t) => {
                self.widen();
                self.wide.extend_from_slice(t);
            }
        }
    }
    pub fn push_str(&mut self, text: &str) {
        if text.is_ascii() {
            self.push_text(Text::Latin1(text.as_bytes()));
        } else {
            text.encode_utf16().for_each(|u| self.push_unit(u));
        }
    }
    pub fn text(&self) -> Text<'_> {
        if self.is_wide {
            Text::Utf16(&self.wide)
        } else {
            Text::Latin1(&self.narrow)
        }
    }
    pub fn finish(self, rt: &mut Runtime) -> JsString {
        rt.new_text(self.text())
    }
    /// `finish` for text whose length user code decides.
    pub fn finish_checked(self, rt: &mut Runtime) -> Result<JsString> {
        if self.len() > MAX_LENGTH {
            rt.throw_string_length()
        } else {
            Ok(self.finish(rt))
        }
    }
}

/// The empty string and the 256 one-byte strings.
/// The empty string and those of one Latin-1 unit, which all runtimes share.
/// They count as interned, and never change: nothing is left to compute.
#[repr(C, align(16))]
struct SharedString {
    cell: StringCell,
    unit: u8,
}
struct SharedStrings {
    cells: [SharedString; 257],
}
// SAFETY: never written. Flattening, hashing and interning, which change other
// strings, find them done, and the collector does not mark them.
unsafe impl Sync for SharedStrings {}
static SHARED: SharedStrings = {
    const EMPTY: SharedString = shared_string(&[], 0);
    let mut cells = [EMPTY; 257];
    let mut unit = 0;
    while unit < 256 {
        cells[unit] = shared_string(&[unit as u8], unit as u8);
        unit += 1;
    }
    SharedStrings { cells }
};
const fn shared_string(text: &[u8], unit: u8) -> SharedString {
    let index = !text.is_empty() && unit.is_ascii_digit();
    let mut header = string_header(INTERNED | if index { IS_INDEX } else { 0 });
    header.gc = crate::heap::GC_STATIC;
    let cell = StringCell {
        header,
        len: text.len() as u32,
        hash: hash_latin1(text),
    };
    SharedString { cell, unit }
}

struct SharedTable([JsString; 256]);
// SAFETY: as `SharedStrings`, to which it points.
unsafe impl Sync for SharedTable {}
static SHARED_TABLE: SharedTable = {
    let mut table = [shared_at(0); 256];
    let mut unit = 0;
    while unit < 256 {
        table[unit] = shared_at(unit);
        unit += 1;
    }
    SharedTable(table)
};
const fn shared_at(i: usize) -> JsString {
    // SAFETY: the address of a static is not null.
    JsString(unsafe { NonNull::new_unchecked((&raw const SHARED.cells[i]) as *mut StringCell) })
}

/// The empty string, and those of one unit by unit.
pub(crate) fn shared_strings() -> (JsString, &'static [JsString; 256]) {
    (shared_at(256), &SHARED_TABLE.0)
}

#[cfg(test)]
mod tests {
    use super::{order_bytes, same_bytes};

    #[test]
    fn order_like_slices() {
        let mut texts: Vec<Vec<u8>> = vec![vec![]];
        for n in [1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 23, 24, 25, 37, 80] {
            for i in [0, n / 2, n - 1] {
                for c in [0, b'a', 0x80, 0xFF] {
                    let mut text = vec![b'a'; n];
                    text[i] = c;
                    texts.push(text);
                }
            }
        }
        for a in &texts {
            for b in &texts {
                assert_eq!(order_bytes(a, b), a.cmp(b), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn bytes_of_every_length() {
        let text: Vec<u8> = (0..40).collect();
        for n in 0..=text.len() {
            assert!(same_bytes(&text[..n], &text.clone()[..n]));
            for i in 0..n {
                let mut other = text[..n].to_vec();
                other[i] ^= 0x80;
                assert!(!same_bytes(&text[..n], &other), "{n} {i}");
            }
            assert!(n == 0 || !same_bytes(&text[..n], &text[..n - 1]));
        }
    }
}
