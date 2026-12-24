//! `Intl.DateTimeFormat`, and `toLocaleString` of `Date` and `Temporal`.

use super::options::{Allowed, ExtensionKey, Options, bound_function, supported_locales_of};
use super::{define_class, intl_class};
use crate::Args;
use crate::builtins::temporal;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_intl::date::{
    Components, DateFormat, Form, HourCycle, Moment, Options as Format, Ranges, Request,
};
use opon_intl::parts::Formatted;
use opon_intl::zone_names::{Style as ZoneStyle, TimeZone};
use opon_temporal::calendar::Calendar;
use opon_temporal::iso::{IsoDate, IsoDateTime, Time};
use opon_temporal::parse::{ZoneId, parse_zone_id};
use std::sync::Arc;

/// What decides how a formatter works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Key {
    data: String,
    system: String,
    calendar: Calendar,
    hours: HourCycle,
    request: Request,
    zone: String,
}

/// Which fields a format must have, and which it gets if it has none of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Defaults {
    /// Any fields; a date.
    Date,
    /// Any fields; a date and a time.
    All,
    /// Fields of dates; a date.
    OnlyDate,
    /// Fields of times; a time.
    OnlyTime,
    /// `All`, and the name of the time zone.
    Zoned,
}

/// What is formatted. Each has a format of its own, with the fields it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject {
    Legacy,
    Date,
    YearMonth,
    MonthDay,
    Time,
    DateTime,
    Instant,
}
const SUBJECTS: usize = 7;

/// A format, once it is known: `None` if it has no field the subject has.
type Slot = Option<Option<Arc<DateFormat>>>;

pub(super) struct DateTimeFormatData {
    locale: String,
    /// The locale with the data.
    data: String,
    system: String,
    calendar: Calendar,
    zone: TimeZone,
    zone_id: String,
    hours: HourCycle,
    /// The options as they were given, and what was made of them.
    given: Components,
    request: Request,
    defaults: Defaults,
    formats: [Slot; SUBJECTS],
    ranges: [Option<Arc<Ranges>>; SUBJECTS],
    /// The function that the getter `format` returns, once it was used.
    bound: Value,
}
intl_class!(
    DateTimeFormatData,
    "DateTimeFormat",
    IntlDateTimeFormatPrototype,
    bound
);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("resolvedOptions", 0, resolved_options),
        ("formatToParts", 1, format_to_parts),
        ("formatRange", 2, format_range),
        ("formatRangeToParts", 2, format_range_to_parts),
    ];
    let (ctor, proto) = define_class::<DateTimeFormatData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
    rt.define_getter(proto, "format", format_getter);
    rt.keep_intl_constructor(ctor, proto);
}

// --- Options -----------------------------------------------------------------------------------

const TEXTS: [&str; 3] = ["narrow", "short", "long"];
const NUMBERS: [&str; 2] = ["2-digit", "numeric"];
const MONTHS: [&str; 5] = ["2-digit", "numeric", "narrow", "short", "long"];
const ZONE_STYLES: [(&str, ZoneStyle); 6] = [
    ("short", ZoneStyle::Short),
    ("long", ZoneStyle::Long),
    ("shortOffset", ZoneStyle::ShortOffset),
    ("longOffset", ZoneStyle::LongOffset),
    ("shortGeneric", ZoneStyle::ShortGeneric),
    ("longGeneric", ZoneStyle::LongGeneric),
];
const STYLES: [&str; 4] = ["full", "long", "medium", "short"];

fn form_name(form: Form) -> &'static str {
    match form {
        Form::Numeric => "numeric",
        Form::TwoDigit => "2-digit",
        Form::Long => "long",
        Form::Short => "short",
        Form::Narrow => "narrow",
    }
}

fn form_option(
    rt: &mut Runtime,
    options: Options,
    name: &str,
    all: &[&'static str],
) -> Result<Option<Form>> {
    let forms = [
        Form::Numeric,
        Form::TwoDigit,
        Form::Long,
        Form::Short,
        Form::Narrow,
    ];
    let found = rt.intl_choice(options, name, all)?;
    Ok(found.and_then(|name| forms.into_iter().find(|&f| form_name(f) == name)))
}

fn components_option(rt: &mut Runtime, options: Options) -> Result<Components> {
    let weekday = form_option(rt, options, "weekday", &TEXTS)?;
    let era = form_option(rt, options, "era", &TEXTS)?;
    let year = form_option(rt, options, "year", &NUMBERS)?;
    let month = form_option(rt, options, "month", &MONTHS)?;
    let day = form_option(rt, options, "day", &NUMBERS)?;
    let day_period = form_option(rt, options, "dayPeriod", &TEXTS)?;
    let hour = form_option(rt, options, "hour", &NUMBERS)?;
    let minute = form_option(rt, options, "minute", &NUMBERS)?;
    let second = form_option(rt, options, "second", &NUMBERS)?;
    let fraction = rt.intl_option(options, "fractionalSecondDigits")?;
    let fraction = rt.intl_number(fraction, "fractionalSecondDigits", 1..=3)?;
    let zone = rt.intl_choice(options, "timeZoneName", &ZONE_STYLES.map(|s| s.0))?;
    Ok(Components {
        weekday,
        era,
        year,
        month,
        day,
        day_period,
        hour,
        minute,
        second,
        fraction: fraction.unwrap_or(0) as u8,
        zone: ZONE_STYLES.iter().find(|s| Some(s.0) == zone).map(|s| s.1),
    })
}

/// `GetDateTimeFormat`, but for the search for a pattern: the fields to show,
/// or `None` if none that were asked for are allowed.
fn fields_for(given: &Components, defaults: Defaults, subject: Subject) -> Option<Components> {
    let numeric = Some(Form::Numeric);
    let has_day = given.weekday.is_some() || given.day.is_some();
    let has_month = given.year.is_some() || given.month.is_some();
    let has_time = given.day_period.is_some()
        || given.hour.is_some()
        || given.minute.is_some()
        || given.second.is_some()
        || given.fraction != 0;
    let mut out = given.clone();
    let set_date = |out: &mut Components| {
        out.year = numeric;
        out.month = numeric;
        out.day = numeric;
    };
    let set_time = |out: &mut Components| {
        out.hour = numeric;
        out.minute = numeric;
        out.second = numeric;
    };
    if let Subject::Legacy | Subject::Instant = subject {
        // A plain `format(instant)` shows the time even if a `Date` would not.
        let defaults = match (subject, defaults) {
            (Subject::Instant, Defaults::Date) => Defaults::All,
            _ => defaults,
        };
        let has_required = match defaults {
            Defaults::OnlyDate => has_day || has_month,
            Defaults::OnlyTime => has_time,
            _ => has_day || has_month || has_time,
        };
        if has_required {
            return Some(out);
        }
        if defaults != Defaults::OnlyTime {
            set_date(&mut out);
        }
        if !matches!(defaults, Defaults::OnlyDate | Defaults::Date) {
            set_time(&mut out);
        }
        if defaults == Defaults::Zoned && out.zone.is_none() {
            out.zone = Some(ZoneStyle::Short);
        }
        return Some(out);
    }
    // Only what the subject has.
    let any = has_day || has_month || has_time;
    out.zone = None;
    if matches!(
        subject,
        Subject::Date | Subject::YearMonth | Subject::MonthDay
    ) {
        out = Components {
            fraction: 0,
            day_period: None,
            hour: None,
            minute: None,
            second: None,
            ..out
        };
    }
    match subject {
        Subject::YearMonth => {
            out.weekday = None;
            out.day = None;
        }
        Subject::MonthDay => {
            out.weekday = None;
            out.year = None;
            out.era = None;
        }
        Subject::Time => {
            out = Components {
                weekday: None,
                era: None,
                year: None,
                month: None,
                day: None,
                ..out
            };
        }
        _ => {}
    }
    let is_empty = Components {
        era: None,
        ..out.clone()
    } == Components::default();
    if !is_empty {
        return Some(out);
    }
    if any {
        return None;
    }
    match subject {
        Subject::Time => set_time(&mut out),
        Subject::YearMonth => {
            out.year = numeric;
            out.month = numeric;
        }
        Subject::MonthDay => {
            out.month = numeric;
            out.day = numeric;
        }
        _ => set_date(&mut out),
    }
    if subject == Subject::DateTime {
        set_time(&mut out);
    }
    Some(out)
}

/// The identifier of a zone, in its proper case, and the zone.
fn zone_option(rt: &mut Runtime, value: Value) -> Result<(String, TimeZone)> {
    let text = rt.to_string(value)?.to_rust_string();
    let found = match parse_zone_id(text.as_bytes()) {
        Some(ZoneId::Offset(minutes)) => {
            let id = opon_temporal::format::offset_minutes(minutes);
            Some((id, TimeZone::Offset(minutes as i32 * 60)))
        }
        Some(ZoneId::Name(name)) => {
            let zone = rt.time_zones.get(name);
            zone.map(|zone| (zone.name().to_owned(), TimeZone::Named(zone)))
        }
        None => None,
    };
    match found {
        Some(found) => Ok(found),
        None => rt.throw_range(&format!("Invalid time zone specified: {text}")),
    }
}

/// `CreateDateTimeFormat` without the object. `zone` is that of a
/// `Temporal.ZonedDateTime`.
fn create(
    rt: &mut Runtime,
    locales: Value,
    options: Value,
    defaults: Defaults,
    zone: Option<(String, TimeZone)>,
) -> Result<DateTimeFormatData> {
    let requested = rt.canonical_locales(locales)?;
    let options = rt.coerce_intl_options(options)?;
    rt.locale_matcher(options)?;
    let calendar = rt.intl_type_option(options, "calendar")?;
    let system = rt.intl_type_option(options, "numberingSystem")?;
    let hour12 = rt.intl_bool_option(options, "hour12")?;
    let hours = rt.intl_choice(options, "hourCycle", &["h11", "h12", "h23", "h24"])?;
    let hours = match hour12 {
        Some(_) => Some(String::new()),
        None => hours.map(str::to_owned),
    };
    let habits = rt.resolve_locale(&requested, Vec::new()).locale;
    let habits = rt.locale_habits(&habits);
    let resolved = rt.resolve_locale(
        &requested,
        vec![
            ExtensionKey {
                key: "ca",
                option: calendar,
                values: Allowed::Calendars(habits.calendar),
            },
            ExtensionKey {
                key: "nu",
                option: system,
                values: Allowed::Systems,
            },
            ExtensionKey {
                key: "hc",
                option: hours,
                values: Allowed::List(&["", "h11", "h12", "h23", "h24"]),
            },
        ],
    );
    let mut values = resolved.values.into_iter();
    let calendar = values.next().and_then(|c| Calendar::from_id(c.as_bytes()));
    let system = values.next().unwrap_or_default();
    let hours = values.next().unwrap_or_default();
    let hours = match hour12 {
        Some(true) => habits.half_day,
        Some(false) => "h23",
        None if hours.is_empty() => habits.hours,
        None => &hours,
    };
    let hours = HourCycle::from_name(hours).unwrap_or(HourCycle::H23);

    let given_zone = rt.intl_option(options, "timeZone")?;
    let (zone_id, zone) = match zone {
        Some(zone) => {
            if !given_zone.is_undefined() {
                return rt
                    .throw_type("Option timeZone is not allowed for a Temporal.ZonedDateTime");
            }
            zone
        }
        None if given_zone.is_undefined() => {
            let name = rt.time_zones.local_primary().name().to_owned();
            // `date_to_locale_string` looks for this very zone.
            (name, TimeZone::Named(rt.time_zones.local()))
        }
        None => zone_option(rt, given_zone)?,
    };
    let given = components_option(rt, options)?;
    rt.intl_choice(options, "formatMatcher", &["basic", "best fit"])?;
    let style = |name: Option<&str>| Some(STYLES.iter().position(|s| Some(*s) == name)? as u8);
    let date = style(rt.intl_choice(options, "dateStyle", &STYLES)?);
    let time = style(rt.intl_choice(options, "timeStyle", &STYLES)?);
    let request = if date.is_some() || time.is_some() {
        if given != Components::default() {
            return rt.throw_type(
                "Can't set explicit date-time components when dateStyle or timeStyle is used",
            );
        }
        if defaults == Defaults::OnlyDate && time.is_some() {
            return rt.throw_type("Invalid option : timeStyle");
        }
        if defaults == Defaults::OnlyTime && date.is_some() {
            return rt.throw_type("Invalid option : dateStyle");
        }
        Request::Styles(date, time)
    } else {
        Request::Components(fields_for(&given, defaults, Subject::Legacy).unwrap_or_default())
    };
    Ok(DateTimeFormatData {
        locale: resolved.locale,
        data: resolved.data,
        system,
        calendar: calendar.unwrap_or(Calendar::Gregory),
        zone,
        zone_id,
        hours,
        given,
        request,
        defaults,
        formats: Default::default(),
        ranges: Default::default(),
        bound: Value::UNDEFINED,
    })
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    let proto = rt.intl_prototype::<DateTimeFormatData>(args.new_target)?;
    let data = create(rt, args.get(0), args.get(1), Defaults::Date, None)?;
    let made = rt.new_native(Some(proto), data);
    rt.chain_intl::<DateTimeFormatData>(args, made)
}

// --- Formats -----------------------------------------------------------------------------------------

impl DateTimeFormatData {
    fn make(&self, rt: &mut Runtime, request: Request) -> Arc<DateFormat> {
        let key = Key {
            data: self.data.clone(),
            system: self.system.clone(),
            calendar: self.calendar,
            hours: self.hours,
            request,
            zone: self.zone_id.clone(),
        };
        let state = &mut rt.intl;
        if let Some(format) = state.dates.get(&key) {
            return format;
        }
        let options = Format {
            calendar: self.calendar,
            system: self.system.clone(),
            hours: self.hours,
            request: key.request.clone(),
            zone: self.zone.clone(),
        };
        let format = DateFormat::new(&mut state.store, &self.data, options);
        state.dates.add(key, format)
    }

    /// The format for a kind of value, or `None` if they have no field in
    /// common.
    fn format_for(&mut self, rt: &mut Runtime, subject: Subject) -> Option<Arc<DateFormat>> {
        if let Some(known) = &self.formats[subject as usize] {
            return known.clone();
        }
        let request = match (&self.request, subject) {
            (request, Subject::Legacy) => Some(request.clone()),
            (Request::Components(_), _) => {
                fields_for(&self.given, self.defaults, subject).map(Request::Components)
            }
            (request, Subject::Instant) => Some(request.clone()),
            (&Request::Styles(date, time), _) => {
                // `AdjustDateTimeStyleFormat`: leave out what it has not.
                let whole = self.format_for(rt, Subject::Legacy)?;
                let all = whole.components();
                let date = date.filter(|_| subject != Subject::Time);
                let time = time.filter(|_| matches!(subject, Subject::Time | Subject::DateTime));
                let is_whole = matches!(subject, Subject::Date | Subject::DateTime | Subject::Time)
                    && (all.zone.is_none() || time.is_none());
                match (date, time) {
                    (None, None) => None,
                    _ if is_whole => Some(Request::Styles(date, time)),
                    _ => {
                        let mut fields = Components { zone: None, ..all };
                        if subject == Subject::Time {
                            let time = Components {
                                era: None,
                                year: None,
                                month: None,
                                ..fields
                            };
                            fields = Components {
                                weekday: None,
                                day: None,
                                ..time
                            };
                        }
                        fields_for(&fields, self.defaults, subject).map(Request::Components)
                    }
                }
            }
        };
        let format = request.map(|request| self.make(rt, request));
        self.formats[subject as usize] = Some(format.clone());
        format
    }

    fn ranges_for(
        &mut self,
        rt: &mut Runtime,
        subject: Subject,
        format: &DateFormat,
    ) -> Arc<Ranges> {
        let slot = &mut self.ranges[subject as usize];
        slot.get_or_insert_with(|| Arc::new(Ranges::new(&mut rt.intl.store, format)))
            .clone()
    }
}

// --- Values ---------------------------------------------------------------------------------------------

/// `ToDateTimeFormattable`: an object of `Temporal`, or a number.
enum Formattable {
    Number(f64),
    Temporal(Object, Subject),
    Zoned,
}

fn to_formattable(rt: &mut Runtime, value: Value) -> Result<Formattable> {
    if let Some(o) = value.as_object() {
        let subject = if o.data::<temporal::PlainDate>().is_some() {
            Subject::Date
        } else if o.data::<temporal::PlainDateTime>().is_some() {
            Subject::DateTime
        } else if o.data::<temporal::PlainTime>().is_some() {
            Subject::Time
        } else if o.data::<temporal::PlainYearMonth>().is_some() {
            Subject::YearMonth
        } else if o.data::<temporal::PlainMonthDay>().is_some() {
            Subject::MonthDay
        } else if o.data::<temporal::Instant>().is_some() {
            Subject::Instant
        } else if o.data::<temporal::ZonedDateTime>().is_some() {
            return Ok(Formattable::Zoned);
        } else {
            return Ok(Formattable::Number(rt.to_number(value)?));
        };
        return Ok(Formattable::Temporal(o, subject));
    }
    Ok(Formattable::Number(rt.to_number(value)?))
}

/// What clocks in a zone show at an instant.
fn moment_at(zone: &TimeZone, ns: i128) -> Moment {
    let seconds = ns.div_euclid(1_000_000_000) as i64;
    let offset = zone.offset(seconds) as i128 * 1_000_000_000;
    Moment {
        local: IsoDateTime::from_epoch_ns(ns + offset),
        seconds,
    }
}

impl DateTimeFormatData {
    fn moment_at(&self, ns: i128) -> Moment {
        moment_at(&self.zone, ns)
    }

    /// `HandleDateTimeValue`
    fn moment(&self, rt: &mut Runtime, value: &Formattable) -> Result<(Moment, Subject)> {
        let (o, subject) = match value {
            Formattable::Number(n) => {
                let time = opon_num::date::time_clip(*n);
                if time.is_nan() {
                    return rt.throw_range("Invalid time value");
                }
                return Ok((self.moment_at(time as i128 * 1_000_000), Subject::Legacy));
            }
            Formattable::Zoned => {
                return rt.throw_type(
                    "Temporal.ZonedDateTime cannot be formatted here; use its toLocaleString method",
                );
            }
            Formattable::Temporal(o, subject) => (*o, *subject),
        };
        const NOON: Time = Time {
            hour: 12,
            ..Time::MIDNIGHT
        };
        let (local, calendar) = if let Some(date) = o.data::<temporal::PlainDate>() {
            (date.date.at(NOON), Some(date.calendar))
        } else if let Some(at) = o.data::<temporal::PlainDateTime>() {
            (at.at, Some(at.calendar))
        } else if let Some(month) = o.data::<temporal::PlainYearMonth>() {
            (month.date.at(NOON), Some(month.calendar))
        } else if let Some(day) = o.data::<temporal::PlainMonthDay>() {
            (day.date.at(NOON), Some(day.calendar))
        } else if let Some(time) = o.data::<temporal::PlainTime>() {
            (IsoDate::new(1970, 1, 1).at(time.time), None)
        } else if let Some(instant) = o.data::<temporal::Instant>() {
            return Ok((self.moment_at(instant.ns.get()), subject));
        } else {
            unreachable!("the subject says which it is")
        };
        // Months of the ISO calendar are not those of others.
        let allows_iso = matches!(subject, Subject::Date | Subject::DateTime);
        if let Some(calendar) = calendar
            && calendar != self.calendar
            && !(allows_iso && calendar == Calendar::Iso)
        {
            return throw_calendar(rt, calendar, self.calendar);
        }
        let seconds = local.epoch_ns().div_euclid(1_000_000_000) as i64;
        Ok((Moment { local, seconds }, subject))
    }

    fn format_value(&mut self, rt: &mut Runtime, value: &Formattable) -> Result<Formatted> {
        let (moment, subject) = self.moment(rt, value)?;
        match self.format_for(rt, subject) {
            Some(format) => Ok(format.format(&moment)),
            None => throw_no_fields(rt),
        }
    }
}

#[cold]
fn throw_calendar<T>(rt: &mut Runtime, own: Calendar, other: Calendar) -> Result<T> {
    rt.throw_range(&format!(
        "Cannot format a date of the calendar {} with a format of the calendar {}",
        own.id(),
        other.id()
    ))
}

#[cold]
fn throw_no_fields<T>(rt: &mut Runtime) -> Result<T> {
    rt.throw_type("The options have no field in common with the value")
}

/// The time to format: now, if there is none.
fn date_argument(rt: &mut Runtime, value: Value) -> Result<Formattable> {
    if value.is_undefined() {
        return Ok(Formattable::Number(rt.now_ms()));
    }
    to_formattable(rt, value)
}

// --- Methods ------------------------------------------------------------------------------------------------

fn format_getter(rt: &mut Runtime, args: &Args) -> Result {
    let (o, mut data) = rt.unwrap_intl::<DateTimeFormatData>(args.this, "format")?;
    let f = bound_function(rt, data.bound, o, format, 1);
    data.bound = f;
    Ok(f)
}

fn format(rt: &mut Runtime, args: &Args) -> Result {
    let o = args.data(0).as_object().expect("the formatter");
    let value = date_argument(rt, args.get(0))?;
    let mut data = o.data::<DateTimeFormatData>().expect("the formatter");
    let text = data.format_value(rt, &value)?.text;
    Ok(rt.string_value(&text))
}

fn format_to_parts(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = super::this::<DateTimeFormatData>(rt, args, "formatToParts")?;
    let value = date_argument(rt, args.get(0))?;
    let text = data.format_value(rt, &value)?;
    Ok(rt.intl_parts(&text, false, None).into())
}

fn range(rt: &mut Runtime, args: &Args, method: &str) -> Result<Formatted> {
    let mut data = super::this::<DateTimeFormatData>(rt, args, method)?;
    if args.get(0).is_undefined() || args.get(1).is_undefined() {
        return rt.throw_type("startDate or endDate cannot be undefined");
    }
    let start = to_formattable(rt, args.get(0))?;
    let end = to_formattable(rt, args.get(1))?;
    let kind = |value: &Formattable| match value {
        Formattable::Number(_) => 0,
        Formattable::Temporal(_, subject) => 1 + *subject as i32,
        Formattable::Zoned => -1,
    };
    if kind(&start) != kind(&end) {
        return rt.throw_type("The start and the end of a range must be of the same type");
    }
    let (a, subject) = data.moment(rt, &start)?;
    let (b, _) = data.moment(rt, &end)?;
    if let (Formattable::Temporal(a, _), Formattable::Temporal(b, _)) = (&start, &end) {
        let (a, b) = (temporal::calendar_of(*a), temporal::calendar_of(*b));
        if let (Some(a), Some(b)) = (a, b)
            && a != b
        {
            return throw_calendar(rt, a, b);
        }
    }
    let Some(format) = data.format_for(rt, subject) else {
        return throw_no_fields(rt);
    };
    let ranges = data.ranges_for(rt, subject, &format);
    Ok(format.format_range(&ranges, &a, &b))
}

fn format_range(rt: &mut Runtime, args: &Args) -> Result {
    let text = range(rt, args, "formatRange")?.text;
    Ok(rt.string_value(&text))
}

fn format_range_to_parts(rt: &mut Runtime, args: &Args) -> Result {
    let text = range(rt, args, "formatRangeToParts")?;
    Ok(rt.intl_parts(&text, true, None).into())
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let (_, mut data) = rt.unwrap_intl::<DateTimeFormatData>(args.this, "resolvedOptions")?;
    let format = data.format_for(rt, Subject::Legacy).expect("always there");
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    rt.put_text(o, "calendar", data.calendar.id());
    rt.put_text(o, "numberingSystem", &data.system);
    rt.put_text(o, "timeZone", &data.zone_id);
    if format.has_hour() {
        rt.put_text(o, "hourCycle", data.hours.name());
        let is_half = matches!(data.hours, HourCycle::H11 | HourCycle::H12);
        rt.put_result(o, "hour12", is_half.into());
    }
    if let Request::Styles(date, time) = data.request {
        for (name, style) in [("dateStyle", date), ("timeStyle", time)] {
            if let Some(style) = style {
                rt.put_text(o, name, STYLES[style as usize]);
            }
        }
        return Ok(o.into());
    }
    let c = format.components();
    let texts = [
        ("weekday", c.weekday),
        ("era", c.era),
        ("year", c.year),
        ("month", c.month),
        ("day", c.day),
        ("dayPeriod", c.day_period),
        ("hour", c.hour),
        ("minute", c.minute),
        ("second", c.second),
    ];
    for (name, form) in texts {
        if let Some(form) = form {
            rt.put_text(o, name, form_name(form));
        }
    }
    if c.fraction != 0 {
        rt.put_result(o, "fractionalSecondDigits", Value::int(c.fraction as i32));
    }
    if let Some((name, _)) = ZONE_STYLES.iter().find(|s| Some(s.1) == c.zone) {
        rt.put_text(o, "timeZoneName", name);
    }
    Ok(o.into())
}

// --- `toLocaleString` --------------------------------------------------------------------------------------------

/// `toLocaleString` and the like of a `Date`.
pub(crate) fn date_to_locale_string(
    rt: &mut Runtime,
    time: f64,
    args: &Args,
    defaults: Defaults,
) -> Result {
    let plain = rt
        .plain_locale(args.get(0), args.get(1))
        .map(|locale| format!("{} {locale}", defaults as u8));
    let ns = time as i128 * 1_000_000;
    if let Some(plain) = &plain {
        let local = rt.time_zones.local();
        if let Some((zone, format)) = rt.intl.plain_dates.get(plain)
            && matches!(zone, TimeZone::Named(zone) if Arc::ptr_eq(zone, &local))
        {
            let text = format.format(&moment_at(zone, ns)).text;
            return Ok(rt.string_value(&text));
        }
    }
    let mut data = create(rt, args.get(0), args.get(1), defaults, None)?;
    let format = data.format_for(rt, Subject::Legacy).expect("always there");
    if let Some(plain) = plain {
        rt.intl
            .plain_dates
            .insert(plain, (data.zone.clone(), format.clone()));
    }
    let text = format.format(&data.moment_at(ns)).text;
    Ok(rt.string_value(&text))
}

/// `toLocaleString` of the classes of `Temporal`. `this` is an object of one.
pub(crate) fn temporal_to_locale_string(rt: &mut Runtime, args: &Args) -> Result {
    let (locales, options) = (args.get(0), args.get(1));
    if let Some(duration) = args
        .this
        .as_object()
        .and_then(|o| o.data::<temporal::Duration>())
    {
        let fields = duration.value.fields;
        return super::duration_format::to_locale_string(rt, &fields, args);
    }
    let value = to_formattable(rt, args.this)?;
    let Formattable::Temporal(_, subject) = value else {
        let zoned = args
            .this
            .as_object()
            .and_then(|o| o.data::<temporal::ZonedDateTime>());
        let zoned = zoned.expect("the caller has checked it");
        let zone = match &zoned.zone {
            opon_temporal::zone::TimeZone::Offset(minutes) => {
                TimeZone::Offset(*minutes as i32 * 60)
            }
            opon_temporal::zone::TimeZone::Named(zone) => TimeZone::Named(zone.clone()),
        };
        let id = zoned.zone.id();
        let mut data = create(rt, locales, options, Defaults::Zoned, Some((id, zone)))?;
        if zoned.calendar != Calendar::Iso && zoned.calendar != data.calendar {
            return throw_calendar(rt, zoned.calendar, data.calendar);
        }
        let moment = data.moment_at(zoned.ns.get());
        let format = data.format_for(rt, Subject::Legacy).expect("always there");
        return Ok(rt.string_value(&format.format(&moment).text));
    };
    let defaults = match subject {
        Subject::Date | Subject::YearMonth | Subject::MonthDay => Defaults::OnlyDate,
        Subject::Time => Defaults::OnlyTime,
        _ => Defaults::All,
    };
    let mut data = create(rt, locales, options, defaults, None)?;
    let text = data.format_value(rt, &value)?.text;
    Ok(rt.string_value(&text))
}
