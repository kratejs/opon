//! Unicode tables: properties, case, normalisation.
//!
//! The data in [`tables`] is generated; this module gives it an interface.

mod normalize;
#[rustfmt::skip]
mod tables;

pub use normalize::{Form, combining_class, compose_pair, is_normalized, normalize};
pub use tables::VERSION;

/// A run of characters with the same case mapping.
///
/// A stride of 2 covers every second character. A stride of 0 covers pairs of
/// neighbours that map to each other.
#[derive(Debug)]
struct CaseRange {
    first: u32,
    last_and_stride: u32,
    delta: i32,
}

impl CaseRange {
    const fn new(first: u32, last: u32, stride: u32, delta: i32) -> Self {
        CaseRange {
            first,
            last_and_stride: last << 2 | stride,
            delta,
        }
    }

    fn last(&self) -> u32 {
        self.last_and_stride >> 2
    }

    fn map(&self, c: u32) -> u32 {
        let odd = (c - self.first) & 1 != 0;
        match self.last_and_stride & 3 {
            0 if odd => c - 1,
            0 => c + 1,
            2 if odd => c,
            _ => c.wrapping_add_signed(self.delta),
        }
    }
}

fn map_case(table: &[CaseRange], c: u32) -> u32 {
    let i = table.partition_point(|r| r.last() < c);
    match table.get(i) {
        Some(r) if r.first <= c => r.map(c),
        _ => c,
    }
}

/// A set of code points as a page index and deduplicated bitmap pages.
#[derive(Debug)]
struct Trie {
    index: &'static [u8],
    pages: &'static [[u64; 4]],
}

impl Trie {
    fn contains(&self, c: u32) -> bool {
        match self.index.get(c as usize >> 8) {
            Some(&page) => self.pages[page as usize][c as usize >> 6 & 3] >> (c & 63) & 1 != 0,
            None => false,
        }
    }
}

/// ID_Start, without the `$` and `_` that ECMAScript adds.
pub fn is_id_start(c: u32) -> bool {
    if c < 0x80 {
        return (c as u8).is_ascii_alphabetic();
    }
    tables::ID_START.contains(c)
}

/// ID_Continue, without the `$`, ZWNJ and ZWJ that ECMAScript adds.
pub fn is_id_continue(c: u32) -> bool {
    if c < 0x80 {
        return (c as u8).is_ascii_alphanumeric() || c == 0x5F;
    }
    tables::ID_CONTINUE.contains(c)
}

/// Cased, as the final sigma rule uses it.
pub fn is_cased(c: u32) -> bool {
    tables::CASED.contains(c)
}

/// Case_Ignorable, as the final sigma rule uses it.
pub fn is_case_ignorable(c: u32) -> bool {
    tables::CASE_IGNORABLE.contains(c)
}

/// The Unicode property White_Space. See [`is_js_space`] for `\s`.
pub fn is_white_space(c: u32) -> bool {
    matches!(c, 9..=13 | 0x20 | 0x85 | 0xA0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000)
}

/// ECMAScript WhiteSpace or LineTerminator: `\s`, and what `trim` removes.
pub fn is_js_space(c: u32) -> bool {
    c != 0x85 && (is_white_space(c) || c == 0xFEFF)
}

/// Simple (one to one) uppercase mapping.
pub fn to_upper_simple(c: u32) -> u32 {
    if c < 0x80 {
        return u32::from((c as u8).to_ascii_uppercase());
    }
    map_case(&tables::UPPER, c)
}

/// Simple (one to one) lowercase mapping.
pub fn to_lower_simple(c: u32) -> u32 {
    if c < 0x80 {
        return u32::from((c as u8).to_ascii_lowercase());
    }
    map_case(&tables::LOWER, c)
}

/// Simple case folding, `scf` in ECMA-262.
pub fn fold_simple(c: u32) -> u32 {
    if c < 0x80 {
        return u32::from((c as u8).to_ascii_lowercase());
    }
    map_case(&tables::FOLD, c)
}

/// The unconditional full uppercase mapping where it is not the simple one:
/// one to three UTF-16 units, zero padded.
pub fn special_upper(c: u32) -> Option<[u16; 3]> {
    if !(0xDF..=0xFB17).contains(&c) {
        return None;
    }
    let i = tables::SPECIAL_UPPER
        .binary_search_by_key(&(c as u16), |e| e.0)
        .ok()?;
    Some(tables::SPECIAL_UPPER[i].1)
}

/// Canonicalize for `i` without `u` or `v`: uppercase, unless that expands or
/// turns a non-ASCII character into an ASCII one.
pub fn canonicalize_unit(c: u16) -> u16 {
    if c < 0x80 {
        return u16::from((c as u8).to_ascii_uppercase());
    }
    if special_upper(c.into()).is_some() {
        return c;
    }
    match to_upper_simple(c.into()) {
        up @ 0x80..=0xFFFF => up as u16,
        _ => c,
    }
}

/// The characters that `i` treats as equal to `c`, without `c` itself.
pub fn case_equivalents(c: u32, unicode: bool) -> impl Iterator<Item = u32> {
    let table: &[CaseRange] = if unicode {
        &tables::ORBIT_FOLD
    } else {
        &tables::ORBIT_UNIT
    };
    std::iter::successors(Some(map_case(table, c)), move |&d| Some(map_case(table, d)))
        .take_while(move |&d| d != c)
}

/// Calls `f` with each character of `first..=last` that has case equivalents.
pub(crate) fn for_each_with_equivalents(
    first: u32,
    last: u32,
    unicode: bool,
    mut f: impl FnMut(u32),
) {
    let table: &[CaseRange] = if unicode {
        &tables::ORBIT_FOLD
    } else {
        &tables::ORBIT_UNIT
    };
    let from = table.partition_point(|r| r.last() < first);
    for r in table[from..].iter().take_while(|r| r.first <= last) {
        (r.first.max(first)..=r.last().min(last))
            .filter(|&c| r.map(c) != c)
            .for_each(&mut f);
    }
}

/// Iterates over the code points of UTF-16 text; lone surrogates are kept.
pub fn code_points(s: &[u16]) -> impl Iterator<Item = u32> {
    let mut i = 0;
    std::iter::from_fn(move || {
        let (c, len) = code_point_at(s, i)?;
        i += len;
        Some(c)
    })
}

/// The code point that starts at `i`, and its length in units.
pub fn code_point_at(s: &[u16], i: usize) -> Option<(u32, usize)> {
    let a = u32::from(*s.get(i)?);
    if a & 0xFC00 == 0xD800
        && let Some(&b) = s.get(i + 1)
        && b & 0xFC00 == 0xDC00
    {
        return Some((0x10000 + ((a & 0x3FF) << 10 | u32::from(b) & 0x3FF), 2));
    }
    Some((a, 1))
}

/// Appends a code point as UTF-16.
pub fn push_code_point(out: &mut Vec<u16>, c: u32) {
    if c < 0x10000 {
        out.push(c as u16);
    } else {
        out.push((0xD7C0 + (c >> 10)) as u16);
        out.push((0xDC00 | c & 0x3FF) as u16);
    }
}

/// `String.prototype.toUpperCase`.
pub fn to_uppercase(s: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(s.len());
    for c in code_points(s) {
        match special_upper(c) {
            Some(up) => out.extend(up.into_iter().filter(|&u| u != 0)),
            None => push_code_point(&mut out, to_upper_simple(c)),
        }
    }
    out
}

/// `String.prototype.toLowerCase`, including the final sigma rule.
pub fn to_lowercase(s: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while let Some((c, len)) = code_point_at(s, i) {
        match c {
            0x130 => out.extend([0x69, 0x307]),
            0x3A3 if is_final_sigma(s, i) => out.push(0x3C2),
            _ => push_code_point(&mut out, to_lower_simple(c)),
        }
        i += len;
    }
    out
}

/// SpecialCasing's Final_Sigma: a cased letter before the sigma at `at` and
/// none after it, case-ignorable characters skipped.
pub fn is_final_sigma(s: &[u16], at: usize) -> bool {
    let mut i = at;
    let before = loop {
        if i == 0 {
            break false;
        }
        i -= 1;
        if i > 0 && s[i] & 0xFC00 == 0xDC00 && s[i - 1] & 0xFC00 == 0xD800 {
            i -= 1;
        }
        let (c, _) = code_point_at(s, i).unwrap_or_default();
        if !is_case_ignorable(c) {
            break is_cased(c);
        }
    };
    before
        && !code_points(&s[at + 1..])
            .find(|&c| !is_case_ignorable(c))
            .is_some_and(is_cased)
}

/// Decodes a slice of `tables::RANGES` into inclusive ranges.
fn ranges(start: u32, end: u32) -> impl Iterator<Item = (u32, u32)> {
    let mut bytes = tables::RANGES[start as usize..end as usize].iter();
    let mut next = 0;
    std::iter::from_fn(move || {
        let mut varint = || {
            let (mut v, mut shift) = (0, 0);
            loop {
                let b = *bytes.next()?;
                v |= u32::from(b & 0x7F) << shift;
                shift += 7;
                if b < 0x80 {
                    return Some(v);
                }
            }
        };
        let first = next + varint()?;
        let last = first + varint()?;
        next = last + 1;
        Some((first, last))
    })
}

/// The code points of a property, as sorted, disjoint, inclusive ranges.
///
/// `\p{name}` is `property(name, None)`: a binary property or a
/// General_Category value. `\p{name=value}` is `property(name, Some(value))`.
/// Names match exactly, as ECMA-262 requires.
pub fn property(name: &str, value: Option<&str>) -> Option<Vec<(u32, u32)>> {
    let find = |table: &[(&str, u32, u32)], name: &str| {
        let i = table.binary_search_by(|e| e.0.cmp(name)).ok()?;
        Some(ranges(table[i].1, table[i].2).collect())
    };
    match (name, value) {
        ("General_Category" | "gc", Some(v)) => find(&tables::GENERAL_CATEGORY, v),
        ("Script" | "sc", Some(v)) => find(&tables::SCRIPT, v),
        ("Script_Extensions" | "scx", Some(v)) => find(&tables::SCRIPT_EXTENSIONS, v),
        (_, Some(_)) => None,
        (_, None) => find(&tables::BINARY, name).or_else(|| find(&tables::GENERAL_CATEGORY, name)),
    }
}

/// The strings of a property of strings, as `\p{name}` under `v` uses them.
pub fn string_property(name: &str) -> Option<Vec<Vec<u32>>> {
    let mut out = Vec::new();
    for &(each, start, end) in &tables::STRING_PROPERTIES {
        // RGI_Emoji is defined as the union of all the others.
        if name != each && name != "RGI_Emoji" {
            continue;
        }
        let mut bytes = &tables::STRINGS[start as usize..end as usize];
        let mut current = Vec::new();
        while let [shared, added, rest @ ..] = bytes {
            let (new, rest) = rest.split_at(usize::from(*added));
            current.truncate(usize::from(*shared));
            current.extend_from_slice(new);
            bytes = rest;
            let s = std::str::from_utf8(&current).expect("the table holds UTF-8");
            out.push(s.chars().map(u32::from).collect());
        }
    }
    (!out.is_empty()).then_some(out)
}
