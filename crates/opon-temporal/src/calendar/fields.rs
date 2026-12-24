//! Dates from the fields of property bags.

use super::{Calendar, Date, MonthCode};
use crate::iso::{IsoDate, MAX_DAYS, MAX_YEAR};
use crate::zone::TimeZone;
use crate::{Error, OUT_OF_RANGE, Overflow, Result, range};

/// Which fields there are, as a set. They are in the order in which the
/// properties are read: that of their names.
pub mod key {
    pub const DAY: u16 = 1 << 0;
    pub const ERA: u16 = 1 << 1;
    pub const ERA_YEAR: u16 = 1 << 2;
    pub const HOUR: u16 = 1 << 3;
    pub const MICROSECOND: u16 = 1 << 4;
    pub const MILLISECOND: u16 = 1 << 5;
    pub const MINUTE: u16 = 1 << 6;
    pub const MONTH: u16 = 1 << 7;
    pub const MONTH_CODE: u16 = 1 << 8;
    pub const NANOSECOND: u16 = 1 << 9;
    pub const OFFSET: u16 = 1 << 10;
    pub const SECOND: u16 = 1 << 11;
    pub const TIME_ZONE: u16 = 1 << 12;
    pub const YEAR: u16 = 1 << 13;
    pub const NAMES: [&str; 14] = [
        "day",
        "era",
        "eraYear",
        "hour",
        "microsecond",
        "millisecond",
        "minute",
        "month",
        "monthCode",
        "nanosecond",
        "offset",
        "second",
        "timeZone",
        "year",
    ];

    pub const DATE: u16 = YEAR | MONTH | MONTH_CODE | DAY;
    pub const TIME: u16 = HOUR | MINUTE | SECOND | MILLISECOND | MICROSECOND | NANOSECOND;
    /// From hour to nanosecond, as in `Fields::time`.
    pub const TIMES: [u16; 6] = [HOUR, MINUTE, SECOND, MILLISECOND, MICROSECOND, NANOSECOND];
}

/// A Calendar Fields Record. Numbers are integers of any size; `month` and
/// `day` are positive.
#[derive(Clone, Debug, Default)]
pub struct Fields {
    pub era: Option<String>,
    pub era_year: Option<f64>,
    pub year: Option<f64>,
    pub month: Option<f64>,
    pub month_code: Option<MonthCode>,
    pub day: Option<f64>,
    /// From hour to nanosecond.
    pub time: [Option<f64>; 6],
    /// In nanoseconds.
    pub offset: Option<i64>,
    pub time_zone: Option<TimeZone>,
}

/// What fields are to describe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Date,
    YearMonth,
    MonthDay,
}

impl Fields {
    /// `CalendarFieldKeysPresent`
    fn keys(&self) -> u16 {
        let mut keys = 0;
        let mut add = |is_there: bool, key| {
            if is_there {
                keys |= key;
            }
        };
        add(self.era.is_some(), key::ERA);
        add(self.era_year.is_some(), key::ERA_YEAR);
        add(self.year.is_some(), key::YEAR);
        add(self.month.is_some(), key::MONTH);
        add(self.month_code.is_some(), key::MONTH_CODE);
        add(self.day.is_some(), key::DAY);
        for (time, key) in self.time.iter().zip(key::TIMES) {
            add(time.is_some(), key);
        }
        add(self.offset.is_some(), key::OFFSET);
        add(self.time_zone.is_some(), key::TIME_ZONE);
        keys
    }

    /// The time, with missing fields as 0.
    pub fn time(&self) -> [f64; 6] {
        self.time.map(|t| t.unwrap_or(0.0))
    }

    /// `CalendarMergeFields`: `changes` replace these fields, and those that
    /// could contradict them go.
    pub fn merge(self, changes: Fields, calendar: Calendar) -> Fields {
        let ignored = calendar.keys_to_ignore(changes.keys());
        fn pick<T>(old: Option<T>, new: Option<T>, ignored: bool) -> Option<T> {
            new.or(old.filter(|_| !ignored))
        }
        let ignores = |key| ignored & key != 0;
        let mut time = changes.time;
        for (new, old) in time.iter_mut().zip(self.time) {
            *new = new.or(old);
        }
        Fields {
            era: pick(self.era, changes.era, ignores(key::ERA)),
            era_year: pick(self.era_year, changes.era_year, ignores(key::ERA_YEAR)),
            year: pick(self.year, changes.year, ignores(key::YEAR)),
            month: pick(self.month, changes.month, ignores(key::MONTH)),
            month_code: pick(
                self.month_code,
                changes.month_code,
                ignores(key::MONTH_CODE),
            ),
            day: changes.day.or(self.day),
            time,
            offset: changes.offset.or(self.offset),
            time_zone: changes.time_zone.or(self.time_zone),
        }
    }
}

/// Fields after `CalendarResolveFields`.
struct Resolved {
    year: Option<f64>,
    /// There if `year` is; may be larger than the number of months.
    month: Option<f64>,
    code: Option<MonthCode>,
    day: f64,
}

const NO_MONTH: Error = Error::Type("month or monthCode is required");
const NO_YEAR: Error = Error::Type("year, or era and eraYear, are required");
const NO_DAY: Error = Error::Type("day is required");
const BAD_MONTH_CODE: Error = Error::Range("Month code does not exist in this calendar");
const MONTH_MISMATCH: Error = Error::Range("month and monthCode must agree");
const NO_LEAP_MONTH: Error = Error::Range("Leap month does not exist in this year");
const NO_SUCH_DATE: Error = Error::Range("Date does not exist in this calendar");

impl Calendar {
    /// `CalendarExtraFields`: `keys` with those that only some calendars have.
    pub fn with_extra_keys(self, keys: u16) -> u16 {
        if keys & key::YEAR != 0 && self.has_eras() {
            keys | key::ERA | key::ERA_YEAR
        } else {
            keys
        }
    }

    /// `CalendarFieldKeysToIgnore`
    fn keys_to_ignore(self, keys: u16) -> u16 {
        const YEARS: u16 = key::ERA | key::ERA_YEAR | key::YEAR;
        const MONTHS: u16 = key::MONTH | key::MONTH_CODE;
        let mut ignored = keys;
        if keys & MONTHS != 0 {
            ignored |= MONTHS;
        }
        if keys & YEARS != 0 {
            ignored |= YEARS;
        }
        if self.has_mid_year_eras() && keys & (MONTHS | key::DAY) != 0 {
            ignored |= key::ERA | key::ERA_YEAR;
        }
        ignored
    }

    /// `ISODateToFields`
    pub fn fields(self, iso: IsoDate, kind: Kind) -> Fields {
        let date = self.date(iso);
        Fields {
            month_code: Some(self.month_code(date.year, date.month)),
            day: (kind != Kind::YearMonth).then_some(date.day as f64),
            year: (kind != Kind::MonthDay).then_some(date.year as f64),
            ..Fields::default()
        }
    }

    /// `CalendarResolveFields`
    fn resolve(self, fields: &Fields, kind: Kind) -> Result<Resolved> {
        if self == Calendar::Iso {
            return resolve_iso(fields, kind);
        }
        let needs_year =
            kind != Kind::MonthDay || fields.month_code.is_none() || fields.month.is_some();
        let has_eras = self.has_eras();
        let era = fields.era.as_deref().filter(|_| has_eras);
        let era_year = fields.era_year.filter(|_| has_eras);
        if needs_year && fields.year.is_none() && (era.is_none() || era_year.is_none()) {
            return Err(NO_YEAR);
        }
        if era.is_some() != era_year.is_some() {
            return Err(Error::Type("era and eraYear must be given together"));
        }
        let day = match (kind, fields.day) {
            (Kind::YearMonth, _) => 1.0,
            (_, Some(day)) => day,
            (_, None) => return Err(NO_DAY),
        };
        if fields.month.is_none() && fields.month_code.is_none() {
            return Err(NO_MONTH);
        }
        let mut year = fields.year;
        if let (Some(era), Some(era_year)) = (era, era_year) {
            let Some(arithmetic) = self.year_of_era(era, era_year) else {
                return range("Invalid era");
            };
            if year.is_some_and(|y| y != arithmetic) {
                return range("year does not agree with era and eraYear");
            }
            year = Some(arithmetic);
        }
        let mut month = fields.month;
        if let Some(code) = fields.month_code {
            if !self.has_month_code(code) {
                return Err(BAD_MONTH_CODE);
            }
            if let Some(year) = year {
                let expected = self.constrained_month(small_year(year)?, code) as f64;
                if month.is_some_and(|m| m != expected) {
                    return Err(MONTH_MISMATCH);
                }
                month = Some(expected);
            }
        }
        Ok(Resolved {
            year,
            month,
            code: fields.month_code,
            day,
        })
    }

    /// Year, month and day that exist, from resolved fields with a year.
    fn regulate(self, fields: &Resolved, year: i32, overflow: Overflow) -> Result<Date> {
        let reject = overflow == Overflow::Reject;
        if reject
            && fields
                .code
                .is_some_and(|code| self.month_of_code(year, code).is_none())
        {
            return Err(NO_LEAP_MONTH);
        }
        let months = self.months_in_year(year);
        let month = fields.month.ok_or(NO_MONTH)?;
        if month > months as f64 && reject {
            return Err(NO_SUCH_DATE);
        }
        let month = month.min(months as f64) as u8;
        let days = self.days_in_month(year, month);
        if fields.day > days as f64 && reject {
            return Err(NO_SUCH_DATE);
        }
        Ok(Date {
            year,
            month,
            day: fields.day.min(days as f64) as u8,
        })
    }

    /// `CalendarDateToISO`
    fn resolved_to_iso(self, fields: &Resolved, overflow: Overflow) -> Result<IsoDate> {
        let year = fields.year.ok_or(NO_YEAR)?;
        if self == Calendar::Iso {
            return IsoDate::regulate(year, fields.month.ok_or(NO_MONTH)?, fields.day, overflow);
        }
        let date = self.regulate(fields, small_year(year)?, overflow)?;
        self.to_iso(date)
    }

    /// `CalendarDateFromFields`
    pub fn date_from_fields(self, fields: &Fields, overflow: Overflow) -> Result<IsoDate> {
        let resolved = self.resolve(fields, Kind::Date)?;
        self.resolved_to_iso(&resolved, overflow)?.check_limits()
    }

    /// `CalendarYearMonthFromFields`: the first day of the month.
    pub fn year_month_from_fields(self, fields: &Fields, overflow: Overflow) -> Result<IsoDate> {
        let resolved = self.resolve(fields, Kind::YearMonth)?;
        let date = self.resolved_to_iso(&resolved, overflow)?;
        if date.is_month_within_limits() {
            Ok(date)
        } else {
            range(OUT_OF_RANGE)
        }
    }

    /// `CalendarMonthDayFromFields`: a date in a reference year.
    pub fn month_day_from_fields(self, fields: &Fields, overflow: Overflow) -> Result<IsoDate> {
        let resolved = self.resolve(fields, Kind::MonthDay)?;
        if self == Calendar::Iso {
            // Any year will do, and all that matters of it is whether it is a
            // leap year.
            let year = resolved.year.unwrap_or(1972.0) % 400.0;
            let month = resolved.month.ok_or(NO_MONTH)?;
            let date = IsoDate::regulate(year, month, resolved.day, overflow)?;
            return Ok(IsoDate { year: 1972, ..date });
        }
        let reject = overflow == Overflow::Reject;
        let (code, day) = match (resolved.year, resolved.code) {
            (Some(year), _) => {
                let year = small_year(year)?;
                let start = self.month_start(year, 1);
                if start > MAX_DAYS || self.month_start(year + 1, 1) < -MAX_DAYS {
                    return range(OUT_OF_RANGE);
                }
                let date = self.regulate(&resolved, year, overflow)?;
                (self.month_code(year, date.month), date.day)
            }
            (None, Some(code)) => {
                let last = self.most_days_in_month(code);
                if resolved.day > last as f64 && reject {
                    return Err(NO_SUCH_DATE);
                }
                (code, resolved.day.min(last as f64) as u8)
            }
            (None, None) => return Err(NO_MONTH),
        };
        if let Some(date) = self.reference_date(code, day) {
            return Ok(date);
        }
        if reject {
            return range("Month and day are not known to occur in this calendar");
        }
        self.reference_date(self.common_month(code), day)
            .ok_or(NO_SUCH_DATE)
    }

    /// The most days that a month has in any year.
    fn most_days_in_month(self, code: MonthCode) -> u8 {
        if let Some(offset) = self.iso_year_offset() {
            return self.days_in_month(1972 + offset, code.number);
        }
        match (self, code.number) {
            // In a leap year.
            (Calendar::Coptic | Calendar::Ethiopic | Calendar::EthiopicAmeteAlem, 13) => 6,
            (Calendar::Indian, 1..=6) | (Calendar::Persian, 1..=6) => 31,
            (Calendar::IslamicCivil | Calendar::IslamicTabular, 12) => 30,
            (Calendar::IslamicCivil | Calendar::IslamicTabular, n) => 29 + n % 2,
            (Calendar::Hebrew, 4 | 6 | 8 | 10 | 12) => 29,
            _ => 30,
        }
    }

    /// The latest date from 1900 to 1972 with this month and day, or else the
    /// earliest until 2035.
    fn reference_date(self, code: MonthCode, day: u8) -> Option<IsoDate> {
        let year_of = |iso| self.date(iso).year;
        let find = |year: i32| {
            let month = self.month_of_code(year, code)?;
            (day <= self.days_in_month(year, month))
                .then(|| self.to_iso(Date { year, month, day }).ok())?
        };
        let (first, last) = (IsoDate::new(1900, 1, 1), IsoDate::new(1972, 12, 31));
        let past = (year_of(first)..=year_of(last)).rev().filter_map(find);
        if let Some(date) = past.into_iter().find(|date| (first..=last).contains(date)) {
            return Some(date);
        }
        let end = IsoDate::new(2035, 12, 31);
        let mut future = (year_of(last)..=year_of(end)).filter_map(find);
        future.find(|date| *date > last && *date <= end)
    }
}

/// The year as an integer to compute with, unless it is far out of range.
fn small_year(year: f64) -> Result<i32> {
    if year.abs() <= MAX_YEAR as f64 {
        Ok(year as i32)
    } else {
        range(OUT_OF_RANGE)
    }
}

fn resolve_iso(fields: &Fields, kind: Kind) -> Result<Resolved> {
    if kind != Kind::MonthDay && fields.year.is_none() {
        return Err(NO_YEAR);
    }
    let day = match (kind, fields.day) {
        (Kind::YearMonth, _) => 1.0,
        (_, Some(day)) => day,
        (_, None) => return Err(NO_DAY),
    };
    let month = match (fields.month, fields.month_code) {
        (None, None) => return Err(NO_MONTH),
        (Some(month), None) => month,
        (month, Some(code)) => {
            if code.leap || code.number > 12 {
                return Err(BAD_MONTH_CODE);
            }
            if month.is_some_and(|m| m != code.number as f64) {
                return Err(MONTH_MISMATCH);
            }
            code.number as f64
        }
    };
    Ok(Resolved {
        year: fields.year,
        month: Some(month),
        code: fields.month_code,
        day,
    })
}
