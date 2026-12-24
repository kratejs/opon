//! Compiling what programs hand in: scripts, bodies of functions, modules.

use crate::env::env;
use crate::support::symbol_key;
use opon_bytecode::compile::{UnitKind, compile};
use opon_syntax::ast::SourceKind;
use opon_syntax::names::Names;
use opon_syntax::{ParseOptions, parse_wtf8};
use opon_vm::cell::Kind;
use opon_vm::code::{Code, Source};
use opon_vm::eval::{ScriptOptions, to_wtf8};
use opon_vm::heap::Marker;
use opon_vm::object::{Internal, NativeData};
use opon_vm::string::JsString;
use opon_vm::{Object, Result, Runtime, Value};
use std::rc::Rc;

/// What `import()` in some code is relative to: the referrer of its unit.
pub struct Referrer {
    /// The library's symbol for whoever takes care of its imports.
    pub id: Value,
    pub name: String,
}
impl NativeData for Referrer {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.id);
    }
}
pub fn new_referrer(rt: &mut Runtime, id: Value, name: &str) -> Value {
    rt.new_internal(Referrer {
        id,
        name: name.to_string(),
    })
    .to_value()
}

/// Compiles a script.
pub fn script(rt: &mut Runtime, source: &Rc<Source>, id: Value) -> Result<Internal<Code>> {
    let code = rt.compile_script(source, &ScriptOptions::default())?;
    let referrer = new_referrer(rt, id, &source.name);
    code.unit.referrer.set(referrer);
    Ok(code)
}

/// Text and how much of it was put in front of a function's body.
pub fn wrap_body(body: &[u8], params: &[String]) -> (Vec<u8>, u32) {
    let head = format!("(function ({}) {{", params.join(", "));
    // A `#!` line counts only at the very start; as a comment it goes anywhere.
    let (start, rest) = match body.strip_prefix(b"#!") {
        Some(rest) => (&b"//"[..], rest),
        None => (&b""[..], body),
    };
    (
        [head.as_bytes(), start, rest, b"\n})"].concat(),
        head.len() as u32,
    )
}

/// Compiles the body of a function with `params` and makes that function.
pub fn function(
    rt: &mut Runtime,
    body: &[u8],
    name: &str,
    offset: (i32, i32),
    params: &[String],
    id: Value,
) -> Result<Object> {
    let code = function_code(rt, body, name, offset, params)?;
    let referrer = new_referrer(rt, id, name);
    code.unit.referrer.set(referrer);
    let this = rt.realm.global_this;
    let f = rt.run_code(code, Value::NULL, this)?;
    Ok(f.as_object().expect("the text is a function"))
}

/// The code that makes the function.
pub fn function_code(
    rt: &mut Runtime,
    body: &[u8],
    name: &str,
    offset: (i32, i32),
    params: &[String],
) -> Result<Internal<Code>> {
    let (text, prefix) = wrap_body(body, params);
    let length = text.len();
    let source = Source::with_offset(name, text, prefix, offset);
    let code = rt.compile_script(&source, &ScriptOptions::default())?;
    // The text may not end the function early and go on after it.
    let unit = &code.unit.unit;
    let is_one_function = match unit.functions[0].functions[..] {
        [only] => unit.functions[only as usize].source.1 as usize == length - 1,
        _ => false,
    };
    if !is_one_function {
        return rt.throw_syntax("Unexpected token '}'");
    }
    Ok(code)
}

fn parses(text: &[u8], kind: SourceKind) -> std::result::Result<bool, String> {
    let options = ParseOptions {
        kind,
        ..ParseOptions::default()
    };
    let mut names = Names::new();
    match parse_wtf8(text, &mut names, &options) {
        Ok(program) => {
            if kind != SourceKind::Module {
                return Ok(true);
            }
            let unit = compile(&program, &mut names, UnitKind::Module).map_err(|e| e.message)?;
            // Something in it must need a module.
            let record = unit.module.as_ref().expect("compiled as a module");
            Ok(record.has_top_level_await
                || !record.requests.is_empty()
                || !record.local_exports.is_empty()
                || contains(text, b"import.meta")
                || contains(text, b"export"))
        }
        Err(error) => Err(error.message),
    }
}
fn contains(text: &[u8], word: &[u8]) -> bool {
    text.windows(word.len()).any(|w| w == word)
}

/// Whether text is a module and could be nothing else: it does not work as the
/// body of a CommonJS module, or of nothing if `bare`.
pub fn needs_module(text: &[u8], bare: bool) -> bool {
    let as_script = if bare {
        parses(text, SourceKind::Script).is_ok()
    } else {
        parses(&wrap_body(text, &cjs_params()).0, SourceKind::Script).is_ok()
    };
    !as_script && parses(text, SourceKind::Module) == Ok(true)
}

pub fn cjs_params() -> Vec<String> {
    ["exports", "require", "module", "__filename", "__dirname"]
        .map(String::from)
        .to_vec()
}

/// The last `//# name=value` in a text.
pub fn magic_comment(text: &[u8], name: &str) -> Option<String> {
    let needle = format!("# {name}=");
    let mut end = text.len();
    loop {
        let at = text[..end]
            .windows(needle.len())
            .rposition(|w| w[1..] == needle.as_bytes()[1..] && matches!(w[0], b'#' | b'@'))?;
        if at >= 2 && matches!(&text[at - 2..at], b"//" | b"/*") {
            let value = &text[at + needle.len()..];
            let stop = |b: &u8| b.is_ascii_whitespace() || matches!(b, b'"' | b'\'');
            let value = &value[..value.iter().position(stop).unwrap_or(value.len())];
            return Some(String::from_utf8_lossy(value).into_owned());
        }
        end = at + needle.len() - 1;
        if end <= needle.len() {
            return None;
        }
    }
}
pub fn magic_value(rt: &mut Runtime, text: &[u8], name: &str) -> Value {
    match magic_comment(text, name) {
        Some(value) => rt.string_value(&value),
        None => Value::UNDEFINED,
    }
}

/// The text of a string argument, as the parser takes it.
pub fn text_of(s: JsString) -> Vec<u8> {
    to_wtf8(s)
}

/// Keeps the line of source an error is about with it, and puts it in front of
/// its stack (`DecorateErrorStack`).
pub fn decorate_error(rt: &mut Runtime, error: Value, into_stack: bool) {
    let Some(object) = error.as_object() else {
        return;
    };
    let env = env(rt);
    let decorated = symbol_key(env.private("decorated_private_symbol"));
    if rt
        .ordinary_property(object, decorated)
        .is_some_and(|p| p.value == Value::TRUE)
    {
        return;
    }
    let Some(arrow) = crate::stack::origin_of(rt, error) else {
        return;
    };
    let arrow = arrow + "\n";
    let text = rt.string_value(&arrow);
    let key = symbol_key(env.private("arrow_message_private_symbol"));
    rt.put_own(object, key, text, opon_vm::shape::attr::ALL);
    if !into_stack {
        return;
    }
    let stack = rt.get(object, rt.names.stack);
    let Ok(Ok(stack)) = rt.catch(stack) else {
        return;
    };
    let Some(stack) = stack.as_string() else {
        return;
    };
    let stack = rt.string_value(&format!("{arrow}\n{}", stack.to_rust_string()));
    let result = rt.set(object, rt.names.stack, stack);
    if rt.catch(result).is_ok() {
        rt.put_own(object, decorated, Value::TRUE, opon_vm::shape::attr::ALL);
    }
}
/// Decorates the exception that is pending and leaves it so.
pub fn decorate_pending(rt: &mut Runtime, into_stack: bool) {
    if rt.is_uncatchable() || !rt.has_exception() {
        return;
    }
    let error = rt.take_exception();
    decorate_error(rt, error, into_stack);
    let _ = rt.throw::<()>(error);
}
