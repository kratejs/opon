//! Character classes in the form the matcher uses.

use crate::charset::CharSet;

/// A set of bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ByteSet(pub [u64; 4]);

impl ByteSet {
    pub fn from_set(set: &CharSet) -> Self {
        let mut bits = ByteSet::default();
        for &(a, b) in set.ranges().iter().take_while(|r| r.0 < 256) {
            bits.insert_range(a as u8, b.min(255) as u8);
        }
        bits
    }

    pub fn insert(&mut self, c: u8) {
        self.0[usize::from(c >> 6)] |= 1 << (c & 63);
    }

    #[inline(always)]
    pub fn contains(&self, c: u8) -> bool {
        self.0[usize::from(c >> 6)] >> (c & 63) & 1 != 0
    }

    pub fn union(&mut self, other: &ByteSet) {
        self.0.iter_mut().zip(other.0).for_each(|(a, b)| *a |= b);
    }

    pub fn intersects(&self, other: &ByteSet) -> bool {
        self.0.iter().zip(other.0).any(|(a, b)| a & b != 0)
    }

    pub fn insert_range(&mut self, from: u8, to: u8) {
        for i in from >> 6..=to >> 6 {
            let low = if i == from >> 6 { from & 63 } else { 0 };
            let high = if i == to >> 6 { to & 63 } else { 63 };
            self.0[usize::from(i)] |= (!0 >> (63 - high)) & (!0 << low);
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = u8> {
        let words = self.0;
        (0..4u8).flat_map(move |i| {
            let mut left = words[usize::from(i)];
            std::iter::from_fn(move || {
                let bit = left.trailing_zeros();
                left &= left.wrapping_sub(1);
                (bit < 64).then_some(i << 6 | bit as u8)
            })
        })
    }

    /// The members as ranges, both ends included.
    pub fn ranges(&self) -> impl Iterator<Item = (u8, u8)> {
        let set = *self;
        let mut from = 0u32;
        std::iter::from_fn(move || {
            let a = set.next(from, 0)?;
            let b = set.next(a, !0).unwrap_or(256);
            from = b;
            Some((a as u8, (b - 1) as u8))
        })
    }

    /// The first member from `from` on, or with `flip` the first non-member.
    fn next(&self, from: u32, flip: u64) -> Option<u32> {
        let mut at = from;
        while at < 256 {
            let left = (self.0[at as usize >> 6] ^ flip) >> (at & 63);
            if left != 0 {
                return Some(at + left.trailing_zeros());
            }
            at = (at | 63) + 1;
        }
        None
    }
}

/// Membership above U+00FF.
#[derive(Debug)]
enum High {
    None,
    /// Everything, surrogates and supplementary characters included.
    All,
    Ranges(Box<[(u32, u32)]>),
    /// Bitmap pages for the BMP, ranges above it.
    Pages {
        index: Box<[u8; 256]>,
        pages: Box<[[u64; 4]]>,
        astral: Box<[(u32, u32)]>,
    },
}

/// Above this many ranges a page table beats a binary search.
const MAX_SEARCHED_RANGES: usize = 6;

/// A set of characters, laid out for matching.
#[derive(Debug)]
pub struct Class {
    pub bytes: ByteSet,
    high: High,
    /// For a byte `b`, bit `b >> 4 & 7` of `nibbles[b >> 7][b & 15]` tells
    /// whether it is a member: two shuffles classify a vector of bytes.
    #[cfg_attr(
        not(any(target_arch = "x86_64", target_arch = "aarch64")),
        expect(dead_code, reason = "only the vector loops use it")
    )]
    pub nibbles: [[u8; 16]; 2],
}

fn search(ranges: &[(u32, u32)], c: u32) -> bool {
    let i = ranges.partition_point(|r| r.1 < c);
    ranges.get(i).is_some_and(|r| r.0 <= c)
}

/// [`High`] for compilers.
#[derive(Clone, Copy, Debug)]
pub enum HighView<'a> {
    None,
    All,
    /// Sorted, inclusive.
    Ranges(&'a [(u32, u32)]),
    /// For a unit `c`, bit `c & 255` of `pages[index[c >> 8]]`. What is above
    /// U+FFFF takes [`Class::contains`].
    Pages {
        index: &'a [u8; 256],
        pages: &'a [[u64; 4]],
    },
}

impl Class {
    pub fn high(&self) -> HighView<'_> {
        match &self.high {
            High::None => HighView::None,
            High::All => HighView::All,
            High::Ranges(r) => HighView::Ranges(r),
            High::Pages { index, pages, .. } => HighView::Pages { index, pages },
        }
    }

    pub fn new(set: &CharSet) -> Self {
        let bytes = ByteSet::from_set(set);
        let mut nibbles = [[0; 16]; 2];
        for b in bytes.iter() {
            nibbles[usize::from(b >> 7)][usize::from(b & 15)] |= 1 << (b >> 4 & 7);
        }
        let ranges: Vec<(u32, u32)> = set
            .ranges()
            .iter()
            .filter(|r| r.1 > 0xFF)
            .map(|r| (r.0.max(0x100), r.1))
            .collect();
        let high = match ranges[..] {
            [] => High::None,
            [(0x100, crate::charset::MAX)] => High::All,
            _ if ranges.len() <= MAX_SEARCHED_RANGES => High::Ranges(ranges.into()),
            _ => paged(&ranges),
        };
        Class {
            bytes,
            high,
            nibbles,
        }
    }

    #[inline(always)]
    pub fn contains(&self, c: u32) -> bool {
        match u8::try_from(c) {
            Ok(b) => self.bytes.contains(b),
            Err(_) => self.contains_high(c),
        }
    }

    #[inline]
    fn contains_high(&self, c: u32) -> bool {
        match &self.high {
            High::None => false,
            High::All => true,
            High::Ranges(r) => search(r, c),
            High::Pages {
                index,
                pages,
                astral,
            } => match index.get(c as usize >> 8) {
                Some(&page) => pages[usize::from(page)][c as usize >> 6 & 3] >> (c & 63) & 1 != 0,
                None => search(astral, c),
            },
        }
    }

    /// Whether any character above U+00FF is a member.
    pub fn has_high(&self) -> bool {
        !matches!(self.high, High::None)
    }

    /// Whether every character above U+00FF is a member.
    pub fn has_all_high(&self) -> bool {
        matches!(self.high, High::All)
    }

    /// Whether every unit from 255 up is a member, or none is. Then units may
    /// be saturated to bytes before they are classified.
    #[cfg_attr(
        not(any(target_arch = "x86_64", target_arch = "aarch64")),
        expect(dead_code, reason = "only the vector loops use it")
    )]
    pub fn saturates(&self) -> bool {
        match self.high {
            High::None => !self.bytes.contains(255),
            High::All => self.bytes.contains(255),
            _ => false,
        }
    }

    pub fn heap_size(&self) -> usize {
        match &self.high {
            High::None | High::All => 0,
            High::Ranges(r) => size_of_val(&r[..]),
            High::Pages { pages, astral, .. } => {
                256 + size_of_val(&pages[..]) + size_of_val(&astral[..])
            }
        }
    }
}

fn paged(ranges: &[(u32, u32)]) -> High {
    let mut bits = vec![[0u64; 4]; 256];
    let mut astral = Vec::new();
    for &(a, b) in ranges {
        if b > 0xFFFF {
            astral.push((a.max(0x10000), b));
        }
        let mut c = a;
        while c <= b.min(0xFFFF) {
            // Fill up to the end of a word at a time.
            let last = (c | 63).min(b);
            let word = &mut bits[c as usize >> 8][c as usize >> 6 & 3];
            *word |= (!0 >> (63 - (last - c))) << (c & 63);
            c = last + 1;
        }
    }
    let mut index = Box::new([0u8; 256]);
    let mut pages: Vec<[u64; 4]> = Vec::new();
    let mut seen = crate::hash::FastMap::default();
    for (i, page) in bits.iter().enumerate() {
        // At most 256 pages, so an index fits a byte.
        index[i] = *seen.entry(*page).or_insert_with(|| {
            pages.push(*page);
            (pages.len() - 1) as u8
        });
    }
    High::Pages {
        index,
        pages: pages.into(),
        astral: astral.into(),
    }
}

/// A necessary condition on the next unit of the input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Filter {
    pub bytes: ByteSet,
    /// Units above U+00FF may match.
    pub high: bool,
    /// There may be no next unit.
    pub end: bool,
}

impl Filter {
    pub const ANY: Filter = Filter {
        bytes: ByteSet([!0; 4]),
        high: true,
        end: true,
    };

    pub fn from_class(class: &Class) -> Self {
        Filter {
            bytes: class.bytes,
            high: class.has_high(),
            end: false,
        }
    }

    pub fn union(&mut self, other: &Filter) {
        self.bytes.union(&other.bytes);
        self.high |= other.high;
        self.end |= other.end;
    }

    #[inline(always)]
    pub fn allows(&self, unit: u32) -> bool {
        match u8::try_from(unit) {
            Ok(b) => self.bytes.contains(b),
            Err(_) => self.high,
        }
    }

    /// Whether only ASCII word characters satisfy it.
    pub fn is_word(&self) -> bool {
        let word = ByteSet::from_set(&crate::charset::word(false));
        !self.high && !self.end && self.bytes.0.iter().zip(word.0).all(|(a, b)| a & !b == 0)
    }

    /// Whether no unit satisfies both.
    pub fn excludes(&self, class: &Class) -> bool {
        !self.bytes.intersects(&class.bytes) && !(self.high && class.has_high())
    }
}

#[cfg(test)]
mod tests {
    use super::ByteSet;

    #[test]
    fn byte_sets() {
        for (a, b) in [
            (0u8, 0u8),
            (0, 255),
            (63, 64),
            (5, 200),
            (128, 191),
            (255, 255),
        ] {
            let mut set = ByteSet::default();
            set.insert_range(a, b);
            set.insert(7);
            let slow: Vec<u8> = (0..=255).filter(|&c| set.contains(c)).collect();
            assert!((0..=255).all(|c| set.contains(c) == (c == 7 || a <= c && c <= b)));
            assert_eq!(set.iter().collect::<Vec<_>>(), slow);
            let all: Vec<u8> = set.ranges().flat_map(|(a, b)| a..=b).collect();
            assert_eq!(all, slow);
            let ranges: Vec<_> = set.ranges().collect();
            assert!(ranges.windows(2).all(|w| w[0].1 + 1 < w[1].0));
        }
        assert_eq!(ByteSet::default().ranges().count(), 0);
    }
}
