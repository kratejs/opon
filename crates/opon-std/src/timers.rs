//! `setTimeout` and its relatives. The numbers are those of quickjs-ng's `os`;
//! the global functions return Node's objects, which convert to them.

use crate::host::{Host, class, host, prototype};
use opon_vm::cell::Kind;
use opon_vm::function::is_callable;
use opon_vm::heap::Marker;
use opon_vm::host_events::{TimerAction, TimerId};
use opon_vm::object::{NativeData, Object};
use opon_vm::shape::attr;
use opon_vm::{Args, List, Result, Runtime, Value};
use std::time::Duration;

pub struct Timer {
    action: Action,
    delay: Duration,
    repeats: bool,
    keeps_alive: bool,
    /// The one of the runtime that will run it next.
    current: TimerId,
}

enum Action {
    Call { function: Value, args: List },
    Resolve(Object),
}

impl Timer {
    pub fn trace(&self, marker: &mut Marker) {
        match &self.action {
            Action::Call { function, args } => {
                marker.value(*function);
                marker.mark(args.as_cell());
            }
            Action::Resolve(promise) => marker.value((*promise).into()),
        }
    }
}

fn schedule(rt: &mut Runtime, number: i64, delay: Duration, keeps_alive: bool) -> TimerId {
    let action = TimerAction::Host(Box::new(move |rt| run(rt, number)));
    rt.add_timer(delay, action, keeps_alive)
}

fn add(rt: &mut Runtime, action: Action, delay: Duration, repeats: bool) -> i64 {
    let number = host(rt).next_timer;
    host(rt).next_timer += 1;
    let current = schedule(rt, number, delay, true);
    let timer = Timer {
        action,
        delay,
        repeats,
        keeps_alive: true,
        current,
    };
    host(rt).timers.insert(number, timer);
    number
}

fn run(rt: &mut Runtime, number: i64) -> Result<()> {
    let mut host = host(rt);
    let Some(timer) = host.timers.get(&number) else {
        return Ok(());
    };
    let (delay, repeats, keeps_alive) = (timer.delay, timer.repeats, timer.keeps_alive);
    let (function, args) = match &timer.action {
        Action::Call { function, args } => (*function, *args),
        Action::Resolve(promise) => {
            let promise = *promise;
            host.timers.remove(&number);
            rt.resolve_promise(promise, Value::UNDEFINED);
            return Ok(());
        }
    };
    if !repeats {
        host.timers.remove(&number);
    }
    let this = Value::UNDEFINED;
    rt.call(function, this, &args)?;
    // Unless the function stopped or restarted it.
    if repeats && host.timers.contains_key(&number) {
        let current = schedule(rt, number, delay, keeps_alive);
        if let Some(timer) = host.timers.get_mut(&number) {
            timer.current = current;
        }
    }
    Ok(())
}

pub fn cancel(rt: &mut Runtime, number: i64) {
    if let Some(timer) = host(rt).timers.remove(&number) {
        rt.cancel_timer(timer.current);
    }
}

fn milliseconds(ms: f64) -> Duration {
    // NaN, what is negative and what does not fit in 32 bits count as 1, as
    // in Node.
    let ms = if ms >= 1.0 && ms <= i32::MAX as f64 {
        ms.trunc()
    } else {
        1.0
    };
    Duration::from_millis(ms as u64)
}

// --- `os` -------------------------------------------------------------------------

fn throw_no_function<T>(rt: &mut Runtime) -> Result<T> {
    rt.throw_type("not a function")
}

/// `os.setTimeout` and, with a magic number, `os.setInterval`.
pub fn os_set_timeout(rt: &mut Runtime, args: &Args) -> Result {
    let function = args.get(0);
    if !is_callable(function) {
        return throw_no_function(rt);
    }
    let delay = crate::host::to_int64(rt, args.get(1))?.max(1);
    let args_list = List::new(rt);
    let action = Action::Call {
        function,
        args: args_list,
    };
    let number = add(
        rt,
        action,
        Duration::from_millis(delay as u64),
        args.magic() != 0,
    );
    Ok(Value::number(number as f64))
}

pub fn os_clear_timeout(rt: &mut Runtime, args: &Args) -> Result {
    let number = crate::host::to_int64(rt, args.get(0))?;
    cancel(rt, number);
    Ok(Value::UNDEFINED)
}

pub fn os_sleep_async(rt: &mut Runtime, args: &Args) -> Result {
    let delay = crate::host::to_int64(rt, args.get(0))?.max(0);
    let promise = rt.new_promise();
    add(
        rt,
        Action::Resolve(promise),
        Duration::from_millis(delay as u64),
        false,
    );
    Ok(promise.into())
}

// --- Globals ----------------------------------------------------------------------

/// What `setTimeout` and `setImmediate` return.
struct Handle {
    number: i64,
}
impl NativeData for Handle {
    const KIND: Kind = Kind::Native;
}

const INTERVAL: i32 = 1;
const IMMEDIATE: i32 = 2;

pub fn init_globals(rt: &mut Runtime, global: Object) {
    for (name, length, magic) in [
        ("setTimeout", 2, 0),
        ("setInterval", 2, INTERVAL),
        ("setImmediate", 1, IMMEDIATE),
    ] {
        rt.define_method_fn(global, name, length, set_timer, magic);
    }
    for name in ["clearTimeout", "clearInterval", "clearImmediate"] {
        rt.define_method_fn(global, name, 1, clear_timer, 0);
    }
}

fn set_timer(rt: &mut Runtime, args: &Args) -> Result {
    let function = args.get(0);
    if !is_callable(function) {
        return crate::host::throw_no_callback(rt, function);
    }
    let is_immediate = args.magic() == IMMEDIATE;
    let (delay, first) = if is_immediate {
        (Duration::ZERO, 1)
    } else {
        (milliseconds(rt.to_number(args.get(1))?), 2)
    };
    let list = List::from_slice(rt, args.list.get(first..).unwrap_or_default());
    let action = Action::Call {
        function,
        args: list,
    };
    let number = add(rt, action, delay, args.magic() == INTERVAL);
    let proto = if is_immediate {
        prototype::<class::Immediate>(rt, |rt, proto| init_handle(rt, proto, "Immediate"))
    } else {
        prototype::<class::Timeout>(rt, |rt, proto| init_handle(rt, proto, "Timeout"))
    };
    Ok(rt.new_native(Some(proto), Handle { number }).into())
}

fn clear_timer(rt: &mut Runtime, args: &Args) -> Result {
    let value = args.get(0);
    let number = match value.as_object().and_then(|o| o.data::<Handle>()) {
        Some(handle) => handle.number,
        None if value.is_number() => value.as_number() as i64,
        None if value.is_string() => rt.to_number(value)? as i64,
        None => return Ok(Value::UNDEFINED),
    };
    cancel(rt, number);
    Ok(Value::UNDEFINED)
}

fn init_handle(rt: &mut Runtime, proto: Object, name: &str) {
    let constructor =
        |rt: &mut Runtime, _: &Args| -> Result { rt.throw_type("Illegal constructor") };
    rt.new_constructor(name, 0, constructor, proto);
    rt.define_methods(
        proto,
        &[
            ("ref", 0, |rt, args| set_ref(rt, args, true)),
            ("unref", 0, |rt, args| set_ref(rt, args, false)),
            ("hasRef", 0, has_ref),
            ("refresh", 0, refresh),
            ("close", 0, close),
        ],
    );
    let (to_primitive, dispose) = (rt.symbols.to_primitive, rt.symbols.dispose);
    rt.define_symbol_method(proto, to_primitive, 0, number_of, attr::HIDDEN);
    rt.define_symbol_method(proto, dispose, 0, close, attr::HIDDEN);
}

fn this_number(rt: &mut Runtime, args: &Args) -> Result<i64> {
    match args.this.as_object().and_then(|o| o.data::<Handle>()) {
        Some(handle) => Ok(handle.number),
        None => rt.throw_type("this is not a timer"),
    }
}
fn number_of(rt: &mut Runtime, args: &Args) -> Result {
    Ok(Value::number(this_number(rt, args)? as f64))
}
fn close(rt: &mut Runtime, args: &Args) -> Result {
    let number = this_number(rt, args)?;
    cancel(rt, number);
    Ok(args.this)
}
fn set_ref(rt: &mut Runtime, args: &Args, keeps_alive: bool) -> Result {
    let number = this_number(rt, args)?;
    if let Some(timer) = host(rt).timers.get_mut(&number) {
        timer.keeps_alive = keeps_alive;
        rt.set_timer_keeps_alive(timer.current, keeps_alive);
    }
    Ok(args.this)
}
fn has_ref(rt: &mut Runtime, args: &Args) -> Result {
    let number = this_number(rt, args)?;
    Ok(host(rt)
        .timers
        .get(&number)
        .is_some_and(|t| t.keeps_alive)
        .into())
}
/// Starts the delay again.
fn refresh(rt: &mut Runtime, args: &Args) -> Result {
    let number = this_number(rt, args)?;
    let mut host: opon_vm::object::Internal<Host> = host(rt);
    if let Some(timer) = host.timers.get_mut(&number) {
        rt.cancel_timer(timer.current);
        timer.current = schedule(rt, number, timer.delay, timer.keeps_alive);
    }
    Ok(args.this)
}
