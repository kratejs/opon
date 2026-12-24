//! `Temporal.PlainDateTime`

use super::options::{Seconds, Units};
use super::*;
use opon_temporal::Overflow;
use opon_temporal::calendar::{Kind as FieldsKind, key};
use opon_temporal::duration::Duration as Span;
use opon_temporal::format::{self, Precision, Show};
use opon_temporal::relative::date_time_difference;
use opon_temporal::round::{RoundingMode, Unit};

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<PlainDateTime>(rt, temporal, 3, constructor);
    rt.define_methods(ctor, &[("from", 1, from), ("compare", 2, compare)]);
    getters::define_date::<PlainDateTime>(rt, proto);
    getters::define_time::<PlainDateTime>(rt, proto);
    define_pairs(rt, proto, add, difference);
    rt.define_methods(
        proto,
        &[
            ("with", 1, with),
            ("withPlainTime", 0, with_plain_time),
            ("withCalendar", 1, with_calendar),
            ("round", 1, round),
            ("equals", 1, equals),
            ("toString", 0, to_string),
            ("toLocaleString", 0, locale_string::<PlainDateTime>(to_json)),
            ("toJSON", 0, to_json),
            ("toZonedDateTime", 1, to_zoned_date_time),
            ("toPlainDate", 0, to_plain_date),
            ("toPlainTime", 0, to_plain_time),
        ],
    );
}

pub(super) fn new(rt: &mut Runtime, at: IsoDateTime, calendar: Calendar) -> Result {
    let at = rt.temporal(at.check_limits())?;
    Ok(rt.new_temporal(PlainDateTime { at, calendar }))
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.PlainDateTime")?;
    let mut fields = [0.0; 3];
    for (i, field) in fields.iter_mut().enumerate() {
        *field = rt.to_integer_with_truncation(args.get(i))?;
    }
    let time = time::time_arguments(rt, args, 3)?;
    let calendar = rt.to_calendar_argument(args.get(9))?;
    let date = date::iso_date(rt, fields)?;
    let time = rt.temporal(Time::regulate(time, Overflow::Reject))?;
    let at = rt.temporal(date.at(time).check_limits())?;
    rt.construct_temporal(args, PlainDateTime { at, calendar })
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let result = rt.to_plain_date_time(args.get(0), args.get(1))?;
    Ok(rt.new_temporal(result))
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let one = rt.to_plain_date_time(args.get(0), Value::UNDEFINED)?;
    let two = rt.to_plain_date_time(args.get(1), Value::UNDEFINED)?;
    compare_result(one.at.cmp(&two.at))
}

/// `AddDurationToDateTime`
fn add(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    let mut duration = rt.to_duration(args.get(0))?;
    if args.magic() == NEGATE {
        duration = duration.negated();
    }
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let duration = duration.to_internal_with_24_hour_days();
    let (days, time) = at.time.plus(duration.time);
    let date = duration
        .date
        .with_days(days)
        .and_then(|d| calendar.add(at.date, d, overflow));
    let date = rt.temporal(date)?;
    new(rt, date.at(time), calendar)
}

/// `DifferenceTemporalPlainDateTime`
fn difference(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDateTime>(rt, args)?;
    let other = rt.to_plain_date_time(args.get(0), Value::UNDEFINED)?;
    date::check_calendars(rt, this.calendar, other.calendar)?;
    let options = rt.temporal_options(args.get(1))?;
    let is_since = args.magic() == NEGATE;
    let (smallest, largest) = (Unit::Nanosecond, Unit::Day);
    let r = rt.difference_settings(is_since, options, Units::DateTime, &[], smallest, largest)?;
    let result = date_time_difference(this.at, other.at, this.calendar, r)
        .and_then(|d| Span::from_internal(d, r.largest));
    let result = rt.temporal(result)?;
    Ok(duration::new(
        rt,
        if is_since { result.negated() } else { result },
    ))
}

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    let changes = rt.partial_object(args.get(0))?;
    let mut fields = calendar.fields(at.date, FieldsKind::Date);
    fields.time = at.time.fields().map(Some);
    let changes = rt.calendar_fields(calendar, changes, key::DATE | key::TIME, None)?;
    let fields = fields.merge(changes, calendar);
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let at = rt.date_time_of_fields(calendar, &fields, overflow)?;
    new(rt, at, calendar)
}

fn with_plain_time(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    let time = time::or_midnight(rt, args.get(0))?;
    new(rt, at.date.at(time), calendar)
}

fn with_calendar(rt: &mut Runtime, args: &Args) -> Result {
    let at = this::<PlainDateTime>(rt, args)?.at;
    let calendar = rt.to_calendar(args.get(0))?;
    new(rt, at, calendar)
}

fn round(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    let options = rt.required_options(args.get(0), Name::SmallestUnit)?;
    let (increment, mode, unit) = rt.round_options_with_day(options)?;
    let at = rt.temporal(at.round(increment, unit, mode))?;
    new(rt, at, calendar)
}

fn equals(rt: &mut Runtime, args: &Args) -> Result {
    let this = *this::<PlainDateTime>(rt, args)?;
    let other = rt.to_plain_date_time(args.get(0), Value::UNDEFINED)?;
    Ok((this.at == other.at && this.calendar == other.calendar).into())
}

fn text(
    rt: &mut Runtime,
    at: IsoDateTime,
    calendar: Calendar,
    precision: Precision,
    show: Show,
) -> Result {
    let mut out = String::with_capacity(48);
    format::date_time(&mut out, at, precision);
    format::calendar(&mut out, calendar, show);
    Ok(rt.string_value(&out))
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    let options = rt.temporal_options(args.get(0))?;
    let show = rt.show_calendar_option(options)?;
    let digits = rt.digits_option(options)?;
    let mode = rt.rounding_mode_option(options, RoundingMode::Trunc)?;
    let smallest = rt.unit_option(options, Name::SmallestUnit)?;
    let Seconds {
        precision,
        unit,
        increment,
    } = rt.seconds_to_show(smallest, digits)?;
    let at = at
        .round(increment, unit, mode)
        .and_then(IsoDateTime::check_limits);
    let at = rt.temporal(at)?;
    text(rt, at, calendar, precision, show)
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    text(rt, at, calendar, Precision::Auto, Show::Auto)
}

fn to_zoned_date_time(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    let zone = rt.to_time_zone(args.get(0))?;
    let options = rt.temporal_options(args.get(1))?;
    let disambiguation = rt.disambiguation_option(options)?;
    let ns = EpochNs::new(rt.temporal(zone.epoch_ns(at, disambiguation))?);
    Ok(rt.new_temporal(ZonedDateTime { ns, zone, calendar }))
}

fn to_plain_date(rt: &mut Runtime, args: &Args) -> Result {
    let PlainDateTime { at, calendar } = *this::<PlainDateTime>(rt, args)?;
    date::new(rt, at.date, calendar)
}

fn to_plain_time(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<PlainDateTime>(rt, args)?.at.time;
    Ok(time::new(rt, time))
}
