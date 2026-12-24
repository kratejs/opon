//! `Promise`.

use super::species_getter;
use crate::Args;
use crate::cell::Kind;
use crate::error::ErrorKind;
use crate::function::{is_callable, is_constructor, native};
use crate::heap::Marker;
use crate::object::{Accessor, Internal, NativeData, Object};
use crate::promise::Capability;
use crate::props::KeyFilter;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::PromisePrototype, Intrinsic::ObjectPrototype, 5);
    let which = Intrinsic::PromiseConstructor;
    let ctor = rt.new_builtin_class(which, "Promise", 1, constructor, proto, 11);
    let mut realm = rt.realm;
    for (name, how) in [
        ("all", How::All),
        ("allSettled", How::AllSettled),
        ("any", How::Any),
        ("race", How::Race),
    ] {
        rt.define_method_fn(ctor, name, 1, combine, how as i32);
    }
    rt.define_method_fn(ctor, "allKeyed", 1, combine_keyed, How::All as i32);
    rt.define_method_fn(
        ctor,
        "allSettledKeyed",
        1,
        combine_keyed,
        How::AllSettled as i32,
    );
    rt.define_methods(
        ctor,
        &[
            ("reject", 1, reject),
            ("try", 1, try_),
            ("withResolvers", 0, with_resolvers),
        ],
    );
    let resolve = rt.define_method_fn(ctor, "resolve", 1, resolve, 0);
    realm.set(Intrinsic::PromiseResolve, resolve);
    let species = PropertyKey::symbol(rt.symbols.species);
    rt.define_accessor(ctor, species, Some(species_getter), None, 0);

    let then = rt.define_method_fn(proto, "then", 2, then, 0);
    realm.set(Intrinsic::PromiseThen, then);
    rt.define_methods(proto, &[("catch", 1, catch), ("finally", 1, finally)]);
    rt.define_tag(proto, "Promise");
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_construct() {
        return rt.throw_type("Promise constructor cannot be invoked without 'new'");
    }
    let executor = args.get(0);
    if !is_callable(executor) {
        let what = rt.describe(executor);
        return rt.throw_type(&format!("Promise resolver {what} is not a function"));
    }
    let proto = rt.prototype_for(args.new_target, Intrinsic::PromisePrototype)?;
    let promise = rt.new_promise_with_proto(proto);
    let (resolve, reject) = rt.resolving_functions(promise);
    let result = rt.call(executor, Value::UNDEFINED, &[resolve.into(), reject.into()]);
    if let Err(error) = rt.catch(result)? {
        rt.call(reject.into(), Value::UNDEFINED, &[error])?;
    }
    Ok(promise.into())
}

// ---------------------------------------------------------------------------
// The prototype

/// `SpeciesConstructor(promise, %Promise%)`; `None` for `%Promise%` itself.
pub(crate) fn species(rt: &mut Runtime, promise: Object) -> Result<Option<Value>> {
    let default = rt.intrinsic(Intrinsic::PromiseConstructor);
    let ctor = rt.get(promise, rt.names.constructor)?;
    if ctor.is_undefined() {
        return Ok(None);
    }
    let Some(ctor) = ctor.as_object() else {
        return rt.throw_type("The .constructor property is not an object");
    };
    let key = PropertyKey::symbol(rt.symbols.species);
    if ctor == default {
        // Do not call the getter if it is the original one.
        let shape = ctor.shape(rt);
        if let Some((slot, attrs)) = shape.lookup(key)
            && attrs & attr::ACCESSOR != 0
        {
            // SAFETY: the attribute says so.
            let getter = unsafe { Accessor::from_slot(ctor.slot(shape, slot)) }.get();
            if let Some(getter) = getter.as_object()
                && getter.kind() == Kind::NativeFunction
                && std::ptr::fn_addr_eq(
                    native(getter).function,
                    species_getter as crate::function::NativeFn,
                )
            {
                return Ok(None);
            }
        }
    }
    let species = rt.get(ctor, key)?;
    if species.is_nullish() || species == default.into() {
        return Ok(None);
    }
    if !is_constructor(species) {
        return rt.throw_type("object.constructor[Symbol.species] is not a constructor");
    }
    Ok(Some(species))
}

fn then_with(
    rt: &mut Runtime,
    promise: Object,
    species: Option<Value>,
    fulfilled: Value,
    rejected: Value,
) -> Result {
    match species {
        None => Ok(rt.promise_derive(promise, fulfilled, rejected).into()),
        Some(species) => {
            let capability = rt.new_capability(species)?;
            rt.promise_then(promise, fulfilled, rejected, Some(capability));
            Ok(capability.promise)
        }
    }
}

fn then(rt: &mut Runtime, args: &Args) -> Result {
    let Some(promise) = args.this.as_object().filter(|o| o.kind() == Kind::Promise) else {
        let what = rt.describe(args.this);
        return rt.throw_type(&format!(
            "Method Promise.prototype.then called on incompatible receiver {what}"
        ));
    };
    let species = species(rt, promise)?;
    then_with(rt, promise, species, args.get(0), args.get(1))
}

fn catch(rt: &mut Runtime, args: &Args) -> Result {
    rt.invoke(args.this, rt.names.then, &[Value::UNDEFINED, args.get(0)])
}

fn finally(rt: &mut Runtime, args: &Args) -> Result {
    let Some(promise) = args.this.as_object() else {
        return rt.throw_type("Promise.prototype.finally called on a non-object");
    };
    let default = rt.intrinsic(Intrinsic::PromiseConstructor);
    let ctor = rt.species_constructor(promise, default)?;
    let on_finally = args.get(0);
    let (fulfilled, rejected) = if is_callable(on_finally) {
        let fulfilled = rt.new_native_closure(then_finally, 1, [on_finally, ctor]);
        let rejected = rt.new_native_closure(catch_finally, 1, [on_finally, ctor]);
        (fulfilled.into(), rejected.into())
    } else {
        (on_finally, on_finally)
    };
    rt.invoke(args.this, rt.names.then, &[fulfilled, rejected])
}

fn then_finally(rt: &mut Runtime, args: &Args) -> Result {
    after_finally(rt, args, |_, args| Ok(args.data(0)))
}
fn catch_finally(rt: &mut Runtime, args: &Args) -> Result {
    after_finally(rt, args, |rt, args| rt.throw(args.data(0)))
}
/// Calls the `finally` handler, waits for what it returns, then goes on as
/// the original promise did.
fn after_finally(rt: &mut Runtime, args: &Args, go_on: crate::function::NativeFn) -> Result {
    let result = rt.call(args.data(0), Value::UNDEFINED, &[])?;
    let promise = resolve_with(rt, args.data(1), result)?;
    let go_on = rt.new_native_closure(go_on, 0, [args.get(0), Value::UNDEFINED]);
    rt.invoke(promise, rt.names.then, &[go_on.into()])
}

// ---------------------------------------------------------------------------
// Static methods

fn is_default(rt: &mut Runtime, ctor: Value) -> bool {
    ctor == rt.intrinsic(Intrinsic::PromiseConstructor).into()
}

/// `PromiseResolve`
fn resolve_with(rt: &mut Runtime, ctor: Value, value: Value) -> Result {
    if is_default(rt, ctor) {
        let promise = rt.promise_resolve(value)?;
        rt.check_terminated()?;
        return Ok(promise.into());
    }
    if let Some(o) = value.as_object()
        && o.kind() == Kind::Promise
        && rt.get(o, rt.names.constructor)? == ctor
    {
        return Ok(value);
    }
    let capability = rt.new_capability(ctor)?;
    rt.call(capability.resolve, Value::UNDEFINED, &[value])?;
    Ok(capability.promise)
}

fn resolve(rt: &mut Runtime, args: &Args) -> Result {
    if !args.this.is_object() {
        return rt.throw_type("PromiseResolve called on non-object");
    }
    resolve_with(rt, args.this, args.get(0))
}

fn reject(rt: &mut Runtime, args: &Args) -> Result {
    reject_with(rt, args.this, args.get(0))
}

fn reject_with(rt: &mut Runtime, ctor: Value, reason: Value) -> Result {
    if is_default(rt, ctor) {
        let promise = rt.new_promise();
        rt.reject_promise(promise, reason);
        return Ok(promise.into());
    }
    let capability = rt.new_capability(ctor)?;
    rt.call(capability.reject, Value::UNDEFINED, &[reason])?;
    Ok(capability.promise)
}

fn try_(rt: &mut Runtime, args: &Args) -> Result {
    if !args.this.is_object() {
        return rt.throw_type("Promise.try called on non-object");
    }
    let result = rt.call(
        args.get(0),
        Value::UNDEFINED,
        args.list.get(1..).unwrap_or(&[]),
    );
    match rt.catch(result)? {
        Ok(value) => resolve_with(rt, args.this, value),
        Err(error) => reject_with(rt, args.this, error),
    }
}

fn with_resolvers(rt: &mut Runtime, args: &Args) -> Result {
    let capability = rt.new_capability(args.this)?;
    let result = rt.new_object();
    for (name, value) in [
        ("promise", capability.promise),
        ("resolve", capability.resolve),
        ("reject", capability.reject),
    ] {
        let key = rt.key(name);
        rt.put_own(result, key, value, attr::ALL);
    }
    Ok(result.into())
}

// ---------------------------------------------------------------------------
// Combinators

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    All,
    AllSettled,
    Any,
    Race,
}
impl How {
    fn from_magic(magic: i32) -> How {
        [How::All, How::AllSettled, How::Any, How::Race][magic as usize]
    }
}

/// What the promises given to one call have in common.
struct Combined {
    how: How,
    /// Results so far, or errors for `any`.
    values: Vec<Value>,
    /// Property keys of the results, for the keyed variants.
    keys: Option<Vec<Value>>,
    /// Promises that have not settled, and one while there may be more.
    remaining: usize,
    capability: Capability,
}
impl NativeData for Combined {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&self.values);
        self.keys.iter().for_each(|keys| marker.values(keys));
        self.capability.trace(marker);
        marker.external += self.values.capacity() * 8;
    }
}

/// One promise's place in the results.
struct Element {
    combined: Internal<Combined>,
    index: usize,
    called: bool,
}
impl NativeData for Element {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.combined.as_cell());
    }
}

/// `{ status, value }` or `{ status, reason }`
fn settled_record(rt: &mut Runtime, value: Value, rejected: bool) -> Value {
    let record = rt.new_object();
    let (status, name) = if rejected {
        ("rejected", "reason")
    } else {
        ("fulfilled", "value")
    };
    let (status_key, status) = (rt.key("status"), rt.string_value(status));
    rt.put_own(record, status_key, status, attr::ALL);
    let key = rt.key(name);
    rt.put_own(record, key, value, attr::ALL);
    record.into()
}

/// Notes one promise's outcome. This is the only thing its two functions do.
fn element_done(
    rt: &mut Runtime,
    mut element: Internal<Element>,
    value: Value,
    rejected: bool,
) -> Result<()> {
    if std::mem::replace(&mut element.called, true) {
        return Ok(());
    }
    let mut combined = element.combined;
    let value = match combined.how {
        How::AllSettled => settled_record(rt, value, rejected),
        _ => value,
    };
    combined.values[element.index] = value;
    one_less(rt, combined)
}

/// Settles the result if that was the last promise.
fn one_less(rt: &mut Runtime, mut combined: Internal<Combined>) -> Result<()> {
    combined.remaining -= 1;
    if combined.remaining > 0 {
        return Ok(());
    }
    let capability = combined.capability;
    // Tracing reads the vectors, so they stay in place until copied.
    let result = match &combined.keys {
        Some(keys) => {
            let result = rt.new_object_with_proto(None);
            for i in 0..keys.len() {
                let key = rt.to_property_key(combined.keys.as_ref().unwrap()[i])?;
                rt.create_data(result, key, combined.values[i])?;
            }
            result
        }
        None => rt.new_array_from(&combined.values),
    };
    if combined.how == How::Any {
        let error = aggregate(rt, result);
        rt.call(capability.reject, Value::UNDEFINED, &[error])?;
    } else {
        rt.call(capability.resolve, Value::UNDEFINED, &[result.into()])?;
    }
    Ok(())
}

fn aggregate(rt: &mut Runtime, errors: Object) -> Value {
    let error = rt.new_error(ErrorKind::Aggregate, "All promises were rejected");
    rt.put_own(error, rt.names.errors, errors.into(), attr::HIDDEN);
    error.into()
}

/// A resolve or reject element function. The second datum tells which.
fn element_function(rt: &mut Runtime, args: &Args) -> Result {
    let element = Internal::<Element>::from_value(args.data(0)).expect("set when made");
    element_done(rt, element, args.get(0), args.data(1).as_bool())?;
    Ok(Value::UNDEFINED)
}

/// The same as a reaction, when nobody could have seen the functions.
fn element_settled(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let element = Internal::<Element>::from_value(data).expect("set when made");
    let combined = element.combined;
    let capability = combined.capability;
    let direct = match combined.how {
        How::All if rejected => Some(capability.reject),
        How::Any if !rejected => Some(capability.resolve),
        _ => None,
    };
    match direct {
        Some(f) => rt.call(f, Value::UNDEFINED, &[value]).map(drop),
        None => element_done(rt, element, value, rejected),
    }
}

/// `GetPromiseResolve`
fn promise_resolve_of(rt: &mut Runtime, ctor: Value) -> Result {
    let object = ctor.as_object().expect("constructors are objects");
    let resolve = rt.get(object, rt.names.resolve)?;
    if !is_callable(resolve) {
        return rt.throw_type("Promise resolve or reject function is not callable");
    }
    Ok(resolve)
}

/// The part of a combinator that runs for each value.
#[derive(Clone, Copy)]
struct Subscriber {
    ctor: Value,
    resolve: Value,
    combined: Internal<Combined>,
    /// `ctor` and `resolve` are the original ones.
    plain: bool,
}
impl Subscriber {
    fn new(
        rt: &mut Runtime,
        ctor: Value,
        resolve: Value,
        combined: Internal<Combined>,
    ) -> Subscriber {
        let plain =
            is_default(rt, ctor) && resolve == rt.intrinsic(Intrinsic::PromiseResolve).into();
        Subscriber {
            ctor,
            resolve,
            combined,
            plain,
        }
    }

    fn add(self, rt: &mut Runtime, value: Value) -> Result<()> {
        let Subscriber {
            ctor,
            resolve,
            mut combined,
            plain,
        } = self;
        let how = combined.how;
        // With the original methods nothing else in the loop checks.
        rt.check_memory()?;
        let index = combined.values.len();
        if how != How::Race {
            combined.values.push(Value::UNDEFINED);
        }
        let next = if plain {
            resolve_with(rt, ctor, value)?
        } else {
            rt.call(resolve, ctor, &[value])?
        };
        let capability = combined.capability;
        let element = if how == How::Race {
            None
        } else {
            combined.remaining += 1;
            Some(rt.new_internal(Element {
                combined,
                index,
                called: false,
            }))
        };
        let then = rt.get_v(next, rt.names.then)?;
        let mut promise = None;
        if then == rt.intrinsic(Intrinsic::PromiseThen).into()
            && let Some(o) = next.as_object()
            && o.kind() == Kind::Promise
        {
            let species = species(rt, o)?;
            if let (None, Some(element)) = (species, element) {
                rt.promise_callback(o, element_settled, element.to_value());
                return Ok(());
            }
            promise = Some((o, species));
        }
        let mut function = |rejected: bool| -> Value {
            let data = [
                element.expect("not a race").to_value(),
                Value::bool(rejected),
            ];
            rt.new_native_closure(element_function, 1, data).into()
        };
        let (fulfilled, rejected) = match how {
            How::All => (function(false), capability.reject),
            How::AllSettled => {
                let fulfilled = function(false);
                (fulfilled, function(true))
            }
            How::Any => (capability.resolve, function(true)),
            How::Race => (capability.resolve, capability.reject),
        };
        match promise {
            Some((promise, species)) => then_with(rt, promise, species, fulfilled, rejected)?,
            None if is_callable(then) => rt.call(then, next, &[fulfilled, rejected])?,
            None => rt.throw_not_callable(then, Some(rt.names.then))?,
        };
        Ok(())
    }
}

/// `IfAbruptRejectPromise`, and the promise to return.
fn promise_or_reject(rt: &mut Runtime, capability: Capability, result: Result<()>) -> Result {
    if let Err(error) = rt.catch(result)? {
        rt.call(capability.reject, Value::UNDEFINED, &[error])?;
    }
    Ok(capability.promise)
}

fn combine(rt: &mut Runtime, args: &Args) -> Result {
    let capability = rt.new_capability(args.this)?;
    let result = subscribe_all(rt, args, capability);
    promise_or_reject(rt, capability, result)
}

fn subscribe_all(rt: &mut Runtime, args: &Args, capability: Capability) -> Result<()> {
    let resolve = promise_resolve_of(rt, args.this)?;
    let how = How::from_magic(args.magic());
    let combined = rt.new_internal(Combined {
        how,
        values: Vec::new(),
        keys: None,
        remaining: 1,
        capability,
    });
    let subscriber = Subscriber::new(rt, args.this, resolve, combined);
    rt.iterate(args.get(0), |rt, value| subscriber.add(rt, value))?;
    if how == How::Race {
        Ok(())
    } else {
        one_less(rt, combined)
    }
}

fn combine_keyed(rt: &mut Runtime, args: &Args) -> Result {
    let capability = rt.new_capability(args.this)?;
    let result = subscribe_keyed(rt, args, capability);
    promise_or_reject(rt, capability, result)
}

fn subscribe_keyed(rt: &mut Runtime, args: &Args, capability: Capability) -> Result<()> {
    let resolve = promise_resolve_of(rt, args.this)?;
    let Some(promises) = args.get(0).as_object() else {
        let what = rt.describe(args.get(0));
        return rt.throw_type(&format!("{what} is not an object"));
    };
    let how = How::from_magic(args.magic());
    let keys = Some(Vec::new());
    let mut combined = rt.new_internal(Combined {
        how,
        values: Vec::new(),
        keys,
        remaining: 1,
        capability,
    });
    let subscriber = Subscriber::new(rt, args.this, resolve, combined);
    let keys = rt.own_keys(promises, KeyFilter::All)?;
    for &key in keys.iter() {
        let property_key = rt.to_property_key(key)?;
        if rt
            .get_own_property(promises, property_key)?
            .is_some_and(|p| p.is_enumerable())
        {
            let value = rt.get(promises, property_key)?;
            combined.keys.as_mut().expect("set above").push(key);
            subscriber.add(rt, value)?;
        }
    }
    one_less(rt, combined)
}
