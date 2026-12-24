//! Options bags. Each option is read, converted and checked in one step; the
//! callers do them in the order of their names.

use super::Name;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::string::{JsString, Text};
use crate::value::Value;
use opon_temporal::Overflow;
use opon_temporal::format::{Precision, Show, seconds_precision};
use opon_temporal::relative::Rounding;
use opon_temporal::round::{RoundingMode, Unit, validate_increment};
use opon_temporal::zone::{Disambiguation, OffsetOption};
use std::borrow::Cow;

/// An options bag, a missing one, or a string that stands for one option.
#[derive(Clone, Copy)]
pub(super) enum Options {
    None,
    Object(Object),
    One(Name, Value),
}

/// A unit option.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UnitOption {
    Unset,
    Auto,
    Is(Unit),
}

/// Which units a method takes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Units {
    Date,
    Time,
    DateTime,
}
impl Units {
    fn contains(self, unit: Unit) -> bool {
        match self {
            Units::Date => unit.is_date(),
            Units::Time => !unit.is_date(),
            Units::DateTime => true,
        }
    }
}

/// How a `toString` method shows seconds.
pub(super) struct Seconds {
    pub precision: Precision,
    pub unit: Unit,
    pub increment: i64,
}

/// The characters of a string for a parser that only accepts ASCII: others
/// become a byte that is none.
pub(super) fn ascii<'a>(s: JsString) -> Cow<'a, [u8]> {
    match s.text() {
        Text::Latin1(text) => Cow::Borrowed(text),
        Text::Utf16(text) => text
            .iter()
            .map(|&unit| u8::try_from(unit).unwrap_or(0xFF))
            .collect(),
    }
}

impl Runtime {
    /// `GetOptionsObject`
    pub(super) fn temporal_options(&mut self, value: Value) -> Result<Options> {
        if value.is_undefined() {
            return Ok(Options::None);
        }
        match value.as_object() {
            Some(o) => Ok(Options::Object(o)),
            None => self.throw_type("Options must be an object"),
        }
    }

    /// The argument of `round` and the like: an options bag, or a string for
    /// its most important option.
    pub(super) fn required_options(&mut self, value: Value, main: Name) -> Result<Options> {
        if value.is_undefined() {
            return self.throw_type("Options are required");
        }
        if value.is_string() {
            return Ok(Options::One(main, value));
        }
        self.temporal_options(value)
    }

    pub(super) fn option(&mut self, options: Options, name: Name) -> Result {
        match options {
            Options::Object(o) => self.get(o, self.temporal.key(name)),
            Options::One(only, value) if only == name => Ok(value),
            _ => Ok(Value::UNDEFINED),
        }
    }

    /// `GetOption` for strings; `parse` knows the allowed ones. `None` if the
    /// option is not there.
    fn string_option<T>(
        &mut self,
        options: Options,
        name: Name,
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) -> Result<Option<T>> {
        let value = self.option(options, name)?;
        if value.is_undefined() {
            return Ok(None);
        }
        let s = self.to_string(value)?;
        match parse(&ascii(s)) {
            Some(value) => Ok(Some(value)),
            None => {
                let (what, name) = (s.to_rust_string(), super::NAMES[name as usize]);
                self.throw_range(&format!(
                    "Value {what} out of range for Temporal options property {name}"
                ))
            }
        }
    }

    pub(super) fn overflow_option(&mut self, options: Options) -> Result<Overflow> {
        let value = self.string_option(options, Name::Overflow, |s| match s {
            b"constrain" => Some(Overflow::Constrain),
            b"reject" => Some(Overflow::Reject),
            _ => None,
        })?;
        Ok(value.unwrap_or(Overflow::Constrain))
    }

    pub(super) fn disambiguation_option(&mut self, options: Options) -> Result<Disambiguation> {
        let value = self.string_option(options, Name::Disambiguation, |s| match s {
            b"compatible" => Some(Disambiguation::Compatible),
            b"earlier" => Some(Disambiguation::Earlier),
            b"later" => Some(Disambiguation::Later),
            b"reject" => Some(Disambiguation::Reject),
            _ => None,
        })?;
        Ok(value.unwrap_or(Disambiguation::Compatible))
    }

    pub(super) fn offset_option(
        &mut self,
        options: Options,
        default: OffsetOption,
    ) -> Result<OffsetOption> {
        let value = self.string_option(options, Name::Offset, |s| match s {
            b"prefer" => Some(OffsetOption::Prefer),
            b"use" => Some(OffsetOption::Use),
            b"ignore" => Some(OffsetOption::Ignore),
            b"reject" => Some(OffsetOption::Reject),
            _ => None,
        })?;
        Ok(value.unwrap_or(default))
    }

    /// `GetDirectionOption`: whether it is "next".
    pub(super) fn direction_option(&mut self, options: Options) -> Result<bool> {
        let value = self.string_option(options, Name::Direction, |s| match s {
            b"next" => Some(true),
            b"previous" => Some(false),
            _ => None,
        })?;
        match value {
            Some(is_next) => Ok(is_next),
            None => self.throw_range("direction is required"),
        }
    }

    pub(super) fn show_calendar_option(&mut self, options: Options) -> Result<Show> {
        let value = self.string_option(options, Name::CalendarName, |s| match s {
            b"auto" => Some(Show::Auto),
            b"always" => Some(Show::Always),
            b"never" => Some(Show::Never),
            b"critical" => Some(Show::Critical),
            _ => None,
        })?;
        Ok(value.unwrap_or(Show::Auto))
    }

    pub(super) fn show_time_zone_option(&mut self, options: Options) -> Result<Show> {
        let value = self.string_option(options, Name::TimeZoneName, |s| match s {
            b"auto" => Some(Show::Auto),
            b"never" => Some(Show::Never),
            b"critical" => Some(Show::Critical),
            _ => None,
        })?;
        Ok(value.unwrap_or(Show::Auto))
    }

    pub(super) fn show_offset_option(&mut self, options: Options) -> Result<bool> {
        let value = self.string_option(options, Name::Offset, |s| match s {
            b"auto" => Some(true),
            b"never" => Some(false),
            _ => None,
        })?;
        Ok(value.unwrap_or(true))
    }

    pub(super) fn rounding_mode_option(
        &mut self,
        options: Options,
        default: RoundingMode,
    ) -> Result<RoundingMode> {
        let value = self.string_option(options, Name::RoundingMode, RoundingMode::from_name)?;
        Ok(value.unwrap_or(default))
    }

    /// `GetRoundingIncrementOption`
    pub(super) fn rounding_increment_option(&mut self, options: Options) -> Result<i64> {
        let value = self.option(options, Name::RoundingIncrement)?;
        if value.is_undefined() {
            return Ok(1);
        }
        let increment = self.to_integer_with_truncation(value)?;
        if !(1.0..=1e9).contains(&increment) {
            return self.throw_range("roundingIncrement value is out of range.");
        }
        Ok(increment as i64)
    }

    /// `GetTemporalUnitValuedOption`
    pub(super) fn unit_option(&mut self, options: Options, name: Name) -> Result<UnitOption> {
        let value = self.string_option(options, name, |s| match s {
            b"auto" => Some(UnitOption::Auto),
            _ => Unit::from_name(s).map(UnitOption::Is),
        })?;
        Ok(value.unwrap_or(UnitOption::Unset))
    }

    fn throw_unit<T>(&mut self) -> Result<T> {
        self.throw_range("Unit is not allowed here")
    }

    /// `ValidateTemporalUnitValue` for a unit that may be missing but not
    /// "auto".
    pub(super) fn validate_unit(&mut self, unit: UnitOption, units: Units) -> Result<Option<Unit>> {
        match unit {
            UnitOption::Unset => Ok(None),
            UnitOption::Is(unit) if units.contains(unit) => Ok(Some(unit)),
            _ => self.throw_unit(),
        }
    }

    /// Checks a unit that must be there.
    pub(super) fn required_unit(&mut self, unit: UnitOption, units: Units) -> Result<Unit> {
        match self.validate_unit(unit, units)? {
            Some(unit) => Ok(unit),
            None => self.throw_range("A unit is required"),
        }
    }

    /// Increment, mode and `smallestUnit` of the `round` methods, which round
    /// half away from zero unless told otherwise. Days are checked by callers.
    pub(super) fn round_options(&mut self, options: Options) -> Result<(i64, RoundingMode, Unit)> {
        let increment = self.rounding_increment_option(options)?;
        let mode = self.rounding_mode_option(options, RoundingMode::HalfExpand)?;
        let unit = self.unit_option(options, Name::SmallestUnit)?;
        let unit = self.required_unit(unit, Units::DateTime)?;
        if unit.is_calendar() {
            return self.throw_unit();
        }
        Ok((increment, mode, unit))
    }

    /// `round_options` of something with a date and a time.
    pub(super) fn round_options_with_day(
        &mut self,
        options: Options,
    ) -> Result<(i64, RoundingMode, Unit)> {
        let (increment, mode, unit) = self.round_options(options)?;
        self.temporal(match unit.max_increment() {
            Some(maximum) => validate_increment(increment, maximum, false),
            None => validate_increment(increment, 1, true),
        })?;
        Ok((increment, mode, unit))
    }

    /// `GetTemporalFractionalSecondDigitsOption`; `None` for "auto".
    pub(super) fn digits_option(&mut self, options: Options) -> Result<Option<u8>> {
        let value = self.option(options, Name::FractionalSecondDigits)?;
        if value.is_undefined() {
            return Ok(None);
        }
        if !value.is_number() {
            let s = self.to_string(value)?;
            if &*ascii(s) != b"auto" {
                return self.throw_range("fractionalSecondDigits must be \"auto\" or 0 through 9");
            }
            return Ok(None);
        }
        let digits = value.as_number().floor();
        if !(0.0..=9.0).contains(&digits) {
            return self.throw_range("fractionalSecondDigits must be \"auto\" or 0 through 9");
        }
        Ok(Some(digits as u8))
    }

    /// Checks `smallestUnit` of a `toString` method and combines it with the
    /// digits.
    pub(super) fn seconds_to_show(
        &mut self,
        unit: UnitOption,
        digits: Option<u8>,
    ) -> Result<Seconds> {
        let smallest = self.validate_unit(unit, Units::Time)?;
        if smallest == Some(Unit::Hour) {
            return self.throw_range("smallestUnit cannot be \"hour\"");
        }
        let (precision, unit, increment) = seconds_precision(smallest, digits);
        Ok(Seconds {
            precision,
            unit,
            increment,
        })
    }

    /// `GetDifferenceSettings`. The difference is always computed as for
    /// `until`, and negated for `since`.
    pub(super) fn difference_settings(
        &mut self,
        is_since: bool,
        options: Options,
        units: Units,
        disallowed: &[Unit],
        smallest_default: Unit,
        largest_default: Unit,
    ) -> Result<Rounding> {
        let largest = self.unit_option(options, Name::LargestUnit)?;
        let increment = self.rounding_increment_option(options)?;
        let mode = self.rounding_mode_option(options, RoundingMode::Trunc)?;
        let smallest = self.unit_option(options, Name::SmallestUnit)?;
        let largest = match largest {
            UnitOption::Auto => None,
            unit => self.validate_unit(unit, units)?,
        };
        if largest.is_some_and(|unit| disallowed.contains(&unit)) {
            return self.throw_unit();
        }
        let smallest = self
            .validate_unit(smallest, units)?
            .unwrap_or(smallest_default);
        if disallowed.contains(&smallest) {
            return self.throw_unit();
        }
        let largest = largest.unwrap_or(largest_default.larger(smallest));
        if largest > smallest {
            return self.throw_range("smallestUnit must be smaller than largestUnit");
        }
        if let Some(maximum) = smallest.max_increment() {
            self.temporal(validate_increment(increment, maximum, false))?;
        }
        let mode = if is_since { mode.negate() } else { mode };
        Ok(Rounding {
            largest,
            smallest,
            increment,
            mode,
        })
    }
}
