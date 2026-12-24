//! `Temporal.PlainYearMonth`

use super::options::Units;
use super::*;
use opon_temporal::Overflow;
use opon_temporal::calendar::{Kind as FieldsKind, key};
use opon_temporal::duration::{DateDuration, Duration as Span, Internal};
use opon_temporal::format::{self, Show};
use opon_temporal::relative::{Rounding, round_date_difference};
use opon_temporal::round::Unit;

const KEYS: u16 = key::YEAR | key::MONTH | key::MONTH_CODE;

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<PlainYearMonth>(rt, temporal, 2, constructor);
    rt.define_methods(ctor, &[("from", 1, from), ("compare", 2, compare)]);
    getters::define_year_month(rt, proto);
    define_pairs(rt, proto, add, difference);
    rt.define_methods(
        proto,
        &[
            ("with", 1, with),
            ("equals", 1, equals),
            ("toString", 0, to_string),
            (
                "toLocaleString",
                0,
                locale_string::<PlainYearMonth>(to_json),
            ),
            ("toJSON", 0, to_json),
            ("toPlainDate", 1, to_plain_date),
        ],
    );
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.PlainYearMonth")?;
    let year = rt.to_integer_with_truncation(args.get(0))?;
    let month = rt.to_integer_with_truncation(args.get(1))?;
    let calendar = rt.to_calendar_argument(args.get(2))?;
    let day = match args.get(3) {
        Value::UNDEFINED => 1.0,
        day => rt.to_integer_with_truncation(day)?,
    };
    let date = date::iso_date(rt, [year, month, day])?;
    if !date.is_month_within_limits() {
        return rt.throw_range("Month is outside of the supported range");
    }
    rt.construct_temporal(args, PlainYearMonth { date, calendar })
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let result = rt.to_year_month(args.get(0), args.get(1))?;
    Ok(rt.new_temporal(result))
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let one = rt.to_year_month(args.get(0), Value::UNDEFINED)?;
    let two = rt.to_year_month(args.get(1), Value::UNDEFINED)?;
    compare_result(one.date.cmp(&two.date))
}

/// The first day of the month, which must be a date within limits.
fn first_day(this: PlainYearMonth) -> opon_temporal::Result<IsoDate> {
    let mut fields = this.calendar.fields(this.date, FieldsKind::YearMonth);
    fields.day = Some(1.0);
    this.calendar.date_from_fields(&fields, Overflow::Constrain)
}

/// `AddDurationToYearMonth`
fn add(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainYearMonth>(rt, args)?;
    let mut duration = rt.to_duration(args.get(0))?;
    if args.magic() == NEGATE {
        duration = duration.negated();
    }
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let Internal { date, time } = duration.to_internal();
    if date.weeks != 0 || date.days != 0 || time != 0 {
        return rt.throw_range("Only years and months can be added to a month");
    }
    let calendar = this.calendar;
    let result = first_day(this).and_then(|first| {
        let added = calendar.add(first, date, overflow)?;
        let fields = calendar.fields(added, FieldsKind::YearMonth);
        calendar.year_month_from_fields(&fields, overflow)
    });
    let date = rt.temporal(result)?;
    Ok(rt.new_temporal(PlainYearMonth { date, calendar }))
}

/// `DifferenceTemporalPlainYearMonth`
fn difference(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainYearMonth>(rt, args)?;
    let other = rt.to_year_month(args.get(0), Value::UNDEFINED)?;
    date::check_calendars(rt, this.calendar, other.calendar)?;
    let options = rt.temporal_options(args.get(1))?;
    let is_since = args.magic() == NEGATE;
    let disallowed = [Unit::Week, Unit::Day];
    let (smallest, largest) = (Unit::Month, Unit::Year);
    let r = rt.difference_settings(
        is_since,
        options,
        Units::Date,
        &disallowed,
        smallest,
        largest,
    )?;
    let result = rt.temporal(months_between(this, other, r))?;
    Ok(duration::new(
        rt,
        if is_since { result.negated() } else { result },
    ))
}

fn months_between(
    one: PlainYearMonth,
    two: PlainYearMonth,
    r: Rounding,
) -> opon_temporal::Result<Span> {
    if one.date == two.date {
        return Ok(Span::default());
    }
    let calendar = one.calendar;
    let (start, end) = (first_day(one)?, first_day(two)?);
    let DateDuration { years, months, .. } = calendar.until(start, end, r.largest);
    let mut result = Internal {
        date: DateDuration::new(years, months, 0, 0)?,
        time: 0,
    };
    if r.smallest != Unit::Month || r.increment != 1 {
        result = round_date_difference(result, start, end, calendar, r)?;
    }
    Span::from_internal(result, Unit::Day)
}

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let PlainYearMonth { date, calendar } = *this::<PlainYearMonth>(rt, args)?;
    let changes = rt.partial_object(args.get(0))?;
    let fields = calendar.fields(date, FieldsKind::YearMonth);
    let changes = rt.calendar_fields(calendar, changes, KEYS, None)?;
    let fields = fields.merge(changes, calendar);
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let date = rt.temporal(calendar.year_month_from_fields(&fields, overflow))?;
    Ok(rt.new_temporal(PlainYearMonth { date, calendar }))
}

fn equals(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainYearMonth>(rt, args)?;
    let other = rt.to_year_month(args.get(0), Value::UNDEFINED)?;
    Ok((this.date == other.date && this.calendar == other.calendar).into())
}

/// `TemporalYearMonthToString`
fn text(rt: &mut Runtime, this: PlainYearMonth, show: Show) -> Result {
    let mut out = String::with_capacity(32);
    format::date(&mut out, this.date);
    if this.calendar == Calendar::Iso && !matches!(show, Show::Always | Show::Critical) {
        // Without the day.
        out.truncate(out.len() - 3);
    }
    format::calendar(&mut out, this.calendar, show);
    Ok(rt.string_value(&out))
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainYearMonth>(rt, args)?;
    let options = rt.temporal_options(args.get(0))?;
    let show = rt.show_calendar_option(options)?;
    text(rt, this, show)
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainYearMonth>(rt, args)?;
    text(rt, this, Show::Auto)
}

fn to_plain_date(rt: &mut Runtime, args: &Args) -> Result {
    let PlainYearMonth { date, calendar } = *this::<PlainYearMonth>(rt, args)?;
    let Some(item) = args.get(0).as_object() else {
        return rt.throw_type("Argument must be an object with a day");
    };
    let fields = calendar.fields(date, FieldsKind::YearMonth);
    let day = rt.calendar_fields(calendar, item, key::DAY, Some(0))?;
    let fields = fields.merge(day, calendar);
    let date = rt.temporal(calendar.date_from_fields(&fields, Overflow::Constrain))?;
    date::new(rt, date, calendar)
}
