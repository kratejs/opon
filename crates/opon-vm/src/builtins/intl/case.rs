//! `toLocaleUpperCase` and `toLocaleLowerCase`: the languages in which case
//! differs from the rules for all.

use crate::Args;
use crate::builtins::string_case;
use crate::runtime::{Result, Runtime};
use crate::string::JsString;
use opon_intl::tag::Tag;
use opon_regexp::unicode;

/// `TransformCase`
pub(crate) fn to_locale_case(rt: &mut Runtime, s: JsString, args: &Args, upper: bool) -> Result {
    let requested = rt.canonical_locales(args.get(0))?;
    let locale = match requested.into_iter().next() {
        Some(locale) => locale,
        None => rt.default_locale(),
    };
    let language = Tag::parse(&locale).unwrap_or_default().id.language;
    let special: fn(&[u32]) -> Vec<u32> = match (language.as_str(), upper) {
        ("tr" | "az", true) => turkish_upper,
        ("tr" | "az", false) => turkish_lower,
        ("lt", true) => lithuanian_upper,
        ("lt", false) => lithuanian_lower,
        ("el", true) => greek_upper,
        _ => |text| text.to_vec(),
    };
    let s = if matches!(language.as_str(), "tr" | "az" | "lt" | "el") {
        // These change what the general rules would get wrong first.
        let text: Vec<u32> = unicode::code_points(&s.text().to_vec()).collect();
        let mut out = crate::string::StringBuilder::new();
        special(&text)
            .into_iter()
            .for_each(|c| out.push_code_point(c));
        out.finish_checked(rt)?
    } else {
        s
    };
    Ok(if upper {
        string_case::to_upper(rt, s)?
    } else {
        string_case::to_lower(rt, s)?
    }
    .into())
}

const DOT_ABOVE: u32 = 0x307;

/// The first mark above a letter that follows at `rest`, or what ends it: no
/// mark that stays below counts.
fn mark_above(rest: &[u32]) -> Option<usize> {
    let i = rest
        .iter()
        .position(|&c| matches!(unicode::combining_class(c), 0 | 230))?;
    (unicode::combining_class(rest[i]) == 230).then_some(i)
}

fn turkish_upper(text: &[u32]) -> Vec<u32> {
    let dotted = |&c: &u32| if c == 'i' as u32 { 0x130 } else { c };
    text.iter().map(dotted).collect()
}

fn turkish_lower(text: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(text.len());
    let mut skip = None;
    for (i, &c) in text.iter().enumerate() {
        if skip == Some(i) {
            continue;
        }
        out.push(match c {
            0x130 => 'i' as u32,
            // `I` with a separate dot is `i`; without one, it has none.
            0x49 => match mark_above(&text[i + 1..]) {
                Some(n) if text[i + 1 + n] == DOT_ABOVE => {
                    skip = Some(i + 1 + n);
                    'i' as u32
                }
                _ => 0x131,
            },
            _ => c,
        });
    }
    out
}

/// Lithuanian keeps the dot of `i` under other marks.
fn lithuanian_lower(text: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(text.len());
    for (i, &c) in text.iter().enumerate() {
        match c {
            0xCC => out.extend([0x69, DOT_ABOVE, 0x300]),
            0xCD => out.extend([0x69, DOT_ABOVE, 0x301]),
            0x128 => out.extend([0x69, DOT_ABOVE, 0x303]),
            0x49 | 0x4A | 0x12E if mark_above(&text[i + 1..]).is_some() => {
                out.extend([if c == 0x12E { 0x12F } else { c + 0x20 }, DOT_ABOVE]);
            }
            _ => out.push(c),
        }
    }
    out
}

fn is_soft_dotted(c: u32) -> bool {
    matches!(c, 0x69 | 0x6A | 0x12F | 0x249 | 0x268 | 0x29D | 0x2B2 | 0x3F3 | 0x456 | 0x458
        | 0x1D62 | 0x1D96 | 0x1DA4 | 0x1DA8 | 0x1E2D | 0x1ECB | 0x2071 | 0x2148 | 0x2149 | 0x2C7C
        | 0x1DF1A | 0x1E04C | 0x1E04D | 0x1E068)
        // Mathematical i and j, in pairs.
        || (0x1D422..=0x1D693).contains(&c) && matches!((c - 0x1D422) % 52, 0 | 1)
}

fn lithuanian_upper(text: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(text.len());
    // After a letter with a soft dot, with nothing above it yet.
    let mut after_dotted = false;
    for &c in text {
        if c == DOT_ABOVE && after_dotted {
            continue;
        }
        match unicode::combining_class(c) {
            0 => after_dotted = is_soft_dotted(c),
            230 => after_dotted = false,
            _ => {}
        }
        out.push(c);
    }
    out
}

/// Capitals have no accents in Greek, but two dots where the accent said that
/// two vowels are not one sound.
fn greek_upper(text: &[u32]) -> Vec<u32> {
    const DIALYTIKA: u32 = 0x308;
    let is_greek = |c: u32| (0x370..0x400).contains(&c) || (0x1F00..0x2000).contains(&c);
    let is_accent = |c: u32| {
        matches!(
            c,
            0x300 | 0x301 | 0x304 | 0x306 | 0x313 | 0x314 | 0x342 | 0x343
        )
    };
    let is_letter = |c: Option<&u32>| c.is_some_and(|&c| unicode::is_cased(c));
    let mut out = Vec::with_capacity(text.len());
    // Whether the last vowel lost an accent.
    let mut lost_accent = false;
    for (i, &c) in text.iter().enumerate() {
        if !is_greek(c) {
            if !(is_accent(c) && out.last().is_some_and(|&c| is_greek(c))) {
                out.push(c);
                lost_accent = false;
            }
            continue;
        }
        let parts = unicode::normalize(&[c as u16], unicode::Form::Nfd);
        let has_accent = parts.iter().any(|&p| is_accent(p as u32));
        let base = parts[0] as u32;
        let mut has_dots = parts.contains(&(DIALYTIKA as u16));
        // "or" keeps its accent, unlike "the".
        let is_alone =
            i.checked_sub(1).is_none_or(|i| !is_letter(text.get(i))) && !is_letter(text.get(i + 1));
        if c == 0x3AE && is_alone {
            out.push(0x389);
            lost_accent = false;
            continue;
        }
        if lost_accent && matches!(base, 0x3B9 | 0x3C5 | 0x399 | 0x3A5) && !has_accent {
            has_dots = true;
        }
        let with_dots = match base {
            0x3B9 | 0x399 if has_dots => Some(0x3AA),
            0x3C5 | 0x3A5 if has_dots => Some(0x3AB),
            _ => None,
        };
        out.push(with_dots.unwrap_or(base));
        if parts.contains(&0x345) {
            out.push(0x3B9);
        }
        lost_accent = has_accent
            && matches!(
                base,
                0x3B1 | 0x3B5 | 0x3B7 | 0x3BF | 0x391 | 0x395 | 0x397 | 0x39F
            );
    }
    out
}
