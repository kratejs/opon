//! What `internalBinding(name)` returns, one file per binding.
//!
//! # Adding one
//!
//! Write `name.rs` with a `pub static BINDING: Binding`, whose `init` fills in
//! a new object, and add it to [`BINDINGS`]. `crate::support` has what most
//! need; objects with an async id or a descriptor are made with
//! `crate::wrap`. Functions Node has and `init` leaves out throw an error that
//! names them, and `tests/bindings.md` lists them.

pub mod blob;
pub mod block_list;
pub mod buffer;
mod bytes;
mod cares;
mod cjs_lexer;
pub mod contextify;
#[cfg(feature = "crypto")]
pub mod crypto;
mod encoding_binding;
pub mod fs;
mod http2;
pub mod http_parser;
mod icu;
mod inspector;
mod js_stream;
mod locks;
pub mod messaging;
pub mod module_wrap;
pub mod modules;
pub mod opon;
pub mod os;
pub mod performance;
pub mod pipe_wrap;
pub mod process_env;
pub mod process_methods;
mod report;
mod serdes;
mod small;
mod stream_pipe;
pub mod string_decoder;
pub mod tcp_wrap;
#[cfg(feature = "crypto")]
mod tls_wrap;
pub mod tty_wrap;
pub mod types;
pub mod udp_wrap;
pub mod url;
mod url_pattern;
pub mod util;
mod v8;
mod zlib;

use crate::shapes::{SHAPES, VALUES};
use crate::support::{Binding, class, set};
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Object, Result, Runtime, Value};

static BINDINGS: &[&Binding] = &[
    &blob::BINDING,
    &block_list::BINDING,
    &buffer::BINDING,
    &crate::async_hooks::BINDING,
    &crate::builtins::BINDING,
    &crate::errors::BINDING,
    &crate::options::BINDING,
    &crate::uv::BINDING,
    &crate::signals::BINDING,
    &crate::sea::BINDING,
    &crate::stream::BINDING,
    &cares::BINDING,
    &cjs_lexer::BINDING,
    &contextify::BINDING,
    #[cfg(feature = "crypto")]
    &crypto::BINDING,
    &encoding_binding::BINDING,
    &fs::BINDING,
    &fs::EVENT_BINDING,
    &fs::directory::BINDING,
    &http2::BINDING,
    &http_parser::BINDING,
    &icu::BINDING,
    &js_stream::BINDING,
    &inspector::BINDING,
    &inspector::PROFILER,
    &locks::BINDING,
    &messaging::BINDING,
    &module_wrap::BINDING,
    &modules::BINDING,
    &opon::BINDING,
    &os::BINDING,
    &performance::BINDING,
    &pipe_wrap::BINDING,
    &process_methods::BINDING,
    &report::BINDING,
    &serdes::BINDING,
    &small::ASYNC_CONTEXT_FRAME,
    &small::CONFIG,
    &small::CONSTANTS,
    &small::CREDENTIALS,
    &small::DIAGNOSTICS_CHANNEL,
    &small::HEAP_UTILS,
    &small::INTERNAL_ONLY_V8,
    &small::MKSNAPSHOT,
    &small::PERMISSION,
    &small::STRING_DECODER,
    &small::SYMBOLS,
    &small::TASK_QUEUE,
    &small::TIMERS,
    &small::TRACE_EVENTS,
    &small::WASM_WEB_API,
    &small::WATCHDOG,
    &small::WORKER,
    &stream_pipe::BINDING,
    &tcp_wrap::BINDING,
    #[cfg(feature = "crypto")]
    &tls_wrap::BINDING,
    &tty_wrap::BINDING,
    &types::BINDING,
    &udp_wrap::BINDING,
    &url::BINDING,
    &url_pattern::BINDING,
    &util::BINDING,
    &v8::BINDING,
    &zlib::BINDING,
];

/// `getInternalBinding(name)`. The library keeps the result.
pub fn get(rt: &mut Runtime, args: &Args) -> Result {
    let name = rt.to_string(args.get(0))?.to_rust_string();
    let shape = SHAPES
        .binary_search_by(|s| s.0.cmp(&*name))
        .ok()
        .map(|i| SHAPES[i].1);
    let binding = BINDINGS.iter().find(|b| b.name == name);
    if shape.is_none() && binding.is_none() {
        return crate::support::throw_code(
            rt,
            ErrorKind::Error,
            "ERR_INVALID_MODULE",
            &format!("No such binding: {name}"),
        );
    }
    let target = rt.new_object();
    match binding {
        Some(binding) => (binding.init)(rt, target)?,
        None => add_values(rt, target, &name)?,
    }
    add_missing(rt, target, &name, shape.unwrap_or(&[]));
    Ok(target.into())
}

/// Gives a binding that is not written yet its constants.
pub(crate) fn add_values(rt: &mut Runtime, target: Object, binding: &str) -> Result<()> {
    let Ok(i) = VALUES.binary_search_by(|v| v.0.cmp(binding)) else {
        return Ok(());
    };
    let json = rt.new_string(VALUES[i].1);
    let values = rt.parse_json(json)?.as_object().expect("an object");
    for key in rt.ordinary_keys(values) {
        if let Some(property) = rt.ordinary_property(values, key) {
            rt.put_own(target, key, property.value, opon_vm::shape::attr::ALL);
        }
    }
    Ok(())
}

/// Puts functions in the place of what is missing that say so when they are
/// called.
fn add_missing(rt: &mut Runtime, target: Object, binding: &str, shape: &[(&str, &[&str])]) {
    for (name, methods) in shape {
        let key = rt.key(name);
        if let Some(found) = rt.ordinary_property(target, key) {
            if let Some(ctor) = found.value.as_object().filter(|_| !methods.is_empty()) {
                add_missing_methods(rt, ctor, &format!("{binding}').{name}"), methods);
            }
            continue;
        }
        let what = rt.string_value(&format!("internalBinding('{binding}').{name}"));
        let f = if methods.is_empty() {
            rt.new_native_closure(missing, 0, [what, Value::UNDEFINED])
        } else {
            // The library may inherit from it or change its prototype.
            let ctor = class(rt, name, None, missing_class, &[]);
            ctor_data(rt, ctor, what);
            ctor
        };
        set(rt, target, name, f.into());
    }
}
fn add_missing_methods(rt: &mut Runtime, ctor: Object, class: &str, methods: &[&str]) {
    let key = rt.names.prototype;
    let Some(proto) = rt
        .ordinary_property(ctor, key)
        .and_then(|p| p.value.as_object())
    else {
        return;
    };
    for method in methods {
        let key = rt.key(method);
        if rt.ordinary_property(proto, key).is_none() {
            let what = rt.string_value(&format!("internalBinding('{class}.{method}"));
            let f = rt.new_native_closure(missing, 0, [what, Value::UNDEFINED]);
            rt.put_own(proto, key, f.into(), opon_vm::shape::attr::HIDDEN);
        }
    }
}
fn missing(rt: &mut Runtime, args: &Args) -> Result {
    let what = args
        .data(0)
        .as_string()
        .map_or(String::new(), |s| s.to_rust_string());
    crate::support::not_implemented(rt, &what)
}
fn missing_class(rt: &mut Runtime, args: &Args) -> Result {
    let key = rt.key("opon:missing");
    let what = rt
        .ordinary_property(args.callee, key)
        .and_then(|p| p.value.as_string());
    let what = what.map_or("A native class".into(), |s| s.to_rust_string());
    crate::support::not_implemented(rt, &what)
}
fn ctor_data(rt: &mut Runtime, ctor: Object, what: Value) {
    let key = rt.key("opon:missing");
    rt.put_own(ctor, key, what, 0);
}

/// `getLinkedBinding(name)`: there are none.
pub fn get_linked(rt: &mut Runtime, args: &Args) -> Result {
    let name = rt.to_string(args.get(0))?.to_rust_string();
    crate::support::throw_code(
        rt,
        ErrorKind::Error,
        "ERR_INVALID_MODULE",
        &format!("No such binding: {name}"),
    )
}
