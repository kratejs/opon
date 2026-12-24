//! Differences and durations with a starting point, whose days, months and
//! years are as long as they are there.

use crate::calendar::Calendar;
use crate::duration::{DateDuration, Internal, round_time, total_time};
use crate::iso::{IsoDate, IsoDateTime, NS_PER_DAY, Time, check_epoch_ns};
use crate::round::{RoundingMode, Unit, divide};
use crate::zone::{Disambiguation, TimeZone};
use crate::{Overflow, Result, range};
use std::cmp::Ordering;

const DAY: i128 = NS_PER_DAY as i128;

/// How to round a difference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rounding {
    pub largest: Unit,
    pub smallest: Unit,
    pub increment: i64,
    pub mode: RoundingMode,
}

impl Rounding {
    fn is_exact(&self) -> bool {
        self.smallest == Unit::Nanosecond && self.increment == 1
    }
}

/// `DifferenceISODateTime`
fn difference(
    one: IsoDateTime,
    two: IsoDateTime,
    calendar: Calendar,
    largest: Unit,
) -> Result<Internal> {
    let mut time = (two.time.to_ns() - one.time.to_ns()) as i128;
    let mut end = two.date;
    let date_sign = one.date.cmp(&end) as i64;
    if time != 0 && time.signum() as i64 == date_sign {
        end = end.add_days(date_sign)?;
        time -= date_sign as i128 * DAY;
    }
    let mut date = calendar.until(one.date, end, largest.larger(Unit::Day));
    if !largest.is_date() {
        time += date.days as i128 * DAY;
        date.days = 0;
    }
    Ok(Internal { date, time })
}

/// A starting point: `RoundRelativeDuration` and what it needs.
struct Start<'a> {
    at: IsoDateTime,
    epoch_ns: i128,
    zone: Option<&'a TimeZone>,
    calendar: Calendar,
}

/// The two multiples of an increment that a duration lies between.
struct Window {
    r1: i64,
    start_ns: i128,
    end_ns: i128,
    start: DateDuration,
    end: DateDuration,
}

struct Nudged {
    duration: Internal,
    epoch_ns: i128,
    /// It grew to the next day or larger unit.
    expanded: bool,
}

impl Start<'_> {
    /// The instant some time after the start, at the same time of day.
    fn after(&self, duration: DateDuration) -> Result<i128> {
        let date = self
            .calendar
            .add(self.at.date, duration, Overflow::Constrain)?;
        self.epoch_ns_of(date)
    }
    fn epoch_ns_of(&self, date: IsoDate) -> Result<i128> {
        let at = date.at(self.at.time);
        match self.zone {
            None => Ok(at.epoch_ns()),
            Some(zone) => zone.epoch_ns(at, Disambiguation::Compatible),
        }
    }

    /// `ComputeNudgeWindow`
    fn window(
        &self,
        sign: i64,
        d: DateDuration,
        increment: i64,
        unit: Unit,
        shifted: bool,
    ) -> Result<Window> {
        let trunc = |n: i64| n - n % increment;
        let step = increment * sign;
        let shift = if shifted { step } else { 0 };
        let r1 = match unit {
            Unit::Year => trunc(d.years) + shift,
            Unit::Month => trunc(d.months) + shift,
            Unit::Week => {
                let base = d.with_weeks(0, 0)?;
                let start = self.calendar.add(self.at.date, base, Overflow::Constrain)?;
                let end = start.add_days(d.days)?;
                trunc(d.weeks + self.calendar.until(start, end, Unit::Week).weeks)
            }
            _ => trunc(d.days),
        };
        let make = |n| match unit {
            Unit::Year => DateDuration::new(n, 0, 0, 0),
            Unit::Month => DateDuration::new(d.years, n, 0, 0),
            Unit::Week => d.with_weeks(n, 0),
            _ => d.with_days(n),
        };
        let r2 = r1 + step;
        let (start, end) = (make(r1)?, make(r2)?);
        // The start itself may be the second of two equal local times, which
        // adding nothing would not find.
        let start_ns = if start.sign() == 0 {
            self.epoch_ns
        } else {
            self.after(start)?
        };
        Ok(Window {
            r1,
            start_ns,
            end_ns: self.after(end)?,
            start,
            end,
        })
    }

    /// `NudgeToCalendarUnit`. The second result is the total.
    fn nudge_to_calendar_unit(
        &self,
        sign: i64,
        duration: Internal,
        dest_ns: i128,
        increment: i64,
        unit: Unit,
        mode: RoundingMode,
    ) -> Result<(Nudged, f64)> {
        let mut expanded = false;
        let mut w = self.window(sign, duration.date, increment, unit, false)?;
        let holds = |w: &Window| {
            let (low, high) = if sign == 1 {
                (w.start_ns, w.end_ns)
            } else {
                (w.end_ns, w.start_ns)
            };
            low <= dest_ns && dest_ns <= high
        };
        if !holds(&w) {
            w = self.window(sign, duration.date, increment, unit, true)?;
            expanded = true;
        }
        // Both have the sign of the duration, so these are magnitudes.
        let whole = (w.end_ns - w.start_ns).abs();
        let done = (dest_ns - w.start_ns) * sign as i128;
        if whole == 0 || done < 0 || done > whole {
            // Only time zones whose days repeat could get here.
            return range("Duration cannot be rounded at this starting point");
        }
        let numerator = w.r1.unsigned_abs() as i128 * whole + done * increment as i128;
        let total = divide(sign as i128 * numerator, whole);
        let up = if done == 0 {
            false
        } else if done == whole {
            true
        } else {
            let odd = w.r1 / increment % 2 != 0;
            mode.rounds_up(sign < 0, (2 * done).cmp(&whole), odd)
        };
        let nudged = if up {
            Nudged {
                duration: Internal {
                    date: w.end,
                    time: 0,
                },
                epoch_ns: w.end_ns,
                expanded: true,
            }
        } else {
            Nudged {
                duration: Internal {
                    date: w.start,
                    time: 0,
                },
                epoch_ns: w.start_ns,
                expanded,
            }
        };
        Ok((nudged, total))
    }

    /// `NudgeToZonedTime`
    fn nudge_to_zoned_time(&self, sign: i64, duration: Internal, r: Rounding) -> Result<Nudged> {
        let start = self
            .calendar
            .add(self.at.date, duration.date, Overflow::Constrain)?;
        let start_ns = self.epoch_ns_of(start)?;
        let end_ns = self.epoch_ns_of(start.add_days(sign)?)?;
        let day_span = end_ns - start_ns;
        let mut time = round_time(duration.time, r.increment, r.smallest, r.mode)?;
        let beyond = time - day_span;
        let expanded = beyond.signum() as i64 != -sign;
        let mut date = duration.date;
        let epoch_ns = if expanded {
            time = round_time(beyond, r.increment, r.smallest, r.mode)?;
            date = date.with_days(date.days + sign)?;
            end_ns + time
        } else {
            start_ns + time
        };
        Ok(Nudged {
            duration: Internal { date, time },
            epoch_ns,
            expanded,
        })
    }

    /// `NudgeToDayOrTime`
    fn nudge_to_day_or_time(
        &self,
        duration: Internal,
        dest_ns: i128,
        r: Rounding,
    ) -> Result<Nudged> {
        let time = duration.time + duration.date.days as i128 * DAY;
        let rounded = round_time(time, r.increment, r.smallest, r.mode)?;
        let days = rounded / DAY;
        let more_days = days - time / DAY;
        let expanded = more_days.signum() == time.signum();
        let (date, rest) = if r.largest.is_date() {
            (duration.date.with_days(days as i64)?, rounded - days * DAY)
        } else {
            (duration.date.with_days(0)?, rounded)
        };
        let epoch_ns = dest_ns + rounded - time;
        Ok(Nudged {
            duration: Internal { date, time: rest },
            epoch_ns,
            expanded,
        })
    }

    /// `BubbleRelativeDuration`: carries into units above `smallest`.
    fn bubble(&self, sign: i64, nudged: Nudged, largest: Unit, smallest: Unit) -> Result<Internal> {
        let mut duration = nudged.duration;
        for index in (largest as usize..smallest as usize).rev() {
            let d = duration.date;
            let end = match Unit::ALL[index] {
                Unit::Week if largest != Unit::Week => continue,
                Unit::Year => DateDuration::new(d.years + sign, 0, 0, 0)?,
                Unit::Month => DateDuration::new(d.years, d.months + sign, 0, 0)?,
                _ => d.with_weeks(d.weeks + sign, 0)?,
            };
            let beyond = nudged.epoch_ns - self.after(end)?;
            if beyond.signum() as i64 == -sign {
                break;
            }
            duration = Internal { date: end, time: 0 };
        }
        Ok(duration)
    }

    /// `RoundRelativeDuration`
    fn round(&self, duration: Internal, dest_ns: i128, r: Rounding) -> Result<Internal> {
        let sign = if duration.sign() < 0 { -1 } else { 1 };
        let nudged = if r.smallest.is_calendar() || self.zone.is_some() && r.smallest == Unit::Day {
            self.nudge_to_calendar_unit(sign, duration, dest_ns, r.increment, r.smallest, r.mode)?
                .0
        } else if self.zone.is_some() {
            self.nudge_to_zoned_time(sign, duration, r)?
        } else {
            self.nudge_to_day_or_time(duration, dest_ns, r)?
        };
        if nudged.expanded && r.smallest != Unit::Week {
            return self.bubble(sign, nudged, r.largest, r.smallest.larger(Unit::Day));
        }
        Ok(nudged.duration)
    }

    /// `TotalRelativeDuration`
    fn total(&self, duration: Internal, dest_ns: i128, unit: Unit) -> Result<f64> {
        if unit.is_calendar() || self.zone.is_some() && unit == Unit::Day {
            let sign = if duration.sign() < 0 { -1 } else { 1 };
            let trunc = RoundingMode::Trunc;
            return Ok(self
                .nudge_to_calendar_unit(sign, duration, dest_ns, 1, unit, trunc)?
                .1);
        }
        Ok(total_time(
            duration.time + duration.date.days as i128 * DAY,
            unit,
        ))
    }
}

/// The difference of two dates, rounded.
pub fn date_difference(
    one: IsoDate,
    two: IsoDate,
    calendar: Calendar,
    r: Rounding,
) -> Result<Internal> {
    if one == two {
        return Ok(Internal::default());
    }
    let date = calendar.until(one, two, r.largest);
    let internal = Internal { date, time: 0 };
    if r.smallest == Unit::Day && r.increment == 1 {
        return Ok(internal);
    }
    round_date_difference(internal, one, two, calendar, r)
}

/// Rounds the difference of two dates.
pub fn round_date_difference(
    difference: Internal,
    one: IsoDate,
    two: IsoDate,
    calendar: Calendar,
    r: Rounding,
) -> Result<Internal> {
    let at = one.at(Time::MIDNIGHT);
    let start = Start {
        at,
        epoch_ns: at.epoch_ns(),
        zone: None,
        calendar,
    };
    start.round(difference, two.at(Time::MIDNIGHT).epoch_ns(), r)
}

/// `DifferencePlainDateTimeWithRounding`
pub fn date_time_difference(
    one: IsoDateTime,
    two: IsoDateTime,
    calendar: Calendar,
    r: Rounding,
) -> Result<Internal> {
    if one == two {
        return Ok(Internal::default());
    }
    one.check_limits()?;
    two.check_limits()?;
    let diff = difference(one, two, calendar, r.largest)?;
    if r.is_exact() {
        return Ok(diff);
    }
    let start = Start {
        at: one,
        epoch_ns: one.epoch_ns(),
        zone: None,
        calendar,
    };
    start.round(diff, two.epoch_ns(), r)
}

/// `DifferencePlainDateTimeWithTotal`
pub fn date_time_total(
    one: IsoDateTime,
    two: IsoDateTime,
    calendar: Calendar,
    unit: Unit,
) -> Result<f64> {
    if one == two {
        return Ok(0.0);
    }
    one.check_limits()?;
    two.check_limits()?;
    let diff = difference(one, two, calendar, unit)?;
    if unit == Unit::Nanosecond {
        return Ok(diff.time as f64);
    }
    let start = Start {
        at: one,
        epoch_ns: one.epoch_ns(),
        zone: None,
        calendar,
    };
    start.total(diff, two.epoch_ns(), unit)
}

/// `DifferenceInstant`
pub fn instant_difference(one: i128, two: i128, r: Rounding) -> Result<Internal> {
    let time = round_time(two - one, r.increment, r.smallest, r.mode)?;
    Ok(Internal {
        date: DateDuration::default(),
        time,
    })
}

/// `AddInstant`
pub fn add_instant(epoch_ns: i128, time: i128) -> Result<i128> {
    check_epoch_ns(epoch_ns + time)
}

/// `AddZonedDateTime`
pub fn add_zoned(
    epoch_ns: i128,
    zone: &TimeZone,
    calendar: Calendar,
    duration: Internal,
    overflow: Overflow,
) -> Result<i128> {
    if duration.date.sign() == 0 {
        return add_instant(epoch_ns, duration.time);
    }
    let at = zone.date_time(epoch_ns);
    let date = calendar.add(at.date, duration.date, overflow)?;
    let at = date.at(at.time).check_limits()?;
    add_instant(
        zone.epoch_ns(at, Disambiguation::Compatible)?,
        duration.time,
    )
}

/// `DifferenceZonedDateTime`
fn zoned_difference(
    one: i128,
    two: i128,
    zone: &TimeZone,
    calendar: Calendar,
    largest: Unit,
) -> Result<Internal> {
    if one == two {
        return Ok(Internal::default());
    }
    let (start, end) = (zone.date_time(one), zone.date_time(two));
    if start.date == end.date {
        return Ok(Internal {
            date: DateDuration::default(),
            time: two - one,
        });
    }
    let sign: i64 = if two < one { 1 } else { -1 };
    let time = end.time.cmp(&start.time) as i64;
    let first = (time == sign) as i64;
    let last = if sign == -1 { 2 } else { 1 };
    for correction in first..=last {
        // The start's time of day on, or a little before, the last date.
        let date = end.date.add_days(correction * sign)?;
        let ns = zone.epoch_ns(date.at(start.time), Disambiguation::Compatible)?;
        let time = two - ns;
        if time.signum() as i64 != sign {
            let date = calendar.until(start.date, date, largest.larger(Unit::Day));
            return Ok(Internal { date, time });
        }
    }
    range("Difference cannot be computed in this time zone")
}

/// `DifferenceZonedDateTimeWithRounding`
pub fn zoned_date_time_difference(
    one: i128,
    two: i128,
    zone: &TimeZone,
    calendar: Calendar,
    r: Rounding,
) -> Result<Internal> {
    if !r.largest.is_date() {
        return instant_difference(one, two, r);
    }
    let diff = zoned_difference(one, two, zone, calendar, r.largest)?;
    if r.is_exact() {
        return Ok(diff);
    }
    let start = Start {
        at: zone.date_time(one),
        epoch_ns: one,
        zone: Some(zone),
        calendar,
    };
    start.round(diff, two, r)
}

/// `DifferenceZonedDateTimeWithTotal`
pub fn zoned_date_time_total(
    one: i128,
    two: i128,
    zone: &TimeZone,
    calendar: Calendar,
    unit: Unit,
) -> Result<f64> {
    if !unit.is_date() {
        return Ok(total_time(two - one, unit));
    }
    let diff = zoned_difference(one, two, zone, calendar, unit)?;
    let start = Start {
        at: zone.date_time(one),
        epoch_ns: one,
        zone: Some(zone),
        calendar,
    };
    start.total(diff, two, unit)
}

/// The end of a duration that starts at midnight: a date and a time of day.
fn end_of(duration: Internal, start: IsoDate, calendar: Calendar) -> Result<IsoDateTime> {
    let (days, time) = Time::MIDNIGHT.plus(duration.time);
    let date = calendar.add(start, duration.date.with_days(days)?, Overflow::Constrain)?;
    Ok(date.at(time))
}

/// Rounds a duration (with days of 24 hours) that starts on a date.
pub fn round_from_date(
    duration: Internal,
    start: IsoDate,
    calendar: Calendar,
    r: Rounding,
) -> Result<Internal> {
    let end = end_of(duration, start, calendar)?;
    date_time_difference(start.at(Time::MIDNIGHT), end, calendar, r)
}

/// The total of a duration (with days of 24 hours) that starts on a date.
pub fn total_from_date(
    duration: Internal,
    start: IsoDate,
    calendar: Calendar,
    unit: Unit,
) -> Result<f64> {
    let end = end_of(duration, start, calendar)?;
    date_time_total(start.at(Time::MIDNIGHT), end, calendar, unit)
}

/// `DateDurationDays`
pub fn days_from_date(duration: DateDuration, start: IsoDate, calendar: Calendar) -> Result<i64> {
    let without_days = duration.with_days(0)?;
    if without_days.sign() == 0 {
        return Ok(duration.days);
    }
    let later = calendar.add(start, without_days, Overflow::Constrain)?;
    Ok(duration.days + later.epoch_days() - start.epoch_days())
}

/// How two durations compare, for `Duration.compare`: the times of two dates
/// apart are days of 24 hours.
pub fn compare_with_days(one: (i128, i64), two: (i128, i64)) -> Result<Ordering> {
    let total = |(time, days): (i128, i64)| crate::duration::add_times(time, days as i128 * DAY);
    Ok(total(one)?.cmp(&total(two)?))
}
