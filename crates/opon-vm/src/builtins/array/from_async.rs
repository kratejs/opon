//! `Array.fromAsync`: an async function written as a state machine.

use super::{callback, construct_or_array, create, get, number, set_length};
use crate::cell::Kind;
use crate::convert::to_boolean;
use crate::function::Args;
use crate::heap::Marker;
use crate::iterate::IteratorRecord;
use crate::object::{Internal, NativeData, Object};
use crate::promise::Capability;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::symbol::PropertyKey;
use crate::value::Value;

/// What to do next, with what was awaited where that matters.
#[derive(Clone, Copy)]
enum Stage {
    /// Ask the iterator for a result.
    Next,
    /// The iterator's result has been awaited.
    Result,
    /// Read an element of an array-like object.
    Element,
    /// The element has been awaited.
    Value,
    /// What the mapping function returned has been awaited.
    Mapped,
    /// The iterator has been closed because of `failure`.
    Closed,
}

struct State {
    stage: Stage,
    capability: Capability,
    /// The array being made.
    out: Object,
    /// `None` for an array-like object.
    record: Option<IteratorRecord>,
    items: Value,
    map: Value,
    this_arg: Value,
    k: u64,
    length: u64,
    failure: Value,
}
impl NativeData for State {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.capability.trace(marker);
        marker.values(&[
            self.out.into(),
            self.items,
            self.map,
            self.this_arg,
            self.failure,
        ]);
        if let Some(record) = self.record {
            marker.values(&[record.iterator.into(), record.next]);
        }
    }
}

pub(super) fn from_async(rt: &mut Runtime, args: &Args) -> Result {
    let constructor = rt.intrinsic(Intrinsic::PromiseConstructor);
    let capability = rt.new_capability(constructor.into())?;
    let result = start(rt, args, capability);
    finish(rt, capability, result)?;
    Ok(capability.promise)
}

/// Settles the promise unless the function is waiting.
fn finish(rt: &mut Runtime, capability: Capability, result: Result<Option<Value>>) -> Result<()> {
    match rt.catch(result)? {
        Ok(None) => {}
        Ok(Some(value)) => {
            rt.call(capability.resolve, Value::UNDEFINED, &[value])?;
        }
        Err(error) => {
            rt.call(capability.reject, Value::UNDEFINED, &[error])?;
        }
    }
    Ok(())
}

fn start(rt: &mut Runtime, args: &Args, capability: Capability) -> Result<Option<Value>> {
    let (items, map) = (args.get(0), args.get(1));
    if !map.is_undefined() {
        callback(rt, map)?;
    }
    let (async_key, key) = (rt.symbols.async_iterator, rt.symbols.iterator);
    let mut record = None;
    if let Some(method) = rt.get_method(items, PropertyKey::symbol(async_key))? {
        record = Some(rt.iterator_from_method(items, method)?);
    } else if let Some(method) = rt.get_method(items, PropertyKey::symbol(key))? {
        let sync = rt.iterator_from_method(items, method)?;
        record = Some(rt.async_from_sync_iterator(sync)?);
    }
    let (out, items, length, stage) = if record.is_some() {
        (
            construct_or_array(rt, args.this, None)?,
            items,
            0,
            Stage::Next,
        )
    } else {
        let items = rt.to_object(items)?;
        let length = rt.length_of(items)?;
        let out = construct_or_array(rt, args.this, Some(length))?;
        (out, items.into(), length, Stage::Element)
    };
    let state = rt.new_internal(State {
        stage,
        capability,
        out,
        record,
        items,
        map,
        this_arg: args.get(2),
        k: 0,
        length,
        failure: Value::UNDEFINED,
    });
    run(rt, state, Ok(Value::UNDEFINED))
}

/// Goes on when `value` settles.
fn wait(rt: &mut Runtime, mut state: Internal<State>, stage: Stage, value: Value) -> Result<()> {
    let promise = rt.promise_resolve(value)?;
    state.stage = stage;
    rt.promise_callback(promise, settled, state.to_value());
    Ok(())
}

fn settled(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let state = Internal::<State>::from_value(data).expect("made by `wait`");
    let result = run(rt, state, if rejected { Err(value) } else { Ok(value) });
    finish(rt, state.capability, result)
}

/// Runs until something has to be awaited, which is `None`, or to the end.
fn run(
    rt: &mut Runtime,
    mut state: Internal<State>,
    awaited: std::result::Result<Value, Value>,
) -> Result<Option<Value>> {
    let stage = state.stage;
    let value = match (awaited, stage) {
        (_, Stage::Closed) => return rt.throw(state.failure),
        (Ok(value), _) => value,
        (Err(error), Stage::Mapped) => {
            let error = rt.throw(error);
            return close(rt, state, error);
        }
        (Err(error), _) => return rt.throw(error),
    };
    match stage {
        Stage::Next | Stage::Element => {}
        Stage::Result => {
            let Some(result) = value.as_object() else {
                let what = rt.describe(value);
                return rt.throw_type(&format!("Iterator result {what} is not an object"));
            };
            if to_boolean(rt.get(result, rt.names.done)?) {
                set_length(rt, state.out, state.k)?;
                return Ok(Some(state.out.into()));
            }
            let value = rt.get(result, rt.names.value)?;
            if !state.map.is_undefined() {
                let waiting = map(rt, state, value);
                return close(rt, state, waiting);
            }
            let stored = create(rt, state.out, state.k, value);
            if stored.is_err() {
                return close(rt, state, stored);
            }
            state.k += 1;
        }
        Stage::Value if !state.map.is_undefined() => {
            map(rt, state, value)?;
            return Ok(None);
        }
        Stage::Value | Stage::Mapped => {
            let stored = create(rt, state.out, state.k, value);
            if stored.is_err() {
                return close(rt, state, stored);
            }
            state.k += 1;
        }
        Stage::Closed => unreachable!("handled above"),
    }
    if let Some(record) = state.record {
        let result = rt.call(record.next, record.iterator.into(), &[])?;
        wait(rt, state, Stage::Result, result)?;
        return Ok(None);
    }
    if state.k >= state.length {
        set_length(rt, state.out, state.length)?;
        return Ok(Some(state.out.into()));
    }
    let items = state.items.as_object().expect("converted at the start");
    let value = get(rt, items, state.k)?;
    wait(rt, state, Stage::Value, value)?;
    Ok(None)
}

fn map(rt: &mut Runtime, state: Internal<State>, value: Value) -> Result<()> {
    let mapped = rt.call(state.map, state.this_arg, &[value, number(state.k)])?;
    wait(rt, state, Stage::Mapped, mapped)
}

/// `AsyncIteratorClose` if `result` is an error. It wins over whatever goes
/// wrong here.
fn close(
    rt: &mut Runtime,
    mut state: Internal<State>,
    result: Result<()>,
) -> Result<Option<Value>> {
    let (Err(throw), Some(record)) = (result, state.record) else {
        return result.map(|()| None);
    };
    if rt.uncatchable {
        return Err(throw);
    }
    state.failure = rt.take_exception();
    let iterator = record.iterator.into();
    let closing = rt
        .get_method(iterator, rt.names.return_)
        .and_then(|method| {
            let Some(method) = method else {
                return Ok(false);
            };
            let result = rt.call(method, iterator, &[])?;
            wait(rt, state, Stage::Closed, result).map(|()| true)
        });
    if let Ok(true) = rt.catch(closing)? {
        return Ok(None);
    }
    rt.throw(state.failure)
}
