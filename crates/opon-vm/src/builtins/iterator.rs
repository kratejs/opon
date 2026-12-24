//! `Iterator`, `%IteratorPrototype%`, `%AsyncIteratorPrototype%` and iterator
//! helpers.

mod helper;
mod zip;

pub(crate) use helper::{init_helper, step as step_helper};

use super::array;
use crate::caller::Caller;
use crate::convert::{same_value_zero, to_boolean};
use crate::error::ErrorKind;
use crate::function::{Args, is_callable};
use crate::heap::Marker;
use crate::iterate::IteratorRecord;
use crate::object::{List, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::{MAX_LENGTH, StringBuilder};
use crate::symbol::PropertyKey;
use crate::value::Value;

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::IteratorPrototype, Intrinsic::ObjectPrototype, 19);
    let which = Intrinsic::IteratorConstructor;
    let ctor = rt.new_builtin_class(which, "Iterator", 0, construct, proto, 4);
    rt.define_methods(
        ctor,
        &[
            ("concat", 0, helper::concat),
            ("from", 1, from),
            ("zip", 1, zip::zip),
            ("zipKeyed", 1, zip::zip_keyed),
        ],
    );
    rt.define_methods(
        proto,
        &[
            ("every", 1, every),
            ("find", 1, find),
            ("forEach", 1, for_each),
            ("includes", 1, includes),
            ("join", 1, join),
            ("reduce", 1, reduce),
            ("some", 1, some),
            ("toArray", 0, to_array),
        ],
    );
    helper::init(rt, proto);
    rt.define_symbol_method(proto, rt.symbols.iterator, 0, return_this, attr::HIDDEN);
    rt.define_symbol_method(proto, rt.symbols.dispose, 0, dispose, attr::HIDDEN);
    // Accessors, so that assigning to an object that inherits from it works as
    // before there was an `Iterator`.
    let key = rt.names.constructor;
    rt.define_accessor(proto, key, Some(get_constructor), Some(set_constructor), 0);
    let key = PropertyKey::symbol(rt.symbols.to_string_tag);
    rt.define_accessor(proto, key, Some(get_tag), Some(set_tag), 0);
}

pub(crate) fn init_wrap(rt: &mut Runtime) {
    let which = Intrinsic::WrapForValidIteratorPrototype;
    let wrap = rt.new_prototype(which, Intrinsic::IteratorPrototype, 2);
    rt.define_methods(wrap, &[("next", 0, wrap_next), ("return", 0, wrap_return)]);
}

pub(crate) fn init_async(rt: &mut Runtime) {
    let which = Intrinsic::AsyncIteratorPrototype;
    let proto = rt.new_prototype(which, Intrinsic::ObjectPrototype, 2);
    rt.define_symbol_method(
        proto,
        rt.symbols.async_iterator,
        0,
        return_this,
        attr::HIDDEN,
    );
    rt.define_symbol_method(
        proto,
        rt.symbols.async_dispose,
        0,
        async_dispose,
        attr::HIDDEN,
    );
}

fn return_this(_: &mut Runtime, args: &Args) -> Result {
    Ok(args.this)
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    if args.new_target.is_undefined() {
        return rt.throw_type("Constructor Iterator requires 'new'");
    }
    if args.new_target == args.callee.into() {
        return rt.throw_type("Abstract class Iterator not directly constructable");
    }
    let proto = rt.prototype_for(args.new_target, Intrinsic::IteratorPrototype)?;
    Ok(rt.new_object_with_proto(Some(proto)).into())
}

// --- `constructor` and `Symbol.toStringTag` ---------------------------------------------

fn get_constructor(rt: &mut Runtime, _: &Args) -> Result {
    Ok(rt.intrinsic(Intrinsic::IteratorConstructor).into())
}
fn set_constructor(rt: &mut Runtime, args: &Args) -> Result {
    set_ignoring_prototype(rt, args, rt.names.constructor)
}
fn get_tag(rt: &mut Runtime, _: &Args) -> Result {
    Ok(rt.string_value("Iterator"))
}
fn set_tag(rt: &mut Runtime, args: &Args) -> Result {
    set_ignoring_prototype(rt, args, PropertyKey::symbol(rt.symbols.to_string_tag))
}

/// `SetterThatIgnoresPrototypeProperties`
fn set_ignoring_prototype(rt: &mut Runtime, args: &Args, key: PropertyKey) -> Result {
    let Some(this) = args.this.as_object() else {
        return rt.throw_type("Iterator.prototype setter called on non-object");
    };
    if this == rt.intrinsic(Intrinsic::IteratorPrototype) {
        return rt.throw_read_only(args.this, key);
    }
    if rt.get_own_property(this, key)?.is_none() {
        rt.create_data(this, key, args.get(0))?;
    } else {
        rt.set(this, key, args.get(0))?;
    }
    Ok(Value::UNDEFINED)
}

// --- Shared steps ---------------------------------------------------------------------------

/// `this` as an iterator whose `next` has not been read yet.
fn receiver(rt: &mut Runtime, args: &Args, method: &str) -> Result<IteratorRecord> {
    match args.this.as_object() {
        Some(iterator) => Ok(IteratorRecord {
            iterator,
            next: Value::UNDEFINED,
        }),
        None => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!(
                "Iterator.prototype.{method} called on non-object {what}"
            ))
        }
    }
}

/// `receiver` and its `next`, for a method whose first argument is a
/// function. The iterator is closed if that is not one.
fn with_callback(rt: &mut Runtime, args: &Args, method: &str) -> Result<IteratorRecord> {
    let record = receiver(rt, args, method)?;
    if !is_callable(args.get(0)) {
        let error = rt.throw_not_callable(args.get(0), None);
        return record.close_with(rt, error);
    }
    rt.iterator_direct(record.iterator)
}

/// `GetIteratorFlattenable`
fn flattenable(rt: &mut Runtime, value: Value, strings: bool) -> Result<IteratorRecord> {
    if !value.is_object() && !(strings && value.is_string()) {
        let what = rt.describe(value);
        return rt.throw_type(&format!("{what} is not an object"));
    }
    let key = PropertyKey::symbol(rt.symbols.iterator);
    match rt.get_method(value, key)? {
        Some(method) => rt.iterator_from_method(value, method),
        None => match value.as_object() {
            Some(iterator) => rt.iterator_direct(iterator),
            None => {
                let what = rt.describe(value);
                rt.throw_type(&format!("{what} is not an object"))
            }
        },
    }
}

// --- Methods that use the iterator up ---------------------------------------------------------

fn to_array(rt: &mut Runtime, args: &Args) -> Result {
    let record = receiver(rt, args, "toArray")?;
    let record = rt.iterator_direct(record.iterator)?;
    let mut list = List::new(rt);
    while let Some(value) = record.step(rt)? {
        list.push(rt, value);
        rt.check_memory()?;
    }
    Ok(list.into_array(rt).into())
}

/// Calls the function for each value until `stop` accepts what it returned.
/// Then closes the iterator and returns that value.
fn visit(
    rt: &mut Runtime,
    args: &Args,
    method: &str,
    stop: impl Fn(Value) -> bool,
) -> Result<Option<Value>> {
    let record = with_callback(rt, args, method)?;
    let f = Caller::new(args.get(0));
    let (mut counter, mut last, mut stopped) = (0usize, Value::UNDEFINED, false);
    call_with_steps(rt, &record, &f, |step, rt, returned| {
        if let Some(returned) = returned {
            if stop(returned) {
                stopped = true;
                return Ok(None);
            }
            counter += 1;
        }
        let next = step(rt)?;
        last = next.unwrap_or(last);
        Ok(next.map(|value| [value, counter.into()]))
    })?;
    if stopped {
        record.close(rt)?;
    }
    Ok(stopped.then_some(last))
}

/// `Caller::each` with values of an iterator: `next` gets a function that steps
/// it. If the callback throws, the iterator is closed; if stepping does, it is
/// done with.
fn call_with_steps<const N: usize>(
    rt: &mut Runtime,
    record: &IteratorRecord,
    f: &Caller,
    mut next: impl FnMut(
        &mut dyn FnMut(&mut Runtime) -> Result<Option<Value>>,
        &mut Runtime,
        Option<Value>,
    ) -> Result<Option<[Value; N]>>,
) -> Result<()> {
    let mut stepping = false;
    let ended = f.each(rt, Value::UNDEFINED, |rt, returned| {
        let mut step = |rt: &mut Runtime| {
            stepping = true;
            let value = record.step(rt)?;
            stepping = false;
            Ok(value)
        };
        next(&mut step, rt, returned)
    });
    if stepping {
        return ended;
    }
    record.close_with(rt, ended)
}

fn for_each(rt: &mut Runtime, args: &Args) -> Result {
    visit(rt, args, "forEach", |_| false)?;
    Ok(Value::UNDEFINED)
}
fn some(rt: &mut Runtime, args: &Args) -> Result {
    Ok(visit(rt, args, "some", to_boolean)?.is_some().into())
}
fn every(rt: &mut Runtime, args: &Args) -> Result {
    Ok(visit(rt, args, "every", |result| !to_boolean(result))?
        .is_none()
        .into())
}
fn find(rt: &mut Runtime, args: &Args) -> Result {
    Ok(visit(rt, args, "find", to_boolean)?.unwrap_or(Value::UNDEFINED))
}

fn reduce(rt: &mut Runtime, args: &Args) -> Result {
    let record = with_callback(rt, args, "reduce")?;
    let mut counter = 0usize;
    let mut result = match args.list.get(1) {
        Some(&initial) => initial,
        None => {
            counter = 1;
            match record.step(rt)? {
                Some(value) => value,
                None => return rt.throw_type("Reduce of a done iterator with no initial value"),
            }
        }
    };
    let f = Caller::new(args.get(0));
    call_with_steps(rt, &record, &f, |step, rt, returned| {
        if let Some(returned) = returned {
            result = returned;
            counter += 1;
        }
        let next = step(rt)?;
        Ok(next.map(|value| [result, value, counter.into()]))
    })?;
    Ok(result)
}

fn includes(rt: &mut Runtime, args: &Args) -> Result {
    let record = receiver(rt, args, "includes")?;
    let mut skip = 0.0;
    if !args.get(1).is_undefined() {
        let n = if args.get(1).is_number() {
            args.get(1).as_number()
        } else {
            f64::NAN
        };
        if n.is_nan() || n.is_finite() && n.fract() != 0.0 {
            let error = rt.throw_type("The number of skipped elements must be an integral Number");
            return record.close_with(rt, error);
        }
        if n < 0.0 || n.is_finite() && n > array::MAX_LENGTH as f64 {
            let error = rt.throw_range("The number of skipped elements is out of range");
            return record.close_with(rt, error);
        }
        skip = n;
    }
    let record = rt.iterator_direct(record.iterator)?;
    while let Some(value) = record.step(rt)? {
        if skip > 0.0 {
            skip -= 1.0;
        } else if same_value_zero(value, args.get(0)) {
            record.close(rt)?;
            return Ok(Value::TRUE);
        }
    }
    Ok(Value::FALSE)
}

fn join(rt: &mut Runtime, args: &Args) -> Result {
    let record = receiver(rt, args, "join")?;
    let separator = match args.get(0) {
        Value::UNDEFINED => rt.char_string(b',' as u16),
        value => {
            let text = rt.to_string(value);
            record.close_with(rt, text)?
        }
    };
    let record = rt.iterator_direct(record.iterator)?;
    let mut out = StringBuilder::new();
    let mut is_first = true;
    while let Some(value) = record.step(rt)? {
        if !std::mem::take(&mut is_first) {
            out.push_text(separator.text());
        }
        if !value.is_nullish() {
            let text = rt.to_string(value);
            out.push_text(record.close_with(rt, text)?.text());
        }
        if out.len() > MAX_LENGTH {
            let error = rt.throw_range("Invalid string length");
            return record.close_with(rt, error);
        }
    }
    Ok(out.finish(rt).into())
}

// --- Disposal -----------------------------------------------------------------------------------

fn dispose(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(method) = rt.get_method(args.this, rt.names.return_)? {
        rt.call(method, args.this, &[])?;
    }
    Ok(Value::UNDEFINED)
}

fn async_dispose(rt: &mut Runtime, args: &Args) -> Result {
    let constructor = rt.intrinsic(Intrinsic::PromiseConstructor);
    let capability = rt.new_capability(constructor.into())?;
    let returned = rt
        .get_method(args.this, rt.names.return_)
        .and_then(|method| {
            let Some(method) = method else {
                return Ok(None);
            };
            let result = rt.call(method, args.this, &[])?;
            rt.promise_resolve(result).map(Some)
        });
    match rt.catch(returned)? {
        Ok(None) => {
            rt.call(capability.resolve, Value::UNDEFINED, &[Value::UNDEFINED])?;
        }
        Ok(Some(promise)) => {
            let ignore =
                rt.new_native_closure(|_, _| Ok(Value::UNDEFINED), 1, [Value::UNDEFINED; 2]);
            rt.promise_then(promise, ignore.into(), Value::UNDEFINED, Some(capability));
        }
        Err(error) => {
            rt.call(capability.reject, Value::UNDEFINED, &[error])?;
        }
    }
    Ok(capability.promise)
}

// --- Iterator.from ----------------------------------------------------------------------------------

/// Data of `%WrapForValidIteratorPrototype%` objects.
struct Wrapped(IteratorRecord);
impl NativeData for Wrapped {
    const KIND: crate::cell::Kind = crate::cell::Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.0.iterator.into(), self.0.next]);
    }
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let record = flattenable(rt, args.get(0), true)?;
    let ctor = rt.intrinsic(Intrinsic::IteratorConstructor);
    if rt.ordinary_has_instance(ctor.into(), record.iterator.into())? {
        return Ok(record.iterator.into());
    }
    let proto = rt.intrinsic(Intrinsic::WrapForValidIteratorPrototype);
    Ok(rt.new_native(Some(proto), Wrapped(record)).into())
}

fn wrapped(rt: &mut Runtime, args: &Args) -> Result<IteratorRecord> {
    match args.this.as_object().and_then(Object::data::<Wrapped>) {
        Some(data) => Ok(data.0),
        None => rt.throw_error(ErrorKind::Type, "The receiver is not a wrapped iterator"),
    }
}
fn wrap_next(rt: &mut Runtime, args: &Args) -> Result {
    let record = wrapped(rt, args)?;
    rt.call(record.next, record.iterator.into(), &[])
}
fn wrap_return(rt: &mut Runtime, args: &Args) -> Result {
    let iterator = wrapped(rt, args)?.iterator.into();
    match rt.get_method(iterator, rt.names.return_)? {
        Some(method) => rt.call(method, iterator, &[]),
        None => Ok(rt.iter_result(Value::UNDEFINED, true).into()),
    }
}
