//! Comparing text as people sort it, with the collator of ICU4X.

use icu_collator::options::{AlternateHandling, CaseLevel, CollatorOptions, MaxVariable, Strength};
use icu_collator::{CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;
use std::cmp::Ordering;

/// Which differences count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensitivity {
    Base,
    Accent,
    Case,
    Variant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// The locale, with a `co` keyword if a special collation is wanted.
    pub locale: String,
    pub sensitivity: Sensitivity,
    pub ignore_punctuation: bool,
    pub numeric: bool,
    /// "upper", "lower" or "false".
    pub case_first: &'static str,
}

pub struct Collator {
    collator: CollatorBorrowed<'static>,
    /// ASCII text can be compared with a table.
    has_plain_ascii: bool,
}

/// The order of printable ASCII in the root collation.
const ASCII_ORDER: &[u8; 95] = b" _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789\
aAbBcCdDeEfFgGhHiIjJkKlLmMnNoOpPqQrRsStTuUvVwWxXyYzZ";

/// Primary weights: a letter's cases share one. 0 for what the table does not
/// cover.
const ASCII_WEIGHTS: [u8; 256] = {
    let mut weights = [0; 256];
    let mut i = 0;
    while i < ASCII_ORDER.len() {
        let c = ASCII_ORDER[i];
        let upper = c.is_ascii_uppercase() as u8;
        weights[c as usize] = i as u8 + 1 - upper;
        i += 1;
    }
    weights
};

/// Languages that sort the letters of ASCII like the root does.
const PLAIN: [&str; 14] = [
    "en", "de", "fr", "it", "pt", "nl", "id", "ms", "ru", "ja", "ko", "zh", "sw", "ga",
];

impl Collator {
    pub fn new(options: &Options) -> Collator {
        let mut name = options.locale.clone();
        if !name.contains("-u-") {
            name.push_str("-u");
        }
        name.push_str("-kf-");
        name.push_str(options.case_first);
        name.push_str(if options.numeric {
            "-kn-true"
        } else {
            "-kn-false"
        });
        let locale = Locale::try_from_str(&name).unwrap_or(Locale::UNKNOWN);
        let mut o = CollatorOptions::default();
        o.strength = Some(match options.sensitivity {
            Sensitivity::Base | Sensitivity::Case => Strength::Primary,
            Sensitivity::Accent => Strength::Secondary,
            Sensitivity::Variant => Strength::Tertiary,
        });
        if options.sensitivity == Sensitivity::Case {
            o.case_level = Some(CaseLevel::On);
        }
        o.alternate_handling = Some(match options.ignore_punctuation {
            true => AlternateHandling::Shifted,
            false => AlternateHandling::NonIgnorable,
        });
        o.max_variable = Some(MaxVariable::Punctuation);
        let collator = CollatorBorrowed::try_new(CollatorPreferences::from(&locale), o)
            .or_else(|_| CollatorBorrowed::try_new(CollatorPreferences::default(), o))
            .expect("the root collation is compiled in");
        let language = options.locale.split('-').next().unwrap_or_default();
        Collator {
            collator,
            has_plain_ascii: PLAIN.contains(&language)
                && options.sensitivity == Sensitivity::Variant
                && !options.numeric
                && !options.ignore_punctuation
                && options.case_first == "false",
        }
    }

    pub fn compare_utf16(&self, a: &[u16], b: &[u16]) -> Ordering {
        self.collator.compare_utf16(a, b)
    }

    pub fn compare_latin1(&self, a: &[u8], b: &[u8]) -> Ordering {
        if let Some(order) = self.compare_ascii(a, b) {
            return order;
        }
        self.collator.compare_latin1(a, b)
    }

    /// `None` if there is something the table does not cover.
    fn compare_ascii(&self, a: &[u8], b: &[u8]) -> Option<Ordering> {
        if !self.has_plain_ascii {
            return None;
        }
        let weight = |&c: &u8| ASCII_WEIGHTS[c as usize];
        let mut primary = Ordering::Equal;
        let mut case = Ordering::Equal;
        for (x, y) in a.iter().zip(b) {
            let (v, w) = (weight(x), weight(y));
            if v == 0 || w == 0 {
                return None;
            }
            if primary.is_eq() {
                primary = v.cmp(&w);
                // Lowercase, which has the greater code, comes first.
                case = case.then(y.cmp(x));
            }
        }
        let common = a.len().min(b.len());
        if a[common..]
            .iter()
            .chain(&b[common..])
            .any(|c| weight(c) == 0)
        {
            return None;
        }
        Some(primary.then(a.len().cmp(&b.len())).then(case))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_agrees_with_the_collator() {
        let options = |locale: &str| Options {
            locale: locale.into(),
            sensitivity: Sensitivity::Variant,
            ignore_punctuation: false,
            numeric: false,
            case_first: "false",
        };
        let samples: Vec<String> = (32..127u8)
            .flat_map(|c| {
                [
                    format!("{}", c as char),
                    format!("a{}", c as char),
                    format!("{}B", c as char),
                ]
            })
            .chain(
                [
                    "co-op", "coop", "Coop", "CO-OP", "resume", "Resume", "a b", "ab", "",
                ]
                .map(String::from),
            )
            .collect();
        for language in PLAIN {
            let collator = Collator::new(&options(language));
            for a in &samples {
                for b in &samples {
                    let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
                    let expected = collator.compare_utf16(&wide(a), &wide(b));
                    let table = collator.compare_ascii(a.as_bytes(), b.as_bytes());
                    assert_eq!(table, Some(expected), "{language}: {a:?} {b:?}");
                }
            }
        }
    }
}
