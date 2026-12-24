//! Durations.

use crate::iso::NS_PER_DAY;
use crate::round::{RoundingMode, Unit, divide, round_to_increment};
use crate::{Result, range};

/// The largest magnitude of the days and time of a duration, in nanoseconds.
pub const MAX_TIME: i128 = (1 << 53) * 1_000_000_000 - 1;

const INVALID: &str = "Duration field out of range";

/// A valid duration. Its fields are integers, from years to nanoseconds; none
/// has another sign than the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Duration {
    pub fields: [f64; 10],
}

/// The date part of a duration. Its fields do not differ in sign.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DateDuration {
    pub years: i64,
    pub months: i64,
    pub weeks: i64,
    pub days: i64,
}

/// An Internal Duration Record: a date part, and nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Internal {
    pub date: DateDuration,
    pub time: i128,
}

fn check_time(ns: i128) -> Result<i128> {
    if ns.abs() <= MAX_TIME {
        Ok(ns)
    } else {
        range(INVALID)
    }
}

/// `AddTimeDuration`
pub fn add_times(one: i128, two: i128) -> Result<i128> {
    check_time(one + two)
}

/// `RoundTimeDuration`; also for days of 24 hours.
pub fn round_time(ns: i128, increment: i64, unit: Unit, mode: RoundingMode) -> Result<i128> {
    check_time(round_to_increment(
        ns,
        increment as i128 * unit.ns() as i128,
        mode,
    ))
}

/// `TotalTimeDuration`, as the nearest double.
pub fn total_time(ns: i128, unit: Unit) -> f64 {
    divide(ns, unit.ns() as i128)
}

impl DateDuration {
    /// `CreateDateDurationRecord`
    pub fn new(years: i64, months: i64, weeks: i64, days: i64) -> Result<DateDuration> {
        let d = DateDuration {
            years,
            months,
            weeks,
            days,
        };
        let fields = [years, months, weeks, days];
        let mixed = fields.iter().any(|&f| f < 0) && fields.iter().any(|&f| f > 0);
        let large = fields[..3].iter().any(|f| f.unsigned_abs() >= 1 << 32);
        if mixed
            || large
            || days as i128 * NS_PER_DAY as i128 > MAX_TIME
            || (days as i128 * NS_PER_DAY as i128) < -MAX_TIME
        {
            return range(INVALID);
        }
        Ok(d)
    }

    pub fn sign(self) -> i64 {
        let fields = [self.years, self.months, self.weeks, self.days];
        fields.into_iter().find(|&f| f != 0).map_or(0, i64::signum)
    }

    /// `AdjustDateDurationRecord`
    pub fn with_days(self, days: i64) -> Result<DateDuration> {
        DateDuration::new(self.years, self.months, self.weeks, days)
    }
    pub fn with_weeks(self, weeks: i64, days: i64) -> Result<DateDuration> {
        DateDuration::new(self.years, self.months, weeks, days)
    }
}

impl Internal {
    /// `InternalDurationSign`
    pub fn sign(self) -> i64 {
        match self.date.sign() {
            0 => self.time.signum() as i64,
            sign => sign,
        }
    }
}

impl Duration {
    /// Checks fields that are integers of any size: `IsValidDuration`.
    pub fn new(fields: [f64; 10]) -> Result<Duration> {
        // Turns -0 into 0.
        let fields = fields.map(|f| f + 0.0);
        let mixed = fields.iter().any(|&f| f < 0.0) && fields.iter().any(|&f| f > 0.0);
        if mixed || fields[..3].iter().any(|f| f.abs() >= 4_294_967_296.0) {
            return range(INVALID);
        }
        let mut total = 0;
        for (i, &field) in fields.iter().enumerate().skip(3) {
            let unit = Unit::ALL[i].ns();
            // Far too large, or not finite, so that the rest cannot overflow.
            if field.is_nan() || field.abs() * unit as f64 > 1e26 {
                return range(INVALID);
            }
            total += field as i128 * unit as i128;
        }
        check_time(total)?;
        Ok(Duration { fields })
    }

    /// `TemporalDurationFromInternal`
    pub fn from_internal(internal: Internal, largest: Unit) -> Result<Duration> {
        let date = internal.date;
        let mut fields = [0.0; 10];
        fields[0] = date.years as f64;
        fields[1] = date.months as f64;
        fields[2] = date.weeks as f64;
        let first = largest.max(Unit::Day) as usize;
        let unit = Unit::ALL[first].ns() as i128;
        fields[first] = (internal.time / unit) as f64;
        // What is left is less than a day.
        let mut rest = (internal.time % unit) as i64;
        for (field, unit) in fields.iter_mut().zip(Unit::ALL).skip(first + 1) {
            *field = (rest / unit.ns()) as f64;
            rest %= unit.ns();
        }
        if first > 3 {
            fields[3] = date.days as f64;
        } else {
            fields[3] = (date.days as i128 + internal.time / NS_PER_DAY as i128) as f64;
        }
        Duration::new(fields)
    }

    pub fn sign(&self) -> i32 {
        match self.fields.iter().find(|&&f| f != 0.0) {
            Some(&f) if f < 0.0 => -1,
            Some(_) => 1,
            None => 0,
        }
    }

    pub fn negated(&self) -> Duration {
        Duration {
            fields: self.fields.map(|f| 0.0 - f),
        }
    }
    pub fn abs(&self) -> Duration {
        Duration {
            fields: self.fields.map(f64::abs),
        }
    }

    /// `DefaultTemporalLargestUnit`
    pub fn largest_unit(&self) -> Unit {
        let first = self.fields.iter().position(|&f| f != 0.0);
        Unit::ALL[first.unwrap_or(9)]
    }

    fn time_from(&self, first: usize) -> i128 {
        let mut total = 0;
        for i in first..10 {
            total += self.fields[i] as i128 * Unit::ALL[i].ns() as i128;
        }
        total
    }

    /// Seconds and smaller units.
    pub(crate) fn time_below_minutes(&self) -> i128 {
        self.time_from(6)
    }

    /// `ToInternalDurationRecord`
    pub fn to_internal(&self) -> Internal {
        let mut internal = self.to_internal_with_24_hour_days();
        internal.date.days = self.fields[3] as i64;
        internal.time -= internal.date.days as i128 * NS_PER_DAY as i128;
        internal
    }

    /// `ToInternalDurationRecordWith24HourDays`
    pub fn to_internal_with_24_hour_days(&self) -> Internal {
        let date = DateDuration {
            years: self.fields[0] as i64,
            months: self.fields[1] as i64,
            weeks: self.fields[2] as i64,
            days: 0,
        };
        Internal {
            date,
            time: self.time_from(3),
        }
    }

    /// `ToDateDurationRecordWithoutTime`
    pub fn to_date_duration(&self) -> DateDuration {
        let internal = self.to_internal_with_24_hour_days();
        DateDuration {
            days: (internal.time / NS_PER_DAY as i128) as i64,
            ..internal.date
        }
    }

    /// `AddDurations`
    pub fn add(&self, other: &Duration) -> Result<Duration> {
        let largest = self.largest_unit().larger(other.largest_unit());
        if largest.is_calendar() {
            return range(
                "Adding years, months or weeks needs a starting point; add them to a date instead",
            );
        }
        let time = add_times(self.time_from(3), other.time_from(3))?;
        Duration::from_internal(
            Internal {
                date: DateDuration::default(),
                time,
            },
            largest,
        )
    }

    /// `round` without a starting point.
    pub fn round(
        &self,
        largest: Unit,
        increment: i64,
        smallest: Unit,
        mode: RoundingMode,
    ) -> Result<Duration> {
        if self.largest_unit().is_calendar() || largest.is_calendar() {
            return range("A starting point is required for years, months or weeks");
        }
        let time = self.time_from(3);
        let step = increment as i128 * smallest.ns() as i128;
        let rounded = round_to_increment(time, step, mode);
        check_time(rounded)?;
        let internal = Internal {
            date: DateDuration::default(),
            time: rounded,
        };
        Duration::from_internal(internal, largest)
    }
}
