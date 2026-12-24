//! Durations: "1 hour, 5 minutes" and "1:05:00".

use crate::data::{Section, Store};
use crate::decimal::{Decimal, Digits, RoundingMode};
use crate::list::{ListFormat, Piece, Type};
use crate::number::{Grouping, NumberFormat, Options, SignDisplay, Style, Width, time_separator};
use crate::parts::{Formatted, Kind};
use std::sync::Arc;

/// Singular, from the largest to the smallest.
pub const UNITS: [&str; 10] = [
    "year",
    "month",
    "week",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];
const HOUR: usize = 4;
const MINUTE: usize = 5;
const SECOND: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitStyle {
    Text(Width),
    Numeric,
    TwoDigit,
    /// A part of a second shown as a fraction of the unit before.
    Fractional,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitOptions {
    pub style: UnitStyle,
    /// Shown even if it is zero.
    pub always: bool,
}

pub struct DurationFormat {
    pub units: [UnitOptions; 10],
    pub fraction_digits: Option<u8>,
    list: ListFormat,
    separator: String,
}

/// A part of the result, and the unit it belongs to.
pub struct Part {
    pub kind: Kind,
    pub text: String,
    pub unit: Option<&'static str>,
}

impl DurationFormat {
    pub fn new(
        store: &mut Store,
        locale: &str,
        system: &str,
        width: Width,
        units: [UnitOptions; 10],
        fraction_digits: Option<u8>,
    ) -> DurationFormat {
        let symbols = store.table(locale, Section::Numbers);
        DurationFormat {
            units,
            fraction_digits,
            list: ListFormat::new(store, locale, Type::Unit, width),
            separator: time_separator(&symbols, system),
        }
    }

    /// Seconds or a part of them, together with all smaller units, exactly.
    fn with_fraction(&self, fields: &[f64; 10], unit: usize) -> Decimal {
        // In nanoseconds. Valid durations are far from the limit.
        let total: i128 = (unit..10)
            .map(|i| fields[i] as i128 * 1000i128.pow(9 - i as u32))
            .sum();
        let mut n = Decimal::parse(&total.to_string()).expect("a number");
        n.scale(-3 * (9 - unit as i32));
        n
    }

    /// `fields` are those of a valid duration. `make` gives a formatter for
    /// options.
    pub fn format(
        &self,
        fields: &[f64; 10],
        mut make: impl FnMut(Options) -> Arc<NumberFormat>,
    ) -> Vec<Part> {
        let is_negative = fields.iter().any(|&f| f < 0.0);
        // Each is one element of the list.
        let mut groups: Vec<Vec<Part>> = Vec::new();
        let mut sign_shown = false;
        let mut in_clock = false;
        for (i, unit) in UNITS.into_iter().enumerate() {
            let UnitOptions { style, always } = self.units[i];
            let mut digits = Digits::default();
            let mut value = Decimal::from_f64(fields[i]);
            let next = self.units.get(i + 1).map(|u| u.style);
            let is_last = i >= SECOND && next == Some(UnitStyle::Fractional);
            if is_last {
                value = self.with_fraction(fields, i);
                digits.max_fraction = self.fraction_digits.unwrap_or(9) as usize;
                digits.min_fraction = self.fraction_digits.unwrap_or(0) as usize;
                digits.mode = RoundingMode::Trunc;
            }
            // Between hours and seconds, minutes are needed.
            let is_needed = i == MINUTE
                && in_clock
                && (self.units[SECOND].always || fields[SECOND..].iter().any(|&f| f != 0.0));
            if !value.is_zero() || always || is_needed {
                let mut sign = SignDisplay::Auto;
                if sign_shown {
                    // Only the first number shows it.
                    sign = SignDisplay::Never;
                } else if value.is_zero() {
                    value.negative = is_negative;
                }
                sign_shown = true;
                let is_clock = matches!(style, UnitStyle::Numeric | UnitStyle::TwoDigit);
                if style == UnitStyle::TwoDigit {
                    digits.min_integer = 2;
                }
                let format = make(Options {
                    style: match style {
                        UnitStyle::Text(width) => Style::Unit {
                            unit: unit.to_owned(),
                            display: width,
                        },
                        _ => Style::Decimal,
                    },
                    grouping: if is_clock {
                        Grouping::Never
                    } else {
                        Grouping::Auto
                    },
                    sign,
                    digits,
                    ..Options::default()
                });
                let text: Formatted = format.format(&value);
                let parts = text.parts().map(|(kind, _, text)| Part {
                    kind,
                    text: text.to_owned(),
                    unit: Some(unit),
                });
                match groups.last_mut() {
                    Some(group) if in_clock => {
                        group.push(Part {
                            kind: Kind::Literal,
                            text: self.separator.clone(),
                            unit: None,
                        });
                        group.extend(parts);
                    }
                    _ => groups.push(parts.collect()),
                }
                in_clock |= is_clock && (HOUR..=SECOND).contains(&i);
            }
            if is_last {
                break;
            }
        }
        let text = |group: &Vec<Part>| group.iter().map(|p| p.text.as_str()).collect::<String>();
        let texts: Vec<String> = groups.iter().map(text).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        for piece in self.list.join(&texts) {
            match piece {
                Piece::Literal(text) => out.push(Part {
                    kind: Kind::Literal,
                    text,
                    unit: None,
                }),
                Piece::Element(i) => out.append(&mut groups[i]),
            }
        }
        out
    }
}
