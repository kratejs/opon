//! Uncaught exceptions, and the `errors` binding.

use crate::env::{env, exit_field};
use crate::support::{Binding, bool_arg, methods, numbers, set};
use opon_vm::error::ErrorData;
use opon_vm::function::is_callable;
use opon_vm::{Args, Object, Result, Runtime, Value};

/// Node's exit codes.
pub mod exit_code {
    pub const GENERIC: i32 = 1;
    pub const INVALID_MONKEY_PATCHING: i32 = 6;
    pub const EXCEPTION_IN_HANDLER: i32 = 7;
    pub const UNSETTLED_AWAIT: i32 = 13;
}

/// Deals with the exception that is pending as nobody has caught it. Returns
/// if the program has a handler for that.
pub fn report_uncaught(rt: &mut Runtime) {
    if rt.is_uncatchable() {
        // The program was told to stop.
        rt.catch_any();
        return;
    }
    let error = rt.take_exception();
    let site = crate::stack::origin_of(rt, error);
    trigger_uncaught(rt, error, false, site.as_deref());
}
pub fn report_if_failed(rt: &mut Runtime, result: Result) {
    if result.is_err() {
        report_uncaught(rt);
    }
}

/// `TriggerUncaughtException`: asks `process._fatalException`, and ends the
/// process if that does not handle the error.
pub fn trigger_uncaught(rt: &mut Runtime, error: Value, from_promise: bool, site: Option<&str>) {
    let environment = env(rt);
    let process = environment.process;
    let handler = rt
        .get_str(process, "_fatalException")
        .unwrap_or(Value::UNDEFINED);
    if !is_callable(handler) {
        print_exception(rt, error, site);
        crate::process::exit(rt, exit_code::INVALID_MONKEY_PATCHING);
    }
    let handled = match rt.call(handler, process.into(), &[error, from_promise.into()]) {
        Ok(handled) => handled,
        Err(_) if rt.is_uncatchable() => {
            rt.catch_any();
            return;
        }
        Err(_) => {
            // The handler itself failed.
            let error = rt.take_exception();
            let site = crate::stack::origin_of(rt, error);
            print_exception(rt, error, site.as_deref());
            crate::process::exit(rt, exit_code::EXCEPTION_IN_HANDLER);
        }
    };
    if handled != Value::FALSE {
        return;
    }
    print_exception(rt, error, site);
    let info = &environment.exit_info;
    let code = if info.get(exit_field::HAS_CODE) != 0 {
        info.get(exit_field::CODE)
    } else {
        exit_code::GENERIC
    };
    crate::process::exit(rt, code);
}

/// Property `name` of an object, if reading it does not throw.
fn quiet_get(rt: &mut Runtime, o: Object, name: &str) -> Value {
    let value = rt.get_str(o, name);
    match rt.catch(value) {
        Ok(Ok(value)) => value,
        _ => Value::UNDEFINED,
    }
}

/// Prints an error and the version, as Node does before it ends.
pub fn print_exception(rt: &mut Runtime, error: Value, site: Option<&str>) {
    let environment = env(rt);
    // The library makes something nicer of the stack, with inspected extras.
    let mut enhanced = Value::UNDEFINED;
    if let Some(object) = error.as_object()
        && is_callable(environment.callbacks.enhance_after_inspector)
        && is_error(object)
    {
        for f in [
            environment.callbacks.enhance_before_inspector,
            environment.callbacks.enhance_after_inspector,
        ] {
            let result = rt.call(f, Value::UNDEFINED, &[error]);
            enhanced = rt
                .catch(result)
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or(Value::UNDEFINED);
        }
    }
    let private = |name: &str| crate::support::symbol_key(environment.private(name));
    let mut arrow = None;
    let mut decorated = false;
    let mut text = enhanced.as_string().map(|s| s.to_rust_string());
    if let Some(object) = error.as_object() {
        let key = private("decorated_private_symbol");
        decorated = rt.get(object, key).is_ok_and(|v| v == Value::TRUE);
        let key = private("arrow_message_private_symbol");
        arrow = rt
            .get(object, key)
            .ok()
            .and_then(|v| v.as_string())
            .map(|s| s.to_rust_string());
        if text.is_none() {
            let stack = quiet_get(rt, object, "stack");
            text = stack
                .as_string()
                .map(|s| s.to_rust_string())
                .filter(|s| !s.is_empty());
        }
    }
    let is_error_object = error.as_object().is_some_and(is_error);
    let mut out = String::new();
    if !decorated && let Some(arrow) = arrow.or(site.map(str::to_string)) {
        if is_error_object {
            out.push_str(&arrow);
            out.push_str("\n\n");
        } else {
            out.push_str(&format!("\n{arrow}\n"));
        }
    }
    match text.filter(|_| is_error_object) {
        Some(text) => out.push_str(&text),
        None => {
            out.push_str(&inspected(rt, error));
            if !error.is_object() && !environment.options.flag("--trace-uncaught") {
                out.push_str(
                    "\n(Use `node --trace-uncaught ...` to show where the exception was thrown)",
                );
            }
        }
    }
    out.push_str(&format!("\n\nNode.js {}\n", crate::process::VERSION));
    crate::stdio::write_stderr(rt, out.as_bytes());
}

fn is_error(o: Object) -> bool {
    o.data::<ErrorData>().is_some()
}

/// `util.inspect(value)`, or something simpler if that fails.
fn inspected(rt: &mut Runtime, value: Value) -> String {
    let require = env(rt).require;
    let id = rt.string_value("internal/util/inspect");
    let text = (|| {
        let module = rt.call(require, Value::UNDEFINED, &[id])?;
        let module = module.as_object().expect("the library's module");
        let inspect = rt.get_str(module, "inspect")?;
        rt.call(inspect, Value::UNDEFINED, &[value])
    })();
    match rt.catch(text) {
        Ok(Ok(text)) => display(rt, text),
        _ => display(rt, value),
    }
}

/// A value as text, without running code of the program.
pub fn display(rt: &mut Runtime, value: Value) -> String {
    match value.as_object() {
        Some(o) if is_error(o) => rt.stack_text(o, None, &[]),
        Some(o) => {
            let name = crate::support::constructor_name(rt, o);
            format!("#<{name}>")
        }
        None => match value.as_symbol() {
            Some(symbol) => crate::support::symbol_key(symbol).display(),
            None => rt
                .to_string(value)
                .map_or(String::new(), |s| s.to_rust_string()),
        },
    }
}

// ---------------------------------------------------------------------------
// The binding

pub static BINDING: Binding = Binding {
    name: "errors",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("setPrepareStackTraceCallback", |rt, args| {
                env(rt).callbacks.prepare_stack_trace = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("setGetSourceMapErrorSource", |rt, args| {
                env(rt).callbacks.source_map_error_source = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("setSourceMapsEnabled", |rt, args| {
                crate::stack::set_source_maps(rt, bool_arg(args, 0));
                Ok(Value::UNDEFINED)
            }),
            ("setMaybeCacheGeneratedSourceMap", |rt, args| {
                env(rt).callbacks.cache_source_map = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("setEnhanceStackForFatalException", |rt, args| {
                let mut env = env(rt);
                env.callbacks.enhance_before_inspector = args.get(0);
                env.callbacks.enhance_after_inspector = args.get(1);
                Ok(Value::UNDEFINED)
            }),
            ("noSideEffectsToString", |rt, args| {
                let text = display(rt, args.get(0));
                Ok(rt.string_value(&text))
            }),
            ("triggerUncaughtException", trigger_uncaught_exception),
            (
                "getErrorSourcePositions",
                crate::stack::error_source_positions,
            ),
        ],
    );
    let codes = numbers(rt, crate::tables::EXIT_CODES);
    set(rt, target, "exitCodes", codes.into());
    Ok(())
}

fn trigger_uncaught_exception(rt: &mut Runtime, args: &Args) -> Result {
    let (error, from_promise) = (args.get(0), bool_arg(args, 1));
    let site = crate::stack::origin_of(rt, error);
    trigger_uncaught(rt, error, from_promise, site.as_deref());
    Ok(Value::UNDEFINED)
}
