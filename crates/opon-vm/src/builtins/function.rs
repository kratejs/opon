//! `Function`, `%Function.prototype%` and the constructors of generator and
//! async functions.

use crate::cell::{Kind, flag};
use crate::eval::to_wtf8;
use crate::function::{Args, NativeFn, is_callable};
use crate::object::{List, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::StringBuilder;
use crate::symbol::PropertyKey;
use crate::value::Value;

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.intrinsic(Intrinsic::FunctionPrototype);
    rt.expect_properties(proto, 10);
    rt.materialize_function(proto);
    let which = Intrinsic::FunctionConstructor;
    rt.new_builtin_class(which, "Function", 1, function_constructor, proto, 0);
    rt.define_methods(
        proto,
        &[
            ("apply", 2, apply),
            ("bind", 1, bind),
            ("call", 1, call),
            ("toString", 0, to_string),
        ],
    );
    rt.define_symbol_method(proto, rt.symbols.has_instance, 1, has_instance, attr::NONE);

    let thrower = rt.new_native_function(rt.names.empty, 0, throw_type_error, 0);
    rt.materialize_function(thrower);
    rt.put_own(thrower, rt.names.length, Value::ZERO, attr::NONE);
    let empty = rt.empty_string().into();
    rt.put_own(thrower, rt.names.name, empty, attr::NONE);
    rt.prevent_extensions(thrower)
        .expect("it is an ordinary object");
    rt.realm.set(Intrinsic::ThrowTypeError, thrower);
    for key in [rt.names.arguments, rt.names.caller] {
        let accessor = rt.new_accessor(thrower.into(), thrower.into()).to_slot();
        rt.put_own(proto, key, accessor, attr::ACCESSOR | attr::CONFIGURABLE);
    }
}

/// `GeneratorFunction` and the like, which are not on the global object: the
/// constructor for a sort of function, whose prototype is `proto`.
pub(super) fn init_kind(rt: &mut Runtime, name: &str, f: NativeFn, proto: Object) {
    let parent = rt.intrinsic(Intrinsic::FunctionConstructor);
    let kind = rt.new_constructor(name, 1, f, proto);
    rt.set_proto_unchecked(kind, Some(parent));
    rt.put_own(proto, rt.names.constructor, kind.into(), attr::CONFIGURABLE);
    rt.define_tag(proto, name);
}
pub(super) fn generator_function(rt: &mut Runtime, args: &Args) -> Result {
    dynamic_function(rt, args, false, true, Intrinsic::GeneratorFunctionPrototype)
}
pub(super) fn async_function(rt: &mut Runtime, args: &Args) -> Result {
    dynamic_function(rt, args, true, false, Intrinsic::AsyncFunctionPrototype)
}
pub(super) fn async_generator_function(rt: &mut Runtime, args: &Args) -> Result {
    let default = Intrinsic::AsyncGeneratorFunctionPrototype;
    dynamic_function(rt, args, true, true, default)
}

impl Runtime {
    /// `f.caller` and `f.arguments` of a sloppy function: what called its
    /// newest activation, and with what. The specification has one accessor for
    /// both, `%ThrowTypeError%`, which cannot know which of them is read, so
    /// property lookup asks here first. `None` when the accessor is to decide.
    pub(crate) fn activation_of(
        &mut self,
        accessor: crate::object::Accessor,
        receiver: Value,
        key: PropertyKey,
    ) -> Option<Value> {
        let thrower = accessor.get().as_object()?;
        if thrower.kind() != Kind::NativeFunction
            || !std::ptr::fn_addr_eq(
                crate::function::native(thrower).function,
                throw_type_error as NativeFn,
            )
        {
            return None;
        }
        let f = receiver.as_object().filter(|&f| is_sloppy(f))?;
        // SAFETY: frames up to the running one are initialised, and all but
        // the outermost run a function.
        unsafe {
            let bottom = self.frames.base();
            let mut frame = self.frame;
            while frame > bottom && (*frame).callee() != f {
                frame = frame.sub(1);
            }
            if frame == bottom {
                return Some(Value::NULL);
            }
            if key == self.names.arguments {
                let code = (*frame).code?;
                // Without the flag, only as many as there are parameters
                // survived the call, and the frame does not say how many there
                // were. The compiler sets it for functions that mention
                // `.arguments`. Machine code leaves in registers whatever was
                // there last, which must not get out.
                let (args, argc) = if code.flags.needs_arguments {
                    ((*frame).args, (*frame).argc as usize)
                } else {
                    ((*frame).base as *const Value, code.param_count as usize)
                };
                let args = std::slice::from_raw_parts(args, argc);
                let mut list = List::with_capacity(self, argc);
                for &arg in args {
                    let is_known =
                        !arg.is_empty() && (code.flags.needs_arguments || !self.has_jit());
                    list.push(self, if is_known { arg } else { Value::UNDEFINED });
                }
                return Some(self.new_arguments(&list, Some(f), None).into());
            }
            // Eval code belongs to the function that contains it. Scripts,
            // native, strict and suspendable functions are not shown.
            loop {
                let from_native = (*frame).flags & crate::interp::frame_flag::ENTRY != 0;
                if from_native && !is_eval_code((*frame).code?) {
                    return Some(Value::NULL);
                }
                frame = frame.sub(1);
                match (*frame).code {
                    Some(code) if is_eval_code(code) => {}
                    Some(_) if is_sloppy((*frame).callee()) => {
                        return Some((*frame).callee().into());
                    }
                    _ => return Some(Value::NULL),
                }
            }
        }
    }
}

/// Whether this is the top level of eval code.
fn is_eval_code(code: crate::object::Internal<crate::code::Code>) -> bool {
    code.unit.unit.is_eval && code.index == 0
}

/// A function on which `caller` and `arguments` may be read.
fn is_sloppy(f: Object) -> bool {
    f.kind() == Kind::Function
        && f.has_flag(flag::CONSTRUCTOR)
        && !crate::function::js(f).code.flags.strict
}

/// `%ThrowTypeError%`, except that sloppy functions let `caller` and
/// `arguments` be read, as in every engine.
fn throw_type_error(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(f) = args.this.as_object().filter(|f| f.kind() == Kind::Function)
        && f.has_flag(flag::CONSTRUCTOR)
        && !crate::function::js(f).code.flags.strict
    {
        return Ok(Value::UNDEFINED);
    }
    rt.throw_type(
        "'caller', 'callee', and 'arguments' properties may not be accessed on strict mode \
         functions or the arguments objects for calls to them",
    )
}

fn function_constructor(rt: &mut Runtime, args: &Args) -> Result {
    dynamic_function(rt, args, false, false, Intrinsic::FunctionPrototype)
}

/// `CreateDynamicFunction`
fn dynamic_function(
    rt: &mut Runtime,
    args: &Args,
    is_async: bool,
    is_generator: bool,
    default: Intrinsic,
) -> Result {
    let (body, params) = match args.list.split_last() {
        Some((&body, params)) => (Some(body), params),
        None => (None, args.list),
    };
    let mut text = Vec::new();
    for (i, &param) in params.iter().enumerate() {
        if i > 0 {
            text.push(b',');
        }
        let param = rt.to_string(param)?;
        text.extend(to_wtf8(param));
    }
    let body = match body {
        Some(body) => to_wtf8(rt.to_string(body)?),
        None => Vec::new(),
    };
    let f = rt.new_dynamic_function(&text, &body, is_async, is_generator)?;
    if args.is_construct() && args.new_target != args.callee.into() {
        let proto = rt.prototype_for(args.new_target, default)?;
        if f.shape(rt).proto() != Some(proto) {
            rt.set_proto_unchecked(f, Some(proto));
        }
    }
    Ok(f.into())
}

fn require_callable(rt: &mut Runtime, this: Value, method: &str) -> Result<Object> {
    match this.as_object() {
        Some(f) if f.is_callable() => Ok(f),
        _ => {
            let what = rt.describe(this);
            rt.throw_type(&format!(
                "Function.prototype.{method} was called on {what}, which is not a function"
            ))
        }
    }
}

fn call(rt: &mut Runtime, args: &Args) -> Result {
    if !is_callable(args.this) {
        return rt.throw_not_callable(args.this, None);
    }
    rt.call(
        args.this,
        args.get(0),
        args.list.get(1..).unwrap_or_default(),
    )
}

fn apply(rt: &mut Runtime, args: &Args) -> Result {
    require_callable(rt, args.this, "apply")?;
    if args.get(1).is_nullish() {
        return rt.call(args.this, args.get(0), &[]);
    }
    call_with_list(rt, args.this, args.get(0), args.get(1), None)
}

/// Calls or, with a `new_target`, constructs with an array's values.
pub(super) fn call_with_list(
    rt: &mut Runtime,
    f: Value,
    this: Value,
    list: Value,
    new_target: Option<Value>,
) -> Result {
    let run = |rt: &mut Runtime, values: &[Value]| match new_target {
        None => rt.call(f, this, values),
        Some(new_target) => rt.construct(f, values, new_target),
    };
    // Calling a JavaScript function copies the arguments before anything can
    // change the array.
    if let Some(array) = list.as_object().filter(|o| o.is_array_kind())
        && f.kind() == Some(Kind::Function)
        && array.elements().len() == array.array_length() as usize
        && !array.elements().contains(&Value::EMPTY)
    {
        return run(rt, array.elements());
    }
    let list = rt.list_from_array_like(list)?;
    run(rt, &list)
}

/// Native functions that do no more than call another one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Forwards {
    Call,
    Apply,
}
pub(crate) fn forwards(f: crate::function::NativeFn) -> Option<Forwards> {
    let is = |g: crate::function::NativeFn| std::ptr::fn_addr_eq(f, g);
    if is(call) {
        Some(Forwards::Call)
    } else if is(apply) {
        Some(Forwards::Apply)
    } else {
        None
    }
}

fn bind(rt: &mut Runtime, args: &Args) -> Result {
    let Some(target) = args.this.as_object().filter(|o| o.is_callable()) else {
        return rt.throw_type("Bind must be called on a function");
    };
    let bound_args = args.list.get(1..).unwrap_or_default();
    let f = rt.new_bound_function(target, args.get(0), bound_args)?;
    copy_name_and_length(rt, f, target, "bound ", bound_args.len())?;
    Ok(f.into())
}

/// `CopyNameAndLength`
pub(super) fn copy_name_and_length(
    rt: &mut Runtime,
    f: Object,
    target: Object,
    prefix: &str,
    arg_count: usize,
) -> Result<()> {
    let mut length = 0.0;
    if rt.has_own_property(target, rt.names.length)? {
        let value = rt.get(target, rt.names.length)?;
        if value.is_number() {
            length = (rt.to_integer(value)? - arg_count as f64).max(0.0);
        }
    }
    rt.put_own(f, rt.names.length, length.into(), attr::CONFIGURABLE);
    let name = rt.get(target, rt.names.name)?;
    let name = name.as_string().unwrap_or(rt.empty_string());
    let prefix = rt.new_string(prefix);
    let name = join(rt, prefix, name)?;
    rt.put_own(f, rt.names.name, name.into(), attr::CONFIGURABLE);
    Ok(())
}

/// Concatenates, or throws when the result would be too long.
pub(super) fn join(
    rt: &mut Runtime,
    a: crate::string::JsString,
    b: crate::string::JsString,
) -> Result<crate::string::JsString> {
    if a.len() + b.len() > crate::string::MAX_LENGTH {
        return rt.throw_range("Invalid string length");
    }
    Ok(rt.concat_strings(a, b))
}

/// Whether this is `Function.prototype[Symbol.hasInstance]`, of any realm:
/// all it does is `ordinary_has_instance`.
pub(crate) fn is_default_has_instance(f: Value) -> bool {
    f.as_object().is_some_and(|f| {
        f.kind() == Kind::NativeFunction
            && std::ptr::fn_addr_eq(
                crate::function::native(f).function,
                has_instance as crate::function::NativeFn,
            )
    })
}

fn has_instance(rt: &mut Runtime, args: &Args) -> Result {
    Ok(rt.ordinary_has_instance(args.this, args.get(0))?.into())
}

/// Writes a name as the syntax of `NativeFunction` allows it: `f`, `get x`,
/// `[Symbol.iterator]`, or a string in brackets.
fn push_native_name(out: &mut StringBuilder, name: &str) {
    let mut name = name;
    for accessor in ["get ", "set "] {
        if let Some(rest) = name.strip_prefix(accessor) {
            out.push_str(accessor);
            name = rest;
        }
    }
    let is_plain = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    if name.starts_with('[') || name.chars().all(is_plain) {
        out.push_str(name);
    } else {
        out.push_str(&format!("[{name:?}]"));
    }
}

/// `NativeFunction`, for functions without source text.
fn native_text(rt: &mut Runtime, name: Value) -> Value {
    let name = name.as_string().map(|n| n.to_rust_string());
    let mut out = StringBuilder::new();
    out.push_str("function ");
    push_native_name(&mut out, &name.unwrap_or_default());
    out.push_str("() { [native code] }");
    out.finish(rt).into()
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let Some(f) = args.this.as_object().filter(|o| o.is_callable()) else {
        return rt.throw_type("Function.prototype.toString requires that 'this' be a Function");
    };
    match f.kind() {
        Kind::Function => {
            let code = crate::function::js(f).code;
            if let Some(text) = code.source_text(rt) {
                return Ok(text);
            }
            let name = rt.code_name(code);
            Ok(native_text(rt, name.into()))
        }
        Kind::NativeFunction => Ok(native_text(rt, crate::function::native_name(f))),
        _ => Ok(rt.string_value("function () { [native code] }")),
    }
}
