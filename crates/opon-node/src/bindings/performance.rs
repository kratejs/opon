//! `performance`: clocks, milestones and histograms.

use crate::env::env;
use crate::support::{Binding, Shared, bool_arg, class, methods, number_arg, numbers, set};
use opon_vm::cell::Kind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::{Data, NativeData};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::collections::BTreeMap;

pub static BINDING: Binding = Binding {
    name: "performance",
    init,
};

/// Fields of `milestones`, in nanoseconds of the monotonic clock but for the
/// first, which is in microseconds since 1970.
pub mod milestone {
    pub const TIME_ORIGIN_TIMESTAMP: usize = 0;
    pub const TIME_ORIGIN: usize = 1;
    pub const ENVIRONMENT: usize = 2;
    pub const NODE_START: usize = 3;
    pub const V8_START: usize = 4;
    pub const LOOP_START: usize = 5;
    pub const LOOP_EXIT: usize = 6;
    pub const BOOTSTRAP_COMPLETE: usize = 7;
}

struct Milestones(Shared<f64>);
impl NativeData for Milestones {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.array);
    }
}

fn now_nanos() -> f64 {
    let (seconds, nanos) = super::process_methods::monotonic();
    seconds as f64 * 1e9 + nanos as f64
}
/// Notes that something has happened now.
pub fn reach(rt: &Runtime, which: usize) {
    if let Some(milestones) = rt.extension::<Milestones>() {
        milestones.0.set(which, now_nanos());
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let milestones = Shared::float64(rt, 8);
    let env = env(rt);
    let origin = now_nanos() - env.started.elapsed().as_nanos() as f64;
    for i in 1..5 {
        milestones.set(i, origin);
    }
    milestones.set(
        milestone::TIME_ORIGIN_TIMESTAMP,
        env.started_unix_ms * 1000.0,
    );
    milestones.set(milestone::ENVIRONMENT, now_nanos());
    milestones.set(milestone::LOOP_START, -1.0);
    milestones.set(milestone::LOOP_EXIT, -1.0);
    milestones.set(milestone::BOOTSTRAP_COMPLETE, -1.0);
    set(rt, target, "milestones", milestones.array);
    rt.set_extension(Milestones(milestones));
    let counts = Shared::uint32(rt, 6);
    set(rt, target, "observerCounts", counts.array);
    let metrics = Shared::int32(rt, 3);
    set(rt, target, "uvMetricsBuffer", metrics.array);
    let constants = numbers(rt, crate::tables::PERFORMANCE);
    for &(name, value) in crate::tables::PERFORMANCE_HIDDEN {
        let key = rt.key(name);
        rt.put_own(constants, key, value.into(), 0);
    }
    set(rt, target, "constants", constants.into());
    let nothing: NativeFn = |_, _| Ok(Value::UNDEFINED);
    methods(
        rt,
        target,
        &[
            ("setupObservers", nothing),
            // Collections are not reported, so nobody hears of them.
            ("installGarbageCollectionTracking", nothing),
            ("removeGarbageCollectionTracking", nothing),
            ("notify", nothing),
            ("loopIdleTime", |rt, _| {
                Ok((crate::env::env(rt).event_loop.idle.as_secs_f64() * 1000.0).into())
            }),
            ("markBootstrapComplete", |rt, _| {
                reach(rt, milestone::BOOTSTRAP_COMPLETE);
                Ok(Value::UNDEFINED)
            }),
            ("uvMetricsInfo", nothing),
            ("now", |rt, _| {
                Ok((crate::env::env(rt).started.elapsed().as_secs_f64() * 1000.0).into())
            }),
            ("createELDHistogram", |rt, args| {
                let class = rt.extension::<Class>().expect("made with the binding").0;
                let proto = crate::support::prototype_of(rt, class);
                let mut histogram = Histogram::new(3_600_000_000_000);
                histogram.interval = Some(number_arg(args, 0).max(1.0) as u64);
                Ok(rt.new_native(Some(proto), histogram).into())
            }),
        ],
    );
    // (lowest, highest, figures)
    let construct: NativeFn = |rt, args| {
        let proto = crate::support::new_target_prototype(rt, args)?;
        let bound = |i: usize, default: i64| match args.get(i) {
            v if v.is_bigint() => opon_vm::bigint::to_i64(v).unwrap_or(default),
            v if v.is_number() => v.as_number() as i64,
            _ => default,
        };
        Ok(rt
            .new_native(Some(proto), Histogram::new(bound(1, i64::MAX)))
            .into())
    };
    let class = class(rt, "Histogram", None, construct, HISTOGRAM);
    set(rt, target, "Histogram", class.into());
    rt.set_extension(Class(class));
    Ok(())
}

struct Class(Object);
impl NativeData for Class {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.into());
    }
}

// ---------------------------------------------------------------------------
// Histograms with a high dynamic range: values are counted in buckets that are
// as wide as three significant figures allow.

struct Histogram {
    /// Counts by the lowest value of the bucket.
    counts: BTreeMap<i64, u64>,
    total: u64,
    exceeds: u64,
    min: i64,
    max: i64,
    highest: i64,
    previous: Option<std::time::Instant>,
    /// For the delay of the event loop: how often to look.
    interval: Option<u64>,
    timer: Option<(u64, u32)>,
}
impl NativeData for Histogram {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}

/// Values below this are counted exactly.
const SUB_BUCKETS: i64 = 2048;

impl Histogram {
    fn new(highest: i64) -> Histogram {
        Histogram {
            counts: BTreeMap::new(),
            total: 0,
            exceeds: 0,
            min: i64::MAX,
            max: 0,
            highest,
            previous: None,
            interval: None,
            timer: None,
        }
    }
    /// The width of the bucket of a value.
    fn width(value: i64) -> i64 {
        if value < SUB_BUCKETS {
            1
        } else {
            1 << (64 - value.leading_zeros() - SUB_BUCKETS.trailing_zeros())
        }
    }
    fn bucket(value: i64) -> i64 {
        value & !(Self::width(value) - 1)
    }
    fn highest_in_bucket(value: i64) -> i64 {
        Self::bucket(value) + Self::width(value) - 1
    }
    fn middle_of_bucket(value: i64) -> f64 {
        (Self::bucket(value) + (Self::width(value) >> 1)) as f64
    }
    fn record(&mut self, value: i64) -> bool {
        if value < 0 || value > self.highest {
            self.exceeds += 1;
            return false;
        }
        *self.counts.entry(Self::bucket(value)).or_default() += 1;
        self.total += 1;
        if value != 0 {
            self.min = self.min.min(value);
        }
        self.max = self.max.max(value);
        true
    }
    fn min(&self) -> i64 {
        if self.counts.contains_key(&0) {
            0
        } else {
            Self::bucket(self.min)
        }
    }
    fn max(&self) -> i64 {
        if self.max == 0 {
            0
        } else {
            Self::highest_in_bucket(self.max)
        }
    }
    /// The average of some power of the distance from `center`.
    fn moment(&self, center: f64, power: i32) -> f64 {
        let sum: f64 = self
            .counts
            .iter()
            .map(|(&value, &count)| {
                (Self::middle_of_bucket(value) - center).powi(power) * count as f64
            })
            .sum();
        sum / self.total as f64
    }
    fn mean(&self) -> f64 {
        self.moment(0.0, 1)
    }
    fn deviation(&self) -> f64 {
        self.moment(self.mean(), 2).sqrt()
    }
    fn percentile(&self, percentile: f64) -> i64 {
        let wanted = ((percentile.min(100.0) / 100.0 * self.total as f64) + 0.5) as u64;
        let wanted = wanted.max(1);
        let mut seen = 0;
        for (&value, &count) in &self.counts {
            seen += count;
            if seen >= wanted {
                return if percentile == 0.0 {
                    value
                } else {
                    Self::highest_in_bucket(value)
                };
            }
        }
        0
    }
    /// Percentiles in steps that halve the distance to 100.
    fn percentiles(&self) -> Vec<(f64, i64)> {
        let (mut out, mut next, mut seen) = (Vec::new(), 0.0f64, 0u64);
        for (&value, &count) in &self.counts {
            seen += count;
            let current = 100.0 * seen as f64 / self.total as f64;
            // The last bucket gives one entry, and then the end.
            while next <= current
                && (seen < self.total || out.last().is_none_or(|l: &(f64, i64)| l.0 < next))
            {
                out.push((next, Self::highest_in_bucket(value)));
                let halvings = ((100.0 / (100.0 - next)).log2()) as i32 + 1;
                next += 100.0 / 2f64.powi(halvings);
                if seen == self.total {
                    break;
                }
            }
        }
        if let Some(&(last, value)) = out.last()
            && last < 100.0
        {
            out.push((100.0, value.max(self.max())));
        }
        if out.is_empty() {
            out.push((100.0, 0));
        }
        out
    }
}

fn this(rt: &mut Runtime, args: &Args) -> Result<Data<Histogram>> {
    match args.this.as_object().and_then(|o| o.data::<Histogram>()) {
        Some(histogram) => Ok(histogram),
        None => rt.throw_type("Illegal invocation"),
    }
}
/// A 64-bit number as a number or a BigInt.
fn integer(rt: &mut Runtime, value: i64, big: bool) -> Value {
    if big {
        opon_vm::bigint::from_i64(rt, value)
    } else {
        (value as f64).into()
    }
}
fn fill_percentiles(rt: &mut Runtime, args: &Args, big: bool) -> Result {
    let list = this(rt, args)?.percentiles();
    let map = crate::support::object_arg(rt, args, 0)?;
    for (percentile, value) in list {
        let value = integer(rt, value, big);
        crate::support::call_method(rt, map, "set", &[percentile.into(), value])?;
    }
    Ok(Value::UNDEFINED)
}

const HISTOGRAM: &[(&str, NativeFn)] = &[
    (
        "count",
        |rt, args| Ok((this(rt, args)?.total as f64).into()),
    ),
    ("countBigInt", |rt, args| {
        let count = this(rt, args)?.total as i64;
        Ok(integer(rt, count, true))
    }),
    ("exceeds", |rt, args| {
        Ok((this(rt, args)?.exceeds as f64).into())
    }),
    ("exceedsBigInt", |rt, args| {
        let count = this(rt, args)?.exceeds as i64;
        Ok(integer(rt, count, true))
    }),
    ("min", |rt, args| Ok((this(rt, args)?.min() as f64).into())),
    ("minBigInt", |rt, args| {
        let min = this(rt, args)?.min();
        Ok(integer(rt, min, true))
    }),
    ("max", |rt, args| Ok((this(rt, args)?.max() as f64).into())),
    ("maxBigInt", |rt, args| {
        let max = this(rt, args)?.max();
        Ok(integer(rt, max, true))
    }),
    ("mean", |rt, args| Ok(this(rt, args)?.mean().into())),
    ("stddev", |rt, args| Ok(this(rt, args)?.deviation().into())),
    ("skewness", |rt, args| {
        let h = this(rt, args)?;
        let deviation = h.deviation();
        Ok(if h.total < 3 || deviation == 0.0 {
            0.0
        } else {
            h.moment(h.mean(), 3) / deviation.powi(3)
        }
        .into())
    }),
    ("kurtosis", |rt, args| {
        let h = this(rt, args)?;
        let deviation = h.deviation();
        let is_defined = h.total >= 4 && deviation != 0.0;
        Ok(if is_defined {
            h.moment(h.mean(), 4) / deviation.powi(4) - 3.0
        } else {
            0.0
        }
        .into())
    }),
    ("percentile", |rt, args| {
        Ok((this(rt, args)?.percentile(number_arg(args, 0)) as f64).into())
    }),
    ("percentileBigInt", |rt, args| {
        let value = this(rt, args)?.percentile(number_arg(args, 0));
        Ok(integer(rt, value, true))
    }),
    ("percentiles", |rt, args| fill_percentiles(rt, args, false)),
    ("percentilesBigInt", |rt, args| {
        fill_percentiles(rt, args, true)
    }),
    ("record", |rt, args| {
        let value = args.get(0);
        let value = match value.is_bigint() {
            true => opon_vm::bigint::to_i64(value).unwrap_or(-1),
            false => number_arg(args, 0) as i64,
        };
        if value < 1 {
            let message = "The value of \"value\" is out of range.";
            return crate::support::throw_code(
                rt,
                opon_vm::error::ErrorKind::Range,
                "ERR_OUT_OF_RANGE",
                message,
            );
        }
        this(rt, args)?.record(value);
        Ok(Value::UNDEFINED)
    }),
    ("recordDelta", |rt, args| {
        let mut h = this(rt, args)?;
        let now = std::time::Instant::now();
        if let Some(before) = h.previous.replace(now) {
            h.record((now - before).as_nanos() as i64);
        }
        Ok(Value::UNDEFINED)
    }),
    ("reset", |rt, args| {
        let mut h = this(rt, args)?;
        (h.total, h.exceeds, h.min, h.max, h.previous) = (0, 0, i64::MAX, 0, None);
        h.counts.clear();
        Ok(Value::UNDEFINED)
    }),
    ("add", |rt, args| {
        let mut h = this(rt, args)?;
        let Some(other) = args.get(0).as_object().and_then(|o| o.data::<Histogram>()) else {
            return rt.throw_type("argument must be a histogram");
        };
        for (value, count) in other.counts.clone() {
            *h.counts.entry(value).or_default() += count;
        }
        (h.total, h.exceeds) = (h.total + other.total, h.exceeds + other.exceeds);
        (h.min, h.max) = (h.min.min(other.min), h.max.max(other.max));
        Ok(Value::UNDEFINED)
    }),
    ("start", |rt, args| {
        let mut h = this(rt, args)?;
        if bool_arg(args, 0) {
            (h.total, h.exceeds, h.min, h.max) = (0, 0, i64::MAX, 0);
            h.counts.clear();
        }
        h.previous = None;
        if h.timer.is_none()
            && let Some(interval) = h.interval
        {
            h.timer = Some(env(rt).event_loop.add_timer(interval, args.this, tick));
        }
        Ok(Value::UNDEFINED)
    }),
    ("stop", |rt, args| {
        if let Some(timer) = this(rt, args)?.timer.take() {
            env(rt).event_loop.cancel_timer(timer);
        }
        Ok(Value::UNDEFINED)
    }),
];

/// Records how late the event loop is.
fn tick(rt: &mut Runtime, histogram: Value) {
    let Some(mut h) = histogram.as_object().and_then(|o| o.data::<Histogram>()) else {
        return;
    };
    let now = std::time::Instant::now();
    if let Some(before) = h.previous.replace(now) {
        let late = (now - before).as_nanos() as i64;
        h.record(late.max(1));
    }
    let interval = h.interval.unwrap_or(10);
    h.timer = Some(env(rt).event_loop.add_timer(interval, histogram, tick));
}
