//! Plural rules.

use crate::data::Store;
use crate::decimal::Rounded;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Category {
    /// In the order in which `pluralCategories` lists them.
    pub const ALL: [Category; 6] = [
        Category::Zero,
        Category::One,
        Category::Two,
        Category::Few,
        Category::Many,
        Category::Other,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Category::Zero => "zero",
            Category::One => "one",
            Category::Two => "two",
            Category::Few => "few",
            Category::Many => "many",
            Category::Other => "other",
        }
    }
    fn from_name(name: &str) -> Category {
        let found = Category::ALL.into_iter().find(|c| c.name() == name);
        found.unwrap_or(Category::Other)
    }
}

/// The operands of plural rules for a number as it is shown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Operands {
    /// The integer part. Only its last digits if it is long, which is enough
    /// as rules divide by nothing greater than a million.
    i: u64,
    /// Number of fraction digits, and the fraction, with trailing zeros.
    v: u32,
    f: u64,
    /// The same without them.
    w: u32,
    t: u64,
    /// The exponent in compact notation.
    e: u32,
}

/// The last digits as a number. A longer one stays greater than what fits.
fn number(digits: &[u8]) -> u64 {
    const KEEP: usize = 15;
    let long = digits.iter().rev().skip(KEEP).any(|&d| d != 0);
    let last = &digits[digits.len().saturating_sub(KEEP)..];
    let n = last.iter().fold(0, |n, &d| n * 10 + d as u64);
    n + if long { 10u64.pow(KEEP as u32) } else { 0 }
}

impl Operands {
    pub fn new(n: &Rounded, exponent: u32) -> Operands {
        // In compact notation, the operands are of the whole number.
        let moved = (exponent as usize).min(n.fraction.len());
        let mut integer = n.integer.clone();
        integer.extend(&n.fraction[..moved]);
        integer.extend(std::iter::repeat_n(0, exponent as usize - moved));
        let fraction = &n.fraction[moved..];
        let trimmed = fraction.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
        Operands {
            i: number(&integer),
            v: fraction.len() as u32,
            f: number(fraction),
            w: trimmed as u32,
            t: number(&fraction[..trimmed]),
            e: exponent,
        }
    }
}

/// `n % 10 = 2..4,9`
#[derive(Clone, Debug)]
struct Relation {
    operand: u8,
    modulus: u64,
    negated: bool,
    ranges: Vec<(u64, u64)>,
}

impl Relation {
    fn parse(text: &str) -> Option<Relation> {
        let (left, right) = text.split_once('=')?;
        let negated = left.ends_with('!');
        let mut left = left.trim_end_matches('!').split_whitespace();
        let operand = *left.next()?.as_bytes().first()?;
        let modulus = left.nth(1).map_or(Some(0), |m| m.parse().ok())?;
        let range = |r: &str| {
            let (from, to) = r.split_once("..").unwrap_or((r, r));
            Some((from.trim().parse().ok()?, to.trim().parse().ok()?))
        };
        Some(Relation {
            operand,
            modulus,
            negated,
            ranges: right.split(',').map(range).collect::<Option<_>>()?,
        })
    }

    fn holds(&self, o: &Operands) -> bool {
        let value = match self.operand {
            // It equals no integer if it has a fraction.
            b'n' if o.t != 0 => return self.negated,
            b'n' | b'i' => o.i,
            b'v' => o.v as u64,
            b'w' => o.w as u64,
            b'f' => o.f,
            b't' => o.t,
            _ => o.e as u64,
        };
        let value = if self.modulus != 0 {
            value % self.modulus
        } else {
            value
        };
        self.ranges
            .iter()
            .any(|&(from, to)| (from..=to).contains(&value))
            != self.negated
    }
}

/// The rules of a language.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    /// Each category with alternatives of relations that hold together.
    rules: Vec<(Category, Vec<Vec<Relation>>)>,
    ranges: Vec<(Category, Category, Category)>,
}

/// Calls `find` with a locale and what it falls back to by truncation.
fn by_language<T>(locale: &str, mut find: impl FnMut(&str) -> Option<T>) -> Option<T> {
    let mut name = locale;
    loop {
        if let Some(found) = find(name) {
            return Some(found);
        }
        name = name.rsplit_once('-')?.0;
    }
}

impl Rules {
    pub fn new(store: &mut Store, locale: &str, ordinal: bool) -> Rules {
        let core = store.core();
        let kind = if ordinal { "po" } else { "pc" };
        let text = by_language(locale, |l| core.get(&format!("{kind}.{l}"))).unwrap_or("");
        let rules = text.split(';').filter_map(|rule| {
            let (category, condition) = rule.split_once(':')?;
            let all = |c: &str| {
                c.split(" and ")
                    .map(Relation::parse)
                    .collect::<Option<Vec<_>>>()
            };
            let any = condition
                .split(" or ")
                .map(all)
                .collect::<Option<Vec<_>>>()?;
            Some((Category::from_name(category), any))
        });
        let ranges = by_language(locale, |l| core.get(&format!("pr.{l}"))).unwrap_or("");
        let ranges = ranges.split(';').filter_map(|r| {
            let mut names = r.split(' ').map(Category::from_name);
            Some((names.next()?, names.next()?, names.next()?))
        });
        Rules {
            rules: rules.collect(),
            ranges: ranges.collect(),
        }
    }

    pub fn select(&self, o: &Operands) -> Category {
        let holds = |any: &Vec<Vec<Relation>>| any.iter().any(|all| all.iter().all(|r| r.holds(o)));
        let found = self.rules.iter().find(|(_, condition)| holds(condition));
        found.map_or(Category::Other, |(category, _)| *category)
    }

    pub fn select_range(&self, start: Category, end: Category) -> Category {
        let found = self.ranges.iter().find(|r| r.0 == start && r.1 == end);
        found.map_or(end, |r| r.2)
    }

    pub fn categories(&self) -> impl Iterator<Item = Category> {
        let has = |c| c == Category::Other || self.rules.iter().any(|r| r.0 == c);
        Category::ALL.into_iter().filter(move |&c| has(c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decimal::{Decimal, Digits};

    #[test]
    fn selection() {
        let mut store = Store::new();
        let mut select = |locale, ordinal, n: f64, exponent| {
            let n = Decimal::from_f64(n).format(&Digits::default());
            let rules = Rules::new(&mut store, locale, ordinal);
            rules.select(&Operands::new(&n, exponent)).name()
        };
        assert_eq!(select("en", false, 1.0, 0), "one");
        assert_eq!(select("en-GB", true, 22.0, 0), "two");
        assert_eq!(select("en", true, 112.0, 0), "other");
        assert_eq!(select("ru", false, 21.0, 0), "one");
        assert_eq!(select("ru", false, 1.5, 0), "other");
        assert_eq!(select("pl", false, 1e20 + 22.0, 0), "many");
        assert_eq!(select("ar", false, 103.0, 0), "few");
        assert_eq!(select("fr", false, 1.5, 6), "many");
        assert_eq!(select("fr", false, 1e6, 0), "many");
        assert_eq!(select("pt-PT", false, 0.0, 0), "other");
        assert_eq!(select("sl", false, 1.5, 0), "few");
        assert_eq!(select("ja", false, 1.0, 0), "other");
    }
}
