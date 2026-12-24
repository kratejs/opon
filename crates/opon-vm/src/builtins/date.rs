//! `Date`. The calendar arithmetic is in `opon_num::date`.

use crate::cell::Kind;
use crate::convert::Hint;
use crate::function::Args;
use crate::object::{Data, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::{JsString, Text};
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_num::date::{
    DateBuffer, Fields, LocalFormat, MAX_TIME, MS_PER_DAY, make_date, make_day, make_time,
    time_clip,
};

pub struct DateData {
    /// `[[DateValue]]`: an integer or NaN.
    pub time: f64,
}
impl NativeData for DateData {
    const KIND: Kind = Kind::Date;
}

/// Parts of a date, in the order of the constructor's parameters.
const YEAR: i32 = 0;
const MONTH: i32 = 1;
const DAY: i32 = 2;
const HOUR: i32 = 3;
const MINUTE: i32 = 4;
const SECOND: i32 = 5;
const MILLISECOND: i32 = 6;
const WEEKDAY: i32 = 7;
/// Added to a part: in UTC rather than local time.
const UTC: i32 = 8;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 8] = {
    use crate::simple::Simple;
    [
        (now, Simple::Any),
        (get_time, Simple::Any),
        (get_part, Simple::Any),
        (to_iso_string, Simple::Any),
        // Without a zone in the text it depends on where the host says it is.
        (parse, Simple::PrimitiveArguments),
        (set_parts, Simple::PrimitiveArguments),
        (set_time, Simple::PrimitiveArguments),
        (get_timezone_offset, Simple::Any),
    ]
};

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::DatePrototype, Intrinsic::ObjectPrototype, 49);
    let which = Intrinsic::DateConstructor;
    let ctor = rt.new_builtin_class(which, "Date", 7, constructor, proto, 3);
    rt.define_methods(
        ctor,
        &[("now", 0, now), ("parse", 1, parse), ("UTC", 7, utc)],
    );

    let parts = [
        ("Date", DAY, 1),
        ("Day", WEEKDAY, 0),
        ("FullYear", YEAR, 3),
        ("Hours", HOUR, 4),
        ("Milliseconds", MILLISECOND, 1),
        ("Minutes", MINUTE, 3),
        ("Month", MONTH, 2),
        ("Seconds", SECOND, 2),
    ];
    for (name, part, setter_length) in parts {
        for (zone, flag) in [("", 0), ("UTC", UTC)] {
            rt.define_method_fn(proto, &format!("get{zone}{name}"), 0, get_part, part | flag);
            if setter_length > 0 {
                let name = format!("set{zone}{name}");
                rt.define_method_fn(proto, &name, setter_length, set_parts, part | flag);
            }
        }
    }
    rt.define_methods(
        proto,
        &[
            ("getTime", 0, get_time),
            ("getTimezoneOffset", 0, get_timezone_offset),
            ("getYear", 0, get_year),
            ("setTime", 1, set_time),
            ("setYear", 1, set_year),
            ("toISOString", 0, to_iso_string),
            ("toJSON", 1, to_json),
            ("toLocaleDateString", 0, to_locale_date_string),
            ("toLocaleString", 0, to_locale_string),
            ("toLocaleTimeString", 0, to_locale_time_string),
            ("toString", 0, to_string),
            ("toDateString", 0, to_date_string),
            ("toTimeString", 0, to_time_string),
            ("valueOf", 0, get_time),
        ],
    );
    let to_utc = rt.define_method_fn(proto, "toUTCString", 0, to_utc_string, 0);
    rt.define_builtin(proto, "toGMTString", to_utc.into(), attr::HIDDEN);
    let symbol = rt.symbols.to_primitive;
    rt.define_symbol_method(proto, symbol, 1, to_primitive, attr::CONFIGURABLE);
    super::temporal::init_date(rt, proto);
}

impl Runtime {
    /// The current time in milliseconds since the epoch.
    pub fn now_ms(&self) -> f64 {
        match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(since) => since.as_millis() as f64,
            Err(before) => -(before.duration().as_millis() as f64),
        }
    }

    pub fn new_date(&mut self, time: f64) -> Object {
        let proto = self.intrinsic(Intrinsic::DatePrototype);
        self.new_native(Some(proto), DateData { time })
    }

    /// `LocalTime` of a finite time value.
    fn local_time(&mut self, time: f64) -> i64 {
        let time = time as i64;
        time + self.time_zones.local_offset(time)
    }

    /// `TimeClip(UTC(t))`
    fn clip_local(&mut self, time: f64) -> f64 {
        // Nothing further out can be a valid time in any zone.
        if time.is_nan() || time.abs() > MAX_TIME + MS_PER_DAY as f64 {
            return f64::NAN;
        }
        time_clip(self.time_zones.utc_from_local(time as i64) as f64)
    }
}

fn this_date(rt: &mut Runtime, args: &Args) -> Result<Data<DateData>> {
    match args.this.as_object().and_then(|o| o.data::<DateData>()) {
        Some(data) => Ok(data),
        None => rt.throw_type("this is not a Date object."),
    }
}

// --- The constructor and its functions -------------------------------------------

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_construct() {
        let now = rt.now_ms();
        return Ok(date_string(rt, now, LocalFormat::DateAndTime).into());
    }
    let time = match args.len() {
        0 => rt.now_ms(),
        1 => {
            let value = args.get(0);
            match value.as_object().and_then(|o| o.data::<DateData>()) {
                Some(data) => data.time,
                None => {
                    let value = rt.to_primitive(value, Hint::Default)?;
                    match value.as_string() {
                        Some(s) => parse_date(rt, s),
                        None => time_clip(rt.to_number(value)?),
                    }
                }
            }
        }
        _ => {
            let time = time_from_args(rt, args)?;
            rt.clip_local(time)
        }
    };
    let proto = rt.prototype_for(args.new_target, Intrinsic::DatePrototype)?;
    Ok(rt.new_native(Some(proto), DateData { time }).into())
}

/// A time from year, month and so on, as `new Date` and `Date.UTC` take them.
fn time_from_args(rt: &mut Runtime, args: &Args) -> Result<f64> {
    let mut parts = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (part, &value) in parts.iter_mut().zip(args.list) {
        *part = rt.to_number(value)?;
    }
    parts[0] = full_year(parts[0]);
    Ok(time_of(&parts))
}

fn time_of(parts: &[f64; 7]) -> f64 {
    let [year, month, day, hour, minute, second, ms] = *parts;
    make_date(
        make_day(year, month, day),
        make_time(hour, minute, second, ms),
    )
}

/// `MakeFullYear`: two digits mean the 20th century.
fn full_year(year: f64) -> f64 {
    let truncated = year.trunc();
    if (0.0..=99.0).contains(&truncated) {
        1900.0 + truncated
    } else {
        year
    }
}

fn now(rt: &mut Runtime, _: &Args) -> Result {
    Ok(Value::number(rt.now_ms()))
}

fn parse(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    Ok(Value::number(parse_date(rt, s)))
}

fn parse_date(rt: &mut Runtime, s: JsString) -> f64 {
    match s.text() {
        Text::Latin1(t) => opon_num::date::parse(t, &mut rt.time_zones),
        Text::Utf16(t) => opon_num::date::parse(t, &mut rt.time_zones),
    }
}

fn utc(rt: &mut Runtime, args: &Args) -> Result {
    Ok(Value::number(time_clip(time_from_args(rt, args)?)))
}

// --- Reading -----------------------------------------------------------------------

fn get_time(rt: &mut Runtime, args: &Args) -> Result {
    Ok(Value::number(this_date(rt, args)?.time))
}

fn get_part(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    if time.is_nan() {
        return Ok(Value::NAN);
    }
    let magic = args.magic();
    let time = if magic & UTC != 0 {
        time as i64
    } else {
        rt.local_time(time)
    };
    // Parts of the day need no calendar.
    let ms = time.rem_euclid(MS_PER_DAY) as i32;
    Ok(Value::int(match magic & !UTC {
        HOUR => ms / 3_600_000,
        MINUTE => ms / 60_000 % 60,
        SECOND => ms / 1000 % 60,
        MILLISECOND => ms % 1000,
        part => {
            let fields = Fields::new(time);
            match part {
                YEAR => fields.year,
                MONTH => fields.month as i32,
                DAY => fields.day as i32,
                _ => fields.weekday as i32,
            }
        }
    }))
}

fn get_year(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    if time.is_nan() {
        return Ok(Value::NAN);
    }
    Ok(Value::int(Fields::new(rt.local_time(time)).year - 1900))
}

fn get_timezone_offset(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    if time.is_nan() {
        return Ok(Value::NAN);
    }
    let offset = rt.time_zones.local_offset(time as i64);
    Ok(Value::number(-offset as f64 / 60_000.0))
}

// --- Changing ----------------------------------------------------------------------

fn set_time(rt: &mut Runtime, args: &Args) -> Result {
    let mut date = this_date(rt, args)?;
    let time = time_clip(rt.to_number(args.get(0))?);
    date.time = time;
    Ok(Value::number(time))
}

/// `setHours(hour, minute, second, ms)` and its relatives: the arguments are
/// the named part and those after it, up to the end of the date or the time.
fn set_parts(rt: &mut Runtime, args: &Args) -> Result {
    let mut date = this_date(rt, args)?;
    // Read before the conversions, which may change it.
    let time = date.time;
    let magic = args.magic();
    let (first, is_utc) = ((magic & !UTC) as usize, magic & UTC != 0);
    let last = if first <= DAY as usize {
        DAY
    } else {
        MILLISECOND
    } as usize;
    let count = args.len().clamp(1, last - first + 1);
    let mut values = [0.0; 4];
    for (i, value) in values[..count].iter_mut().enumerate() {
        *value = rt.to_number(args.get(i))?;
    }
    let time = match time {
        t if !t.is_nan() && is_utc => t as i64,
        t if !t.is_nan() => rt.local_time(t),
        _ if first == YEAR as usize => 0,
        _ => return Ok(Value::NAN),
    };
    let mut parts = parts_of(time);
    parts[first..first + count].copy_from_slice(&values[..count]);
    let time = time_of(&parts);
    let time = if is_utc {
        time_clip(time)
    } else {
        rt.clip_local(time)
    };
    date.time = time;
    Ok(Value::number(time))
}

fn parts_of(time: i64) -> [f64; 7] {
    let f = Fields::new(time);
    [
        f.year as f64,
        f.month as f64,
        f.day as f64,
        f.hour as f64,
        f.minute as f64,
        f.second as f64,
        f.millisecond as f64,
    ]
}

fn set_year(rt: &mut Runtime, args: &Args) -> Result {
    let mut date = this_date(rt, args)?;
    let time = date.time;
    let year = rt.to_number(args.get(0))?;
    let mut parts = parts_of(if time.is_nan() {
        0
    } else {
        rt.local_time(time)
    });
    parts[0] = full_year(year);
    // A NaN year makes the whole time NaN.
    let time = rt.clip_local(time_of(&parts));
    date.time = time;
    Ok(Value::number(time))
}

// --- To text -----------------------------------------------------------------------

/// `ToDateString` and its parts.
fn date_string(rt: &mut Runtime, time: f64, format: LocalFormat) -> JsString {
    if time.is_nan() {
        return rt.new_latin1(b"Invalid Date");
    }
    let time = time as i64;
    let period = rt.time_zones.local_period(time.div_euclid(1000));
    let zone = if format == LocalFormat::Date {
        String::new()
    } else {
        rt.time_zones.local().display_name(&period)
    };
    let mut buffer = DateBuffer::new();
    let text = buffer.local(time, period.offset, &zone, format);
    rt.new_string(text)
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    Ok(date_string(rt, time, LocalFormat::DateAndTime).into())
}

fn to_date_string(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    Ok(date_string(rt, time, LocalFormat::Date).into())
}

fn to_time_string(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    Ok(date_string(rt, time, LocalFormat::Time).into())
}

fn to_utc_string(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    if time.is_nan() {
        return Ok(rt.new_latin1(b"Invalid Date").into());
    }
    let mut buffer = DateBuffer::new();
    let text = buffer.utc(time as i64);
    Ok(rt.new_latin1(text.as_bytes()).into())
}

fn to_iso_string(rt: &mut Runtime, args: &Args) -> Result {
    let time = this_date(rt, args)?.time;
    if time.is_nan() {
        return rt.throw_range("Invalid time value");
    }
    let mut buffer = DateBuffer::new();
    let text = buffer.iso(time as i64);
    Ok(rt.new_latin1(text.as_bytes()).into())
}

fn to_json(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.this)?;
    let value = rt.to_primitive(o.into(), Hint::Number)?;
    if value.is_number() && !value.as_number().is_finite() {
        return Ok(Value::NULL);
    }
    let key = rt.key("toISOString");
    rt.invoke(o.into(), key, &[])
}

fn to_locale_string(rt: &mut Runtime, args: &Args) -> Result {
    locale_string(rt, args, true, true)
}

fn to_locale_date_string(rt: &mut Runtime, args: &Args) -> Result {
    locale_string(rt, args, true, false)
}

fn to_locale_time_string(rt: &mut Runtime, args: &Args) -> Result {
    locale_string(rt, args, false, true)
}

/// `toLocaleString` and its two parts.
fn locale_string(rt: &mut Runtime, args: &Args, date: bool, time: bool) -> Result {
    let value = this_date(rt, args)?.time;
    if value.is_nan() {
        return Ok(rt.new_latin1(b"Invalid Date").into());
    }
    #[cfg(feature = "intl")]
    {
        use super::intl::{Defaults, date_to_locale_string};
        let defaults = match (date, time) {
            (true, true) => Defaults::All,
            (true, false) => Defaults::OnlyDate,
            _ => Defaults::OnlyTime,
        };
        date_to_locale_string(rt, value, args, defaults)
    }
    #[cfg(not(feature = "intl"))]
    {
        let local = rt.local_time(value);
        Ok(rt.string_value(&english(local, date, time)))
    }
}

/// The form `en-US` uses, for builds without `Intl`.
#[cfg(not(feature = "intl"))]
fn english(local: i64, date: bool, time: bool) -> String {
    let f = Fields::new(local);
    let mut text = String::new();
    if date {
        // Years before 1 count backwards from 1 BC.
        let year = if f.year > 0 { f.year } else { 1 - f.year };
        text = format!("{}/{}/{year}", f.month + 1, f.day);
    }
    if date && time {
        text.push_str(", ");
    }
    if time {
        let hour = (f.hour + 11) % 12 + 1;
        let half = if f.hour < 12 { "AM" } else { "PM" };
        text.push_str(&format!("{hour}:{:02}:{:02} {half}", f.minute, f.second));
    }
    text
}

/// `Date.prototype[Symbol.toPrimitive]`
fn to_primitive(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.this.as_object() else {
        return rt.throw_type("Date.prototype[Symbol.toPrimitive] called on non-object");
    };
    let key = match args.get(0).as_string() {
        Some(s) => rt.string_key(s),
        None => PropertyKey::NONE,
    };
    let hint = if key == rt.names.string || key == rt.names.default {
        Hint::String
    } else if key == rt.names.number {
        Hint::Number
    } else {
        let what = rt.describe(args.get(0));
        let what = what.trim_matches('"');
        return rt.throw_type(&format!("Invalid hint: {what}"));
    };
    rt.ordinary_to_primitive(o, hint)
}
