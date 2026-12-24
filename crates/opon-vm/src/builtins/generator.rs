//! Generators, async generators and async-from-sync iterators.

use crate::Args;
use crate::cell::Kind;
use crate::function::NativeFn;
use crate::heap::Marker;
use crate::iterate::{AsyncFromSyncData, IteratorRecord};
use crate::object::{NativeData, Object};
use crate::promise::GeneratorData;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::value::Value;
use opon_bytecode::isa::resume;

/// Generators and the prototype of their functions, which refer to each other.
pub(crate) fn init_sync(rt: &mut Runtime) {
    let next = init_kind(
        rt,
        "Generator",
        (Intrinsic::GeneratorPrototype, Intrinsic::IteratorPrototype),
        Intrinsic::GeneratorFunctionPrototype,
        super::function::generator_function,
        generator_method,
    );
    rt.realm.set(Intrinsic::GeneratorNext, next);
}

pub(crate) fn init_async(rt: &mut Runtime) {
    init_kind(
        rt,
        "AsyncGenerator",
        (
            Intrinsic::AsyncGeneratorPrototype,
            Intrinsic::AsyncIteratorPrototype,
        ),
        Intrinsic::AsyncGeneratorFunctionPrototype,
        super::function::async_generator_function,
        async_generator_method,
    );
}

pub(crate) fn init_async_function(rt: &mut Runtime) {
    let which = Intrinsic::AsyncFunctionPrototype;
    let proto = rt.new_prototype(which, Intrinsic::FunctionPrototype, 2);
    super::function::init_kind(rt, "AsyncFunction", super::function::async_function, proto);
}

pub(crate) fn init_from_sync(rt: &mut Runtime) {
    let which = Intrinsic::AsyncFromSyncIteratorPrototype;
    let proto = rt.new_prototype(which, Intrinsic::AsyncIteratorPrototype, 3);
    rt.define_methods(
        proto,
        &[
            ("next", 1, from_sync_next),
            ("return", 1, from_sync_return),
            ("throw", 1, from_sync_throw),
        ],
    );
}

/// Sets up a generator prototype, given with its parent, and the prototype of
/// its functions. Returns the `next` method.
fn init_kind(
    rt: &mut Runtime,
    name: &str,
    (proto, parent): (Intrinsic, Intrinsic),
    functions: Intrinsic,
    constructor: NativeFn,
    method: NativeFn,
) -> Object {
    let proto = rt.new_prototype(proto, parent, 5);
    let functions = rt.new_prototype(functions, Intrinsic::FunctionPrototype, 3);
    let kind = format!("{name}Function");
    super::function::init_kind(rt, &kind, constructor, functions);
    rt.put_own(
        functions,
        rt.names.prototype,
        proto.into(),
        attr::CONFIGURABLE,
    );
    rt.put_own(
        proto,
        rt.names.constructor,
        functions.into(),
        attr::CONFIGURABLE,
    );
    let next = rt.define_method_fn(proto, "next", 1, method, resume::NEXT);
    rt.define_method_fn(proto, "return", 1, method, resume::RETURN);
    rt.define_method_fn(proto, "throw", 1, method, resume::THROW);
    rt.define_tag(proto, name);
    next
}

fn generator_method(rt: &mut Runtime, args: &Args) -> Result {
    let (value, done) = rt.generator_resume(args.this, args.magic(), args.get(0))?;
    if !done
        && let Some(data) = args
            .this
            .as_object()
            .and_then(|o| o.data::<GeneratorData>())
        && data.coroutine.raw_result
    {
        // `yield*` hands on the inner iterator's own result object.
        return Ok(value);
    }
    Ok(rt.iter_result(value, done).into())
}

fn async_generator_method(rt: &mut Runtime, args: &Args) -> Result {
    rt.async_generator_request(args.this, args.magic(), args.get(0))
}

// ---------------------------------------------------------------------------
// %AsyncFromSyncIteratorPrototype%. User code never sees these objects, only
// what the methods do.

/// Waiting for the value of a synchronous iterator's result.
struct Unwrap {
    promise: Object,
    record: IteratorRecord,
    done: bool,
    /// Close the iterator if the value is a promise that rejects.
    close: bool,
}
impl NativeData for Unwrap {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[
            self.promise.into(),
            self.record.iterator.into(),
            self.record.next,
        ]);
    }
}

fn record_of(args: &Args) -> IteratorRecord {
    let data = args
        .this
        .as_object()
        .and_then(|o| o.data::<AsyncFromSyncData>());
    data.expect("only the runtime calls these").record
}

/// Runs `f` and returns `promise`, which gets the error if there is one.
fn settle_with(rt: &mut Runtime, f: impl FnOnce(&mut Runtime, Object) -> Result<()>) -> Result {
    let promise = rt.new_promise();
    let result = f(rt, promise);
    if let Err(error) = rt.catch(result)? {
        rt.reject_promise(promise, error);
    }
    Ok(promise.into())
}

/// `AsyncFromSyncIteratorContinuation`
fn unwrap(
    rt: &mut Runtime,
    result: Value,
    promise: Object,
    record: IteratorRecord,
    close: bool,
) -> Result<()> {
    let result = result.as_object().expect("checked by the callers");
    let done = rt.get(result, rt.names.done)?;
    let done = crate::convert::to_boolean(done);
    let value = rt.get(result, rt.names.value)?;
    let mut wrapper = rt.promise_resolve(value);
    if wrapper.is_err() && !done && close {
        wrapper = record.close_with(rt, wrapper);
    }
    let wrapper = wrapper?;
    let data = rt.new_internal(Unwrap {
        promise,
        record,
        done,
        close: close && !done,
    });
    rt.promise_callback(wrapper, unwrapped, data.to_value());
    Ok(())
}

fn unwrapped(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let data = crate::object::Internal::<Unwrap>::from_value(data).expect("made by `unwrap`");
    let (promise, record) = (data.promise, data.record);
    if !rejected {
        let result = rt.iter_result(value, data.done);
        rt.resolve_promise(promise, result.into());
        return rt.check_terminated();
    }
    let mut error = value;
    if data.close {
        let failed: Result<()> = rt.throw(value);
        let closed = record.close_with(rt, failed);
        if let Err(e) = rt.catch(closed)? {
            error = e;
        }
    }
    rt.reject_promise(promise, error);
    Ok(())
}

fn check_result(rt: &mut Runtime, result: Value) -> Result<()> {
    if result.is_object() {
        return Ok(());
    }
    let what = rt.describe(result);
    rt.throw_type(&format!("Iterator result {what} is not an object"))
}

fn from_sync_next(rt: &mut Runtime, args: &Args) -> Result {
    let record = record_of(args);
    settle_with(rt, |rt, promise| {
        let result = rt.call(record.next, record.iterator.into(), args.list)?;
        check_result(rt, result)?;
        unwrap(rt, result, promise, record, true)
    })
}

fn from_sync_return(rt: &mut Runtime, args: &Args) -> Result {
    let record = record_of(args);
    settle_with(rt, |rt, promise| {
        let iterator = record.iterator.into();
        let Some(method) = rt.get_method(iterator, rt.names.return_)? else {
            let result = rt.iter_result(args.get(0), true);
            rt.resolve_promise(promise, result.into());
            return rt.check_terminated();
        };
        let result = rt.call(method, iterator, args.list)?;
        check_result(rt, result)?;
        unwrap(rt, result, promise, record, false)
    })
}

fn from_sync_throw(rt: &mut Runtime, args: &Args) -> Result {
    let record = record_of(args);
    settle_with(rt, |rt, promise| {
        let iterator = record.iterator.into();
        let Some(method) = rt.get_method(iterator, rt.names.throw)? else {
            // The protocol was violated: let the iterator clean up.
            record.close(rt)?;
            return rt.throw_type("The iterator does not provide a 'throw' method");
        };
        let result = rt.call(method, iterator, args.list)?;
        check_result(rt, result)?;
        unwrap(rt, result, promise, record, true)
    })
}
