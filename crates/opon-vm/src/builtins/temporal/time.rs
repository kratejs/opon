//! `Temporal.PlainTime`

use super::options::{Seconds, Units};
use super::*;
use opon_temporal::Overflow;
use opon_temporal::calendar::key;
use opon_temporal::duration::Duration as Span;
use opon_temporal::format::{self, Precision};
use opon_temporal::relative::instant_difference;
use opon_temporal::round::{RoundingMode, Unit, validate_increment};

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<PlainTime>(rt, temporal, 0, constructor);
    rt.define_methods(ctor, &[("from", 1, from), ("compare", 2, compare)]);
    getters::define_time::<PlainTime>(rt, proto);
    define_pairs(rt, proto, add, difference);
    rt.define_methods(
        proto,
        &[
            ("with", 1, with),
            ("round", 1, round),
            ("equals", 1, equals),
            ("toString", 0, to_string),
            ("toLocaleString", 0, locale_string::<PlainTime>(to_json)),
            ("toJSON", 0, to_json),
        ],
    );
}

pub(super) fn new(rt: &mut Runtime, time: Time) -> Value {
    rt.new_temporal(PlainTime { time })
}

/// `ToTimeRecordOrMidnight`
pub(super) fn or_midnight(rt: &mut Runtime, value: Value) -> Result<Time> {
    if value.is_undefined() {
        return Ok(Time::MIDNIGHT);
    }
    rt.to_plain_time(value, Value::UNDEFINED)
}

/// Hour to nanosecond, as the constructors take them from argument `first`.
pub(super) fn time_arguments(rt: &mut Runtime, args: &Args, first: usize) -> Result<[f64; 6]> {
    let mut fields = [0.0; 6];
    for (i, field) in fields.iter_mut().enumerate() {
        let value = args.get(first + i);
        if !value.is_undefined() {
            *field = rt.to_integer_with_truncation(value)?;
        }
    }
    Ok(fields)
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.PlainTime")?;
    let fields = time_arguments(rt, args, 0)?;
    let time = rt.temporal(Time::regulate(fields, Overflow::Reject))?;
    rt.construct_temporal(args, PlainTime { time })
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let time = rt.to_plain_time(args.get(0), args.get(1))?;
    Ok(new(rt, time))
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let one = rt.to_plain_time(args.get(0), Value::UNDEFINED)?;
    let two = rt.to_plain_time(args.get(1), Value::UNDEFINED)?;
    compare_result(one.cmp(&two))
}

/// `AddDurationToTime`
fn add(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<PlainTime>(rt, args)?.time;
    let duration = rt
        .to_duration(args.get(0))?
        .to_internal_with_24_hour_days()
        .time;
    let (_, time) = time.plus(if args.magic() == NEGATE {
        -duration
    } else {
        duration
    });
    Ok(new(rt, time))
}

/// `DifferenceTemporalPlainTime`
fn difference(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<PlainTime>(rt, args)?.time;
    let other = rt.to_plain_time(args.get(0), Value::UNDEFINED)?;
    let options = rt.temporal_options(args.get(1))?;
    let is_since = args.magic() == NEGATE;
    let (smallest, largest) = (Unit::Nanosecond, Unit::Hour);
    let r = rt.difference_settings(is_since, options, Units::Time, &[], smallest, largest)?;
    let result = instant_difference(time.to_ns() as i128, other.to_ns() as i128, r)
        .and_then(|d| Span::from_internal(d, r.largest));
    let result = rt.temporal(result)?;
    Ok(duration::new(
        rt,
        if is_since { result.negated() } else { result },
    ))
}

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let mut fields = this::<PlainTime>(rt, args)?.time.fields();
    let changes = rt.partial_object(args.get(0))?;
    let changes = rt.calendar_fields(Calendar::Iso, changes, key::TIME, None)?;
    for (field, change) in fields.iter_mut().zip(changes.time) {
        *field = change.unwrap_or(*field);
    }
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let time = rt.temporal(Time::regulate(fields, overflow))?;
    Ok(new(rt, time))
}

fn round(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<PlainTime>(rt, args)?.time;
    let options = rt.required_options(args.get(0), Name::SmallestUnit)?;
    let (increment, mode, unit) = rt.round_options(options)?;
    let Some(maximum) = unit.max_increment() else {
        return rt.throw_range("A time cannot be rounded to days");
    };
    rt.temporal(validate_increment(increment, maximum, false))?;
    let (_, time) = time.round(increment, unit, mode);
    Ok(new(rt, time))
}

fn equals(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<PlainTime>(rt, args)?.time;
    Ok((rt.to_plain_time(args.get(0), Value::UNDEFINED)? == time).into())
}

fn text(rt: &mut Runtime, time: Time, precision: Precision) -> Result {
    let mut out = String::with_capacity(18);
    format::time(&mut out, time, precision);
    Ok(rt.string_value(&out))
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<PlainTime>(rt, args)?.time;
    let options = rt.temporal_options(args.get(0))?;
    let digits = rt.digits_option(options)?;
    let mode = rt.rounding_mode_option(options, RoundingMode::Trunc)?;
    let smallest = rt.unit_option(options, Name::SmallestUnit)?;
    let Seconds {
        precision,
        unit,
        increment,
    } = rt.seconds_to_show(smallest, digits)?;
    let (_, time) = time.round(increment, unit, mode);
    text(rt, time, precision)
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<PlainTime>(rt, args)?.time;
    text(rt, time, Precision::Auto)
}
