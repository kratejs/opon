//! Date algorithms: the time-value arithmetic of ECMAScript `Date`, its text
//! formats, and time zones.

mod builtin;
mod names;
mod parse;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;
mod zone;
mod zones;

pub use parse::{ParsedDate, parse, parse_fields};
pub use zone::{LocalOffsets, Period, Zone};
pub use zones::TimeZones;

use crate::math::{to_integer_or_infinity, trunc};

pub const MS_PER_DAY: i64 = 86_400_000;

/// The largest absolute time value, 10^8 days.
pub const MAX_TIME: f64 = 8.64e15;

/// Shifts every supported year into the naturals: 3670 Gregorian cycles.
const YEARS: u32 = 400 * 3670;
const DAYS: u32 = 719_468 + 146_097 * 3670;

/// The days from 1970-01-01 to a date of the proleptic Gregorian calendar.
/// `month` is 0..=11; the year must be within ±1.1 million.
///
/// This and [`civil_from_days`] are the algorithms of Neri and Schneider,
/// "Euclidean affine functions and their application to calendar algorithms".
#[inline]
pub fn days_from_civil(year: i32, month: u32, day: i32) -> i32 {
    // The computational year starts in March.
    let january_or_february = month < 2;
    let y = (year as u32)
        .wrapping_add(YEARS)
        .wrapping_sub(january_or_february as u32);
    let m = month + if january_or_february { 13 } else { 1 };
    let century = y / 100;
    let days = (1461 * y as u64 / 4) as u32 - century + century / 4 + (979 * m - 2919) / 32;
    days.wrapping_sub(DAYS) as i32 + day - 1
}

/// Year, month (0..=11) and day (1..=31) of a day number.
#[inline]
pub fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let n = (days as u32).wrapping_add(DAYS);
    let n1 = 4 * n + 3;
    let century = n1 / 146_097;
    let n2 = n1 % 146_097 / 4 * 4 + 3;
    let p = 2_939_745 * n2 as u64;
    let year_of_century = (p >> 32) as u32;
    let day_of_year = p as u32 / 2_939_745 / 4;
    let n3 = 2141 * day_of_year + 197_913;
    let (m, d) = (n3 >> 16, (n3 & 0xFFFF) / 2141);
    let next_year = day_of_year >= 306;
    let year = (100 * century + year_of_century)
        .wrapping_sub(YEARS)
        .wrapping_add(next_year as u32) as i32;
    (year, if next_year { m - 13 } else { m - 1 }, d + 1)
}

/// 0 for Sunday.
#[inline]
pub fn weekday(days: i32) -> u32 {
    (days as i64 + 4).rem_euclid(7) as u32
}

/// A time value taken apart. Months count from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fields {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    pub weekday: u32,
}

impl Fields {
    /// Of a finite time value, already shifted to local time if wanted.
    #[inline]
    pub fn new(time: i64) -> Self {
        let days = time.div_euclid(MS_PER_DAY) as i32;
        let ms = time.rem_euclid(MS_PER_DAY) as u32;
        let (year, month, day) = civil_from_days(days);
        let (seconds, millisecond) = (ms / 1000, ms % 1000);
        let (minutes, second) = (seconds / 60, seconds % 60);
        Self {
            year,
            month,
            day,
            hour: minutes / 60,
            minute: minutes % 60,
            second,
            millisecond,
            weekday: weekday(days),
        }
    }
}

/// `MakeTime`.
#[inline]
pub fn make_time(hour: f64, minute: f64, second: f64, ms: f64) -> f64 {
    if !(hour.is_finite() && minute.is_finite() && second.is_finite() && ms.is_finite()) {
        return f64::NAN;
    }
    let i = to_integer_or_infinity;
    i(hour) * 3_600_000.0 + i(minute) * 60_000.0 + i(second) * 1000.0 + i(ms)
}

/// `MakeDay`. Like V8, NaN when the year or month is so large that no valid
/// time could come of it.
#[inline]
pub fn make_day(year: f64, month: f64, date: f64) -> f64 {
    let (y, m) = (trunc(year), trunc(month));
    if !(y.abs() <= 1_000_000.0 && m.abs() <= 10_000_000.0 && date.is_finite()) {
        return f64::NAN;
    }
    let (y, m) = (y as i32, m as i32);
    let year = y + m.div_euclid(12);
    // Months can move the year past what the algorithm covers.
    if year.abs() > 1_100_000 {
        return f64::NAN;
    }
    days_from_civil(year, m.rem_euclid(12) as u32, 1) as f64 + to_integer_or_infinity(date) - 1.0
}

/// `MakeDate`.
#[inline]
pub fn make_date(day: f64, time: f64) -> f64 {
    let v = day * MS_PER_DAY as f64 + time;
    if v.is_finite() { v } else { f64::NAN }
}

/// `TimeClip`.
#[inline]
pub fn time_clip(time: f64) -> f64 {
    if time.abs() <= MAX_TIME {
        to_integer_or_infinity(time)
    } else {
        f64::NAN
    }
}

const WEEKDAYS: [&[u8; 3]; 7] = [b"Sun", b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat"];
const MONTHS: [&[u8; 3]; 12] = [
    b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec",
];

/// Room for every date format.
pub struct DateBuffer {
    bytes: [u8; 160],
    len: usize,
}

impl Default for DateBuffer {
    fn default() -> Self {
        Self::new()
    }
}

/// Which parts [`DateBuffer::local`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalFormat {
    /// `toString`
    DateAndTime,
    /// `toDateString`
    Date,
    /// `toTimeString`
    Time,
}

impl DateBuffer {
    #[inline]
    pub fn new() -> Self {
        Self {
            bytes: [0; 160],
            len: 0,
        }
    }

    fn push(&mut self, s: &[u8]) {
        let n = s.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&s[..n]);
        self.len += n;
    }

    /// `width` digits, or more if the value needs them.
    fn number(&mut self, v: u32, width: usize) {
        let mut digits = [b'0'; 10];
        let at = crate::format::write_u64_before(&mut digits, 10, v as u64);
        self.push(&digits[at.min(10 - width)..]);
    }

    fn text(&self) -> &str {
        // Only a cut inside a multi-byte zone name could be invalid.
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }

    /// `toISOString` of a finite time value.
    pub fn iso(&mut self, time: i64) -> &str {
        self.len = 0;
        let f = Fields::new(time);
        if (0..=9999).contains(&f.year) {
            self.number(f.year as u32, 4);
        } else {
            self.push(if f.year < 0 { b"-" } else { b"+" });
            self.number(f.year.unsigned_abs(), 6);
        }
        self.push(b"-");
        self.number(f.month + 1, 2);
        self.push(b"-");
        self.number(f.day, 2);
        self.push(b"T");
        self.clock(&f);
        self.push(b".");
        self.number(f.millisecond, 3);
        self.push(b"Z");
        self.text()
    }

    fn clock(&mut self, f: &Fields) {
        self.number(f.hour, 2);
        self.push(b":");
        self.number(f.minute, 2);
        self.push(b":");
        self.number(f.second, 2);
    }

    fn year(&mut self, year: i32) {
        if year < 0 {
            self.push(b"-");
        }
        self.number(year.unsigned_abs(), 4);
    }

    /// `toUTCString` of a finite time value.
    pub fn utc(&mut self, time: i64) -> &str {
        self.len = 0;
        let f = Fields::new(time);
        self.push(WEEKDAYS[f.weekday as usize]);
        self.push(b", ");
        self.number(f.day, 2);
        self.push(b" ");
        self.push(MONTHS[f.month as usize]);
        self.push(b" ");
        self.year(f.year);
        self.push(b" ");
        self.clock(&f);
        self.push(b" GMT");
        self.text()
    }

    /// `toString` and its parts, for a finite time value in a zone
    /// `offset_seconds` ahead of UTC and called `zone_name`.
    pub fn local(
        &mut self,
        time: i64,
        offset_seconds: i32,
        zone_name: &str,
        format: LocalFormat,
    ) -> &str {
        self.len = 0;
        let f = Fields::new(time + offset_seconds as i64 * 1000);
        if format != LocalFormat::Time {
            self.push(WEEKDAYS[f.weekday as usize]);
            self.push(b" ");
            self.push(MONTHS[f.month as usize]);
            self.push(b" ");
            self.number(f.day, 2);
            self.push(b" ");
            self.year(f.year);
        }
        if format == LocalFormat::DateAndTime {
            self.push(b" ");
        }
        if format != LocalFormat::Date {
            self.clock(&f);
            // Seconds of an offset are dropped.
            let minutes = offset_seconds / 60;
            self.push(if minutes < 0 { b" GMT-" } else { b" GMT+" });
            self.number(minutes.unsigned_abs() / 60, 2);
            self.number(minutes.unsigned_abs() % 60, 2);
            self.push(b" (");
            self.push(zone_name.as_bytes());
            self.push(b")");
        }
        self.text()
    }
}
