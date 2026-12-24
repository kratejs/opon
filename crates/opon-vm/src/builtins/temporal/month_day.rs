//! `Temporal.PlainMonthDay`

use super::*;
use opon_temporal::Overflow;
use opon_temporal::calendar::{Kind as FieldsKind, key};
use opon_temporal::format::{self, Show};

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<PlainMonthDay>(rt, temporal, 2, constructor);
    rt.define_methods(ctor, &[("from", 1, from)]);
    getters::define_month_day(rt, proto);
    rt.define_methods(
        proto,
        &[
            ("with", 1, with),
            ("equals", 1, equals),
            ("toString", 0, to_string),
            ("toLocaleString", 0, locale_string::<PlainMonthDay>(to_json)),
            ("toJSON", 0, to_json),
            ("toPlainDate", 1, to_plain_date),
        ],
    );
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.PlainMonthDay")?;
    let month = rt.to_integer_with_truncation(args.get(0))?;
    let day = rt.to_integer_with_truncation(args.get(1))?;
    let calendar = rt.to_calendar_argument(args.get(2))?;
    let year = match args.get(3) {
        Value::UNDEFINED => 1972.0,
        year => rt.to_integer_with_truncation(year)?,
    };
    let date = date::iso_date(rt, [year, month, day])?;
    let date = rt.temporal(date.check_limits())?;
    rt.construct_temporal(args, PlainMonthDay { date, calendar })
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let result = rt.to_month_day(args.get(0), args.get(1))?;
    Ok(rt.new_temporal(result))
}

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let PlainMonthDay { date, calendar } = *this::<PlainMonthDay>(rt, args)?;
    let changes = rt.partial_object(args.get(0))?;
    let fields = calendar.fields(date, FieldsKind::MonthDay);
    let changes = rt.calendar_fields(calendar, changes, key::DATE, None)?;
    let fields = fields.merge(changes, calendar);
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let date = rt.temporal(calendar.month_day_from_fields(&fields, overflow))?;
    Ok(rt.new_temporal(PlainMonthDay { date, calendar }))
}

fn equals(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainMonthDay>(rt, args)?;
    let other = rt.to_month_day(args.get(0), Value::UNDEFINED)?;
    Ok((this.date == other.date && this.calendar == other.calendar).into())
}

/// `TemporalMonthDayToString`
fn text(rt: &mut Runtime, this: PlainMonthDay, show: Show) -> Result {
    let mut out = String::with_capacity(32);
    format::date(&mut out, this.date);
    if this.calendar == Calendar::Iso && !matches!(show, Show::Always | Show::Critical) {
        // Without the year.
        out.drain(..out.len() - 5);
    }
    format::calendar(&mut out, this.calendar, show);
    Ok(rt.string_value(&out))
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainMonthDay>(rt, args)?;
    let options = rt.temporal_options(args.get(0))?;
    let show = rt.show_calendar_option(options)?;
    text(rt, this, show)
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainMonthDay>(rt, args)?;
    text(rt, this, Show::Auto)
}

fn to_plain_date(rt: &mut Runtime, args: &Args) -> Result {
    let PlainMonthDay { date, calendar } = *this::<PlainMonthDay>(rt, args)?;
    let Some(item) = args.get(0).as_object() else {
        return rt.throw_type("Argument must be an object with a year");
    };
    let fields = calendar.fields(date, FieldsKind::MonthDay);
    let year = rt.calendar_fields(calendar, item, key::YEAR, Some(0))?;
    let fields = fields.merge(year, calendar);
    let date = rt.temporal(calendar.date_from_fields(&fields, Overflow::Constrain))?;
    date::new(rt, date, calendar)
}
