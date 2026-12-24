//! What [`install`] puts on the global object. Everything that is not needed
//! at once is made when it is first looked at.

use crate::host::{Host, host};
use crate::{
    console, dom_exception, encoding, event_loop, module_loader, structured_clone, timers,
    url_class,
};
use opon_vm::function::is_callable;
use opon_vm::promise::Job;
use opon_vm::shape::attr;
use opon_vm::{Args, Result, Runtime, Value};
use std::sync::Arc;

#[derive(Clone)]
pub struct Options {
    /// `scriptArgs`: the script and what follows it on the command line.
    pub script_args: Vec<String>,
    /// `execArgv`: the whole command line.
    pub exec_args: Vec<String>,
    /// Make `std`, `os` and `bjson` global variables.
    pub std_globals: bool,
    /// Accept TypeScript that cannot simply be erased.
    pub transform_types: bool,
    /// Makes a runtime, without a realm, for a worker.
    pub new_runtime: Arc<dyn Fn() -> Box<Runtime> + Send + Sync>,
}
impl Default for Options {
    fn default() -> Options {
        Options {
            script_args: Vec::new(),
            exec_args: Vec::new(),
            std_globals: false,
            transform_types: false,
            new_runtime: Arc::new(Runtime::new),
        }
    }
}

/// Sets up a runtime and its current realm: the globals, the modules `std`,
/// `os` and `bjson`, and a loader for files. The program then has to run
/// [`crate::run_event_loop`]. Another realm of the same runtime gets the
/// globals; the options are those of the first call.
pub fn install(rt: &mut Runtime, options: &Options) {
    rt.enter(|rt| {
        if set_up_host(rt, options) {
            rt.hooks.promise_rejection = Some(Box::new(event_loop::track_rejection));
            module_loader::install(rt, options.transform_types);
        }
        install_globals(rt);
    });
}

/// For embedders with a module loader of their own: makes the modules
/// `qjs:std`, `qjs:os` and `qjs:bjson`, also without the prefix, known to the
/// current realm, and changes nothing else. Timers and handlers of `os` run in
/// [`crate::run_event_loop`] or [`crate::event_loop::turn`].
pub fn install_modules(rt: &mut Runtime, options: &Options) {
    rt.enter(|rt| {
        set_up_host(rt, options);
        for name in ["std", "os", "bjson"] {
            let key = format!("qjs:{name}");
            let module = crate::modules::load(rt, &key).expect("a built-in module");
            rt.register_module(&key, module);
            rt.register_module(name, module);
        }
    });
}

/// Returns false if the runtime has been set up before.
fn set_up_host(rt: &mut Runtime, options: &Options) -> bool {
    let is_new = rt.extension::<Host>().is_none();
    if is_new {
        rt.set_extension(Host::new(options.clone()));
    }
    is_new
}

/// The globals alone, for another realm of a runtime that is set up.
pub fn install_globals(rt: &mut Runtime) {
    let global = rt.realm.global;
    rt.define_method_fn(global, "print", 1, console::print, 0);
    rt.define_method_fn(global, "queueMicrotask", 1, queue_microtask, 0);
    rt.define_method_fn(global, "gc", 0, collect, 0);
    timers::init_globals(rt, global);
    // As on the web, functions and namespaces can be enumerated and classes
    // cannot; but nobody wants a list of either.
    type Lazy = (&'static str, fn(&mut Runtime) -> Value);
    let lazy: [Lazy; 16] = [
        ("console", console::new_console),
        ("performance", new_performance),
        ("navigator", new_navigator),
        ("scriptArgs", |rt| strings(rt, |o| &o.script_args)),
        ("execArgv", |rt| strings(rt, |o| &o.exec_args)),
        ("argv0", |rt| {
            let name = host(rt)
                .options
                .exec_args
                .first()
                .cloned()
                .unwrap_or_default();
            rt.string_value(&name)
        }),
        ("structuredClone", |rt| {
            function(rt, "structuredClone", 1, structured_clone::structured_clone)
        }),
        ("atob", |rt| function(rt, "atob", 1, encoding::atob)),
        ("btoa", |rt| function(rt, "btoa", 1, encoding::btoa)),
        ("TextEncoder", encoding::text_encoder),
        ("TextDecoder", encoding::text_decoder),
        ("URL", url_class::url),
        ("URLSearchParams", url_class::url_search_params),
        ("DOMException", dom_exception::constructor),
        ("std", |rt| namespace(rt, "qjs:std")),
        ("os", |rt| namespace(rt, "qjs:os")),
    ];
    let with_std = host(rt).options.std_globals;
    let count = if with_std { lazy.len() } else { lazy.len() - 2 };
    for &(name, make) in &lazy[..count] {
        rt.define_lazy(global, name, attr::HIDDEN, make);
    }
    if with_std {
        rt.define_lazy(global, "bjson", attr::HIDDEN, |rt| {
            namespace(rt, "qjs:bjson")
        });
    }
}

fn function(rt: &mut Runtime, name: &str, length: u32, f: opon_vm::function::NativeFn) -> Value {
    let key = rt.key(name);
    rt.new_native_function(key, length, f, 0).into()
}

fn strings(rt: &mut Runtime, get: fn(&Options) -> &Vec<String>) -> Value {
    let texts = get(&host(rt).options).clone();
    let mut list = opon_vm::List::new(rt);
    for text in texts {
        let text = rt.string_value(&text);
        list.push(rt, text);
    }
    list.into_array(rt).into()
}

/// The namespace of a built-in module, which always loads.
fn namespace(rt: &mut Runtime, key: &str) -> Value {
    let namespace = rt.import_now(key).and_then(|found| match found {
        Some((module, _)) => rt.module_namespace(module).map(Value::from),
        None => Ok(Value::UNDEFINED),
    });
    namespace.unwrap_or_else(|_| {
        rt.catch_any();
        Value::UNDEFINED
    })
}

fn collect(rt: &mut Runtime, _: &Args) -> Result {
    rt.collect();
    Ok(Value::UNDEFINED)
}

fn queue_microtask(rt: &mut Runtime, args: &Args) -> Result {
    let function = args.get(0);
    if !is_callable(function) {
        return crate::host::throw_no_callback(rt, function);
    }
    let realm = rt.realm;
    rt.enqueue(Job::Call {
        function,
        args: Vec::new(),
        realm,
    });
    Ok(Value::UNDEFINED)
}

fn new_performance(rt: &mut Runtime) -> Value {
    let performance = rt.new_object();
    rt.define_methods(performance, &[("now", 0, performance_now)]);
    // Milliseconds since the epoch, at the same moment that `now` counts from.
    let origin = rt.now_ms() - host(rt).start.elapsed().as_secs_f64() * 1000.0;
    rt.define_builtin(performance, "timeOrigin", Value::number(origin), attr::ALL);
    rt.define_tag(performance, "Performance");
    performance.into()
}

fn performance_now(rt: &mut Runtime, _: &Args) -> Result {
    Ok(Value::number(
        host(rt).start.elapsed().as_secs_f64() * 1000.0,
    ))
}

fn new_navigator(rt: &mut Runtime) -> Value {
    let proto = rt.new_object();
    let key = rt.key("userAgent");
    let get = |rt: &mut Runtime, _: &Args| -> Result {
        Ok(rt.string_value(concat!("opon/", env!("CARGO_PKG_VERSION"))))
    };
    rt.define_accessor(proto, key, Some(get), None, 0);
    rt.define_tag(proto, "Navigator");
    rt.new_object_with_proto(Some(proto)).into()
}
