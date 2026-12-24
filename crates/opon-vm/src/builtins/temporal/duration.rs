//! `Temporal.Duration`

use super::convert::RelativeTo;
use super::options::{Seconds, UnitOption, Units};
use super::*;
use opon_temporal::Overflow;
use opon_temporal::duration::{self as span, Duration as Span, Internal};
use opon_temporal::format::{self, Precision};
use opon_temporal::relative::{self, Rounding};
use opon_temporal::round::{RoundingMode, Unit, validate_increment};

/// The getters, in the order of the fields.
const FIELDS: [&str; 10] = [
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
];

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<Duration>(rt, temporal, 0, constructor);
    rt.define_methods(ctor, &[("from", 1, from), ("compare", 2, compare)]);
    for (i, name) in FIELDS.into_iter().enumerate() {
        let key = rt.key(name);
        rt.define_accessor(proto, key, Some(field), None, i as i32);
    }
    rt.define_getter(proto, "sign", sign);
    rt.define_getter(proto, "blank", blank);
    rt.define_method_fn(proto, "add", 1, add, 0);
    rt.define_method_fn(proto, "subtract", 1, add, NEGATE);
    rt.define_methods(
        proto,
        &[
            ("with", 1, with),
            ("negated", 0, negated),
            ("abs", 0, abs),
            ("round", 1, round),
            ("total", 1, total),
            ("toString", 0, to_string),
            ("toJSON", 0, to_json),
            ("toLocaleString", 0, locale_string::<Duration>(to_json)),
        ],
    );
}

pub(super) fn new(rt: &mut Runtime, value: Span) -> Value {
    rt.new_temporal(Duration { value })
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.Duration")?;
    let mut fields = [0.0; 10];
    for (i, field) in fields.iter_mut().enumerate() {
        let value = args.get(i);
        if !value.is_undefined() {
            *field = rt.to_integer_if_integral(value)?;
        }
    }
    let value = rt.temporal(Span::new(fields))?;
    rt.construct_temporal(args, Duration { value })
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let value = rt.to_duration(args.get(0))?;
    Ok(new(rt, value))
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let one = rt.to_duration(args.get(0))?;
    let two = rt.to_duration(args.get(1))?;
    let options = rt.temporal_options(args.get(2))?;
    let relative_to = rt.relative_to_option(options)?;
    if one == two {
        return Ok(Value::int(0));
    }
    let units = [one.largest_unit(), two.largest_unit()];
    let (d1, d2) = (one.to_internal(), two.to_internal());
    if let RelativeTo::Zoned(z) = &relative_to
        && units.iter().any(|u| u.is_date())
    {
        let end = |d| relative::add_zoned(z.ns.get(), &z.zone, z.calendar, d, Overflow::Constrain);
        let (end1, end2) = (rt.temporal(end(d1))?, rt.temporal(end(d2))?);
        return compare_result(end1.cmp(&end2));
    }
    let (mut days1, mut days2) = (d1.date.days, d2.date.days);
    if units.iter().any(|u| u.is_calendar()) {
        let RelativeTo::Date(start) = relative_to else {
            return rt.throw_range("relativeTo is required to compare years, months or weeks");
        };
        let days = |d: Internal| relative::days_from_date(d.date, start.date, start.calendar);
        days1 = rt.temporal(days(d1))?;
        days2 = rt.temporal(days(d2))?;
    }
    let order = relative::compare_with_days((d1.time, days1), (d2.time, days2));
    compare_result(rt.temporal(order)?)
}

fn field(rt: &mut Runtime, args: &Args) -> Result {
    let fields = this::<Duration>(rt, args)?.value.fields;
    Ok(Value::number(fields[args.magic() as usize]))
}

fn sign(rt: &mut Runtime, args: &Args) -> Result {
    Ok(Value::int(this::<Duration>(rt, args)?.value.sign()))
}

fn blank(rt: &mut Runtime, args: &Args) -> Result {
    Ok((this::<Duration>(rt, args)?.value.sign() == 0).into())
}

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let fields = this::<Duration>(rt, args)?.value.fields;
    let Some(changes) = args.get(0).as_object() else {
        return rt.throw_type("Argument must be an object");
    };
    let fields = rt.duration_fields(changes, fields)?;
    let value = rt.temporal(Span::new(fields))?;
    Ok(new(rt, value))
}

fn negated(rt: &mut Runtime, args: &Args) -> Result {
    let value = this::<Duration>(rt, args)?.value.negated();
    Ok(new(rt, value))
}

fn abs(rt: &mut Runtime, args: &Args) -> Result {
    let value = this::<Duration>(rt, args)?.value.abs();
    Ok(new(rt, value))
}

/// `AddDurations`
fn add(rt: &mut Runtime, args: &Args) -> Result {
    let one = this::<Duration>(rt, args)?.value;
    let mut two = rt.to_duration(args.get(0))?;
    if args.magic() == NEGATE {
        two = two.negated();
    }
    let value = rt.temporal(one.add(&two))?;
    Ok(new(rt, value))
}

fn round(rt: &mut Runtime, args: &Args) -> Result {
    let duration = this::<Duration>(rt, args)?.value;
    let options = rt.required_options(args.get(0), Name::SmallestUnit)?;
    let largest = rt.unit_option(options, Name::LargestUnit)?;
    let relative_to = rt.relative_to_option(options)?;
    let increment = rt.rounding_increment_option(options)?;
    let mode = rt.rounding_mode_option(options, RoundingMode::HalfExpand)?;
    let smallest = rt.unit_option(options, Name::SmallestUnit)?;
    let smallest = rt.validate_unit(smallest, Units::DateTime)?;
    if smallest.is_none() && largest == UnitOption::Unset {
        return rt.throw_range("largestUnit or smallestUnit is required");
    }
    let smallest = smallest.unwrap_or(Unit::Nanosecond);
    let largest = match largest {
        UnitOption::Is(unit) => unit,
        _ => duration.largest_unit().larger(smallest),
    };
    if largest > smallest {
        return rt.throw_range("smallestUnit must be smaller than largestUnit");
    }
    if let Some(maximum) = smallest.max_increment() {
        rt.temporal(validate_increment(increment, maximum, false))?;
    }
    if increment > 1 && largest != smallest && smallest.is_date() {
        return rt.throw_range("Days and larger units with an increment cannot be balanced");
    }
    let r = Rounding {
        largest,
        smallest,
        increment,
        mode,
    };
    let result = match &relative_to {
        RelativeTo::None => duration.round(largest, increment, smallest, mode),
        RelativeTo::Zoned(z) => round_from_zoned(&duration, z, r),
        RelativeTo::Date(start) => {
            let duration = duration.to_internal_with_24_hour_days();
            relative::round_from_date(duration, start.date, start.calendar, r)
                .and_then(|d| Span::from_internal(d, largest))
        }
    };
    let value = rt.temporal(result)?;
    Ok(new(rt, value))
}

fn round_from_zoned(
    duration: &Span,
    z: &ZonedDateTime,
    r: Rounding,
) -> opon_temporal::Result<Span> {
    let (start, duration) = (z.ns.get(), duration.to_internal());
    let end = relative::add_zoned(start, &z.zone, z.calendar, duration, Overflow::Constrain)?;
    let d = relative::zoned_date_time_difference(start, end, &z.zone, z.calendar, r)?;
    // The time is less than a day, which may have more than 24 hours.
    Span::from_internal(d, r.largest.max(Unit::Hour))
}

fn total(rt: &mut Runtime, args: &Args) -> Result {
    let duration = this::<Duration>(rt, args)?.value;
    let options = rt.required_options(args.get(0), Name::Unit)?;
    let relative_to = rt.relative_to_option(options)?;
    let unit = rt.unit_option(options, Name::Unit)?;
    let unit = rt.required_unit(unit, Units::DateTime)?;
    let with_days = duration.to_internal_with_24_hour_days();
    let result = match &relative_to {
        RelativeTo::None => {
            if unit.is_calendar() || duration.largest_unit().is_calendar() {
                return rt.throw_range("relativeTo is required for years, months or weeks");
            }
            Ok(span::total_time(with_days.time, unit))
        }
        RelativeTo::Zoned(z) => {
            let (start, duration) = (z.ns.get(), duration.to_internal());
            relative::add_zoned(start, &z.zone, z.calendar, duration, Overflow::Constrain).and_then(
                |end| relative::zoned_date_time_total(start, end, &z.zone, z.calendar, unit),
            )
        }
        RelativeTo::Date(start) => {
            relative::total_from_date(with_days, start.date, start.calendar, unit)
        }
    };
    Ok(Value::number(rt.temporal(result)?))
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let duration = this::<Duration>(rt, args)?.value;
    let options = rt.temporal_options(args.get(0))?;
    let digits = rt.digits_option(options)?;
    let mode = rt.rounding_mode_option(options, RoundingMode::Trunc)?;
    let smallest = rt.unit_option(options, Name::SmallestUnit)?;
    if smallest == UnitOption::Is(Unit::Minute) {
        return rt.throw_range("smallestUnit cannot be \"minute\"");
    }
    let Seconds {
        precision,
        unit,
        increment,
    } = rt.seconds_to_show(smallest, digits)?;
    let mut value = duration;
    if unit != Unit::Nanosecond || increment != 1 {
        let internal = duration.to_internal();
        let rounded = span::round_time(internal.time, increment, unit, mode).and_then(|time| {
            let largest = duration.largest_unit().larger(Unit::Second);
            Span::from_internal(Internal { time, ..internal }, largest)
        });
        value = rt.temporal(rounded)?;
    }
    Ok(rt.string_value(&format::duration(&value, precision)))
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let duration = this::<Duration>(rt, args)?.value;
    Ok(rt.string_value(&format::duration(&duration, Precision::Auto)))
}
