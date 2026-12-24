//! Iterator helpers: the lazy methods of `Iterator.prototype`, and
//! `Iterator.concat`. The specification describes each as a generator; here
//! each is a small state machine.

use super::zip::{self, Zip};
use super::{flattenable, receiver, with_callback};
use crate::builtins::array::MAX_LENGTH;
use crate::caller::Caller;
use crate::cell::Kind;
use crate::convert::to_boolean;
use crate::function::Args;
use crate::heap::Marker;
use crate::iterate::IteratorRecord;
use crate::object::{Data, List, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::symbol::PropertyKey;
use crate::value::Value;

pub(super) fn init(rt: &mut Runtime, iterator: Object) {
    rt.define_methods(
        iterator,
        &[
            ("chunks", 1, chunks),
            ("drop", 1, drop_),
            ("filter", 1, filter),
            ("flatMap", 1, flat_map),
            ("map", 1, map),
            ("take", 1, take),
            ("windows", 1, windows),
        ],
    );
}

pub(crate) fn init_helper(rt: &mut Runtime) {
    let which = Intrinsic::IteratorHelperPrototype;
    let proto = rt.new_prototype(which, Intrinsic::IteratorPrototype, 3);
    let next = rt.define_method_fn(proto, "next", 0, next, 0);
    rt.realm.set(Intrinsic::IteratorHelperNext, next);
    rt.define_methods(proto, &[("return", 0, return_)]);
    rt.define_tag(proto, "Iterator Helper");
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// `next` has not been called.
    Start,
    Yielded,
    /// As `Yielded`, but the underlying iterators are used up.
    Last,
    Running,
    Done,
}

/// Data of `%IteratorHelperPrototype%` objects.
pub(super) struct Helper {
    state: State,
    /// How many values were taken from the underlying iterator.
    counter: u64,
    source: Source,
}

pub(super) enum Source {
    Map {
        from: IteratorRecord,
        f: Caller,
    },
    Filter {
        from: IteratorRecord,
        f: Caller,
    },
    /// How many are left, perhaps infinitely many.
    Take {
        from: IteratorRecord,
        left: f64,
    },
    Drop {
        from: IteratorRecord,
        left: f64,
    },
    FlatMap {
        from: IteratorRecord,
        f: Caller,
        inner: Option<IteratorRecord>,
    },
    Chunks {
        from: IteratorRecord,
        size: u32,
    },
    Windows {
        from: IteratorRecord,
        size: u32,
        partial: bool,
        buffer: Vec<Value>,
    },
    /// Iterables with their `Symbol.iterator` methods.
    Concat {
        items: Vec<(Value, Value)>,
        at: usize,
        inner: Option<IteratorRecord>,
    },
    Zip(Zip),
}

pub(super) fn trace_record(record: &IteratorRecord, marker: &mut Marker) {
    marker.values(&[record.iterator.into(), record.next]);
}

impl NativeData for Helper {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        use Source::*;
        match &self.source {
            Map { from, f } | Filter { from, f } => {
                trace_record(from, marker);
                marker.value(f.function());
            }
            Take { from, .. } | Drop { from, .. } | Chunks { from, .. } => {
                trace_record(from, marker);
            }
            FlatMap { from, f, inner } => {
                trace_record(from, marker);
                marker.value(f.function());
                inner.iter().for_each(|r| trace_record(r, marker));
            }
            Windows { from, buffer, .. } => {
                trace_record(from, marker);
                marker.values(buffer);
                marker.external += buffer.capacity() * 8;
            }
            Concat { items, inner, .. } => {
                items.iter().for_each(|i| marker.values(&[i.0, i.1]));
                inner.iter().for_each(|r| trace_record(r, marker));
                marker.external += items.capacity() * 16;
            }
            Zip(zip) => zip.trace(marker),
        }
    }
}

pub(super) fn new(rt: &mut Runtime, source: Source) -> Value {
    let proto = rt.intrinsic(Intrinsic::IteratorHelperPrototype);
    rt.new_native(
        Some(proto),
        Helper {
            state: State::Start,
            counter: 0,
            source,
        },
    )
    .into()
}

// --- Methods --------------------------------------------------------------------------

fn map(rt: &mut Runtime, args: &Args) -> Result {
    let from = with_callback(rt, args, "map")?;
    Ok(new(
        rt,
        Source::Map {
            from,
            f: Caller::new(args.get(0)),
        },
    ))
}
fn filter(rt: &mut Runtime, args: &Args) -> Result {
    let from = with_callback(rt, args, "filter")?;
    Ok(new(
        rt,
        Source::Filter {
            from,
            f: Caller::new(args.get(0)),
        },
    ))
}
fn flat_map(rt: &mut Runtime, args: &Args) -> Result {
    let from = with_callback(rt, args, "flatMap")?;
    Ok(new(
        rt,
        Source::FlatMap {
            from,
            f: Caller::new(args.get(0)),
            inner: None,
        },
    ))
}

/// The argument of `take` and `drop`.
fn limit(rt: &mut Runtime, args: &Args, method: &str) -> Result<(IteratorRecord, f64)> {
    let record = receiver(rt, args, method)?;
    let n = rt.to_number(args.get(0));
    let n = record.close_with(rt, n)?.trunc();
    if n.is_nan() || n < 0.0 || n.is_finite() && n > MAX_LENGTH as f64 {
        let what = rt.describe(args.get(0));
        let error = rt.throw_range(&format!(
            "{what} must be a non-negative safe integer or Infinity"
        ));
        return record.close_with(rt, error);
    }
    Ok((rt.iterator_direct(record.iterator)?, n))
}
fn take(rt: &mut Runtime, args: &Args) -> Result {
    let (from, left) = limit(rt, args, "take")?;
    Ok(new(rt, Source::Take { from, left }))
}
fn drop_(rt: &mut Runtime, args: &Args) -> Result {
    let (from, left) = limit(rt, args, "drop")?;
    Ok(new(rt, Source::Drop { from, left }))
}

/// The size argument of `chunks` and `windows`, which is not converted.
fn size(rt: &mut Runtime, record: IteratorRecord, value: Value) -> Result<u32> {
    let n = if value.is_number() {
        value.as_number()
    } else {
        f64::NAN
    };
    if n.is_nan() || n.is_infinite() || n.fract() != 0.0 {
        let error = rt.throw_type("The size must be an integral Number");
        return record.close_with(rt, error);
    }
    if !(1.0..=u32::MAX as f64).contains(&n) {
        let error = rt.throw_range("The size must be between 1 and 2^32 - 1");
        return record.close_with(rt, error);
    }
    Ok(n as u32)
}
fn chunks(rt: &mut Runtime, args: &Args) -> Result {
    let record = receiver(rt, args, "chunks")?;
    let size = size(rt, record, args.get(0))?;
    let from = rt.iterator_direct(record.iterator)?;
    Ok(new(rt, Source::Chunks { from, size }))
}
fn windows(rt: &mut Runtime, args: &Args) -> Result {
    let record = receiver(rt, args, "windows")?;
    let size = size(rt, record, args.get(0))?;
    let undersized = args.get(1);
    let partial = match undersized.as_string() {
        _ if undersized.is_undefined() => false,
        Some(s) if s == *"only-full" => false,
        Some(s) if s == *"allow-partial" => true,
        _ => {
            let error = rt.throw_type("The second argument must be 'only-full' or 'allow-partial'");
            return record.close_with(rt, error);
        }
    };
    let from = rt.iterator_direct(record.iterator)?;
    Ok(new(
        rt,
        Source::Windows {
            from,
            size,
            partial,
            buffer: Vec::new(),
        },
    ))
}

/// `Iterator.concat`
pub(super) fn concat(rt: &mut Runtime, args: &Args) -> Result {
    let key = PropertyKey::symbol(rt.symbols.iterator);
    let mut methods = List::with_capacity(rt, args.len());
    for &item in args.list {
        let method = if item.is_object() {
            rt.get_method(item, key)?
        } else {
            None
        };
        let Some(method) = method else {
            let what = rt.describe(item);
            return rt.throw_type(&format!("{what} is not an iterable object"));
        };
        methods.push(rt, method);
    }
    let items = args
        .list
        .iter()
        .copied()
        .zip(methods.iter().copied())
        .collect();
    Ok(new(
        rt,
        Source::Concat {
            items,
            at: 0,
            inner: None,
        },
    ))
}

// --- %IteratorHelperPrototype% ------------------------------------------------------------

fn helper(rt: &mut Runtime, args: &Args) -> Result<Data<Helper>> {
    match args.this.as_object().and_then(Object::data::<Helper>) {
        Some(data) => Ok(data),
        None => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!("{what} is not an iterator helper"))
        }
    }
}

fn next(rt: &mut Runtime, args: &Args) -> Result {
    let data = helper(rt, args)?;
    let value = step_data(rt, data)?;
    Ok(rt
        .iter_result(value.unwrap_or(Value::UNDEFINED), value.is_none())
        .into())
}

/// What `next` does, without the result object.
pub(crate) fn step(rt: &mut Runtime, o: Object) -> Option<Result<Option<Value>>> {
    o.data::<Helper>().map(|data| step_data(rt, data))
}
fn step_data(rt: &mut Runtime, mut data: Data<Helper>) -> Result<Option<Value>> {
    match data.state {
        State::Running => return rt.throw_type("Generator is already running"),
        State::Done => return Ok(None),
        State::Last => {
            data.state = State::Done;
            return Ok(None);
        }
        State::Start | State::Yielded => data.state = State::Running,
    }
    let result = rt.check_stack().and_then(|()| advance(rt, data));
    data.state = match result {
        Ok(Some(_)) if data.state == State::Last => State::Last,
        Ok(Some(_)) => State::Yielded,
        _ => State::Done,
    };
    result
}

/// The number of an element, mostly an int.
#[inline(always)]
fn position(n: u64) -> Value {
    i32::try_from(n).map_or_else(|_| Value::double(n as f64), Value::int)
}

/// Finds the next value. No borrow of `data` may last across a call.
fn advance(rt: &mut Runtime, mut data: Data<Helper>) -> Result<Option<Value>> {
    let counter = data.counter;
    let mut borrowed = data;
    match &mut borrowed.source {
        &mut Source::Map { from, f } => {
            let Some(value) = from.step(rt)? else {
                return Ok(None);
            };
            data.counter += 1;
            let mapped = f.call(rt, Value::UNDEFINED, [value, position(counter)]);
            from.close_with(rt, mapped).map(Some)
        }
        &mut Source::Filter { from, f } => {
            while let Some(value) = from.step(rt)? {
                let index = position(data.counter);
                data.counter += 1;
                let selected = f.call(rt, Value::UNDEFINED, [value, index]);
                if to_boolean(from.close_with(rt, selected)?) {
                    return Ok(Some(value));
                }
            }
            Ok(None)
        }
        Source::Take { from, left } => {
            let from = *from;
            if *left == 0.0 {
                from.close(rt)?;
                return Ok(None);
            }
            *left -= 1.0;
            from.step(rt)
        }
        Source::Drop { from, left } => {
            let (from, count) = (*from, std::mem::take(left));
            let mut skipped = 0.0;
            while skipped < count {
                if !from.skip(rt)? {
                    return Ok(None);
                }
                skipped += 1.0;
            }
            from.step(rt)
        }
        &mut Source::FlatMap { from, f, inner } => {
            let mut current = inner;
            loop {
                if let Some(inner) = current {
                    let value = inner.step(rt);
                    if let Some(value) = from.close_with(rt, value)? {
                        return Ok(Some(value));
                    }
                }
                let Some(value) = from.step(rt)? else {
                    return Ok(None);
                };
                let index = position(data.counter);
                data.counter += 1;
                let opened = f
                    .call(rt, Value::UNDEFINED, [value, index])
                    .and_then(|mapped| flattenable(rt, mapped, false));
                current = Some(from.close_with(rt, opened)?);
                if let Source::FlatMap { inner, .. } = &mut data.source {
                    *inner = current;
                }
            }
        }
        &mut Source::Chunks { from, size } => {
            let mut chunk = List::with_capacity(rt, size.min(64) as usize);
            while let Some(value) = from.step(rt)? {
                chunk.push(rt, value);
                if chunk.len() == size as usize {
                    return Ok(Some(chunk.into_array(rt).into()));
                }
            }
            if chunk.is_empty() {
                return Ok(None);
            }
            data.state = State::Last;
            Ok(Some(chunk.into_array(rt).into()))
        }
        &mut Source::Windows {
            from,
            size,
            partial,
            ..
        } => loop {
            let value = from.step(rt)?;
            let Source::Windows { buffer, .. } = &mut data.source else {
                unreachable!()
            };
            match value {
                Some(value) => {
                    if buffer.len() == size as usize {
                        buffer.remove(0);
                    }
                    if buffer.len() == buffer.capacity() {
                        rt.note_external(buffer.capacity().max(4) * 8);
                    }
                    buffer.push(value);
                    if buffer.len() < size as usize {
                        continue;
                    }
                }
                None if partial && !buffer.is_empty() && buffer.len() < size as usize => {
                    data.state = State::Last;
                }
                None => return Ok(None),
            }
            let Source::Windows { buffer, .. } = &data.source else {
                unreachable!()
            };
            return Ok(Some(rt.new_array_from(buffer).into()));
        },
        &mut Source::Concat { inner, .. } => {
            let mut current = inner;
            loop {
                if let Some(inner) = current
                    && let Some(value) = inner.step(rt)?
                {
                    return Ok(Some(value));
                }
                let Source::Concat { items, at, .. } = &mut data.source else {
                    unreachable!()
                };
                let Some(&(iterable, method)) = items.get(*at) else {
                    return Ok(None);
                };
                *at += 1;
                current = Some(rt.iterator_from_method(iterable, method)?);
                if let Source::Concat { inner, .. } = &mut data.source {
                    *inner = current;
                }
            }
        }
        Source::Zip(_) => zip::advance(rt, data),
    }
}

impl Helper {
    pub(super) fn zip(&mut self) -> &mut Zip {
        match &mut self.source {
            Source::Zip(zip) => zip,
            _ => unreachable!("the caller checked"),
        }
    }
}

fn return_(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = helper(rt, args)?;
    match data.state {
        State::Running => return rt.throw_type("Generator is already running"),
        State::Done => {}
        State::Last => data.state = State::Done,
        // Closing may call back: a helper that never ran is done already, one
        // that did counts as running.
        State::Start => {
            data.state = State::Done;
            close(rt, data)?;
        }
        State::Yielded => {
            data.state = State::Running;
            let result = close(rt, data);
            data.state = State::Done;
            result?;
        }
    }
    Ok(rt.iter_result(Value::UNDEFINED, true).into())
}

/// Closes what the helper takes its values from.
fn close(rt: &mut Runtime, data: Data<Helper>) -> Result<()> {
    match &data.source {
        &Source::Map { from, .. }
        | &Source::Filter { from, .. }
        | &Source::Take { from, .. }
        | &Source::Drop { from, .. }
        | &Source::Chunks { from, .. }
        | &Source::Windows { from, .. } => from.close(rt),
        &Source::FlatMap { from, inner, .. } => {
            if let Some(inner) = inner {
                let result = inner.close(rt);
                from.close_with(rt, result)?;
            }
            from.close(rt)
        }
        &Source::Concat { inner, .. } => inner.map_or(Ok(()), |inner| inner.close(rt)),
        Source::Zip(zip) => {
            let open = zip.open(rt);
            zip::close_all(rt, &open, Ok(()))
        }
    }
}
