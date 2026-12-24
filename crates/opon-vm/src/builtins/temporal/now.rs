//! `Temporal.Now`

use super::*;

pub(super) fn init(rt: &mut Runtime, temporal: Object) {
    let now = rt.new_object();
    rt.define_tag(now, "Temporal.Now");
    rt.define_methods(
        now,
        &[
            ("timeZoneId", 0, time_zone_id),
            ("instant", 0, instant),
            ("plainDateTimeISO", 0, plain_date_time),
            ("zonedDateTimeISO", 0, zoned_date_time),
            ("plainDateISO", 0, plain_date),
            ("plainTimeISO", 0, plain_time),
        ],
    );
    rt.define_builtin(temporal, "Now", now.into(), attr::HIDDEN);
}

/// `SystemUTCEpochNanoseconds`
fn now() -> i128 {
    let ns = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => since.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    };
    ns.clamp(
        -opon_temporal::iso::MAX_INSTANT,
        opon_temporal::iso::MAX_INSTANT,
    )
}

/// The zone of the argument, or that of the system.
fn zone(rt: &mut Runtime, args: &Args) -> Result<TimeZone> {
    if args.get(0).is_undefined() {
        return Ok(TimeZone::Named(rt.time_zones.local_primary()));
    }
    rt.to_time_zone(args.get(0))
}

fn time_zone_id(rt: &mut Runtime, _: &Args) -> Result {
    let zone = rt.time_zones.local_primary();
    Ok(rt.string_value(zone.name()))
}

fn instant(rt: &mut Runtime, _: &Args) -> Result {
    Ok(rt.new_temporal(Instant {
        ns: EpochNs::new(now()),
    }))
}

fn zoned_date_time(rt: &mut Runtime, args: &Args) -> Result {
    let zone = zone(rt, args)?;
    let ns = EpochNs::new(now());
    Ok(rt.new_temporal(ZonedDateTime {
        ns,
        zone,
        calendar: Calendar::Iso,
    }))
}

fn plain_date_time(rt: &mut Runtime, args: &Args) -> Result {
    let at = zone(rt, args)?.date_time(now());
    Ok(rt.new_temporal(PlainDateTime {
        at,
        calendar: Calendar::Iso,
    }))
}

fn plain_date(rt: &mut Runtime, args: &Args) -> Result {
    let date = zone(rt, args)?.date_time(now()).date;
    Ok(rt.new_temporal(PlainDate {
        date,
        calendar: Calendar::Iso,
    }))
}

fn plain_time(rt: &mut Runtime, args: &Args) -> Result {
    let time = zone(rt, args)?.date_time(now()).time;
    Ok(rt.new_temporal(PlainTime { time }))
}
