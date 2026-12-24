//! `Temporal`. The arithmetic is in the crate `opon-temporal`; here are the
//! objects, and the reading of arguments in the order the specification gives.
//!
//! `Temporal` has hundreds of functions, so a realm makes them when something
//! first asks for the global property. The functions take apart their
//! arguments into plain Rust values (`Date`, `Duration`, ...) and only make
//! an object of the result.

// Conversions run user code, so they need the runtime mutably.
#![allow(clippy::wrong_self_convention)]

mod convert;
mod date;
mod date_time;
mod duration;
mod getters;
mod instant;
mod month_day;
mod now;
mod options;
mod time;
mod year_month;
mod zoned;

#[cfg(feature = "intl")]
pub(crate) use convert::calendar_of;

use crate::cell::Kind;
use crate::function::{Args, NativeFn};
use crate::heap::Marker;
use crate::object::{Data, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_num::bigint::Int;
use opon_temporal::Error;
use opon_temporal::calendar::Calendar;
use opon_temporal::iso::{IsoDate, IsoDateTime, Time};
use opon_temporal::zone::TimeZone;

/// What `Date` has because of `Temporal`.
pub(super) fn init_date(rt: &mut Runtime, date: Object) {
    rt.define_methods(date, &[("toTemporalInstant", 0, instant::from_date)]);
}

/// Makes `%Temporal%` and all in it.
pub(crate) fn init(rt: &mut Runtime) {
    if rt.temporal.keys.is_empty() {
        // Not in a vector until all are there: interned strings that
        // nothing refers to are collected.
        let mut keys = [PropertyKey::NONE; NAMES.len()];
        for (key, name) in keys.iter_mut().zip(NAMES) {
            *key = rt.key(name);
        }
        rt.temporal.keys = keys.into();
    }
    let temporal = rt.new_object();
    rt.define_tag(temporal, "Temporal");
    instant::init(rt, temporal);
    date::init(rt, temporal);
    time::init(rt, temporal);
    date_time::init(rt, temporal);
    zoned::init(rt, temporal);
    year_month::init(rt, temporal);
    month_day::init(rt, temporal);
    duration::init(rt, temporal);
    now::init(rt, temporal);
    rt.realm.set(Intrinsic::Temporal, temporal);
}

// --- Names -------------------------------------------------------------------------

macro_rules! keys {
    ($($name:ident = $text:expr,)*) => {
        /// The names of properties that are read from arguments.
        #[derive(Clone, Copy, PartialEq, Eq)]
        // Many are only used by their position.
        #[allow(dead_code)]
        enum Name { $($name),* }
        const NAMES: &[&str] = &[$($text),*];
    };
}
// The first are those of `opon_temporal::calendar::key`, in the same order,
// and then the fields of durations in the order in which they are read.
keys! {
    Day = "day", Era = "era", EraYear = "eraYear", Hour = "hour", Microsecond = "microsecond",
    Millisecond = "millisecond", Minute = "minute", Month = "month", MonthCode = "monthCode",
    Nanosecond = "nanosecond", Offset = "offset", Second = "second", TimeZone = "timeZone",
    Year = "year",
    Days = "days", Hours = "hours", Microseconds = "microseconds", Milliseconds = "milliseconds",
    Minutes = "minutes", Months = "months", Nanoseconds = "nanoseconds", Seconds = "seconds",
    Weeks = "weeks", Years = "years",
    Calendar = "calendar", CalendarName = "calendarName", Direction = "direction",
    Disambiguation = "disambiguation", FractionalSecondDigits = "fractionalSecondDigits",
    LargestUnit = "largestUnit", Overflow = "overflow", PlainTime = "plainTime",
    RelativeTo = "relativeTo", RoundingIncrement = "roundingIncrement",
    RoundingMode = "roundingMode", SmallestUnit = "smallestUnit", TimeZoneName = "timeZoneName",
    Unit = "unit",
}

/// What `Temporal` keeps per runtime: `NAMES` as keys, once it was used.
#[derive(Default)]
pub struct State {
    keys: Box<[PropertyKey]>,
}
impl State {
    pub(crate) fn trace(&self, marker: &mut Marker) {
        self.keys
            .iter()
            .filter_map(|k| k.cell())
            .for_each(|c| marker.mark(c));
    }
    fn key(&self, name: Name) -> PropertyKey {
        self.keys[name as usize]
    }
}

// --- Objects -----------------------------------------------------------------------

/// Nanoseconds since the epoch, aligned like everything else in cells.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EpochNs([u64; 2]);
impl EpochNs {
    pub fn new(ns: i128) -> EpochNs {
        EpochNs([ns as u64, (ns >> 64) as u64])
    }
    pub fn get(self) -> i128 {
        (self.0[1] as i128) << 64 | self.0[0] as i128
    }
}

#[derive(Clone, Copy)]
pub struct Instant {
    pub ns: EpochNs,
}
#[derive(Clone, Copy)]
pub struct PlainDate {
    pub date: IsoDate,
    pub calendar: Calendar,
}
#[derive(Clone, Copy)]
pub struct PlainTime {
    pub time: Time,
}
#[derive(Clone, Copy)]
pub struct PlainDateTime {
    pub at: IsoDateTime,
    pub calendar: Calendar,
}
#[derive(Clone)]
pub struct ZonedDateTime {
    pub ns: EpochNs,
    pub zone: TimeZone,
    pub calendar: Calendar,
}
/// `date` is the first day of the month in the calendar.
#[derive(Clone, Copy)]
pub struct PlainYearMonth {
    pub date: IsoDate,
    pub calendar: Calendar,
}
/// `date` is in the calendar's reference year.
#[derive(Clone, Copy)]
pub struct PlainMonthDay {
    pub date: IsoDate,
    pub calendar: Calendar,
}
#[derive(Clone, Copy)]
pub struct Duration {
    pub value: opon_temporal::duration::Duration,
}

/// The data of a class of `Temporal`.
trait Class: NativeData {
    const NAME: &str;
    const PROTOTYPE: Intrinsic;
}
macro_rules! classes {
    ($($name:ident $prototype:ident,)*) => {$(
        impl NativeData for $name {
            const KIND: Kind = Kind::Native;
        }
        impl Class for $name {
            const NAME: &str = stringify!($name);
            const PROTOTYPE: Intrinsic = Intrinsic::$prototype;
        }
    )*};
}
classes! {
    Instant TemporalInstantPrototype,
    PlainDate TemporalPlainDatePrototype,
    PlainTime TemporalPlainTimePrototype,
    PlainDateTime TemporalPlainDateTimePrototype,
    ZonedDateTime TemporalZonedDateTimePrototype,
    PlainYearMonth TemporalPlainYearMonthPrototype,
    PlainMonthDay TemporalPlainMonthDayPrototype,
    Duration TemporalDurationPrototype,
}

impl ZonedDateTime {
    /// The local date and time.
    pub fn at(&self) -> IsoDateTime {
        self.zone.date_time(self.ns.get())
    }
}

/// Makes the constructor of a class, its prototype and what all classes have.
fn define_class<T: Class>(
    rt: &mut Runtime,
    temporal: Object,
    length: u32,
    constructor: NativeFn,
) -> (Object, Object) {
    let parent = rt.intrinsic(Intrinsic::ObjectPrototype);
    let proto = rt.new_object_with_proto(Some(parent));
    rt.realm.set(T::PROTOTYPE, proto);
    let ctor = rt.new_constructor(T::NAME, length, constructor, proto);
    rt.define_builtin(temporal, T::NAME, ctor.into(), attr::HIDDEN);
    rt.define_tag(proto, &format!("Temporal.{}", T::NAME));
    rt.define_methods(proto, &[("valueOf", 0, value_of::<T>)]);
    (ctor, proto)
}

fn value_of<T: Class>(rt: &mut Runtime, _: &Args) -> Result {
    let name = T::NAME;
    let instead = match name {
        "PlainMonthDay" => "equals()",
        "Duration" => "Temporal.Duration.compare()",
        _ => "compare() or equals()",
    };
    rt.throw_type(&format!(
        "Do not use Temporal.{name}.prototype.valueOf; use {instead} for comparison."
    ))
}

impl Runtime {
    /// `%Temporal%` of the current realm.
    pub fn temporal_object(&mut self) -> Object {
        self.intrinsic(Intrinsic::Temporal)
    }

    /// Makes an object of the current realm.
    fn new_temporal<T: Class>(&mut self, data: T) -> Value {
        let proto = self.intrinsic(T::PROTOTYPE);
        self.new_native(Some(proto), data).into()
    }

    /// Makes the object a constructor returns.
    fn construct_temporal<T: Class>(&mut self, args: &Args, data: T) -> Result {
        let new_target = args.new_target.as_object().expect("called with `new`");
        let proto = match self.get(new_target, self.names.prototype)?.as_object() {
            Some(proto) => proto,
            None => {
                let realm = self.function_realm(new_target)?;
                self.intrinsic_of(realm, T::PROTOTYPE)
            }
        };
        Ok(self.new_native(Some(proto), data).into())
    }

    /// Turns an error of the arithmetic into an exception.
    #[inline]
    fn temporal<T>(&mut self, result: opon_temporal::Result<T>) -> Result<T> {
        match result {
            Ok(value) => Ok(value),
            Err(Error::Range(message)) => self.throw_range(message),
            Err(Error::Type(message)) => self.throw_type(message),
        }
    }
}

/// `RequireInternalSlot(this value, ...)`
#[inline]
fn this<T: Class>(rt: &mut Runtime, args: &Args) -> Result<Data<T>> {
    match args.this.as_object().and_then(|o| o.data::<T>()) {
        Some(data) => Ok(data),
        None => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!("Receiver is not a Temporal.{}: {what}", T::NAME))
        }
    }
}

fn new_bigint(rt: &mut Runtime, n: i128) -> Value {
    let magnitude = n.unsigned_abs();
    let limbs = [magnitude as u64, (magnitude >> 64) as u64];
    let len = limbs.iter().rposition(|&l| l != 0).map_or(0, |i| i + 1);
    crate::bigint::from_int(rt, Int::new(n < 0, &limbs[..len]))
}

/// The function `toLocaleString` of a class. Without `Intl` it is that of
/// `toJSON`.
#[cfg(feature = "intl")]
fn locale_string<T: Class>(_json: NativeFn) -> NativeFn {
    |rt, args| {
        this::<T>(rt, args)?;
        super::intl::temporal_to_locale_string(rt, args)
    }
}
#[cfg(not(feature = "intl"))]
fn locale_string<T: Class>(json: NativeFn) -> NativeFn {
    json
}

fn compare_result(order: std::cmp::Ordering) -> Result {
    Ok(Value::int(order as i32))
}

/// Whether a method is `since` or `subtract` rather than `until` or `add`: the
/// two share their Rust function, and this is its magic number.
const NEGATE: i32 = 1;

fn define_pairs(rt: &mut Runtime, proto: Object, add: NativeFn, difference: NativeFn) {
    rt.define_method_fn(proto, "add", 1, add, 0);
    rt.define_method_fn(proto, "subtract", 1, add, NEGATE);
    rt.define_method_fn(proto, "until", 1, difference, 0);
    rt.define_method_fn(proto, "since", 1, difference, NEGATE);
}
