//! `opon --test262-worker`: runs test262 tests for `opon-test262`, whose crate
//! docs define the protocol.

use crate::agents;
use opon_std::module_loader::{self, FileLoader};
use opon_test262::protocol::{Kind, Outcome, Request, Response, read_frame, write_frame};
use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::host_events::TimerAction;
use opon_vm::module::{ImportRequest, Loaded, Module, ModuleHost};
use opon_vm::object::Object;
use opon_vm::promise::{PromiseData, PromiseState};
use opon_vm::realm::Intrinsic;
use opon_vm::realm::Realm;
use opon_vm::shape::attr;
use opon_vm::{Args, Result, Runtime, Value};
use std::cell::RefCell;
use std::time::{Duration, Instant};

thread_local! {
    /// What the running test has printed. This process does nothing else.
    static PRINTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn run() {
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    while let Ok(Some(frame)) = read_frame(&mut input) {
        let request = Request::decode(&frame).expect("a valid request");
        let response = run_test(&request);
        if write_frame(&mut output, &response.encode()).is_err() {
            return;
        }
    }
}

fn run_test(request: &Request) -> Response {
    PRINTED.take();
    let mut rt = Runtime::new();
    opon_jit::install(&mut rt);
    rt.set_can_block(request.can_block);
    let realm = rt.new_realm();
    rt.hooks.modules = Some(std::rc::Rc::new(TestLoader(FileLoader::default())));
    rt.enter(|rt| add_host(rt, realm));
    let result = run_in(&mut rt, request);
    agents::stop_all();
    let (outcome, error) = match result {
        Ok(()) => (Outcome::Ok, None),
        Err(outcome) => (outcome, Some(rt.take_exception())),
    };
    let (error_name, message) = match error {
        Some(error) => rt.enter(|rt| describe(rt, error)),
        None => (None, None),
    };
    Response {
        outcome,
        error_name,
        message,
        printed: PRINTED.take(),
    }
}

fn run_in(rt: &mut Runtime, request: &Request) -> std::result::Result<(), Outcome> {
    let sloppy = ScriptOptions::default();
    for include in &request.includes {
        let source = Source::new(include.clone(), read(include));
        rt.eval_script(&source, &sloppy)
            .map_err(|_| Outcome::Runtime)?;
    }
    let mut text = read(&request.path);
    if request.strict {
        text.splice(0..0, *b"\"use strict\";\n");
    }
    let source = Source::new(request.path.clone(), text);
    match request.kind {
        Kind::Script => rt.enter(|rt| {
            let code = rt
                .compile_script(&source, &sloppy)
                .map_err(|_| Outcome::Parse)?;
            let this = rt.realm.global_this;
            rt.run_code(code, Value::NULL, this)
                .map_err(|_| Outcome::Runtime)
        })?,
        Kind::Module => {
            run_module(rt, &source.name, &source.text)?;
            Value::UNDEFINED
        }
    };
    loop {
        rt.run_jobs().map_err(|_| Outcome::Runtime)?;
        // An asynchronous test ends by saying so. Until then it may wait for
        // a timer or for an agent.
        let has_ended =
            PRINTED.with_borrow(|p| p.iter().any(|l| l.starts_with("Test262:AsyncTest")));
        let can_go_on = rt.has_pending_host_events() || agents::any_running();
        if !request.is_async || has_ended || !can_go_on {
            return Ok(());
        }
        rt.wait_for_host_event(Some(Instant::now() + Duration::from_millis(20)));
    }
}

/// Errors in what the module imports belong to the resolution phase, whatever
/// they are.
fn run_module(rt: &mut Runtime, path: &str, text: &[u8]) -> std::result::Result<(), Outcome> {
    let source = Source::new(module_loader::key_of(path), text);
    rt.enter(|rt| {
        let module = rt
            .compile_module(&source, &ScriptOptions::default())
            .map_err(|_| Outcome::Parse)?;
        rt.register_module(&source.name, module);
        let loaded = rt
            .load_requested_modules(module)
            .map_err(|_| Outcome::Resolution)?;
        settled(rt, loaded).map_err(|_| Outcome::Resolution)?;
        rt.link_module(module).map_err(|_| Outcome::Resolution)?;
        let evaluated = rt.evaluate_module(module).map_err(|_| Outcome::Runtime)?;
        settled(rt, evaluated).map_err(|_| Outcome::Runtime)
    })
}

/// Runs all jobs, then throws if the promise was rejected.
fn settled(rt: &mut Runtime, promise: Object) -> Result<()> {
    rt.run_jobs()?;
    let data = promise.data::<PromiseData>().expect("a promise");
    match data.state {
        PromiseState::Rejected => rt.throw(data.value),
        _ => Ok(()),
    }
}

/// Files, and the module with a source object that test262 asks for.
struct TestLoader(FileLoader);

const MODULE_SOURCE: &str = "<module source>";

impl ModuleHost for TestLoader {
    fn resolve(&self, rt: &mut Runtime, request: &ImportRequest) -> Result<String> {
        self.0.resolve(rt, request)
    }
    fn load(&self, rt: &mut Runtime, key: &str, attributes: &[(String, String)]) -> Result<Loaded> {
        if key != MODULE_SOURCE {
            return self.0.load(rt, key, attributes);
        }
        let module = rt.new_native_module(key, &[], std::rc::Rc::new(|_, _| Ok(())));
        // As `WebAssembly.Module.prototype` would be.
        let proto = rt.intrinsic(Intrinsic::AbstractModuleSourcePrototype);
        let proto = rt.new_object_with_proto(Some(proto));
        let source = rt.new_module_source("Module", Some(proto), Box::new(()));
        rt.set_module_source(module, source);
        Ok(Loaded::Module(module))
    }
    fn import_meta(&self, rt: &mut Runtime, module: Module, meta: Object) -> Result<()> {
        self.0.import_meta(rt, module, meta)
    }
}

fn read(path: &str) -> Vec<u8> {
    let bytes = std::fs::read(path).expect("the runner names existing files");
    // The parser takes WTF-8; a few tests hold other bytes on purpose.
    String::from_utf8_lossy(&bytes).into_owned().into_bytes()
}

/// The name of an error's constructor, and its message.
pub(crate) fn describe(rt: &mut Runtime, error: Value) -> (Option<String>, Option<String>) {
    let Some(o) = error.as_object() else {
        let text = rt.to_string(error).map(|s| s.to_rust_string());
        return (None, text.ok());
    };
    let mut text = |o: Object, key: &str| {
        let value = rt.get_str(o, key).ok()?;
        Some(value.as_string()?.to_rust_string())
    };
    let message = text(o, "message");
    let stack = text(o, "stack");
    let name = rt
        .get_str(o, "constructor")
        .ok()
        .and_then(|c| c.as_object())
        .and_then(|c| rt.get_str(c, "name").ok())
        .and_then(|n| n.as_string())
        .map(|n| n.to_rust_string());
    let message = match (message, stack) {
        (Some(m), Some(s)) if std::env::var_os("OPON_STACKS").is_some() => {
            Some(format!("{m}\n{s}"))
        }
        (m, _) => m,
    };
    (name, message)
}

// ---------------------------------------------------------------------------
// The host's side: `print` and `$262`

fn print(rt: &mut Runtime, args: &Args) -> Result {
    let line = rt.to_string(args.get(0))?.to_rust_string();
    PRINTED.with_borrow_mut(|p| p.push(line));
    Ok(Value::UNDEFINED)
}

/// Adds the host's functions to a realm. Returns its `$262`.
pub(crate) fn add_host(rt: &mut Runtime, realm: Realm) -> Object {
    rt.in_realm(realm, |rt| {
        let global = rt.realm.global;
        rt.define_method_fn(global, "print", 1, print, 0);
        let host = rt.new_object();
        rt.define_builtin(global, "$262", host.into(), attr::HIDDEN);
        rt.define_builtin(host, "global", global.into(), attr::HIDDEN);
        rt.define_methods(
            host,
            &[
                ("createRealm", 0, create_realm),
                ("evalScript", 1, eval_script),
                ("detachArrayBuffer", 1, detach_array_buffer),
                ("gc", 0, gc),
            ],
        );
        let html_dda = rt.define_method_fn(host, "IsHTMLDDA", 0, |_, _| Ok(Value::NULL), 0);
        rt.set_html_dda(html_dda);
        let source_proto = rt.intrinsic(Intrinsic::AbstractModuleSourcePrototype);
        let constructor = rt.names.constructor;
        if let Ok(ctor) = rt.get(source_proto, constructor) {
            rt.define_builtin(host, "AbstractModuleSource", ctor, attr::HIDDEN);
        }
        let agent = agents::new_object(rt);
        rt.define_builtin(host, "agent", agent.into(), attr::HIDDEN);
        // Tests would make their own out of a busy loop.
        rt.define_method_fn(global, "setTimeout", 2, set_timeout, 0);
        host
    })
}

fn create_realm(rt: &mut Runtime, _: &Args) -> Result {
    let realm = rt.new_realm();
    Ok(add_host(rt, realm).into())
}

fn eval_script(rt: &mut Runtime, args: &Args) -> Result {
    let text = rt.to_string(args.get(0))?;
    let source = Source::new("<evalScript>", opon_vm::eval::to_wtf8(text));
    // The function belongs to the realm of its `$262`, which is current now.
    rt.eval_script(&source, &ScriptOptions::default())
}

fn detach_array_buffer(rt: &mut Runtime, args: &Args) -> Result {
    use opon_vm::typed_array::BufferData;
    let Some(mut data) = args.get(0).as_object().and_then(|o| o.data::<BufferData>()) else {
        return rt.throw_type("not an ArrayBuffer");
    };
    if data.is_immutable() {
        return rt.throw_type("the buffer is immutable");
    }
    data.detach();
    Ok(Value::NULL)
}

fn set_timeout(rt: &mut Runtime, args: &Args) -> Result {
    let delay = rt.to_number(args.get(1))?;
    let delay = Duration::try_from_secs_f64(delay.max(0.0) / 1000.0).unwrap_or_default();
    let function = args.get(0);
    let args = args.list.get(2..).unwrap_or_default().to_vec();
    let id = rt.add_timer(delay, TimerAction::Call { function, args }, true);
    Ok((id.0 as f64).into())
}

fn gc(rt: &mut Runtime, _: &Args) -> Result {
    rt.collect();
    Ok(Value::UNDEFINED)
}
