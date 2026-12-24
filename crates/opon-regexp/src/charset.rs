//! Sets of code points, as used while compiling.

use crate::unicode;

pub const MAX: u32 = 0x10FFFF;

/// Sorted, disjoint, non-adjacent inclusive ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CharSet(Vec<(u32, u32)>);

impl CharSet {
    pub fn all() -> Self {
        CharSet(vec![(0, MAX)])
    }

    pub fn single(c: u32) -> Self {
        CharSet(vec![(c, c)])
    }

    /// Builds a set from ranges in any order.
    pub fn from_ranges(mut ranges: Vec<(u32, u32)>) -> Self {
        if !ranges.windows(2).all(|w| w[0].1 + 1 < w[1].0) {
            ranges.sort_unstable();
            let mut len = 0;
            for i in 0..ranges.len() {
                let r = ranges[i];
                if len > 0 && r.0 <= ranges[len - 1].1 + 1 {
                    ranges[len - 1].1 = ranges[len - 1].1.max(r.1);
                } else {
                    ranges[len] = r;
                    len += 1;
                }
            }
            ranges.truncate(len);
        }
        CharSet(ranges)
    }

    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn is_all(&self) -> bool {
        self.0 == [(0, MAX)]
    }

    pub fn contains(&self, c: u32) -> bool {
        let i = self.0.partition_point(|r| r.1 < c);
        self.0.get(i).is_some_and(|r| r.0 <= c)
    }

    pub fn intersects(&self, first: u32, last: u32) -> bool {
        let i = self.0.partition_point(|r| r.1 < first);
        self.0.get(i).is_some_and(|r| r.0 <= last)
    }

    pub fn union(&self, other: &CharSet) -> CharSet {
        CharSet::from_ranges([&self.0[..], &other.0].concat())
    }

    pub fn complement(&self) -> CharSet {
        let mut out = Vec::with_capacity(self.0.len() + 1);
        let mut next = 0;
        for &(a, b) in &self.0 {
            if a > next {
                out.push((next, a - 1));
            }
            next = b + 1;
        }
        if next <= MAX {
            out.push((next, MAX));
        }
        CharSet(out)
    }

    pub fn intersection(&self, other: &CharSet) -> CharSet {
        let (mut i, mut j) = (0, 0);
        let mut out = Vec::new();
        while let (Some(a), Some(b)) = (self.0.get(i), other.0.get(j)) {
            let (first, last) = (a.0.max(b.0), a.1.min(b.1));
            if first <= last {
                out.push((first, last));
            }
            if a.1 < b.1 { i += 1 } else { j += 1 }
        }
        CharSet(out)
    }

    pub fn difference(&self, other: &CharSet) -> CharSet {
        self.intersection(&other.complement())
    }

    /// Adds every character that `i` treats as equal to a member.
    pub fn close_over_case(&self, unicode: bool) -> CharSet {
        if self.is_all() {
            return self.clone();
        }
        let mut extra = Vec::new();
        for &(a, b) in &self.0 {
            unicode::for_each_with_equivalents(a, b, unicode, |c| {
                extra.extend(
                    unicode::case_equivalents(c, unicode)
                        .filter(|e| !(a..=b).contains(e))
                        .map(|e| (e, e)),
                );
            });
        }
        if extra.is_empty() {
            return self.clone();
        }
        extra.extend_from_slice(&self.0);
        CharSet::from_ranges(extra)
    }

    /// The only member, if there is exactly one.
    pub fn as_single(&self) -> Option<u32> {
        match self.0[..] {
            [(a, b)] if a == b => Some(a),
            _ => None,
        }
    }

    /// Whether every member is one UTF-16 unit that is never half of a pair,
    /// so that a matcher in Unicode mode may look at single units.
    pub fn is_unit_only(&self) -> bool {
        !self.intersects(0xD800, 0xDFFF) && !self.intersects(0x10000, MAX)
    }
}

/// `\d`.
pub fn digits() -> CharSet {
    CharSet(vec![(0x30, 0x39)])
}

/// `\w`. With `i` in Unicode mode it includes the characters that fold to one
/// of the ASCII word characters.
pub fn word(unicode_ignore_case: bool) -> CharSet {
    let mut r = vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)];
    if unicode_ignore_case {
        r.extend([(0x17F, 0x17F), (0x212A, 0x212A)]);
    }
    CharSet(r)
}

/// `\s`.
pub fn space() -> CharSet {
    CharSet(vec![
        (9, 13),
        (0x20, 0x20),
        (0xA0, 0xA0),
        (0x1680, 0x1680),
        (0x2000, 0x200A),
        (0x2028, 0x2029),
        (0x202F, 0x202F),
        (0x205F, 0x205F),
        (0x3000, 0x3000),
        (0xFEFF, 0xFEFF),
    ])
}

/// What `.` does not match without `s`.
pub fn line_terminators() -> CharSet {
    CharSet(vec![(0xA, 0xA), (0xD, 0xD), (0x2028, 0x2029)])
}
