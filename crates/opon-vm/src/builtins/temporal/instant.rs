//! `Temporal.Instant`

use super::options::Seconds;
use super::*;
use opon_temporal::duration::Duration as Span;
use opon_temporal::format::{self, Precision};
use opon_temporal::iso::check_epoch_ns;
use opon_temporal::relative::{add_instant, instant_difference};
use opon_temporal::round::{RoundingMode, Unit, round_as_if_positive, validate_increment};

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<Instant>(rt, temporal, 1, constructor);
    rt.define_methods(
        ctor,
        &[
            ("from", 1, from),
            ("fromEpochMilliseconds", 1, from_epoch_milliseconds),
            ("fromEpochNanoseconds", 1, from_epoch_nanoseconds),
            ("compare", 2, compare),
        ],
    );
    rt.define_getter(proto, "epochMilliseconds", epoch_milliseconds);
    rt.define_getter(proto, "epochNanoseconds", epoch_nanoseconds);
    define_pairs(rt, proto, add, difference);
    rt.define_methods(
        proto,
        &[
            ("round", 1, round),
            ("equals", 1, equals),
            ("toString", 0, to_string),
            ("toLocaleString", 0, locale_string::<Instant>(to_json)),
            ("toJSON", 0, to_json),
            ("toZonedDateTimeISO", 1, to_zoned_date_time),
        ],
    );
}

fn new(rt: &mut Runtime, ns: opon_temporal::Result<i128>) -> Result {
    let ns = EpochNs::new(rt.temporal(ns)?);
    Ok(rt.new_temporal(Instant { ns }))
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.Instant")?;
    let ns = EpochNs::new(rt.to_epoch_ns(args.get(0))?);
    rt.construct_temporal(args, Instant { ns })
}

/// `Date.prototype.toTemporalInstant`
pub(super) fn from_date(rt: &mut Runtime, args: &Args) -> Result {
    let date = args
        .this
        .as_object()
        .and_then(|o| o.data::<crate::builtins::date::DateData>());
    let Some(date) = date else {
        return rt.throw_type("this is not a Date object.");
    };
    from_milliseconds(rt, date.time)
}

fn from_milliseconds(rt: &mut Runtime, ms: f64) -> Result {
    // `NumberToBigInt` refuses what is no integer.
    if !ms.is_finite() || ms.trunc() != ms {
        return rt.throw_range(
            "The number cannot be converted to an instant because it is not an integer",
        );
    }
    // Larger numbers would overflow, and are out of range.
    let ms = ms.clamp(-1e20, 1e20) as i128;
    new(rt, check_epoch_ns(ms * 1_000_000))
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let ns = rt.to_instant(args.get(0))?;
    new(rt, Ok(ns))
}

fn from_epoch_milliseconds(rt: &mut Runtime, args: &Args) -> Result {
    let ms = rt.to_number(args.get(0))?;
    from_milliseconds(rt, ms)
}

fn from_epoch_nanoseconds(rt: &mut Runtime, args: &Args) -> Result {
    let ns = rt.to_epoch_ns(args.get(0))?;
    new(rt, Ok(ns))
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let one = rt.to_instant(args.get(0))?;
    let two = rt.to_instant(args.get(1))?;
    compare_result(one.cmp(&two))
}

fn epoch_milliseconds(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    Ok(Value::number(ns.div_euclid(1_000_000) as f64))
}

fn epoch_nanoseconds(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    Ok(new_bigint(rt, ns))
}

/// `AddDurationToInstant`
fn add(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    let duration = rt.to_duration(args.get(0))?;
    if duration.largest_unit().is_date() {
        return rt.throw_range("Only hours and smaller units can be added to an instant");
    }
    let time = duration.to_internal_with_24_hour_days().time;
    new(
        rt,
        add_instant(ns, if args.magic() == NEGATE { -time } else { time }),
    )
}

/// `DifferenceTemporalInstant`
fn difference(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    let other = rt.to_instant(args.get(0))?;
    let options = rt.temporal_options(args.get(1))?;
    let is_since = args.magic() == NEGATE;
    let (smallest, largest) = (Unit::Nanosecond, Unit::Second);
    let units = super::options::Units::Time;
    let r = rt.difference_settings(is_since, options, units, &[], smallest, largest)?;
    let result = instant_difference(ns, other, r).and_then(|d| Span::from_internal(d, r.largest));
    let result = rt.temporal(result)?;
    Ok(duration::new(
        rt,
        if is_since { result.negated() } else { result },
    ))
}

fn round(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    let options = rt.required_options(args.get(0), Name::SmallestUnit)?;
    let (increment, mode, unit) = rt.round_options(options)?;
    if unit == Unit::Day {
        return rt.throw_range("An instant cannot be rounded to days");
    }
    rt.temporal(validate_increment(
        increment,
        Unit::Day.ns() / unit.ns(),
        true,
    ))?;
    let step = increment as i128 * unit.ns() as i128;
    new(rt, Ok(round_as_if_positive(ns, step, mode)))
}

fn equals(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    Ok((rt.to_instant(args.get(0))? == ns).into())
}

/// `TemporalInstantToString`
fn text(ns: i128, zone: Option<&TimeZone>, precision: Precision) -> String {
    let mut out = String::with_capacity(40);
    let at = zone.map_or_else(|| IsoDateTime::from_epoch_ns(ns), |zone| zone.date_time(ns));
    format::date_time(&mut out, at, precision);
    match zone {
        Some(zone) => out.push_str(&format::offset_rounded(zone.offset_ns(ns))),
        None => out.push('Z'),
    }
    out
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    let options = rt.temporal_options(args.get(0))?;
    let digits = rt.digits_option(options)?;
    let mode = rt.rounding_mode_option(options, RoundingMode::Trunc)?;
    let smallest = rt.unit_option(options, Name::SmallestUnit)?;
    let zone = rt.option(options, Name::TimeZone)?;
    let Seconds {
        precision,
        unit,
        increment,
    } = rt.seconds_to_show(smallest, digits)?;
    let zone = if zone.is_undefined() {
        None
    } else {
        Some(rt.to_time_zone(zone)?)
    };
    let ns = round_as_if_positive(ns, increment as i128 * unit.ns() as i128, mode);
    Ok(rt.string_value(&text(ns, zone.as_ref(), precision)))
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns.get();
    Ok(rt.string_value(&text(ns, None, Precision::Auto)))
}

fn to_zoned_date_time(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<Instant>(rt, args)?.ns;
    let zone = rt.to_time_zone(args.get(0))?;
    Ok(rt.new_temporal(ZonedDateTime {
        ns,
        zone,
        calendar: Calendar::Iso,
    }))
}
