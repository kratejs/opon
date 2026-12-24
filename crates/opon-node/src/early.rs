//! Runs simple scripts before the library is there.
//!
//! Setting the library up takes most of the time of a short program, and one
//! that only computes and prints text has no use for it. So the text of the
//! main script is looked at first. If nothing in it could tell the difference,
//! it runs at once, with a `console` that writes text and numbers. When that
//! gets something it cannot print, or the script throws, the library is set up
//! after all, as late as that, and everything goes on as always.
//!
//! What must not be possible in such a script: to use what Node adds to the
//! language, to change built-in objects, which the library copies when it is
//! set up, and to look at a stack, which has Node's loader at its end. All of
//! that needs a name from [`TELLING`], and the script's names are known. A
//! name put together at run time and a function of `Math` or the like that is
//! replaced get past this; so far that is accepted.
//!
//! Until Node's tests have run with it, it is on only if `OPON_LAZY_BOOT` is
//! set.

use crate::bootstrap::{set_up, spin};
use crate::options::Options;
use crate::support::{call_method, to_utf8};
use crate::{async_hooks, builtins, compile, env, errors};
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::shape::attr;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::os::fd::RawFd;
use std::time::Instant;

/// Names that a script may not have, sorted.
static TELLING: &[&str] = &[
    "AbortController",
    "AbortSignal",
    "Atomics",
    "Blob",
    "BroadcastChannel",
    "Buffer",
    "ByteLengthQueuingStrategy",
    "CloseEvent",
    "CompressionStream",
    "CountQueuingStrategy",
    "Crypto",
    "CryptoKey",
    "CustomEvent",
    "DOMException",
    "DecompressionStream",
    "Event",
    "EventSource",
    "EventTarget",
    "File",
    "FinalizationRegistry",
    "FormData",
    "Function",
    "Headers",
    "Iterator",
    "MessageChannel",
    "MessageEvent",
    "MessagePort",
    "Navigator",
    "Performance",
    "PerformanceEntry",
    "PerformanceMark",
    "PerformanceMeasure",
    "PerformanceObserver",
    "PerformanceObserverEntryList",
    "PerformanceResourceTiming",
    "Promise",
    "Proxy",
    "ReadableByteStreamController",
    "ReadableStream",
    "ReadableStreamBYOBReader",
    "ReadableStreamBYOBRequest",
    "ReadableStreamDefaultController",
    "ReadableStreamDefaultReader",
    "Reflect",
    "Request",
    "Response",
    "ShadowRealm",
    "SharedArrayBuffer",
    "Storage",
    "SubtleCrypto",
    "TextDecoder",
    "TextDecoderStream",
    "TextEncoder",
    "TextEncoderStream",
    "TransformStream",
    "TransformStreamDefaultController",
    "URL",
    "URLPattern",
    "URLSearchParams",
    "WeakRef",
    "WebAssembly",
    "WebSocket",
    "WritableStream",
    "WritableStreamDefaultController",
    "WritableStreamDefaultWriter",
    "__defineGetter__",
    "__defineSetter__",
    "__dirname",
    "__filename",
    "__lookupGetter__",
    "__lookupSetter__",
    "__proto__",
    "atob",
    "btoa",
    "callee",
    "caller",
    "captureStackTrace",
    "clearImmediate",
    "clearInterval",
    "clearTimeout",
    "constructor",
    "crypto",
    "defineProperties",
    "defineProperty",
    "eval",
    "exports",
    "fetch",
    "fromAsync",
    "gc",
    "getPrototypeOf",
    "global",
    "globalThis",
    "localStorage",
    "module",
    "navigator",
    "performance",
    "prepareStackTrace",
    "process",
    "prototype",
    "queueMicrotask",
    "require",
    "sessionStorage",
    "setImmediate",
    "setInterval",
    "setPrototypeOf",
    "setTimeout",
    "stack",
    "stackTraceLimit",
    "structuredClone",
    "then",
];

/// The methods of `console` there are, and where they write.
const METHODS: [(&str, RawFd); 5] = [
    ("log", 1),
    ("info", 1),
    ("debug", 1),
    ("error", 2),
    ("warn", 2),
];

/// What V8 has below the frame of the main script: from
/// `node --stack-trace-limit=30` with the release in `node-version`.
const LOADER_FRAMES: [&str; 7] = [
    "Module._compile (node:internal/modules/cjs/loader:1929:14)",
    "Object..js (node:internal/modules/cjs/loader:2060:10)",
    "Module.load (node:internal/modules/cjs/loader:1651:32)",
    "Module._load (node:internal/modules/cjs/loader:1443:12)",
    "wrapModuleLoad (node:internal/modules/cjs/loader:261:19)",
    "Module.executeUserEntryPoint [as runMain] (node:internal/modules/run_main:154:5)",
    "node:internal/main/run_main_module:33:47",
];

struct Early {
    /// The file of the main script.
    path: String,
    started: Instant,
    /// Taken when the library is set up.
    options: Option<Options>,
    /// Whether the outputs are terminals, where numbers have colors.
    is_terminal: [bool; 2],
}
impl NativeData for Early {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, _: &mut Marker) {}
}

/// Runs the main script if it can do without the library. Otherwise nothing
/// has happened, and the options come back.
pub fn run(
    rt: &mut Runtime,
    options: Options,
    started: Instant,
) -> std::result::Result<i32, Options> {
    let Some((path, function)) = load(rt, &options) else {
        return Err(options);
    };
    let is_terminal = [1, 2].map(|fd| {
        // SAFETY: a plain number.
        unsafe { libc::isatty(fd) == 1 }
    });
    rt.set_extension(Early {
        path,
        started,
        options: Some(options),
        is_terminal,
    });
    let console = rt.new_object();
    for (i, (name, _)) in METHODS.iter().enumerate() {
        let key = rt.key(name);
        let f = rt.new_native_function(key, 0, print, i as i32);
        rt.put_own(console, key, f.into(), attr::ALL);
    }
    let (global, key) = (rt.realm.global, rt.key("console"));
    rt.put_own(global, key, console.into(), attr::HIDDEN);
    let exports = rt.new_object();
    let result = rt.call(function.into(), exports.into(), &[]);
    if result.is_ok() && !is_set_up(rt) && !rt.has_jobs() {
        // Nobody can be waiting for `exit`, and the heap need not be freed.
        std::process::exit(0);
    }
    let error = if result.is_err() {
        rt.catch_any()
    } else {
        None
    };
    if !is_set_up(rt) && boot(rt).is_err() {
        let error = rt.take_exception();
        errors::print_exception(rt, error, None);
        // `kBootstrapFailure`
        return Ok(10);
    }
    let process = env::env(rt).process.into();
    let ids = async_hooks::AsyncIds {
        id: 1.0,
        trigger: 0.0,
    };
    let result = async_hooks::in_scope(rt, process, ids, |rt| match error {
        Some(error) => rt.throw(error),
        None => Ok(Value::UNDEFINED),
    });
    errors::report_if_failed(rt, result);
    Ok(spin(rt))
}

/// The main script as a function, if it may run early.
fn load(rt: &mut Runtime, options: &Options) -> Option<(String, Object)> {
    std::env::var_os("OPON_LAZY_BOOT")?;
    // Any of Node's variables may change what it does.
    if std::env::vars_os().any(|(name, _)| name.as_encoded_bytes().starts_with(b"NODE_"))
        || !options.exec_args.is_empty()
    {
        return None;
    }
    let path = std::fs::canonicalize(options.args.first()?).ok()?;
    let extension = path.extension()?;
    let path = path.to_str()?.to_string();
    if extension != "cjs" && (extension != "js" || crate::bindings::modules::may_be_module(&path)) {
        return None;
    }
    let text = std::fs::read(&path).ok()?;
    if !is_plain(&text) {
        return None;
    }
    // It has no parameters. Their names are among `TELLING`.
    let Ok(code) = compile::function_code(rt, &text, &path, (0, 0), &[]) else {
        // Perhaps a module. The loader finds out, or says what is wrong.
        rt.take_exception();
        return None;
    };
    let has_telling = code
        .unit
        .unit
        .names
        .iter()
        .any(|name| TELLING.binary_search_by(|t| t.as_bytes().cmp(&name)).is_ok());
    if has_telling {
        return None;
    }
    let this = rt.realm.global_this;
    // Makes the function; nothing of the script runs yet.
    let function = rt.run_code(code, Value::NULL, this).ok()?.as_object()?;
    Some((path, function))
}

/// Whether the text has none of the syntax that needs the library. Words in
/// comments and strings count too: that costs time and nothing else.
fn is_plain(text: &[u8]) -> bool {
    let has = |word: &[u8]| text.windows(word.len()).any(|w| w == word);
    // A name with `\u` in it would not be recognised below.
    if [&b"import"[..], b"async", b"await", b"arguments", b"\\u"]
        .iter()
        .any(|word| has(word))
    {
        return false;
    }
    // `console` may only be there to call one of its methods.
    let word = b"console";
    text.windows(word.len())
        .enumerate()
        .filter(|(_, w)| w == word)
        .all(|(i, _)| {
            let Some(rest) = text[i + word.len()..].strip_prefix(b".") else {
                return false;
            };
            METHODS.iter().any(|(name, _)| {
                rest.strip_prefix(name.as_bytes())
                    .is_some_and(|r| r.first() == Some(&b'('))
            })
        })
}

fn is_set_up(rt: &Runtime) -> bool {
    rt.extension::<Early>()
        .is_none_or(|early| early.options.is_none())
}

/// Sets the library up in the middle of the script.
fn boot(rt: &mut Runtime) -> Result<()> {
    let mut early = rt.extension::<Early>().expect("the script runs early");
    let options = early.options.take().expect("only once");
    set_up(rt, options, early.started)?;
    // Does what `run_main_module` does before it runs the script.
    builtins::run_script(rt, "internal/main/opon_late")?;
    Ok(())
}

/// A method of `console`.
fn print(rt: &mut Runtime, args: &Args) -> Result {
    let (name, fd) = METHODS[args.magic() as usize];
    if !is_set_up(rt) {
        if let Some(text) = text_of(rt, args, fd) {
            // As Node, which ignores that nobody reads it.
            crate::stdio::write_all(fd, &text);
            return Ok(Value::UNDEFINED);
        }
        boot(rt)?;
    }
    let console = rt.get_str(rt.realm.global, "console")?;
    let Some(console) = console.as_object() else {
        return rt.throw_type("console is not an object");
    };
    call_method(rt, console, name, args.list)
}

/// The line to print, if that needs no `util.inspect`.
fn text_of(rt: &mut Runtime, args: &Args, fd: RawFd) -> Option<Vec<u8>> {
    let early = rt.extension::<Early>()?;
    let is_terminal = early.is_terminal[fd as usize - 1];
    let mut out = Vec::new();
    for (i, &value) in args.list.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        if let Some(text) = value.as_string() {
            let text = to_utf8(text);
            if i == 0 && args.list.len() > 1 && text.contains(&b'%') {
                return None;
            }
            out.extend(text);
        } else if is_terminal || value.is_object() || value.is_symbol() || value.is_bigint() {
            return None;
        } else if value.is_number()
            && value.as_number() == 0.0
            && value.as_number().is_sign_negative()
        {
            out.extend(b"-0");
        } else {
            let text = rt.to_string(value).ok()?;
            out.extend(to_utf8(text));
        }
    }
    out.push(b'\n');
    Some(out)
}

/// The frames that are missing at the end of a stack because the main script
/// was not called by the loader. `last` is the file of the last frame of
/// `count`.
pub fn missing_frames(rt: &Runtime, last: &str, count: usize) -> &'static [&'static str] {
    let limit = rt.realm.stack_trace_limit;
    let limit = if limit.is_number() {
        limit.as_number() as usize
    } else {
        0
    };
    match rt.extension::<Early>() {
        Some(early) if early.path == last => {
            &LOADER_FRAMES[..limit.saturating_sub(count).min(LOADER_FRAMES.len())]
        }
        _ => &[],
    }
}
