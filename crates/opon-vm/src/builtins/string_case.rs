//! Case conversion and collation of strings.

use crate::runtime::{Result, Runtime};
use crate::string::{JsString, MAX_LENGTH, Text};
use opon_regexp::unicode;
#[cfg(not(feature = "intl"))]
use std::cmp::Ordering;

#[inline(always)]
fn is_upper_latin1(b: u8) -> bool {
    b.is_ascii_uppercase() || (0xC0..=0xDE).contains(&b) && b != 0xD7
}

/// Lowercase letters whose capital is Latin-1 too.
#[inline(always)]
fn is_lower_latin1(b: u8) -> bool {
    b.is_ascii_lowercase() || (0xE0..=0xFE).contains(&b) && b != 0xF7
}

pub fn to_lower(rt: &mut Runtime, s: JsString) -> Result<JsString> {
    let units = match s.text() {
        Text::Latin1(&[b]) if is_upper_latin1(b) => return Ok(rt.char_string((b | 0x20) as u16)),
        Text::Latin1(t) => {
            if !t.iter().any(|&b| is_upper_latin1(b)) {
                return Ok(s);
            }
            if t.is_ascii() {
                return Ok(rt.new_latin1_edited(t, <[u8]>::make_ascii_lowercase));
            }
            return Ok(rt.new_latin1_edited(t, |t| {
                t.iter_mut()
                    .filter(|b| is_upper_latin1(**b))
                    .for_each(|b| *b |= 0x20);
            }));
        }
        Text::Utf16(t) => rt.case_tables.lower(t),
    };
    finish(rt, &units)
}

pub fn to_upper(rt: &mut Runtime, s: JsString) -> Result<JsString> {
    // These leave Latin-1 or become two letters.
    let special = |b: u8| matches!(b, 0xB5 | 0xDF | 0xFF);
    let units = match s.text() {
        Text::Latin1(&[b]) if is_lower_latin1(b) => return Ok(rt.char_string((b & !0x20) as u16)),
        Text::Latin1(t) => {
            if !t.iter().any(|&b| is_lower_latin1(b) || special(b)) {
                return Ok(s);
            }
            if t.is_ascii() {
                return Ok(rt.new_latin1_edited(t, <[u8]>::make_ascii_uppercase));
            }
            if !t.iter().any(|&b| special(b)) {
                return Ok(rt.new_latin1_edited(t, |t| {
                    t.iter_mut()
                        .filter(|b| is_lower_latin1(**b))
                        .for_each(|b| *b &= !0x20);
                }));
            }
            unicode::to_uppercase(&s.text().to_vec())
        }
        Text::Utf16(t) => rt.case_tables.upper(t),
    };
    finish(rt, &units)
}

/// Characters below this are converted by table: Latin, Greek, Cyrillic,
/// Armenian and Hebrew.
const TABLE_END: usize = 0x600;
/// In a table: more than another single character. (NUL stays itself, and is
/// rare enough to take the long way.)
const SPECIAL: u16 = 0;

/// Case mappings of the first characters, made when first needed.
#[derive(Default)]
pub struct CaseTables {
    lower: Vec<u16>,
    upper: Vec<u16>,
}

impl CaseTables {
    fn lower(&mut self, t: &[u16]) -> Vec<u16> {
        if self.lower.is_empty() {
            // The final sigma depends on what is around it.
            let is_special = |c| c == 0x130 || c == 0x3A3;
            self.lower = table(is_special, unicode::to_lower_simple);
        }
        convert(t, &self.lower, |out, i, c| match c {
            0x130 => out.extend([0x69, 0x307]),
            0x3A3 if unicode::is_final_sigma(t, i) => out.push(0x3C2),
            _ => unicode::push_code_point(out, unicode::to_lower_simple(c)),
        })
    }

    fn upper(&mut self, t: &[u16]) -> Vec<u16> {
        if self.upper.is_empty() {
            let is_special = |c| unicode::special_upper(c).is_some();
            self.upper = table(is_special, unicode::to_upper_simple);
        }
        convert(t, &self.upper, |out, _, c| {
            match unicode::special_upper(c) {
                Some(units) => out.extend(units.into_iter().filter(|&u| u != 0)),
                None => unicode::push_code_point(out, unicode::to_upper_simple(c)),
            }
        })
    }
}

fn table(is_special: impl Fn(u32) -> bool, map: impl Fn(u32) -> u32) -> Vec<u16> {
    let entry = |c| {
        if is_special(c) {
            SPECIAL
        } else {
            map(c) as u16
        }
    };
    (0..TABLE_END as u32).map(entry).collect()
}

/// Maps units through `table` and the rest, code points at an index, through
/// `other`.
fn convert(t: &[u16], table: &[u16], other: impl Fn(&mut Vec<u16>, usize, u32)) -> Vec<u16> {
    let mut out = Vec::with_capacity(t.len());
    let mut i = 0;
    while let Some(&unit) = t.get(i) {
        match table.get(unit as usize) {
            Some(&mapped) if mapped != SPECIAL => out.push(mapped),
            // Most of the CJK characters, which have no case.
            None if (0x3000..0xA000).contains(&unit) => out.push(unit),
            _ => {
                let (c, len) = unicode::code_point_at(t, i).unwrap_or((unit.into(), 1));
                other(&mut out, i, c);
                i += len;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Some characters become several, so the length needs a check.
fn finish(rt: &mut Runtime, units: &[u16]) -> Result<JsString> {
    if units.len() > MAX_LENGTH {
        return rt.throw_string_length();
    }
    Ok(rt.new_utf16(units))
}

/// The order of printable ASCII in the root collation.
#[cfg(not(feature = "intl"))]
const ASCII_ORDER: &[u8; 95] = b" _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789\
aAbBcCdDeEfFgGhHiIjJkKlLmMnNoOpPqQrRsStTuUvVwWxXyYzZ";

/// Primary weights: a letter's cases share one.
#[cfg(not(feature = "intl"))]
const ASCII_WEIGHTS: [u8; 128] = {
    let mut weights = [0; 128];
    let mut i = 0;
    while i < ASCII_ORDER.len() {
        let c = ASCII_ORDER[i];
        weights[c as usize] = if c.is_ascii_uppercase() {
            i as u8
        } else {
            i as u8 + 1
        };
        i += 1;
    }
    weights
};

#[cfg(not(feature = "intl"))]
fn primary(c: u32) -> u32 {
    let c = unicode::fold_simple(c);
    match ASCII_WEIGHTS.get(c as usize) {
        Some(&weight) => weight as u32,
        None => c,
    }
}

/// A comparison for people: letters first by letter, then by accent, then
/// lowercase before uppercase. It stands in for `Intl.Collator` with the root
/// collation, and like it treats canonically equivalent strings as equal.
#[cfg(not(feature = "intl"))]
pub fn collate(a: Text, b: Text) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    if let (Text::Latin1(a), Text::Latin1(b)) = (a, b)
        && a.is_ascii()
        && b.is_ascii()
    {
        let weight = |&b: &u8| ASCII_WEIGHTS[b as usize];
        let by_letter = a.iter().map(weight).cmp(b.iter().map(weight));
        // Lowercase has the greater code.
        return by_letter.then_with(|| b.cmp(a));
    }
    let decompose = |t: Text| {
        let units = unicode::normalize(&t.to_vec(), unicode::Form::Nfd);
        unicode::code_points(&units).collect::<Vec<_>>()
    };
    let (a, b) = (decompose(a), decompose(b));
    let is_mark = |c: u32| unicode::combining_class(c) != 0;
    let letters = |s: &[u32]| -> Vec<u32> {
        s.iter()
            .filter(|&&c| !is_mark(c))
            .map(|&c| primary(c))
            .collect()
    };
    let marks =
        |s: &[u32]| -> Vec<u32> { s.iter().map(|&c| if is_mark(c) { c } else { 0 }).collect() };
    letters(&a)
        .cmp(&letters(&b))
        .then_with(|| marks(&a).cmp(&marks(&b)))
        .then_with(|| b.cmp(&a))
}
