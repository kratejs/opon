//! Getters that several classes have. Their magic number says which field.

use super::*;
use opon_temporal::calendar::MonthCode;

/// Something with a date in some calendar.
pub(super) trait HasDate: Class {
    fn date(&self) -> (IsoDate, Calendar);
}
/// Something with a time of day.
pub(super) trait HasTime: Class {
    fn time(&self) -> Time;
}

impl HasDate for PlainDate {
    fn date(&self) -> (IsoDate, Calendar) {
        (self.date, self.calendar)
    }
}
impl HasDate for PlainDateTime {
    fn date(&self) -> (IsoDate, Calendar) {
        (self.at.date, self.calendar)
    }
}
impl HasDate for ZonedDateTime {
    fn date(&self) -> (IsoDate, Calendar) {
        (self.at().date, self.calendar)
    }
}
impl HasDate for PlainYearMonth {
    fn date(&self) -> (IsoDate, Calendar) {
        (self.date, self.calendar)
    }
}
impl HasDate for PlainMonthDay {
    fn date(&self) -> (IsoDate, Calendar) {
        (self.date, self.calendar)
    }
}
impl HasTime for PlainTime {
    fn time(&self) -> Time {
        self.time
    }
}
impl HasTime for PlainDateTime {
    fn time(&self) -> Time {
        self.at.time
    }
}
impl HasTime for ZonedDateTime {
    fn time(&self) -> Time {
        self.at().time
    }
}

macro_rules! fields {
    ($($name:ident = $text:expr,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        #[repr(i32)]
        enum Field { $($name),* }
        const FIELDS: &[(Field, &str)] = &[$((Field::$name, $text)),*];
    };
}
fields! {
    CalendarId = "calendarId", MonthCode = "monthCode", Day = "day", Era = "era",
    EraYear = "eraYear", Year = "year", Month = "month", DaysInMonth = "daysInMonth",
    DaysInYear = "daysInYear", MonthsInYear = "monthsInYear", InLeapYear = "inLeapYear",
    DayOfWeek = "dayOfWeek", DayOfYear = "dayOfYear", WeekOfYear = "weekOfYear",
    YearOfWeek = "yearOfWeek", DaysInWeek = "daysInWeek",
}

fn define(rt: &mut Runtime, proto: Object, fields: &[(Field, &str)], get: NativeFn) {
    for &(field, name) in fields {
        let key = rt.key(name);
        rt.define_accessor(proto, key, Some(get), None, field as i32);
    }
}

/// Defines all getters about a date.
pub(super) fn define_date<T: HasDate>(rt: &mut Runtime, proto: Object) {
    define(rt, proto, FIELDS, date_field::<T>);
}
/// Defines those that a month of a year has.
pub(super) fn define_year_month(rt: &mut Runtime, proto: Object) {
    let of_month = |f: Field| f != Field::Day && (f as i32) < Field::DayOfWeek as i32;
    for &(field, name) in FIELDS.iter().filter(|f| of_month(f.0)) {
        define(rt, proto, &[(field, name)], date_field::<PlainYearMonth>);
    }
}
/// Defines those that a day without a year has.
pub(super) fn define_month_day(rt: &mut Runtime, proto: Object) {
    define(rt, proto, &FIELDS[..3], date_field::<PlainMonthDay>);
}

fn date_field<T: HasDate>(rt: &mut Runtime, args: &Args) -> Result {
    let (iso, calendar) = this::<T>(rt, args)?.date();
    let field = FIELDS[args.magic() as usize].0;
    match field {
        Field::CalendarId => return Ok(rt.string_value(calendar.id())),
        Field::DayOfWeek => return Ok(Value::int(iso.day_of_week() as i32)),
        Field::DaysInWeek => return Ok(Value::int(7)),
        Field::WeekOfYear | Field::YearOfWeek => {
            if calendar != Calendar::Iso {
                return Ok(Value::UNDEFINED);
            }
            let (week, year) = iso.week_of_year();
            return Ok(Value::int(if field == Field::WeekOfYear {
                week as i32
            } else {
                year
            }));
        }
        _ => {}
    }
    let date = calendar.date(iso);
    Ok(match field {
        Field::Year => Value::int(date.year),
        Field::Month => Value::int(date.month as i32),
        Field::Day => Value::int(date.day as i32),
        Field::MonthCode => {
            let code: MonthCode = calendar.month_code(date.year, date.month);
            rt.string_value(&code.to_string())
        }
        Field::Era => match calendar.era(iso, date.year) {
            Some((era, _)) => rt.string_value(era),
            None => Value::UNDEFINED,
        },
        Field::EraYear => match calendar.era(iso, date.year) {
            Some((_, year)) => Value::int(year),
            None => Value::UNDEFINED,
        },
        Field::DayOfYear => Value::int(calendar.day_of_year(iso, date) as i32),
        Field::DaysInMonth => Value::int(calendar.days_in_month(date.year, date.month) as i32),
        Field::DaysInYear => Value::int(calendar.days_in_year(date.year) as i32),
        Field::MonthsInYear => Value::int(calendar.months_in_year(date.year) as i32),
        _ => calendar.is_leap_year(date.year).into(),
    })
}

/// Defines the getters from hour to nanosecond.
pub(super) fn define_time<T: HasTime>(rt: &mut Runtime, proto: Object) {
    let names = [
        "hour",
        "minute",
        "second",
        "millisecond",
        "microsecond",
        "nanosecond",
    ];
    for (i, name) in names.into_iter().enumerate() {
        let key = rt.key(name);
        rt.define_accessor(proto, key, Some(time_field::<T>), None, i as i32);
    }
}

fn time_field<T: HasTime>(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<T>(rt, args)?.time();
    Ok(Value::int(time.fields()[args.magic() as usize] as i32))
}
