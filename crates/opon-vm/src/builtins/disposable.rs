//! `DisposableStack` and `AsyncDisposableStack`.

use crate::Args;
use crate::cell::Kind;
use crate::function::{NativeFn, is_callable};
use crate::heap::Marker;
use crate::object::{Data, Internal, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::runtime_fn::{Disposables, THROW};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;

/// Both sorts of stack, told apart by type as well.
struct Stack<const ASYNC: bool> {
    /// None once disposed.
    list: Option<Internal<Disposables>>,
}
impl<const ASYNC: bool> NativeData for Stack<ASYNC> {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        self.list
            .iter()
            .for_each(|list| marker.mark(list.as_cell()));
    }
}

const fn class_name(is_async: bool) -> &'static str {
    if is_async {
        "AsyncDisposableStack"
    } else {
        "DisposableStack"
    }
}
const fn class(is_async: bool) -> Intrinsic {
    if is_async {
        Intrinsic::AsyncDisposableStackConstructor
    } else {
        Intrinsic::DisposableStackConstructor
    }
}
const fn prototype(is_async: bool) -> Intrinsic {
    if is_async {
        Intrinsic::AsyncDisposableStackPrototype
    } else {
        Intrinsic::DisposableStackPrototype
    }
}

pub(crate) fn init(rt: &mut Runtime) {
    let dispose = PropertyKey::symbol(rt.symbols.dispose);
    init_stack::<false>(rt, "dispose", dispose_all, dispose);
}
pub(crate) fn init_async(rt: &mut Runtime) {
    let dispose = PropertyKey::symbol(rt.symbols.async_dispose);
    init_stack::<true>(rt, "disposeAsync", dispose_async, dispose);
}

fn init_stack<const ASYNC: bool>(rt: &mut Runtime, name: &str, f: NativeFn, symbol: PropertyKey) {
    let proto = rt.new_prototype(prototype(ASYNC), Intrinsic::ObjectPrototype, 9);
    let class_name = class_name(ASYNC);
    rt.new_builtin_class(class(ASYNC), class_name, 0, constructor::<ASYNC>, proto, 0);
    rt.define_methods(
        proto,
        &[
            ("adopt", 2, adopt::<ASYNC>),
            ("defer", 1, defer::<ASYNC>),
            ("move", 0, move_::<ASYNC>),
            ("use", 1, use_::<ASYNC>),
        ],
    );
    let f = rt.define_method_fn(proto, name, 0, f, 0);
    rt.put_own(proto, symbol, f.into(), attr::HIDDEN);
    rt.define_getter(proto, "disposed", disposed::<ASYNC>);
    rt.define_tag(proto, class_name);
}

fn new_stack<const ASYNC: bool>(
    rt: &mut Runtime,
    proto: Object,
    list: Internal<Disposables>,
) -> Value {
    rt.new_native(Some(proto), Stack::<ASYNC> { list: Some(list) })
        .into()
}

fn constructor<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, class_name(ASYNC))?;
    let proto = rt.prototype_for(args.new_target, prototype(ASYNC))?;
    let list = rt.new_internal(Disposables::default());
    Ok(new_stack::<ASYNC>(rt, proto, list))
}

fn this_stack<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result<Data<Stack<ASYNC>>> {
    match args.this.as_object().and_then(|o| o.data()) {
        Some(stack) => Ok(stack),
        None => {
            let (class, what) = (class_name(ASYNC), rt.describe(args.this));
            rt.throw_type(&format!(
                "{class} method called on incompatible receiver {what}"
            ))
        }
    }
}

/// The resources of a stack that must not be disposed yet.
fn this_list<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result<Internal<Disposables>> {
    match this_stack::<ASYNC>(rt, args)?.list {
        Some(list) => Ok(list),
        None => rt.throw_reference(&format!("{} already disposed", class_name(ASYNC))),
    }
}

fn disposed<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_stack::<ASYNC>(rt, args)?.list.is_none().into())
}

fn use_<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result {
    let list = this_list::<ASYNC>(rt, args)?;
    rt.add_disposable(list, args.get(0), ASYNC, None)?;
    Ok(args.get(0))
}

fn check_callback(rt: &mut Runtime, f: Value) -> Result<()> {
    if is_callable(f) {
        return Ok(());
    }
    rt.throw_not_callable(f, None)
}

fn adopt<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result {
    let list = this_list::<ASYNC>(rt, args)?;
    check_callback(rt, args.get(1))?;
    let method = rt.new_native_closure(
        |rt, args| rt.call(args.data(0), Value::UNDEFINED, &[args.data(1)]),
        0,
        [args.get(1), args.get(0)],
    );
    rt.add_disposable(list, Value::UNDEFINED, ASYNC, Some(method.into()))?;
    Ok(args.get(0))
}

fn defer<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result {
    let list = this_list::<ASYNC>(rt, args)?;
    check_callback(rt, args.get(0))?;
    rt.add_disposable(list, Value::UNDEFINED, ASYNC, Some(args.get(0)))?;
    Ok(Value::UNDEFINED)
}

fn move_<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result {
    let list = this_list::<ASYNC>(rt, args)?;
    let proto = rt.intrinsic(prototype(ASYNC));
    let moved = new_stack::<ASYNC>(rt, proto, list);
    this_stack::<ASYNC>(rt, args)?.list = None;
    Ok(moved)
}

/// A completion that is not a throw, for `dispose_next`.
fn normal() -> [Value; 2] {
    [Value::int(THROW + 1), Value::UNDEFINED]
}

fn dispose_all(rt: &mut Runtime, args: &Args) -> Result {
    let Some(list) = this_stack::<false>(rt, args)?.list.take() else {
        return Ok(Value::UNDEFINED);
    };
    let mut completion = normal();
    rt.dispose_next(list, &mut completion)?;
    if completion[0] == Value::int(THROW) {
        return rt.throw(completion[1]);
    }
    Ok(Value::UNDEFINED)
}

/// A `disposeAsync` call under way.
struct Disposing {
    list: Internal<Disposables>,
    completion: [Value; 2],
    promise: Object,
}
impl NativeData for Disposing {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.list.as_cell());
        marker.values(&self.completion);
        marker.value(self.promise.into());
    }
}

fn dispose_async(rt: &mut Runtime, args: &Args) -> Result {
    let promise = rt.new_promise();
    let stack = this_stack::<true>(rt, args);
    match rt.catch(stack)? {
        Err(error) => rt.reject_promise(promise, error),
        Ok(mut stack) => match stack.list.take() {
            None => rt.resolve_promise(promise, Value::UNDEFINED),
            Some(list) => {
                let state = rt.new_internal(Disposing {
                    list,
                    completion: normal(),
                    promise,
                });
                go_on(rt, state)?;
            }
        },
    }
    Ok(promise.into())
}

/// Disposes of resources until one has to be waited for or none is left.
fn go_on(rt: &mut Runtime, mut state: Internal<Disposing>) -> Result<()> {
    loop {
        let (list, mut completion) = (state.list, state.completion);
        let pending = rt.dispose_next(list, &mut completion);
        state.completion = completion;
        let pending = pending?;
        if pending.is_empty() {
            if completion[0] == Value::int(THROW) {
                rt.reject_promise(state.promise, completion[1]);
            } else {
                rt.resolve_promise(state.promise, Value::UNDEFINED);
            }
            return Ok(());
        }
        let promise = rt.promise_resolve(pending);
        match rt.catch(promise)? {
            Ok(promise) => {
                rt.promise_callback(promise, awaited, state.to_value());
                return Ok(());
            }
            Err(error) => {
                rt.fold_error(error, &mut completion);
                state.completion = completion;
            }
        }
    }
}

fn awaited(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let mut state = Internal::<Disposing>::from_value(data).expect("set by `go_on`");
    if rejected {
        let mut completion = state.completion;
        rt.fold_error(value, &mut completion);
        state.completion = completion;
    }
    go_on(rt, state)
}
