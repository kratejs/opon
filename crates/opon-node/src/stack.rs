//! Stack traces as V8 makes them: call sites for `Error.prepareStackTrace`,
//! their text, and the lines of source that go above uncaught errors.

use crate::env::env;
use crate::support::set;
use opon_vm::cell::Kind;
use opon_vm::code::Source;
use opon_vm::error::{CallInfo, ErrorData, StackFrame};
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};

struct CallSite(CallInfo);
impl NativeData for CallSite {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.0.frame.code.as_cell());
        marker.values(&[self.0.function, self.0.this]);
    }
}

/// The prototype of call sites, made on first use.
struct Prototype(Object);
impl NativeData for Prototype {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.into());
    }
}

/// `Hooks::stack`: has the library's `prepareStackTraceCallback` make a stack.
pub fn make_stack(rt: &mut Runtime, error: Object, calls: &[CallInfo]) -> Result {
    let callback = env(rt).callbacks.prepare_stack_trace;
    if !opon_vm::function::is_callable(callback) {
        let text = default_text(rt, error, calls);
        return Ok(rt.string_value(&text));
    }
    let proto = prototype(rt);
    let sites = rt.new_array();
    for &call in calls {
        let site = rt.new_native(Some(proto), CallSite(call));
        crate::support::push(rt, sites, site.into());
    }
    let global = rt.realm.global_this;
    let stack = rt.call(
        callback,
        Value::UNDEFINED,
        &[global, error.into(), sites.into()],
    )?;
    let missing = calls.last().map_or(&[][..], |c| {
        crate::early::missing_frames(rt, file(&c.frame), calls.len())
    });
    match stack.as_string().filter(|_| !missing.is_empty()) {
        Some(text) => {
            let mut text = text.to_rust_string();
            missing
                .iter()
                .for_each(|frame| text.push_str(&format!("\n    at {frame}")));
            Ok(rt.string_value(&text))
        }
        None => Ok(stack),
    }
}

/// The stack while the library is not there yet.
fn default_text(rt: &mut Runtime, error: Object, calls: &[CallInfo]) -> String {
    let mut text = rt.stack_text(error, None, &[]);
    for call in calls {
        text.push_str("\n    at ");
        text.push_str(&site_text(rt, call));
    }
    text
}

// ---------------------------------------------------------------------------
// What V8 says about a call

fn file(frame: &StackFrame) -> &str {
    &frame.code.unit.source.name
}
fn is_eval(call: &CallInfo) -> bool {
    call.frame.code.unit.unit.is_eval
}
/// The receiver is no object that the function would be a method of.
fn is_toplevel(rt: &Runtime, call: &CallInfo) -> bool {
    call.this.is_nullish()
        || call.this == rt.realm.global_this
        || call.this == rt.realm.global.into()
}
fn function_name(call: &CallInfo) -> String {
    let code = call.frame.code;
    if code.is_top_level() {
        return if is_eval(call) {
            "eval".into()
        } else {
            String::new()
        };
    }
    code.name_text()
}
fn type_name(rt: &mut Runtime, call: &CallInfo) -> Option<String> {
    if is_toplevel(rt, call) || call.is_constructor {
        return None;
    }
    let object = match call.this.as_object() {
        Some(o) if o.kind() == Kind::Proxy => return Some("Proxy".into()),
        // A class whose static method this is.
        Some(o) if o.is_callable() => {
            let name = quiet(rt, |rt| rt.get(o, rt.names.name))?
                .as_string()?
                .to_rust_string();
            return Some(if name.is_empty() {
                "Function".into()
            } else {
                name
            });
        }
        Some(o) => o,
        None => rt.prototype_of_primitive(call.this),
    };
    Some(crate::support::constructor_name(rt, object))
}
/// The name of the property of the receiver that holds the function.
fn method_name(rt: &mut Runtime, call: &CallInfo) -> Option<String> {
    if is_toplevel(rt, call) || call.is_constructor {
        return None;
    }
    let receiver = match call.this.as_object() {
        Some(o) => o,
        None => rt.prototype_of_primitive(call.this),
    };
    let name = function_name(call);
    let name = name
        .strip_prefix("get ")
        .or(name.strip_prefix("set "))
        .unwrap_or(&name)
        .to_string();
    let holds = |rt: &mut Runtime, o: Object, key| {
        let property = rt.ordinary_property(o, key)?;
        let found = match property.accessor() {
            Some(accessor) => accessor.get() == call.function || accessor.set() == call.function,
            None => property.value == call.function,
        };
        found.then_some(())
    };
    let mut found = None;
    let mut next = Some(receiver);
    let mut steps = 0;
    while let Some(o) = next {
        if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) || steps > 100 {
            return None;
        }
        steps += 1;
        if !name.is_empty() {
            let key = rt.key(&name);
            if holds(rt, o, key).is_some() {
                return Some(name);
            }
        }
        for key in rt.ordinary_keys(o) {
            if holds(rt, o, key).is_some() {
                if found.is_some() {
                    // It is there under several names.
                    return None;
                }
                found = Some(key.display());
            }
        }
        if found.is_some() {
            return found;
        }
        next = o.shape(rt).proto();
    }
    None
}

fn location(call: &CallInfo) -> String {
    let (line, column) = call.frame.code.position(call.frame.pc as usize);
    match file(&call.frame) {
        "" | "<eval>" | "<anonymous>" => format!("<anonymous>:{line}:{column}"),
        name => format!("{name}:{line}:{column}"),
    }
}

/// `CallSite.prototype.toString`
fn site_text(rt: &mut Runtime, call: &CallInfo) -> String {
    let location = location(call);
    let mut out = String::new();
    if call.frame.is_async {
        out.push_str("async ");
    }
    let name = function_name(call);
    if call.is_constructor {
        let name = if name.is_empty() {
            "<anonymous>"
        } else {
            &name
        };
        out.push_str(&format!("new {name}"));
    } else if is_toplevel(rt, call) {
        if name.is_empty() {
            return out + &location;
        }
        out.push_str(&name);
    } else {
        let type_name = type_name(rt, call).unwrap_or_default();
        let method = method_name(rt, call).unwrap_or_default();
        if name.is_empty() {
            let method = if method.is_empty() {
                "<anonymous>"
            } else {
                &method
            };
            let dot = if type_name.is_empty() { "" } else { "." };
            out.push_str(&format!("{type_name}{dot}{method}"));
        } else {
            let is_accessor = name.starts_with("get ") || name.starts_with("set ");
            if !type_name.is_empty() && !name.starts_with(&type_name) && !is_accessor {
                out.push_str(&format!("{type_name}."));
            }
            out.push_str(&name);
            let is_known = name == method
                || name.ends_with(&format!(".{method}"))
                || name.ends_with(&format!(" {method}"));
            if !method.is_empty() && !is_known {
                out.push_str(&format!(" [as {method}]"));
            }
        }
    }
    format!("{out} ({location})")
}

fn quiet(rt: &mut Runtime, f: impl FnOnce(&mut Runtime) -> Result) -> Option<Value> {
    let result = f(rt);
    rt.catch(result).ok()?.ok()
}

// ---------------------------------------------------------------------------
// The object

fn this(rt: &mut Runtime, args: &Args) -> Result<CallInfo> {
    match args.this.as_object().and_then(|o| o.data::<CallSite>()) {
        Some(site) => Ok(site.0),
        None => rt.throw_type("CallSite method called on an incompatible receiver"),
    }
}
fn string_or_null(rt: &mut Runtime, text: Option<String>) -> Result {
    Ok(match text {
        Some(text) if !text.is_empty() => rt.string_value(&text),
        _ => Value::NULL,
    })
}
fn position(rt: &mut Runtime, args: &Args) -> Result<(u32, u32)> {
    let frame = this(rt, args)?.frame;
    Ok(frame.code.position(frame.pc as usize))
}
fn enclosing(rt: &mut Runtime, args: &Args) -> Result<(u32, u32)> {
    let code = this(rt, args)?.frame.code;
    Ok(code.unit.source.position(code.source_range().0))
}

fn prototype(rt: &mut Runtime) -> Object {
    if let Some(proto) = rt.extension::<Prototype>() {
        return proto.0;
    }
    let proto = rt.new_object();
    let no: NativeFn = |_, _| Ok(false.into());
    let null: NativeFn = |_, _| Ok(Value::NULL);
    let file_name: NativeFn = |rt, args| {
        let call = this(rt, args)?;
        let name = file(&call.frame).to_string();
        Ok(match &*name {
            "<eval>" | "<anonymous>" => Value::UNDEFINED,
            _ => rt.string_value(&name),
        })
    };
    let list: &[(&str, NativeFn)] = &[
        ("getColumnNumber", |rt, args| {
            Ok(position(rt, args)?.1.into())
        }),
        ("getEnclosingColumnNumber", |rt, args| {
            Ok(enclosing(rt, args)?.1.into())
        }),
        ("getEnclosingLineNumber", |rt, args| {
            Ok(enclosing(rt, args)?.0.into())
        }),
        ("getEvalOrigin", |rt, args| {
            Ok(if is_eval(&this(rt, args)?) {
                rt.string_value("eval at <anonymous>")
            } else {
                Value::UNDEFINED
            })
        }),
        ("getFileName", file_name),
        ("getFunction", |rt, args| {
            let call = this(rt, args)?;
            // Not that of strict code.
            Ok(if call.frame.code.flags.strict {
                Value::UNDEFINED
            } else {
                call.function
            })
        }),
        ("getFunctionName", |rt, args| {
            let name = function_name(&this(rt, args)?);
            string_or_null(rt, Some(name))
        }),
        ("getLineNumber", |rt, args| Ok(position(rt, args)?.0.into())),
        ("getMethodName", |rt, args| {
            let call = this(rt, args)?;
            let name = method_name(rt, &call);
            string_or_null(rt, name)
        }),
        ("getPosition", |rt, args| {
            let frame = this(rt, args)?.frame;
            Ok(frame.code.offset(frame.pc as usize).into())
        }),
        ("getPromiseIndex", null),
        ("getScriptNameOrSourceURL", file_name),
        ("getScriptHash", |rt, _| Ok(rt.empty_string().into())),
        ("getThis", |rt, args| {
            let call = this(rt, args)?;
            Ok(if call.frame.code.flags.strict {
                Value::UNDEFINED
            } else {
                call.this
            })
        }),
        ("getTypeName", |rt, args| {
            let call = this(rt, args)?;
            let name = type_name(rt, &call);
            string_or_null(rt, name)
        }),
        ("isAsync", |rt, args| {
            Ok(this(rt, args)?.frame.is_async.into())
        }),
        ("isConstructor", |rt, args| {
            Ok(this(rt, args)?.is_constructor.into())
        }),
        ("isEval", |rt, args| Ok(is_eval(&this(rt, args)?).into())),
        ("isNative", no),
        ("isPromiseAll", no),
        ("isToplevel", |rt, args| {
            let call = this(rt, args)?;
            Ok(is_toplevel(rt, &call).into())
        }),
        ("toString", |rt, args| {
            let call = this(rt, args)?;
            let text = site_text(rt, &call);
            Ok(rt.string_value(&text))
        }),
    ];
    for &(name, f) in list {
        rt.define_method_fn(proto, name, 0, f, 0);
    }
    let constructor = rt.key("CallSite");
    let constructor = rt.new_native_function(constructor, 0, |_, _| Ok(Value::UNDEFINED), 0);
    rt.put_own(
        proto,
        rt.names.constructor,
        constructor.into(),
        opon_vm::shape::attr::HIDDEN,
    );
    rt.set_extension(Prototype(proto));
    proto
}

// ---------------------------------------------------------------------------
// Lines of source

/// What goes above an uncaught error: the place, the line and an arrow, as
/// long as what it points at on that line.
pub fn arrow_at(source: &Source, start: u32, end: u32) -> Option<String> {
    let (line, column) = source.position(start);
    let (last_line, last_column) = source.position(end.max(start));
    let text = String::from_utf8_lossy(source.line(line)?).into_owned();
    let mut out = format!("{}:{line}\n{text}\n", source.name);
    let before = text.chars().take(column.saturating_sub(1) as usize);
    out.extend(before.map(|c| if c == '\t' { '\t' } else { ' ' }));
    let width = if last_line == line {
        last_column.saturating_sub(column)
    } else {
        1
    };
    out.extend(std::iter::repeat_n('^', width.max(1) as usize));
    Some(out)
}
pub fn arrow_of(frame: &StackFrame) -> Option<String> {
    let offset = frame.code.offset(frame.pc as usize);
    arrow_at(&frame.code.unit.source, offset, offset)
}

/// The place an error comes from: that of the `throw` statement that threw it,
/// else its innermost call.
pub fn origin_of(rt: &mut Runtime, error: Value) -> Option<String> {
    if let Some(frame) = rt.throw_site(error) {
        return arrow_of(&frame);
    }
    let data = error.as_object()?.data::<ErrorData>()?;
    if let Some((source, start, end)) = &data.place {
        return arrow_at(source, *start, *end);
    }
    arrow_of(&data.origin?)
}

pub fn set_source_maps(rt: &mut Runtime, enabled: bool) {
    env(rt).source_maps = enabled;
}

/// `getErrorSourcePositions(error)`: where the source of an error is, for
/// `internal/errors/error_source`.
pub fn error_source_positions(rt: &mut Runtime, args: &Args) -> Result {
    let error = args.get(0);
    let frame = rt.throw_site(error).or_else(|| {
        let data = error.as_object()?.data::<ErrorData>()?;
        data.origin
    });
    let Some(frame) = frame else {
        return Ok(rt.new_object().into());
    };
    let (line, column) = frame.code.position(frame.pc as usize);
    let source = frame.code.unit.source.clone();
    let out = rt.new_object();
    let text = source
        .line(line)
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .unwrap_or_default();
    crate::support::set_string(rt, out, "sourceLine", &text);
    crate::support::set_string(rt, out, "scriptResourceName", &source.name);
    set(rt, out, "lineNumber", line.into());
    set(rt, out, "startColumn", (column - 1).into());
    Ok(out.into())
}
