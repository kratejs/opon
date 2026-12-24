//! Dates and times of the ISO 8601 calendar, and the time line.

use crate::round::{RoundingMode, Unit, round_to_increment};
use crate::{OUT_OF_RANGE, Overflow, Result, range};
use opon_num::date::{civil_from_days, days_from_civil};

pub const NS_PER_DAY: i64 = 86_400_000_000_000;
/// The last instant; the first is as far before the epoch.
pub const MAX_INSTANT: i128 = MAX_DAYS as i128 * NS_PER_DAY as i128;
pub const MAX_DAYS: i64 = 100_000_000;
/// Years beyond this are out of range in every calendar.
pub(crate) const MAX_YEAR: i64 = 1_000_000;

/// A date that exists. Its year may be out of Temporal's range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IsoDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

pub fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        2 => 28 + is_leap_year(year) as u8,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl IsoDate {
    pub const fn new(year: i32, month: u8, day: u8) -> IsoDate {
        IsoDate { year, month, day }
    }

    /// A date from integers of any size, if it exists and its year is one
    /// that can be computed with.
    pub fn from_numbers(year: f64, month: f64, day: f64) -> Option<IsoDate> {
        if year.abs() > MAX_YEAR as f64 || !(1.0..=12.0).contains(&month) {
            return None;
        }
        let (year, month) = (year as i32, month as u8);
        (1.0..=days_in_month(year, month) as f64)
            .contains(&day)
            .then_some(IsoDate::new(year, month, day as u8))
    }

    /// `RegulateISODate`. `month` and `day` are positive.
    pub fn regulate(year: f64, month: f64, day: f64, overflow: Overflow) -> Result<IsoDate> {
        let (month, day) = match overflow {
            Overflow::Reject => (month, day),
            Overflow::Constrain if year.abs() <= MAX_YEAR as f64 => {
                let month = month.clamp(1.0, 12.0);
                let last = days_in_month(year as i32, month as u8);
                (month, day.clamp(1.0, last as f64))
            }
            Overflow::Constrain => (month, day),
        };
        match IsoDate::from_numbers(year, month, day) {
            Some(date) => Ok(date),
            None if year.abs() > MAX_YEAR as f64 => range(OUT_OF_RANGE),
            None => range("Date does not exist"),
        }
    }

    /// Days since 1970-01-01.
    #[inline]
    pub fn epoch_days(self) -> i64 {
        days_from_civil(self.year, self.month as u32 - 1, self.day as i32) as i64
    }

    /// The date some days after the epoch, unless that is far out of range.
    #[inline]
    pub fn from_epoch_days(days: i64) -> Result<IsoDate> {
        if days.abs() > MAX_DAYS + 1000 {
            return range(OUT_OF_RANGE);
        }
        let (year, month, day) = civil_from_days(days as i32);
        Ok(IsoDate::new(year, month as u8 + 1, day as u8))
    }

    /// `AddDaysToISODate`
    pub fn add_days(self, days: i64) -> Result<IsoDate> {
        IsoDate::from_epoch_days(self.epoch_days().saturating_add(days))
    }

    /// `ISODateWithinLimits`
    pub fn is_within_limits(self) -> bool {
        // Noon is within limits on the day before the first instant's too.
        (-MAX_DAYS - 1..=MAX_DAYS).contains(&self.epoch_days())
    }
    pub fn check_limits(self) -> Result<IsoDate> {
        if self.is_within_limits() {
            Ok(self)
        } else {
            range(OUT_OF_RANGE)
        }
    }

    /// `CheckISODaysRange`
    pub fn check_days(self) -> Result {
        if self.epoch_days().abs() > MAX_DAYS {
            range(OUT_OF_RANGE)
        } else {
            Ok(())
        }
    }

    /// `ISOYearMonthWithinLimits`
    pub fn is_month_within_limits(self) -> bool {
        ((-271_821, 4)..=(275_760, 9)).contains(&(self.year, self.month))
    }

    /// From 1 for Monday to 7 for Sunday.
    pub fn day_of_week(self) -> u8 {
        // The epoch was a Thursday.
        (self.epoch_days() + 3).rem_euclid(7) as u8 + 1
    }

    pub fn day_of_year(self) -> u16 {
        (self.epoch_days() - IsoDate::new(self.year, 1, 1).epoch_days()) as u16 + 1
    }

    /// `ISOWeekOfYear`: the week and the year it belongs to.
    pub fn week_of_year(self) -> (u8, i32) {
        // A week belongs to the year of its Thursday.
        let thursday = self.epoch_days() + 4 - self.day_of_week() as i64;
        let year = civil_from_days(thursday as i32).0;
        let first = IsoDate::new(year, 1, 1).epoch_days();
        (((thursday - first) / 7) as u8 + 1, year)
    }

    pub fn at(self, time: Time) -> IsoDateTime {
        IsoDateTime { date: self, time }
    }
}

/// A time of day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millisecond: u16,
    pub microsecond: u16,
    pub nanosecond: u16,
}

impl Time {
    pub const MIDNIGHT: Time = Time {
        hour: 0,
        minute: 0,
        second: 0,
        millisecond: 0,
        microsecond: 0,
        nanosecond: 0,
    };

    /// `RegulateTime`, for integers of any size from hour to nanosecond.
    pub fn regulate(fields: [f64; 6], overflow: Overflow) -> Result<Time> {
        const MAX: [f64; 6] = [23.0, 59.0, 59.0, 999.0, 999.0, 999.0];
        let mut f = fields;
        for (value, max) in f.iter_mut().zip(MAX) {
            if overflow == Overflow::Constrain {
                *value = value.clamp(0.0, max);
            } else if !(0.0..=max).contains(value) {
                return range("Time does not exist");
            }
        }
        Ok(Time {
            hour: f[0] as u8,
            minute: f[1] as u8,
            second: f[2] as u8,
            millisecond: f[3] as u16,
            microsecond: f[4] as u16,
            nanosecond: f[5] as u16,
        })
    }

    /// From hour to nanosecond.
    pub fn fields(self) -> [f64; 6] {
        [
            self.hour as f64,
            self.minute as f64,
            self.second as f64,
            self.millisecond as f64,
            self.microsecond as f64,
            self.nanosecond as f64,
        ]
    }

    /// The part below a second, in nanoseconds.
    pub fn subsecond(self) -> u32 {
        (self.millisecond as u32 * 1000 + self.microsecond as u32) * 1000 + self.nanosecond as u32
    }

    /// Nanoseconds since midnight.
    pub fn to_ns(self) -> i64 {
        let seconds = (self.hour as i64 * 60 + self.minute as i64) * 60 + self.second as i64;
        seconds * 1_000_000_000 + self.subsecond() as i64
    }

    /// `ns` is less than a day.
    pub fn from_ns(ns: i64) -> Time {
        let (seconds, below) = ((ns / 1_000_000_000) as u32, (ns % 1_000_000_000) as u32);
        Time {
            hour: (seconds / 3600) as u8,
            minute: (seconds / 60 % 60) as u8,
            second: (seconds % 60) as u8,
            millisecond: (below / 1_000_000) as u16,
            microsecond: (below / 1000 % 1000) as u16,
            nanosecond: (below % 1000) as u16,
        }
    }

    /// `AddTime`: the time after a duration, and the days that passed.
    pub fn plus(self, duration: i128) -> (i64, Time) {
        let ns = self.to_ns() as i128 + duration;
        let day = NS_PER_DAY as i128;
        (
            ns.div_euclid(day) as i64,
            Time::from_ns(ns.rem_euclid(day) as i64),
        )
    }

    /// `RoundTime`: the days carried, and the time.
    pub fn round(self, increment: i64, unit: Unit, mode: RoundingMode) -> (i64, Time) {
        // Only what is below the next larger unit takes part: whether a
        // multiple is even counts from there.
        let whole = match unit {
            Unit::Year | Unit::Month | Unit::Week | Unit::Day | Unit::Hour => NS_PER_DAY,
            Unit::Minute => Unit::Hour.ns(),
            Unit::Second => Unit::Minute.ns(),
            Unit::Millisecond => Unit::Second.ns(),
            Unit::Microsecond => Unit::Millisecond.ns(),
            Unit::Nanosecond => Unit::Microsecond.ns(),
        };
        let ns = self.to_ns();
        let part = (ns % whole) as i128;
        let step = increment as i128 * unit.ns() as i128;
        let rounded = round_to_increment(part, step, mode) - part;
        self.plus(rounded)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IsoDateTime {
    pub date: IsoDate,
    pub time: Time,
}

impl IsoDateTime {
    /// `GetUTCEpochNanoseconds`
    pub fn epoch_ns(self) -> i128 {
        self.date.epoch_days() as i128 * NS_PER_DAY as i128 + self.time.to_ns() as i128
    }

    /// `GetISOPartsFromEpoch`, for anything within a few days of an instant.
    pub fn from_epoch_ns(ns: i128) -> IsoDateTime {
        // Dividing 64-bit numbers is several times faster.
        const SECOND: i128 = 1_000_000_000;
        let (seconds, below) = match i64::try_from(ns) {
            Ok(ns) => (ns.div_euclid(SECOND as i64), ns.rem_euclid(SECOND as i64)),
            Err(_) => (ns.div_euclid(SECOND) as i64, ns.rem_euclid(SECOND) as i64),
        };
        let (days, second) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
        let (year, month, day) = civil_from_days(days as i32);
        IsoDate::new(year, month as u8 + 1, day as u8)
            .at(Time::from_ns(second * SECOND as i64 + below))
    }

    /// `ISODateTimeWithinLimits`
    pub fn is_within_limits(self) -> bool {
        let limit = MAX_INSTANT + NS_PER_DAY as i128;
        self.epoch_ns().abs() < limit
    }
    pub fn check_limits(self) -> Result<IsoDateTime> {
        if self.is_within_limits() {
            Ok(self)
        } else {
            range(OUT_OF_RANGE)
        }
    }

    /// `RoundISODateTime`
    pub fn round(self, increment: i64, unit: Unit, mode: RoundingMode) -> Result<IsoDateTime> {
        let (days, time) = self.time.round(increment, unit, mode);
        Ok(self.date.add_days(days)?.at(time))
    }
}

/// `IsValidEpochNanoseconds`, or a RangeError.
pub fn check_epoch_ns(ns: i128) -> Result<i128> {
    if ns.abs() <= MAX_INSTANT {
        Ok(ns)
    } else {
        range("Instant is outside of the supported range")
    }
}
