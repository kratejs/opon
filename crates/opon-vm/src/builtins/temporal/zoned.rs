//! `Temporal.ZonedDateTime`

use super::options::{Seconds, Units};
use super::*;
use opon_temporal::calendar::{Kind as FieldsKind, key};
use opon_temporal::duration::{Duration as Span, total_time};
use opon_temporal::format::{self, Precision, Show};
use opon_temporal::relative::{add_zoned, zoned_date_time_difference};
use opon_temporal::round::{RoundingMode, Unit, round_as_if_positive, round_to_increment};
use opon_temporal::zone::{Disambiguation, OffsetBehaviour, OffsetOption};

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let (ctor, proto) = define_class::<ZonedDateTime>(rt, temporal, 2, constructor);
    rt.define_methods(ctor, &[("from", 1, from), ("compare", 2, compare)]);
    getters::define_date::<ZonedDateTime>(rt, proto);
    getters::define_time::<ZonedDateTime>(rt, proto);
    let getters: [(&str, NativeFn); 6] = [
        ("timeZoneId", time_zone_id),
        ("epochMilliseconds", epoch_milliseconds),
        ("epochNanoseconds", epoch_nanoseconds),
        ("hoursInDay", hours_in_day),
        ("offsetNanoseconds", offset_nanoseconds),
        ("offset", offset),
    ];
    for (name, get) in getters {
        rt.define_getter(proto, name, get);
    }
    define_pairs(rt, proto, add, difference);
    rt.define_methods(
        proto,
        &[
            ("with", 1, with),
            ("withPlainTime", 0, with_plain_time),
            ("withTimeZone", 1, with_time_zone),
            ("withCalendar", 1, with_calendar),
            ("round", 1, round),
            ("equals", 1, equals),
            ("toString", 0, to_string),
            ("toLocaleString", 0, locale_string::<ZonedDateTime>(to_json)),
            ("toJSON", 0, to_json),
            ("startOfDay", 0, start_of_day),
            ("getTimeZoneTransition", 1, get_time_zone_transition),
            ("toInstant", 0, to_instant),
            ("toPlainDate", 0, to_plain_date),
            ("toPlainTime", 0, to_plain_time),
            ("toPlainDateTime", 0, to_plain_date_time),
        ],
    );
}

/// An object with another instant than `this`.
fn with_ns(rt: &mut Runtime, this: ZonedDateTime, ns: opon_temporal::Result<i128>) -> Result {
    let ns = EpochNs::new(rt.temporal(ns)?);
    Ok(rt.new_temporal(ZonedDateTime { ns, ..this }))
}

/// A copy of what `this` is, for use across calls into user code.
fn receiver(rt: &mut Runtime, args: &Args) -> Result<ZonedDateTime> {
    Ok((*this::<ZonedDateTime>(rt, args)?).clone())
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Temporal.ZonedDateTime")?;
    let ns = EpochNs::new(rt.to_epoch_ns(args.get(0))?);
    let zone = rt.to_time_zone_argument(args.get(1))?;
    let calendar = rt.to_calendar_argument(args.get(2))?;
    rt.construct_temporal(args, ZonedDateTime { ns, zone, calendar })
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let result = rt.to_zoned(args.get(0), args.get(1))?;
    Ok(rt.new_temporal(result))
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let one = rt.to_zoned(args.get(0), Value::UNDEFINED)?.ns.get();
    let two = rt.to_zoned(args.get(1), Value::UNDEFINED)?.ns.get();
    compare_result(one.cmp(&two))
}

// --- Getters -------------------------------------------------------------------------

fn time_zone_id(rt: &mut Runtime, args: &Args) -> Result {
    let id = this::<ZonedDateTime>(rt, args)?.zone.id();
    Ok(rt.string_value(&id))
}

fn epoch_milliseconds(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<ZonedDateTime>(rt, args)?.ns.get();
    Ok(Value::number(ns.div_euclid(1_000_000) as f64))
}

fn epoch_nanoseconds(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<ZonedDateTime>(rt, args)?.ns.get();
    Ok(new_bigint(rt, ns))
}

/// The instants at which the day of a date starts and ends.
fn day(zone: &TimeZone, date: IsoDate) -> opon_temporal::Result<(i128, i128)> {
    Ok((
        zone.start_of_day(date)?,
        zone.start_of_day(date.add_days(1)?)?,
    ))
}

fn hours_in_day(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let (start, end) = rt.temporal(day(&this.zone, this.at().date))?;
    Ok(Value::number(total_time(end - start, Unit::Hour)))
}

fn offset_ns(rt: &mut Runtime, args: &Args) -> Result<i64> {
    let this = this::<ZonedDateTime>(rt, args)?;
    Ok(this.zone.offset_ns(this.ns.get()))
}

fn offset_nanoseconds(rt: &mut Runtime, args: &Args) -> Result {
    Ok(Value::number(offset_ns(rt, args)? as f64))
}

fn offset(rt: &mut Runtime, args: &Args) -> Result {
    let text = format::offset(offset_ns(rt, args)?);
    Ok(rt.string_value(&text))
}

// --- Arithmetic ----------------------------------------------------------------------

/// `AddDurationToZonedDateTime`
fn add(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let mut duration = rt.to_duration(args.get(0))?;
    if args.magic() == NEGATE {
        duration = duration.negated();
    }
    let options = rt.temporal_options(args.get(1))?;
    let overflow = rt.overflow_option(options)?;
    let duration = duration.to_internal();
    let ns = add_zoned(this.ns.get(), &this.zone, this.calendar, duration, overflow);
    with_ns(rt, this, ns)
}

/// `DifferenceTemporalZonedDateTime`
fn difference(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let other = rt.to_zoned(args.get(0), Value::UNDEFINED)?;
    date::check_calendars(rt, this.calendar, other.calendar)?;
    let options = rt.temporal_options(args.get(1))?;
    let is_since = args.magic() == NEGATE;
    let (smallest, largest) = (Unit::Nanosecond, Unit::Hour);
    let r = rt.difference_settings(is_since, options, Units::DateTime, &[], smallest, largest)?;
    // Days may differ in length between two zones.
    if r.largest.is_date() && !rt.time_zone_equals(&this.zone, &other.zone) {
        return rt.throw_range("Time zones must be the same for a difference in days or more");
    }
    let (one, two) = (this.ns.get(), other.ns.get());
    let result = zoned_date_time_difference(one, two, &this.zone, this.calendar, r)
        .and_then(|d| Span::from_internal(d, r.largest.max(Unit::Hour)));
    let result = rt.temporal(result)?;
    Ok(duration::new(
        rt,
        if is_since { result.negated() } else { result },
    ))
}

fn round(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let options = rt.required_options(args.get(0), Name::SmallestUnit)?;
    let (increment, mode, unit) = rt.round_options_with_day(options)?;
    let ns = this.ns.get();
    if unit == Unit::Nanosecond && increment == 1 {
        return with_ns(rt, this, Ok(ns));
    }
    let at = this.at();
    let result = if unit == Unit::Day {
        day(&this.zone, at.date)
            .map(|(start, end)| {
                // When clocks go back over midnight, the end of a day comes
                // after the next one has started. Take it as its last moment.
                let progress = ns.min(end - 1) - start;
                start + round_to_increment(progress, end - start, mode)
            })
            .and_then(opon_temporal::iso::check_epoch_ns)
    } else {
        at.round(increment, unit, mode).and_then(|at| {
            let offset = OffsetBehaviour::Option(this.zone.offset_ns(ns));
            let (compatible, prefer) = (Disambiguation::Compatible, OffsetOption::Prefer);
            this.zone
                .interpret(at.date, Some(at.time), offset, compatible, prefer, false)
        })
    };
    with_ns(rt, this, result)
}

fn equals(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let other = rt.to_zoned(args.get(0), Value::UNDEFINED)?;
    let equal = this.ns == other.ns
        && this.calendar == other.calendar
        && rt.time_zone_equals(&this.zone, &other.zone);
    Ok(equal.into())
}

// --- With other parts --------------------------------------------------------------------

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let changes = rt.partial_object(args.get(0))?;
    let (at, calendar) = (this.at(), this.calendar);
    let mut fields = calendar.fields(at.date, FieldsKind::Date);
    fields.time = at.time.fields().map(Some);
    let offset = this.zone.offset_ns(this.ns.get());
    let keys = key::DATE | key::TIME | key::OFFSET;
    let changes = rt.calendar_fields(calendar, changes, keys, None)?;
    let fields = fields.merge(changes, calendar);
    let options = rt.temporal_options(args.get(1))?;
    let disambiguation = rt.disambiguation_option(options)?;
    let option = rt.offset_option(options, OffsetOption::Prefer)?;
    let overflow = rt.overflow_option(options)?;
    let at = rt.date_time_of_fields(calendar, &fields, overflow)?;
    let behaviour = OffsetBehaviour::Option(fields.offset.unwrap_or(offset));
    let ns = this.zone.interpret(
        at.date,
        Some(at.time),
        behaviour,
        disambiguation,
        option,
        false,
    );
    with_ns(rt, this, ns)
}

fn with_plain_time(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let date = this.at().date;
    let ns = if args.get(0).is_undefined() {
        this.zone.start_of_day(date)
    } else {
        let time = rt.to_plain_time(args.get(0), Value::UNDEFINED)?;
        this.zone
            .epoch_ns(date.at(time), Disambiguation::Compatible)
    };
    with_ns(rt, this, ns)
}

fn with_time_zone(rt: &mut Runtime, args: &Args) -> Result {
    let ZonedDateTime { ns, calendar, .. } = receiver(rt, args)?;
    let zone = rt.to_time_zone(args.get(0))?;
    Ok(rt.new_temporal(ZonedDateTime { ns, zone, calendar }))
}

fn with_calendar(rt: &mut Runtime, args: &Args) -> Result {
    let ZonedDateTime { ns, zone, .. } = receiver(rt, args)?;
    let calendar = rt.to_calendar(args.get(0))?;
    Ok(rt.new_temporal(ZonedDateTime { ns, zone, calendar }))
}

fn start_of_day(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let ns = this.zone.start_of_day(this.at().date);
    with_ns(rt, this, ns)
}

fn get_time_zone_transition(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let options = rt.required_options(args.get(0), Name::Direction)?;
    let is_next = rt.direction_option(options)?;
    let ns = this.ns.get();
    let transition = if is_next {
        this.zone.next_transition(ns)
    } else {
        this.zone.previous_transition(ns)
    };
    match transition {
        Some(ns) => with_ns(rt, this, Ok(ns)),
        None => Ok(Value::NULL),
    }
}

// --- To others ---------------------------------------------------------------------------

fn to_instant(rt: &mut Runtime, args: &Args) -> Result {
    let ns = this::<ZonedDateTime>(rt, args)?.ns;
    Ok(rt.new_temporal(Instant { ns }))
}

fn to_plain_date(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    date::new(rt, this.at().date, this.calendar)
}

fn to_plain_time(rt: &mut Runtime, args: &Args) -> Result {
    let time = this::<ZonedDateTime>(rt, args)?.at().time;
    Ok(time::new(rt, time))
}

fn to_plain_date_time(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    date_time::new(rt, this.at(), this.calendar)
}

/// What a string shows.
struct Parts {
    precision: Precision,
    calendar: Show,
    time_zone: Show,
    offset: bool,
}

/// `TemporalZonedDateTimeToString`; `ns` is rounded.
fn text(rt: &mut Runtime, this: &ZonedDateTime, ns: i128, parts: Parts) -> Result {
    let mut out = String::with_capacity(64);
    format::date_time(&mut out, this.zone.date_time(ns), parts.precision);
    if parts.offset {
        out.push_str(&format::offset_rounded(this.zone.offset_ns(ns)));
    }
    format::time_zone(&mut out, &this.zone, parts.time_zone);
    format::calendar(&mut out, this.calendar, parts.calendar);
    Ok(rt.string_value(&out))
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let options = rt.temporal_options(args.get(0))?;
    let calendar = rt.show_calendar_option(options)?;
    let digits = rt.digits_option(options)?;
    let offset = rt.show_offset_option(options)?;
    let mode = rt.rounding_mode_option(options, RoundingMode::Trunc)?;
    let smallest = rt.unit_option(options, Name::SmallestUnit)?;
    let time_zone = rt.show_time_zone_option(options)?;
    let Seconds {
        precision,
        unit,
        increment,
    } = rt.seconds_to_show(smallest, digits)?;
    let ns = round_as_if_positive(this.ns.get(), increment as i128 * unit.ns() as i128, mode);
    text(
        rt,
        &this,
        ns,
        Parts {
            precision,
            calendar,
            time_zone,
            offset,
        },
    )
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let this = receiver(rt, args)?;
    let auto = Show::Auto;
    let parts = Parts {
        precision: Precision::Auto,
        calendar: auto,
        time_zone: auto,
        offset: true,
    };
    text(rt, &this, this.ns.get(), parts)
}
