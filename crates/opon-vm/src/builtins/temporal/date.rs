//! `Temporal.PlainDate`

use super::options::Units;
use super::*;
use opon_temporal::calendar::{Kind as FieldsKind, key};
use opon_temporal::duration::Duration as Span;
use opon_temporal::format::{self, Show};
use opon_temporal::relative::date_difference;
use opon_temporal::round::Unit;
use opon_temporal::zone::Disambiguation;

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<PlainDate>(rt, temporal, 3, constructor);
    rt.define_methods(ctor, &[("from", 1, from), ("compare", 2, compare)]);
    getters::define_date::<PlainDate>(rt, proto);
    define_pairs(rt, proto, add, difference);
    rt.define_methods(
        proto,
        &[
            ("toPlainYearMonth", 0, to_year_month),
            ("toPlainMonthDay", 0, to_month_day),
            ("with", 1, with),
            ("withCalendar", 1, with_calendar),
            ("equals", 1, equals),
            ("toPlainDateTime", 0, to_date_time),
            ("toZonedDateTime", 1, to_zoned_date_time),
            ("toString", 0, to_string),
            ("toLocaleString", 0, locale_string::<PlainDate>(to_json)),
            ("toJSON", 0, to_json),
        ],
    );
}

pub(super) fn new(rt: &mut Runtime, date: IsoDate, calendar: Calendar) -> Result {
    let date = rt.temporal(date.check_limits())?;
    Ok(rt.new_temporal(PlainDate { date, calendar }))
}

/// Year, month and day, as the constructors take them.
pub(super) fn iso_date(rt: &mut Runtime, [year, month, day]: [f64; 3]) -> Result<IsoDate> {
    match IsoDate::from_numbers(year, month, day) {
        Some(date) => Ok(date),
        None => rt.throw_range("Invalid ISO date"),
    }
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.PlainDate")?;
    let mut fields = [0.0; 3];
    for (i, field) in fields.iter_mut().enumerate() {
        *field = rt.to_integer_with_truncation(args.get(i))?;
    }
    let calendar = rt.to_calendar_argument(args.get(3))?;
    let date = iso_date(rt, fields)?;
    let date = rt.temporal(date.check_limits())?;
    rt.construct_temporal(args, PlainDate { date, calendar })
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let date = rt.to_plain_date(args.get(0), args.get(1))?;
    Ok(rt.new_temporal(date))
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let one = rt.to_plain_date(args.get(0), Value::UNDEFINED)?;
    let two = rt.to_plain_date(args.get(1), Value::UNDEFINED)?;
    compare_result(one.date.cmp(&two.date))
}

fn to_year_month(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDate>(rt, args)?;
    let result = rt.year_month_of(this.date, this.calendar)?;
    Ok(rt.new_temporal(result))
}

fn to_month_day(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDate>(rt, args)?;
    let result = rt.month_day_of(this.date, this.calendar)?;
    Ok(rt.new_temporal(result))
}

/// `AddDurationToDate`
fn add(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDate { date, calendar } = *this::<PlainDate>(rt, args)?;
    let mut duration = rt.to_duration(args.get(0))?;
    if args.magic() == NEGATE {
        duration = duration.negated();
    }
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let date = rt.temporal(calendar.add(date, duration.to_date_duration(), overflow))?;
    new(rt, date, calendar)
}

/// `DifferenceTemporalPlainDate`
fn difference(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDate>(rt, args)?;
    let other = rt.to_plain_date(args.get(0), Value::UNDEFINED)?;
    check_calendars(rt, this.calendar, other.calendar)?;
    let options = rt.temporal_options(args.get(1))?;
    let is_since = args.magic() == NEGATE;
    let r = rt.difference_settings(is_since, options, Units::Date, &[], Unit::Day, Unit::Day)?;
    let result = date_difference(this.date, other.date, this.calendar, r)
        .and_then(|d| Span::from_internal(d, Unit::Day));
    let result = rt.temporal(result)?;
    Ok(duration::new(
        rt,
        if is_since { result.negated() } else { result },
    ))
}

/// Differences need one calendar.
pub(super) fn check_calendars(rt: &mut Runtime, one: Calendar, two: Calendar) -> Result<()> {
    if one != two {
        let message = format!("Calendars must be the same: {} and {}", one.id(), two.id());
        return rt.throw_range(&message);
    }
    Ok(())
}

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDate { date, calendar } = *this::<PlainDate>(rt, args)?;
    let changes = rt.partial_object(args.get(0))?;
    let fields = calendar.fields(date, FieldsKind::Date);
    let changes = rt.calendar_fields(calendar, changes, key::DATE, None)?;
    let fields = fields.merge(changes, calendar);
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let date = rt.temporal(calendar.date_from_fields(&fields, overflow))?;
    new(rt, date, calendar)
}

fn with_calendar(rt: &mut Runtime, args: &Args) -> Result {
    let date = this::<PlainDate>(rt, args)?.date;
    let calendar = rt.to_calendar(args.get(0))?;
    new(rt, date, calendar)
}

fn equals(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDate>(rt, args)?;
    let other = rt.to_plain_date(args.get(0), Value::UNDEFINED)?;
    Ok((this.date == other.date && this.calendar == other.calendar).into())
}

fn to_date_time(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDate { date, calendar } = *this::<PlainDate>(rt, args)?;
    let time = time::or_midnight(rt, args.get(0))?;
    date_time::new(rt, date.at(time), calendar)
}

fn to_zoned_date_time(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDate { date, calendar } = *this::<PlainDate>(rt, args)?;
    let item = args.get(0);
    let mut zone = Value::UNDEFINED;
    if let Some(o) = item.as_object() {
        zone = rt.get(o, rt.temporal.key(Name::TimeZone))?;
    }
    if zone.is_undefined() {
        let zone = rt.to_time_zone(item)?;
        return zoned_at(rt, date, Value::UNDEFINED, zone, calendar);
    }
    let zone = rt.to_time_zone(zone)?;
    let o = item.as_object().expect("has a property");
    let time = rt.get(o, rt.temporal.key(Name::PlainTime))?;
    zoned_at(rt, date, time, zone, calendar)
}

/// A date at some time, or at the start of the day.
fn zoned_at(
    rt: &mut Runtime,
    date: IsoDate,
    time: Value,
    zone: TimeZone,
    calendar: Calendar,
) -> Result {
    let ns = if time.is_undefined() {
        zone.start_of_day(date)
    } else {
        let time = rt.to_plain_time(time, Value::UNDEFINED)?;
        let at = rt.temporal(date.at(time).check_limits())?;
        zone.epoch_ns(at, Disambiguation::Compatible)
    };
    let ns = EpochNs::new(rt.temporal(ns)?);
    Ok(rt.new_temporal(ZonedDateTime { ns, zone, calendar }))
}

fn text(rt: &mut Runtime, this: PlainDate, show: Show) -> Result {
    let mut out = String::with_capacity(32);
    format::date(&mut out, this.date);
    format::calendar(&mut out, this.calendar, show);
    Ok(rt.string_value(&out))
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDate>(rt, args)?;
    let options = rt.temporal_options(args.get(0))?;
    let show = rt.show_calendar_option(options)?;
    text(rt, this, show)
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDate>(rt, args)?;
    text(rt, this, Show::Auto)
}
