//! `Error`, its subclasses, and stack traces.

use crate::error::ErrorKind;
use crate::function::Args;
use crate::object::Object;
use crate::props::Descriptor;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::StringBuilder;
use crate::value::Value;

/// Makes the class of one kind of error.
pub(crate) fn init(rt: &mut Runtime, kind: ErrorKind) {
    use ErrorKind::*;
    match kind {
        Error => init_error(rt),
        Type => init_native(rt, Type, 1, |rt, args| construct(rt, args, Type)),
        Range => init_native(rt, Range, 1, |rt, args| construct(rt, args, Range)),
        Syntax => init_native(rt, Syntax, 1, |rt, args| construct(rt, args, Syntax)),
        Reference => init_native(rt, Reference, 1, |rt, args| construct(rt, args, Reference)),
        Eval => init_native(rt, Eval, 1, |rt, args| construct(rt, args, Eval)),
        Uri => init_native(rt, Uri, 1, |rt, args| construct(rt, args, Uri)),
        Internal => init_native(rt, Internal, 1, |rt, args| construct(rt, args, Internal)),
        Aggregate => init_native(rt, Aggregate, 2, |rt, args| construct(rt, args, Aggregate)),
        Suppressed => init_native(rt, Suppressed, 3, |rt, args| {
            construct(rt, args, Suppressed)
        }),
    }
}

fn init_error(rt: &mut Runtime) {
    let kind = ErrorKind::Error;
    let proto = rt.new_prototype(kind.prototype(), Intrinsic::ObjectPrototype, 5);
    let error = define(
        rt,
        kind,
        1,
        |rt, args| construct(rt, args, ErrorKind::Error),
        proto,
        4,
    );
    rt.define_methods(
        error,
        &[
            ("captureStackTrace", 2, capture_stack_trace),
            ("isError", 1, is_error),
        ],
    );
    let limit = rt.key("stackTraceLimit");
    rt.define_accessor(
        error,
        limit,
        Some(|rt, _| Ok(rt.realm.stack_trace_limit)),
        Some(|rt, args| {
            rt.realm.stack_trace_limit = args.get(0);
            Ok(Value::UNDEFINED)
        }),
        0,
    );
    super::call_site::init(rt, error);
    rt.define_methods(proto, &[("toString", 0, to_string)]);
    rt.define_accessor(proto, rt.names.stack, Some(get_stack), Some(set_stack), 0);
}

fn init_native(rt: &mut Runtime, kind: ErrorKind, length: u32, f: crate::function::NativeFn) {
    let proto = rt.new_prototype(kind.prototype(), Intrinsic::ErrorPrototype, 3);
    let ctor = define(rt, kind, length, f, proto, 0);
    let parent = rt.intrinsic(Intrinsic::ErrorConstructor);
    rt.set_proto_unchecked(ctor, Some(parent));
}

fn define(
    rt: &mut Runtime,
    kind: ErrorKind,
    length: u32,
    f: crate::function::NativeFn,
    proto: Object,
    room: usize,
) -> Object {
    let ctor = rt.new_builtin_class(kind.constructor(), kind.name(), length, f, proto, room);
    let name = rt.string_value(kind.name());
    rt.put_own(proto, rt.names.name, name, attr::HIDDEN);
    let empty = rt.empty_string().into();
    rt.put_own(proto, rt.names.message, empty, attr::HIDDEN);
    ctor
}

#[inline(always)]
fn construct(rt: &mut Runtime, args: &Args, kind: ErrorKind) -> Result {
    // Called or constructed makes no difference.
    let new_target = if args.is_construct() {
        args.new_target
    } else {
        args.callee.into()
    };
    let proto = rt.prototype_for(new_target, kind.prototype())?;
    let limit = rt.realm.stack_trace_limit;
    let mut is_replaced = false;
    if limit.is_object() {
        // For the moment of capturing it counts as a number.
        let number = rt.to_number(limit);
        let number = rt.catch(number)?.unwrap_or(0.0);
        // The conversion may have set another one, which then stays.
        is_replaced = rt.realm.stack_trace_limit == limit;
        if is_replaced {
            rt.realm.stack_trace_limit = number.into();
        }
    }
    let error = rt.new_error_object(Some(proto));
    if is_replaced {
        rt.realm.stack_trace_limit = limit;
    }
    let message = match kind {
        ErrorKind::Aggregate => 1,
        ErrorKind::Suppressed => 2,
        _ => 0,
    };
    let (message, options) = (args.get(message), args.get(message + 1));
    if !message.is_undefined() {
        let message = rt.to_string(message)?;
        rt.add_slot(error, rt.names.message, message.into(), attr::HIDDEN);
    }
    if kind == ErrorKind::Suppressed {
        rt.add_slot(error, rt.names.error, args.get(0), attr::HIDDEN);
        rt.add_slot(error, rt.names.suppressed, args.get(1), attr::HIDDEN);
        rt.prepare_error(error)?;
        return Ok(error.into());
    }
    // `InstallErrorCause`
    if let Some(options) = options.as_object()
        && rt.has_property(options, rt.names.cause)?
    {
        let cause = rt.get(options, rt.names.cause)?;
        rt.add_slot(error, rt.names.cause, cause, attr::HIDDEN);
    }
    if kind == ErrorKind::Aggregate {
        let errors = rt.iterate_to_list(args.get(0))?.into_array(rt);
        rt.add_slot(error, rt.names.errors, errors.into(), attr::HIDDEN);
    }
    rt.prepare_error(error)?;
    Ok(error.into())
}

fn is_error(_: &mut Runtime, args: &Args) -> Result {
    let o = args.get(0).as_object();
    Ok(o.is_some_and(|o| o.kind() == crate::cell::Kind::Error)
        .into())
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.this.as_object() else {
        let what = rt.describe(args.this);
        return rt.throw_type(&format!(
            "Error.prototype.toString requires that 'this' be a JSReceiver, not {what}"
        ));
    };
    let name = match rt.get(o, rt.names.name)? {
        Value::UNDEFINED => rt.new_string("Error"),
        name => rt.to_string(name)?,
    };
    let message = match rt.get(o, rt.names.message)? {
        Value::UNDEFINED => rt.empty_string(),
        message => rt.to_string(message)?,
    };
    if name.is_empty() {
        return Ok(message.into());
    }
    if message.is_empty() {
        return Ok(name.into());
    }
    let mut out = StringBuilder::new();
    out.push_text(name.text());
    out.push_str(": ");
    out.push_text(message.text());
    Ok(out.finish(rt).into())
}

fn get_stack(rt: &mut Runtime, args: &Args) -> Result {
    match args.this.as_object() {
        Some(o) => Ok(rt.error_stack(o)),
        None => rt.throw_type("Error.prototype.stack getter called on non-object"),
    }
}

fn set_stack(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.this.as_object() else {
        return rt.throw_type("Error.prototype.stack setter called on non-object");
    };
    let value = args.get(0);
    if !value.is_string() {
        return rt.throw_type("Error.prototype.stack must be set to a string");
    }
    // `SetterThatIgnoresPrototypeProperties`
    if o == rt.intrinsic(Intrinsic::ErrorPrototype) {
        return rt.throw_read_only(args.this, rt.names.stack);
    }
    if rt.get_own_property(o, rt.names.stack)?.is_none() {
        rt.create_data(o, rt.names.stack, value)?;
    } else {
        rt.set(o, rt.names.stack, value)?;
    }
    Ok(Value::UNDEFINED)
}

/// `Error.captureStackTrace(object, function)`: gives any object a `stack`
/// property with the calls that led to `function`.
fn capture_stack_trace(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.get(0).as_object() else {
        let what = rt.describe(args.get(0));
        return rt.throw_type(&format!(
            "Invalid object passed to captureStackTrace: {what}"
        ));
    };
    let below = args.get(1).as_object();
    if rt.hooks.stack.is_some() {
        rt.capture_calls(o, below)?;
        return Ok(Value::UNDEFINED);
    }
    let text = match rt.prepared_stack(o, below)? {
        Some(stack) => stack,
        None => {
            let frames = rt.stack_frames(below);
            let text = rt.stack_text(o, None, &frames);
            rt.string_value(&text)
        }
    };
    rt.define_or_throw(o, rt.names.stack, &Descriptor::data(text, attr::HIDDEN))?;
    Ok(Value::UNDEFINED)
}
