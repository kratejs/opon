//! ISO 8601 and RFC 9557 text.

use crate::calendar::Calendar;
use crate::duration::Duration;
use crate::iso::{IsoDate, IsoDateTime, Time};
use crate::round::{RoundingMode, Unit, round_to_increment};
use crate::zone::{MINUTE, TimeZone};
use std::fmt::Write;

/// Digits after the seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    /// As many as there are.
    Auto,
    /// Not even seconds.
    Minute,
    Digits(u8),
}

/// `ToSecondsStringPrecisionRecord`: what to round to, and what to show.
/// `digits` is `None` for "auto".
pub fn seconds_precision(smallest: Option<Unit>, digits: Option<u8>) -> (Precision, Unit, i64) {
    match (smallest, digits) {
        (Some(Unit::Minute), _) => (Precision::Minute, Unit::Minute, 1),
        (Some(Unit::Second), _) | (None, Some(0)) => (Precision::Digits(0), Unit::Second, 1),
        (Some(Unit::Millisecond), _) => (Precision::Digits(3), Unit::Millisecond, 1),
        (Some(Unit::Microsecond), _) => (Precision::Digits(6), Unit::Microsecond, 1),
        (Some(_), _) => (Precision::Digits(9), Unit::Nanosecond, 1),
        (None, None) => (Precision::Auto, Unit::Nanosecond, 1),
        (None, Some(n)) => {
            let unit = match n {
                1..=3 => Unit::Millisecond,
                4..=6 => Unit::Microsecond,
                _ => Unit::Nanosecond,
            };
            (Precision::Digits(n), unit, 10i64.pow((9 - n as u32) % 3))
        }
    }
}

/// Whether to show an annotation: the `calendarName` and `timeZoneName`
/// options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    Auto,
    Always,
    Never,
    Critical,
}

fn two(out: &mut String, n: u32) {
    out.push((b'0' + (n / 10) as u8) as char);
    out.push((b'0' + (n % 10) as u8) as char);
}

/// `PadISOYear`
pub fn year(out: &mut String, year: i32) {
    let _ = match year {
        0..=9999 => {
            two(out, year as u32 / 100);
            two(out, year as u32 % 100);
            Ok(())
        }
        _ if year < 0 => write!(out, "-{:06}", -year),
        _ => write!(out, "+{year:06}"),
    };
}

pub fn date(out: &mut String, date: IsoDate) {
    year(out, date.year);
    out.push('-');
    two(out, date.month as u32);
    out.push('-');
    two(out, date.day as u32);
}

/// `FormatFractionalSeconds`
fn fraction(out: &mut String, ns: u32, precision: Precision) {
    let digits = match precision {
        Precision::Minute => 0,
        Precision::Digits(n) => n as usize,
        Precision::Auto if ns == 0 => 0,
        Precision::Auto => {
            let mut rest = ns;
            let mut n = 9;
            while rest.is_multiple_of(10) {
                rest /= 10;
                n -= 1;
            }
            n
        }
    };
    if digits > 0 {
        let _ = write!(out, ".{ns:09}");
        out.truncate(out.len() - (9 - digits));
    }
}

/// `TimeRecordToString`
pub fn time(out: &mut String, time: Time, precision: Precision) {
    two(out, time.hour as u32);
    out.push(':');
    two(out, time.minute as u32);
    if precision != Precision::Minute {
        out.push(':');
        two(out, time.second as u32);
        fraction(out, time.subsecond(), precision);
    }
}

pub fn date_time(out: &mut String, at: IsoDateTime, precision: Precision) {
    date(out, at.date);
    out.push('T');
    time(out, at.time, precision);
}

/// `FormatCalendarAnnotation`
pub fn calendar(out: &mut String, calendar: Calendar, show: Show) {
    if show == Show::Never || show == Show::Auto && calendar == Calendar::Iso {
        return;
    }
    out.push_str(if show == Show::Critical {
        "[!u-ca="
    } else {
        "[u-ca="
    });
    out.push_str(calendar.id());
    out.push(']');
}

pub fn time_zone(out: &mut String, zone: &TimeZone, show: Show) {
    if show != Show::Never {
        out.push_str(if show == Show::Critical { "[!" } else { "[" });
        match zone {
            TimeZone::Named(zone) => out.push_str(zone.name()),
            TimeZone::Offset(_) => out.push_str(&zone.id()),
        }
        out.push(']');
    }
}

/// `FormatOffsetTimeZoneIdentifier`
pub fn offset_minutes(minutes: i16) -> String {
    let mut out = String::with_capacity(6);
    out.push(if minutes < 0 { '-' } else { '+' });
    let minutes = minutes.unsigned_abs() as u32;
    two(&mut out, minutes / 60);
    out.push(':');
    two(&mut out, minutes % 60);
    out
}

/// `FormatUTCOffsetNanoseconds`
pub fn offset(ns: i64) -> String {
    let mut out = String::from(if ns < 0 { "-" } else { "+" });
    let ns = ns.abs();
    let precision = if ns % MINUTE == 0 {
        Precision::Minute
    } else {
        Precision::Auto
    };
    time(&mut out, Time::from_ns(ns), precision);
    out
}

/// `FormatDateTimeUTCOffsetRounded`
pub fn offset_rounded(ns: i64) -> String {
    let rounded = round_to_increment(ns as i128, MINUTE as i128, RoundingMode::HalfExpand);
    offset_minutes((rounded / MINUTE as i128) as i16)
}

/// `TemporalDurationToString`
pub fn duration(d: &Duration, precision: Precision) -> String {
    let mut out = String::from(if d.sign() < 0 { "-P" } else { "P" });
    let part = |out: &mut String, value: f64, designator: char| {
        if value != 0.0 {
            // An integer below 2^54.
            let _ = write!(out, "{}{designator}", value.abs() as u64);
        }
    };
    let [years, months, weeks, days, hours, minutes, ..] = d.fields;
    part(&mut out, years, 'Y');
    part(&mut out, months, 'M');
    part(&mut out, weeks, 'W');
    part(&mut out, days, 'D');
    let date_end = out.len();
    out.push('T');
    part(&mut out, hours, 'H');
    part(&mut out, minutes, 'M');
    let seconds = d.time_below_minutes().unsigned_abs();
    if seconds != 0 || d.largest_unit() >= Unit::Second || precision != Precision::Auto {
        let _ = write!(out, "{}", seconds / 1_000_000_000);
        fraction(&mut out, (seconds % 1_000_000_000) as u32, precision);
        out.push('S');
    }
    if out.len() == date_end + 1 {
        out.pop();
    }
    out
}
