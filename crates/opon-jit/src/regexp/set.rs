//! Sets of units, for code that tests them.

use opon_regexp::native::{ByteSet, Class, Filter, HighView};

/// What a set has above U+00FF.
#[derive(Clone, Copy, Debug)]
pub enum High<'a> {
    None,
    All,
    /// Sorted, inclusive; not all in the BMP.
    Ranges(&'a [(u32, u32)]),
    /// For a unit `c`, bit `c & 255` of `pages[index[c >> 8]]`.
    Pages {
        index: &'a [u8; 256],
        pages: &'a [[u64; 4]],
    },
}

/// A set of units.
#[derive(Clone, Copy, Debug)]
pub struct Set<'a> {
    pub bytes: ByteSet,
    pub high: High<'a>,
    /// Where characters above U+FFFF can be looked up.
    pub class: Option<&'a Class>,
}

fn and(a: ByteSet, b: ByteSet) -> ByteSet {
    ByteSet(std::array::from_fn(|i| a.0[i] & b.0[i]))
}
fn not(a: ByteSet) -> ByteSet {
    ByteSet(a.0.map(|w| !w))
}

impl<'a> Set<'a> {
    pub fn of_class(class: &'a Class) -> Set<'a> {
        Set {
            bytes: class.bytes,
            high: match class.high() {
                HighView::None => High::None,
                HighView::All => High::All,
                HighView::Ranges(r) => High::Ranges(r),
                HighView::Pages { index, pages } => High::Pages { index, pages },
            },
            class: Some(class),
        }
    }

    pub fn of_filter(filter: &Filter) -> Set<'a> {
        Set {
            bytes: filter.bytes,
            high: if filter.high { High::All } else { High::None },
            class: None,
        }
    }

    /// The units a filter rejects.
    pub fn outside(filter: &Filter) -> Set<'a> {
        Set {
            bytes: not(filter.bytes),
            high: if filter.high { High::None } else { High::All },
            class: None,
        }
    }

    /// The units of this set that the filter rejects.
    pub fn without(&self, filter: &Filter) -> Set<'a> {
        Set {
            bytes: and(self.bytes, not(filter.bytes)),
            high: if filter.high { High::None } else { self.high },
            class: self.class,
        }
    }

    /// Whether it has every unit the filter allows.
    pub fn covers(&self, filter: &Filter) -> bool {
        !filter.end
            && and(filter.bytes, not(self.bytes)).0 == [0; 4]
            && (!filter.high || matches!(self.high, High::All))
    }

    /// Whether it has no unit that the filter allows.
    pub fn excludes(&self, filter: &Filter) -> bool {
        and(filter.bytes, self.bytes).0 == [0; 4]
            && !(filter.high && !matches!(self.high, High::None))
    }

    /// Whether it has the units that the filter allows, and no others.
    pub fn is(&self, filter: &Filter) -> bool {
        !filter.end
            && self.bytes == filter.bytes
            && match self.high {
                High::None => !filter.high,
                High::All => filter.high,
                _ => false,
            }
    }

    /// As a filter that allows all of it.
    pub fn filter(&self) -> Filter {
        Filter {
            bytes: self.bytes,
            high: !matches!(self.high, High::None),
            end: false,
        }
    }

    /// Its ranges, up to U+00FF or (if `wide`) U+FFFF. `None` if these are too
    /// many to look at one by one.
    pub fn ranges(&self, wide: bool) -> Option<Vec<(u16, u16)>> {
        let mut all: Vec<(u16, u16)> = Vec::new();
        for (a, b) in self.bytes.ranges() {
            extend(&mut all, a.into(), b.into());
        }
        if wide {
            match self.high {
                High::None => {}
                High::All => extend(&mut all, 0x100, 0xFFFF),
                High::Ranges(r) => r
                    .iter()
                    .filter(|r| r.0 <= 0xFFFF)
                    .for_each(|r| extend(&mut all, r.0 as u16, r.1.min(0xFFFF) as u16)),
                High::Pages { .. } => return None,
            }
        }
        Some(all)
    }
}

/// Adds a range behind the others, or to the last one if they touch.
fn extend(all: &mut Vec<(u16, u16)>, from: u16, to: u16) {
    match all.last_mut() {
        Some(last) if u32::from(last.1) + 1 == u32::from(from) => last.1 = to,
        _ => all.push((from, to)),
    }
}

/// The gaps between sorted ranges.
pub fn complement(ranges: &[(u16, u16)], max: u16) -> Vec<(u16, u16)> {
    let mut out = Vec::new();
    let mut from = 0u32;
    for &(a, b) in ranges {
        if u32::from(a) > from {
            out.push((from as u16, a - 1));
        }
        from = u32::from(b) + 1;
    }
    if from <= u32::from(max) {
        out.push((from as u16, max));
    }
    out
}

/// What both filters allow.
pub fn both(a: &Filter, b: &Filter) -> Filter {
    Filter {
        bytes: and(a.bytes, b.bytes),
        high: a.high && b.high,
        end: a.end && b.end,
    }
}

/// What `a` allows and `b` does not. Units above U+00FF stay if in doubt.
pub fn except(a: &Filter, b: &Filter) -> Filter {
    Filter {
        bytes: and(a.bytes, not(b.bytes)),
        high: a.high && !b.high,
        end: a.end && !b.end,
    }
}

pub fn is_empty(f: &Filter) -> bool {
    f.bytes.0 == [0; 4] && !f.high && !f.end
}
