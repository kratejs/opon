//! Objects of the native side that JavaScript holds: requests and handles.
//!
//! Each such object carries a [`Wrap`]: its async ids and whatever Rust data
//! the class needs, as a [`WrapState`]. The classes `AsyncWrap` and
//! `HandleWrap` are the parents of those the bindings define:
//!
//! ```ignore
//! let ctor = wrap::class(rt, "Signal", Parent::Handle, construct, &[("start", start)]);
//! // in `construct`:
//! wrap::construct(rt, args, "SIGNALWRAP", Signal { number: 0 })
//! // in `start`:
//! let signal = wrap::state::<Signal>(rt, args.this)?;
//! ```

use crate::async_hooks::{AsyncIds, call_back, emit_destroy, new_resource};
use crate::env::env;
use crate::support::{class as new_class, new_target_prototype, set, symbol_key, throw_plain};
use opon_vm::cell::Kind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::object::{Data, NativeData};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::any::Any;

/// What a class keeps in its objects.
pub trait WrapState: Any {
    /// Visits every value the state refers to.
    fn trace(&self, _marker: &mut Marker) {}
    /// A handle is being closed: stop watching, close descriptors. What is
    /// left must not call back any more.
    fn close(&mut self, _rt: &mut Runtime, _this: Object) {}
    /// `ref()` or `unref()` was called on a handle.
    fn referenced(&mut self, _rt: &mut Runtime, _referenced: bool) {}
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HandleState {
    /// No handle, but a request.
    None,
    Open,
    Closing,
    Closed,
}

pub struct Wrap {
    pub ids: AsyncIds,
    pub provider: &'static str,
    handle: HandleState,
    pub is_referenced: bool,
    /// Whether the event loop waits for it while it is referenced.
    is_active: bool,
    state: Box<dyn WrapState>,
}
impl NativeData for Wrap {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        self.state.trace(marker);
    }
}

pub enum Parent {
    Async,
    Handle,
    /// Another class.
    Class(Object),
}

/// The two base classes.
struct Bases {
    asynchronous: Object,
    handle: Object,
}
impl NativeData for Bases {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.asynchronous.into(), self.handle.into()]);
    }
}

fn bases(rt: &mut Runtime) -> (Object, Object) {
    if let Some(bases) = rt.extension::<Bases>() {
        return (bases.asynchronous, bases.handle);
    }
    let construct: NativeFn = |rt, _| crate::support::illegal(rt);
    let asynchronous = new_class(
        rt,
        "AsyncWrap",
        None,
        construct,
        &[
            ("getAsyncId", |rt, args| Ok(this(rt, args)?.ids.id.into())),
            ("asyncReset", |rt, args| {
                let mut wrap = this(rt, args)?;
                emit_destroy(rt, wrap.ids.id);
                let object = args.this.as_object().expect("it has data");
                let resource = args.get(0).as_object().unwrap_or(object);
                wrap.ids = new_resource(rt, resource, wrap.provider);
                Ok(Value::UNDEFINED)
            }),
            ("getProviderType", |rt, args| {
                let provider = this(rt, args)?.provider;
                let i = crate::tables::PROVIDERS.iter().position(|p| *p == provider);
                Ok(Value::from(i.unwrap_or(0)))
            }),
        ],
    );
    let handle = new_class(
        rt,
        "HandleWrap",
        Some(asynchronous),
        construct,
        &[
            ("close", close),
            ("hasRef", |rt, args| {
                let wrap = this(rt, args)?;
                Ok((wrap.handle == HandleState::Open && wrap.is_referenced).into())
            }),
            ("ref", |rt, args| reference(rt, args, true)),
            ("unref", |rt, args| reference(rt, args, false)),
        ],
    );
    rt.set_extension(Bases {
        asynchronous,
        handle,
    });
    (asynchronous, handle)
}

/// Defines a class whose instances carry a [`Wrap`].
pub fn class(
    rt: &mut Runtime,
    name: &str,
    parent: Parent,
    construct: NativeFn,
    methods: &[(&str, NativeFn)],
) -> Object {
    let (asynchronous, handle) = bases(rt);
    let parent = match parent {
        Parent::Async => asynchronous,
        Parent::Handle => handle,
        Parent::Class(class) => class,
    };
    new_class(rt, name, Some(parent), construct, methods)
}
/// `class`, as a property of a binding.
pub fn define_class(
    rt: &mut Runtime,
    target: Object,
    name: &str,
    parent: Parent,
    construct: NativeFn,
    methods: &[(&str, NativeFn)],
) -> Object {
    let ctor = class(rt, name, parent, construct, methods);
    set(rt, target, name, ctor.into());
    ctor
}

fn new_wrap(
    rt: &mut Runtime,
    proto: Object,
    provider: &'static str,
    handle: HandleState,
    state: impl WrapState,
) -> Object {
    let wrap = Wrap {
        ids: AsyncIds::default(),
        provider,
        handle,
        is_referenced: true,
        is_active: false,
        state: Box::new(state),
    };
    let object = rt.new_native(Some(proto), wrap);
    let ids = new_resource(rt, object, provider);
    data(object).expect("just made").ids = ids;
    object
}

/// A request, in its constructor.
pub fn construct_request(
    rt: &mut Runtime,
    args: &Args,
    provider: &'static str,
    state: impl WrapState,
) -> Result {
    let proto = new_target_prototype(rt, args)?;
    Ok(new_wrap(rt, proto, provider, HandleState::None, state).into())
}
/// An object that is a resource only at times: it has no async id until
/// somebody sets `ids`.
pub fn construct_idle(
    rt: &mut Runtime,
    args: &Args,
    provider: &'static str,
    state: impl WrapState,
) -> Result {
    let proto = new_target_prototype(rt, args)?;
    let wrap = Wrap {
        ids: AsyncIds::default(),
        provider,
        handle: HandleState::None,
        is_referenced: true,
        is_active: false,
        state: Box::new(state),
    };
    Ok(rt.new_native(Some(proto), wrap).into())
}
/// A handle, in its constructor.
pub fn construct_handle(
    rt: &mut Runtime,
    args: &Args,
    provider: &'static str,
    state: impl WrapState,
) -> Result {
    let proto = new_target_prototype(rt, args)?;
    let object = new_wrap(rt, proto, provider, HandleState::Open, state);
    env(rt).event_loop.handles.push(object);
    Ok(object.into())
}
/// An object of `class` without calling its constructor.
pub fn new_request(
    rt: &mut Runtime,
    class: Object,
    provider: &'static str,
    state: impl WrapState,
) -> Object {
    let proto = crate::support::prototype_of(rt, class);
    new_wrap(rt, proto, provider, HandleState::None, state)
}
pub fn new_handle(
    rt: &mut Runtime,
    class: Object,
    provider: &'static str,
    state: impl WrapState,
) -> Object {
    let proto = crate::support::prototype_of(rt, class);
    let object = new_wrap(rt, proto, provider, HandleState::Open, state);
    env(rt).event_loop.handles.push(object);
    object
}

/// A request that has no use for state.
pub struct NoState;
impl WrapState for NoState {}

pub fn data(object: Object) -> Option<Data<Wrap>> {
    object.data::<Wrap>()
}
fn this(rt: &mut Runtime, args: &Args) -> Result<Data<Wrap>> {
    match args.this.as_object().and_then(data) {
        Some(wrap) => Ok(wrap),
        None => rt.throw_type("Illegal invocation"),
    }
}

/// The state of an object, if it is of the class that has a `T`. Do not hold
/// on to it across calls into JavaScript.
pub fn state_of<'a, T: WrapState>(object: Object) -> Option<&'a mut T> {
    let mut wrap = data(object)?;
    let state: &mut dyn Any = &mut *wrap.state;
    // SAFETY: the state is boxed and lives as long as the object, which the
    // caller has in hand.
    state
        .downcast_mut::<T>()
        .map(|state| unsafe { &mut *(state as *mut T) })
}
pub fn state<'a, T: WrapState>(rt: &mut Runtime, value: Value) -> Result<&'a mut T> {
    match value.as_object().and_then(state_of::<T>) {
        Some(state) => Ok(state),
        None => rt.throw_type("Illegal invocation"),
    }
}

// ---------------------------------------------------------------------------
// Calling back

/// Calls a method of the object in its async context, from the event loop.
pub fn call(rt: &mut Runtime, object: Object, name: &str, args: &[Value]) -> Option<Value> {
    let function = match rt.get_str(object, name) {
        Ok(function) => function,
        Err(_) => {
            crate::errors::report_uncaught(rt);
            return None;
        }
    };
    if !is_callable(function) {
        return None;
    }
    let ids = data(object)?.ids;
    call_back(rt, object, function, args, ids)
}
/// `call` for a request that ends with it.
pub fn finish(rt: &mut Runtime, object: Object, args: &[Value]) {
    call(rt, object, "oncomplete", args);
    if let Some(wrap) = data(object) {
        emit_destroy(rt, wrap.ids.id);
    }
}

// ---------------------------------------------------------------------------
// Handles

/// Says whether a handle does something that the event loop should wait for.
pub fn set_active(rt: &mut Runtime, object: Object, active: bool) {
    let Some(mut wrap) = data(object) else { return };
    let was = wrap.is_active && wrap.is_referenced;
    wrap.is_active = active;
    count(rt, was, active && wrap.is_referenced);
}
fn count(rt: &mut Runtime, was: bool, is: bool) {
    let event_loop = &mut env(rt).event_loop;
    event_loop.alive = event_loop.alive + is as usize - was as usize;
}

fn reference(rt: &mut Runtime, args: &Args, referenced: bool) -> Result {
    let mut wrap = this(rt, args)?;
    if wrap.handle == HandleState::Open {
        let was = wrap.is_active && wrap.is_referenced;
        wrap.is_referenced = referenced;
        count(rt, was, wrap.is_active && referenced);
        wrap.state.referenced(rt, referenced);
    }
    Ok(Value::UNDEFINED)
}

pub fn is_open(object: Object) -> bool {
    data(object).is_some_and(|wrap| wrap.handle == HandleState::Open)
}

/// `handle.close(callback)`: the callback runs in the closing phase.
fn close(rt: &mut Runtime, args: &Args) -> Result {
    this(rt, args)?;
    let object = args.this.as_object().expect("it has data");
    close_handle(rt, object, args.get(0))
}
pub fn close_handle(rt: &mut Runtime, object: Object, callback: Value) -> Result {
    let Some(mut wrap) = data(object) else {
        return throw_plain(rt, "not a handle");
    };
    if wrap.handle != HandleState::Open {
        return Ok(Value::UNDEFINED);
    }
    wrap.handle = HandleState::Closing;
    set_active(rt, object, false);
    wrap.state.close(rt, object);
    if is_callable(callback) {
        let key = symbol_key(env(rt).symbol("handle_onclose"));
        rt.set(object, key, callback)?;
    }
    env(rt).event_loop.add_closing(object.into(), |rt, object| {
        let object = object.as_object().expect("a handle");
        let mut wrap = data(object).expect("a handle");
        wrap.handle = HandleState::Closed;
        env(rt).event_loop.handles.retain(|h| *h != object);
        let key = symbol_key(env(rt).symbol("handle_onclose"));
        let callback = rt.get(object, key).unwrap_or(Value::UNDEFINED);
        if is_callable(callback) {
            call_back(rt, object, callback, &[], wrap.ids);
        }
        emit_destroy(rt, wrap.ids.id);
    });
    Ok(Value::UNDEFINED)
}

/// The object a user knows for a handle: its `owner_symbol`, if it has one.
pub fn owner(rt: &mut Runtime, object: Object) -> Object {
    let key = symbol_key(env(rt).symbol("owner_symbol"));
    rt.get(object, key)
        .ok()
        .and_then(|o| o.as_object())
        .unwrap_or(object)
}

/// Whether the event loop waits for a handle.
pub fn keeps_alive(object: Object) -> bool {
    data(object).is_some_and(|wrap| wrap.is_active && wrap.is_referenced)
}
/// The name that `process.getActiveResourcesInfo` has for it.
pub fn resource_name(object: Object) -> &'static str {
    match data(object).map_or("", |wrap| wrap.provider) {
        "TCPSERVERWRAP" => "TCPServerWrap",
        "TCPWRAP" => "TCPSocketWrap",
        "PIPEWRAP" => "PipeWrap",
        "PIPESERVERWRAP" => "PipeServerWrap",
        "TTYWRAP" => "TTYWrap",
        "UDPWRAP" => "UDPWRAP",
        "SIGNALWRAP" => "SignalWrap",
        "FSEVENTWRAP" => "FSEventWrap",
        "STATWATCHER" => "StatWatcher",
        "PROCESSWRAP" => "ProcessWrap",
        "MESSAGEPORT" => "MessagePort",
        other => other,
    }
}

/// What `unref()` does.
pub fn unreference(rt: &mut Runtime, object: Object) {
    if let Some(mut wrap) = data(object) {
        let was = wrap.is_active && wrap.is_referenced;
        wrap.is_referenced = false;
        count(rt, was, false);
    }
}
