//! Adding durations to dates and taking differences, in any calendar.

use super::{Calendar, Date, MonthCode};
use crate::duration::DateDuration;
use crate::iso::{IsoDate, MAX_DAYS, MAX_YEAR};
use crate::round::Unit;
use crate::{OUT_OF_RANGE, Overflow, Result, range};

/// What the mean month of a lunisolar calendar is counted in, per day.
const FRACTIONS: i64 = 10_000_000_000;

impl Calendar {
    /// The mean month of a lunisolar calendar. It must be precise: millions of
    /// them may not drift by more than some days.
    fn mean_month(self) -> i64 {
        match self {
            // 29 days, 12 hours and 793 parts of 1080 to the hour.
            Calendar::Hebrew => 295_305_941_358,
            _ => 295_305_888_426,
        }
    }

    /// The month a number of months after another.
    fn add_months(self, year: i32, month: u8, months: i64) -> Result<(i32, u8)> {
        // No more than this fit between the first and the last date.
        if months.abs() > 8_000_000 {
            return range(OUT_OF_RANGE);
        }
        if let Some(n) = self.fixed_months() {
            let total = year as i64 * n as i64 + month as i64 - 1 + months;
            return Ok((
                total.div_euclid(n as i64) as i32,
                total.rem_euclid(n as i64) as u8 + 1,
            ));
        }
        let near = month as i64 + months;
        if near >= 1 && near <= self.months_in_year(year) as i64 {
            return Ok((year, near as u8));
        }
        // Months follow the moon, so the middle of the wanted one can be
        // told, give or take a few days.
        let mean = self.mean_month();
        let middle = (months * mean + mean / 2).div_euclid(FRACTIONS);
        let day = self.month_start(year, month) + middle;
        if day.abs() > MAX_DAYS + 500 {
            return range(OUT_OF_RANGE);
        }
        let date = self.date(IsoDate::from_epoch_days(day)?);
        Ok((date.year, date.month))
    }

    /// `CalendarDateAdd`
    pub fn add(self, iso: IsoDate, duration: DateDuration, overflow: Overflow) -> Result<IsoDate> {
        let days = duration.days + 7 * duration.weeks;
        if duration.years == 0 && duration.months == 0 {
            return iso.add_days(days)?.check_limits();
        }
        let date = self.date(iso);
        let year = date.year as i64 + duration.years;
        if year.abs() > MAX_YEAR {
            return range(OUT_OF_RANGE);
        }
        let year = year as i32;
        let code = self.month_code(date.year, date.month);
        let month = match self.month_of_code(year, code) {
            Some(month) => month,
            None if overflow == Overflow::Reject => {
                return range("Leap month does not exist in the resulting year");
            }
            None => self.constrained_month(year, code),
        };
        let (year, month) = self.add_months(year, month, duration.months)?;
        let last = self.days_in_month(year, month);
        if date.day > last && overflow == Overflow::Reject {
            return range("Day does not exist in the resulting month");
        }
        let day = date.day.min(last);
        self.to_iso(Date { year, month, day })?
            .add_days(days)?
            .check_limits()
    }

    /// The position of a month, or of the one that stands in for it.
    pub(super) fn constrained_month(self, year: i32, code: MonthCode) -> u8 {
        self.month_of_code(year, code).unwrap_or_else(|| {
            let common = self.common_month(code);
            self.month_of_code(year, common).unwrap_or(common.number)
        })
    }

    /// `CalendarDateUntil`. Both dates are within limits.
    pub fn until(self, one: IsoDate, two: IsoDate, largest: Unit) -> DateDuration {
        let mut result = DateDuration::default();
        let mut days = two.epoch_days() - one.epoch_days();
        if days == 0 {
            return result;
        }
        if largest < Unit::Week {
            let difference = Difference::new(self, one, two);
            if largest == Unit::Year {
                let guess = difference.target.year as i64 - difference.from.year as i64;
                result.years = difference.largest(guess, |years| difference.surpasses(years, 0));
            }
            let guess = difference.guess_months(result.years);
            result.months =
                difference.largest(guess, |months| difference.surpasses(result.years, months));
            // Within limits, as it is not past the target.
            let months = DateDuration {
                weeks: 0,
                days: 0,
                ..result
            };
            let base = self.add_unchecked(one, months);
            days = two.epoch_days() - base;
        }
        if largest == Unit::Week {
            result.weeks = days / 7;
            days %= 7;
        }
        result.days = days;
        result
    }

    /// Adds years and months without checking limits, for a result that is
    /// between two dates within them or at most a month away.
    fn add_unchecked(self, iso: IsoDate, duration: DateDuration) -> i64 {
        let date = self.date(iso);
        let year = (date.year as i64 + duration.years) as i32;
        let month = self.constrained_month(year, self.month_code(date.year, date.month));
        let (year, month) = self
            .add_months(year, month, duration.months)
            .unwrap_or((year, month));
        let day = date.day.min(self.days_in_month(year, month));
        self.month_start(year, month) + day as i64 - 1
    }
}

/// Two dates whose difference is wanted.
struct Difference {
    calendar: Calendar,
    from: Date,
    from_code: MonthCode,
    target: Date,
    target_code: MonthCode,
    sign: i64,
}

impl Difference {
    fn new(calendar: Calendar, one: IsoDate, two: IsoDate) -> Difference {
        let (from, target) = (calendar.date(one), calendar.date(two));
        Difference {
            calendar,
            from,
            from_code: calendar.month_code(from.year, from.month),
            target,
            target_code: calendar.month_code(target.year, target.month),
            sign: if one < two { 1 } else { -1 },
        }
    }

    /// `NonISODateSurpasses` for years and months: whether the start moved by
    /// them would be past the target. A day that its month does not have
    /// still counts as such.
    fn surpasses(&self, years: i64, months: i64) -> bool {
        // Past in the direction of the difference.
        let is_past = |order: std::cmp::Ordering| order as i64 == self.sign;
        let year = (self.from.year as i64 + years) as i32;
        let target = (self.target.year, self.target_code, self.target.day);
        if is_past((year, self.from_code, self.from.day).cmp(&target)) {
            return true;
        }
        let month = self.calendar.constrained_month(year, self.from_code);
        let Ok((year, month)) = self.calendar.add_months(year, month, months) else {
            return true;
        };
        let target = (self.target.year, self.target.month, self.target.day);
        is_past((year, month, self.from.day).cmp(&target))
    }

    /// The number furthest from zero that does not surpass, near a guess.
    fn largest(&self, guess: i64, surpasses: impl Fn(i64) -> bool) -> i64 {
        let mut n = if guess.signum() == self.sign {
            guess
        } else {
            0
        };
        while n != 0 && surpasses(n) {
            n -= self.sign;
        }
        while !surpasses(n + self.sign) {
            n += self.sign;
        }
        n
    }

    /// About how many months are between the start moved by some years and the
    /// target.
    fn guess_months(&self, years: i64) -> i64 {
        let year = self.from.year as i64 + years;
        if let Some(n) = self.calendar.fixed_months() {
            return (self.target.year as i64 - year) * n as i64 + self.target.month as i64
                - self.from.month as i64;
        }
        let month = self.calendar.constrained_month(year as i32, self.from_code);
        let days = self
            .calendar
            .month_start(self.target.year, self.target.month)
            - self.calendar.month_start(year as i32, month);
        let mean = self.calendar.mean_month();
        (days * FRACTIONS + mean / 2).div_euclid(mean)
    }
}
