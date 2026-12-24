//! Relative times: "in 3 days", "yesterday".

use crate::data::{LocaleTable, Section, Store};
use crate::decimal::Decimal;
use crate::number::{NumberFormat, Options, Width};
use crate::parts::{Formatted, Kind};
use crate::plural::Rules;
use std::sync::Arc;

pub const UNITS: [&str; 8] = [
    "second", "minute", "hour", "day", "week", "month", "quarter", "year",
];

pub struct RelativeTimeFormat {
    table: LocaleTable,
    width: Width,
    /// Whether to say "yesterday" rather than "1 day ago".
    auto: bool,
    numbers: NumberFormat,
    plurals: Arc<Rules>,
}

impl RelativeTimeFormat {
    pub fn new(store: &mut Store, locale: &str, system: &str, width: Width, auto: bool) -> Self {
        RelativeTimeFormat {
            table: store.table(locale, Section::Relative),
            width,
            auto,
            numbers: NumberFormat::new(store, locale, system, Options::default()),
            plurals: store.plural_rules(locale, false),
        }
    }

    /// The text for the first of `keys` in the first style that has any.
    fn find(&self, unit: &str, keys: &[&str]) -> Option<&str> {
        let styles: &[char] = match self.width {
            Width::Long => &['l'],
            Width::Short => &['s', 'l'],
            Width::Narrow => &['n', 's', 'l'],
        };
        let of = |style| {
            keys.iter()
                .find_map(|key| self.table.get(&format!("{unit}.{style}.{key}")))
        };
        styles.iter().find_map(of)
    }

    /// `unit` is one of `UNITS`; the value is finite.
    pub fn format(&self, value: f64, unit: &str) -> Formatted {
        let mut out = Formatted::new();
        if self.auto && value.trunc() == value && value.abs() <= 2.0 {
            // -0 is 0 here.
            if let Some(text) = self.find(unit, &[&(value as i32).to_string()]) {
                out.push(Kind::Literal, text);
                return out;
            }
        }
        let mut n = Decimal::from_f64(value);
        let sign = if n.negative { '-' } else { '+' };
        n.negative = false;
        let category = self.numbers.select(&self.plurals, &n);
        let exact = format!("{sign}.{}", category.name());
        let pattern = self
            .find(unit, &[&exact, &sign.to_string()])
            .unwrap_or("{0}");
        let (before, after) = pattern.split_once("{0}").unwrap_or((pattern, ""));
        out.push(Kind::Literal, before);
        if pattern.contains("{0}") {
            out.append(&self.numbers.format(&n));
        }
        out.push(Kind::Literal, after);
        out
    }
}
