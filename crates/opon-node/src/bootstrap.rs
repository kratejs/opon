//! From the command line to the end of the program.

use crate::env::{self, env, exit_field};
use crate::errors::report_uncaught;
use crate::options::{INVALID, Options};
use crate::support::{call_method, set};
use crate::{async_hooks, builtins, event_loop, primordials, process};
use opon_vm::object::Internal;
use opon_vm::{Object, Result, Runtime, Value};
use std::sync::Arc;
use std::time::Instant;

/// What the command gives the library.
pub struct Command {
    /// The command line, program first.
    pub args: Vec<String>,
    /// Makes a runtime without a realm; also for threads later.
    pub new_runtime: Arc<dyn Fn() -> Box<Runtime> + Send + Sync>,
}

/// Runs a command line as Node does. Returns the exit code, if the program
/// does not end the process itself.
pub fn main(command: Command) -> i32 {
    let started = Instant::now();
    let program = command
        .args
        .first()
        .cloned()
        .unwrap_or_else(|| "node".into());
    let options = match crate::sea::program() {
        Some(program) => sea_options(program, command.args),
        None => read_options(command.args),
    };
    let options = match options {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{program}: {message}");
            return INVALID;
        }
    };
    if options.flag("--version") {
        println!("{}", process::VERSION);
        return 0;
    }
    if options.flag("--v8-options") {
        for (name, takes_value) in crate::tables::V8_OPTIONS {
            println!("  --{name}{}", if *takes_value { "=value" } else { "" });
        }
        return 0;
    }
    if options.flag("--permission") {
        // Nothing checks yet, and running all the same would be a promise that
        // is not kept.
        eprintln!("{program}: --permission is not implemented in opon");
        return INVALID;
    }
    if options.is_set("--experimental-sea-config") {
        return crate::sea::write_blob(&options.text("--experimental-sea-config"));
    }
    if let Some(file) = &options.own.compile {
        return crate::sea::compile(
            file,
            options.own.out.as_deref(),
            own_removed(&options.exec_args),
        );
    }
    if options.is_set("--run") {
        return crate::run_script::run(&options);
    }
    // Writing to what nobody reads is an error that streams report.
    // SAFETY: no other thread runs yet.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let mut rt = (command.new_runtime)();
    if options.own.no_jit || options.v8_flag("jitless") {
        // Nothing is ever called often enough.
        rt.set_jit_threshold(u32::MAX);
    }
    if let Some(kilobytes) = options
        .v8_value("stack-size")
        .and_then(|n| n.parse::<usize>().ok())
    {
        // The main thread has eight megabytes.
        rt.set_native_stack((kilobytes << 10).clamp(64 << 10, 7 << 20));
    } else {
        rt.set_native_stack(4 << 20);
    }
    if let Some(megabytes) = options
        .v8_value("max-old-space-size")
        .and_then(|n| n.parse::<usize>().ok())
    {
        rt.set_memory_limit(megabytes.max(16) << 20);
    }
    rt.new_realm();
    // Everything runs in here, so that values in these frames are seen.
    rt.enter(|rt| run(rt, options, started))
}

fn read_options(words: Vec<String>) -> std::result::Result<Options, String> {
    // A file with variables may hold `NODE_OPTIONS`, so it is read before.
    let first = Options::parse(words.clone(), None);
    if let Ok(first) = &first {
        load_env_files(first)?;
    }
    let from_env = crate::bindings::process_env::get("NODE_OPTIONS").filter(|o| !o.is_empty());
    match from_env {
        Some(text) => Options::parse(words, Some(&String::from_utf8_lossy(&text))),
        None => first,
    }
}

/// The options that a program in an executable runs with. Its whole command
/// line is its own, but for one option if it allows that.
fn sea_options(
    program: &crate::sea::Program,
    words: Vec<String>,
) -> std::result::Result<Options, String> {
    use crate::sea::Extension;
    let mut words = words.into_iter();
    let name = words.next().unwrap_or_else(|| "node".into());
    let mut rest: Vec<String> = words.collect();
    let mut line = vec![name.clone()];
    line.extend(program.exec_args.iter().cloned());
    let mut more = None;
    match program.extension {
        Extension::None => {}
        Extension::Env => {
            let text = crate::bindings::process_env::get("NODE_OPTIONS").filter(|o| !o.is_empty());
            more = text.map(|t| String::from_utf8_lossy(&t).into_owned());
        }
        Extension::Cli => {
            const PREFIX: &str = "--node-options=";
            more = rest
                .iter()
                .find_map(|w| w.strip_prefix(PREFIX))
                .map(str::to_string);
            rest.retain(|w| !w.starts_with(PREFIX));
        }
    }
    let mut options = Options::parse(line, more.as_deref())?;
    // As if the executable was the script too, so that arguments are where
    // programs look for them.
    options.args = [name].into_iter().chain(rest).collect();
    Ok(options)
}

/// Options without those that `--compile` itself needs.
fn own_removed(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        match word.split_once('=').map_or(&**word, |(name, _)| name) {
            "--compile" | "--out" => {
                if !word.contains('=') {
                    words.next();
                }
            }
            _ => out.push(word.clone()),
        }
    }
    out
}

fn load_env_files(options: &Options) -> std::result::Result<(), String> {
    for (name, may_be_missing) in [("--env-file", false), ("--env-file-if-exists", true)] {
        for path in options.list(name) {
            match std::fs::read_to_string(&path) {
                Ok(text) => crate::bindings::process_methods::load_env(&text),
                Err(_) if may_be_missing => {
                    eprintln!("{path} not found. Continuing without it.");
                }
                Err(_) => return Err(format!("{path}: not found")),
            }
        }
    }
    Ok(())
}

fn run(rt: &mut Runtime, options: Options, started: Instant) -> i32 {
    let program = crate::sea::program();
    let options = match program {
        Some(_) => options,
        None => match crate::early::run(rt, options, started) {
            Ok(code) => return code,
            Err(options) => options,
        },
    };
    let set_up = set_up(rt, options, started);
    if set_up.is_err() {
        let error = rt.take_exception();
        crate::errors::print_exception(rt, error, None);
        // `kBootstrapFailure`
        return 10;
    }
    let script = main_script(&env(rt).options);
    let result = async_hooks::in_scope(
        rt,
        env(rt).process.into(),
        // What the main script does, it does as resource 1.
        async_hooks::AsyncIds {
            id: 1.0,
            trigger: 0.0,
        },
        |rt| match program {
            Some(program) => crate::sea::run(rt, program),
            None => builtins::run_script(rt, script),
        },
    );
    if result.is_err() {
        report_uncaught(rt);
    }
    spin(rt)
}

/// Which script of `internal/main/` a command line asks for.
fn main_script(options: &Options) -> &'static str {
    let script = options.args.first().map(|s| &**s);
    let has_script = script.is_some_and(|s| s != "-");
    let interactive = options.flag("--interactive");
    if script == Some("inspect") {
        "internal/main/inspect"
    } else if options.flag("--help") {
        "internal/main/print_help"
    } else if options.flag("--prof-process") {
        "internal/main/prof_process"
    } else if options.flag("--check") && !interactive {
        "internal/main/check_syntax"
    } else if options.flag("--test") {
        "internal/main/test_runner"
    } else if options.flag("--watch") {
        "internal/main/watch_mode"
    } else if options.is_set("--eval") && !interactive {
        "internal/main/eval_string"
    } else if has_script {
        "internal/main/run_main_module"
    // SAFETY: a plain number.
    } else if interactive || script.is_none() && unsafe { libc::isatty(0) } == 1 {
        "internal/main/repl"
    } else {
        "internal/main/eval_stdin"
    }
}

/// Runs the event loop, `beforeExit` and `exit`. Returns the exit code.
pub fn spin(rt: &mut Runtime) -> i32 {
    let env = env(rt);
    loop {
        event_loop::run(rt);
        async_hooks::run_destroy_hooks(rt);
        let code = Value::int(exit_code_now(rt));
        emit(rt, "beforeExit", code);
        if !event_loop::is_alive(rt) {
            break;
        }
    }
    env.exit_info.set(exit_field::EXITING, 1);
    let code = Value::int(exit_code_now(rt));
    emit(rt, "exit", code);
    let code = exit_code_now(rt);
    if code == crate::errors::exit_code::UNSETTLED_AWAIT {
        crate::bindings::module_wrap::warn_about_unsettled_await(rt);
    }
    process::exit(rt, code)
}

fn exit_code_now(rt: &Runtime) -> i32 {
    let info = &env(rt).exit_info;
    if info.get(exit_field::HAS_CODE) != 0 {
        info.get(exit_field::CODE)
    } else {
        0
    }
}

/// `process.emit(event, value)`
fn emit(rt: &mut Runtime, event: &str, value: Value) {
    let process = env(rt).process;
    let result = async_hooks::in_scope(rt, process.into(), Default::default(), |rt| {
        let event = rt.string_value(event);
        call_method(rt, process, "emit", &[event, value])
    });
    if result.is_err() {
        report_uncaught(rt);
    }
}

// ---------------------------------------------------------------------------
// Setting up

/// Runs the library's bootstrap scripts.
pub fn set_up(rt: &mut Runtime, options: Options, started: Instant) -> Result<()> {
    let limit = options
        .v8_value("stack-trace-limit")
        .and_then(|v| v.parse::<f64>().ok());
    let process = process::new_object(rt);
    let mut env = env::new(rt, options, process, started);
    if let Some(limit) = limit {
        rt.realm.stack_trace_limit = limit.into();
    }
    env.primordials = primordials::new(rt)?.into();
    rt.hooks.stack = Some(crate::stack::make_stack);
    if env.options.v8_flag("expose-gc") {
        expose_gc(rt);
    }
    process::fill(rt, &env);
    let exports = rt.new_object();
    run_per_context(rt, exports)?;
    let get_internal = rt.key("getInternalBinding");
    let get_internal = rt.new_native_function(get_internal, 1, crate::bindings::get, 0);
    let get_linked = rt.key("getLinkedBinding");
    let get_linked = rt.new_native_function(get_linked, 1, crate::bindings::get_linked, 0);
    let realm = builtins::Builtin::find("internal/bootstrap/realm").expect("part of the library");
    let realm = realm.function(rt)?;
    let args = [
        process.into(),
        get_linked.into(),
        get_internal.into(),
        env.primordials,
    ];
    rt.call(realm, Value::UNDEFINED, &args)?;
    for script in [
        "internal/bootstrap/node",
        "internal/bootstrap/web/exposed-wildcard",
        "internal/bootstrap/web/exposed-window-or-worker",
        "internal/bootstrap/switches/is_main_thread",
        "internal/bootstrap/switches/does_own_process_state",
    ] {
        builtins::run_script(rt, script)?;
    }
    Ok(())
}

/// The object that the scripts of a context share.
pub struct PerContext(pub Object);
impl opon_vm::object::NativeData for PerContext {
    const KIND: opon_vm::cell::Kind = opon_vm::cell::Kind::Internal;
    fn trace(&self, marker: &mut opon_vm::heap::Marker) {
        marker.value(self.0.into());
    }
}

/// Runs the scripts that every context needs, in the current realm.
fn run_per_context(rt: &mut Runtime, exports: Object) -> Result<()> {
    let env: Internal<env::Env> = env(rt);
    let private = rt.new_object_with_proto(None);
    for &(name, symbol) in &env.private_symbols {
        set(rt, private, name, symbol.into());
    }
    let symbols = rt.new_object_with_proto(None);
    for &(name, symbol) in &env.symbols {
        set(rt, symbols, name, symbol.into());
    }
    let args = [
        exports.into(),
        env.primordials,
        private.into(),
        symbols.into(),
    ];
    for id in ["primordials", "domexception", "messageport"] {
        let id = format!("internal/per_context/{id}");
        let script = builtins::Builtin::find(&id).expect("part of the library");
        let function = script.function(rt)?;
        rt.call(function, Value::UNDEFINED, &args)?;
    }
    rt.set_extension(PerContext(exports));
    Ok(())
}

/// `--expose-gc`: `globalThis.gc()`.
pub fn expose_gc(rt: &mut Runtime) {
    let global = rt.realm.global;
    let gc = rt.key("gc");
    let function = rt.new_native_function(
        gc,
        0,
        |rt, args| {
            rt.collect();
            // `gc({ execution: 'async' })` returns a promise.
            let Some(options) = args.get(0).as_object() else {
                return Ok(Value::UNDEFINED);
            };
            let execution = rt.get_str(options, "execution")?;
            if execution
                .as_string()
                .is_none_or(|e| e.to_rust_string() != "async")
            {
                return Ok(Value::UNDEFINED);
            }
            let promise = rt.new_promise();
            rt.resolve_promise(promise, Value::UNDEFINED);
            Ok(promise.into())
        },
        0,
    );
    rt.put_own(global, gc, function.into(), opon_vm::shape::attr::HIDDEN);
}
