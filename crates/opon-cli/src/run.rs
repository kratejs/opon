//! Runs a program from beginning to end.

use crate::args::{Goal, Options, Program, fail};
use crate::{compile, memory, repl};
use opon_std::host::{host, write_stderr, write_stdout};
use opon_std::inspect::{InspectOptions, allows_colors, inspect};
use opon_std::module_loader::{self, Format, key_of};
use opon_std::{commonjs, event_loop, report, script, top_level_await};
use opon_vm::code::Source;
use opon_vm::module::Module;
use opon_vm::{Result, Runtime, Value};
use std::path::Path;
use std::sync::Arc;

/// The name of code from the command line.
const EVAL: &str = "[eval]";
const STDIN: &str = "[stdin]";

/// Node's exit code for a top-level `await` that nothing will end.
const UNSETTLED: i32 = 13;

/// Runs what the command line asks for. Returns the exit code.
pub fn start(options: Options) -> i32 {
    if options.trace {
        memory::trace();
    }
    // The first thread has eight megabytes, some of which are in use.
    const ENOUGH: usize = 6 << 20;
    match options.stack_size {
        Some(size) if size > ENOUGH => {
            let thread = std::thread::Builder::new().stack_size(size.saturating_add(2 << 20));
            match thread.spawn(move || run(options)) {
                Ok(thread) => thread.join().unwrap_or(1),
                Err(error) => fail(&format!("cannot make a stack of {size} bytes: {error}")),
            }
        }
        _ => run(options),
    }
}

fn run(options: Options) -> i32 {
    let jit = options.jit;
    let (memory_limit, stack_size) = (options.memory_limit, options.stack_size);
    let new_runtime = move || {
        let mut rt = Runtime::new();
        if jit {
            opon_jit::install(&mut rt);
        }
        if let Some(bytes) = memory_limit {
            rt.set_memory_limit(bytes);
        }
        rt
    };
    let mut rt = new_runtime();
    if let Some(bytes) = stack_size {
        rt.set_stack_size(bytes);
    }
    rt.new_realm();
    let std_options = opon_std::Options {
        script_args: options.script_args.clone(),
        exec_args: options.command_line.clone(),
        std_globals: options.std_globals,
        transform_types: options.transform_types,
        new_runtime: Arc::new(new_runtime),
    };
    opon_std::install(&mut rt, &std_options);
    // Everything runs in here, so that values in these frames are seen.
    let mut code = rt.enter(|rt| match run_program(rt, &options) {
        Ok(code) => code,
        Err(_) => {
            report::report_exception(rt);
            1
        }
    });
    if options.interactive || matches!(options.program, Program::Interactive) {
        code = rt.enter(repl::run);
    }
    if options.dump {
        memory::dump(&mut rt);
    }
    finish(&mut rt, code)
}

/// Ends the process. The runtime is not taken apart: the system is faster at
/// that.
fn finish(rt: &mut Runtime, code: i32) -> i32 {
    host(rt).flush_all();
    opon_std::modules::os_module::restore_terminal();
    std::process::exit(code)
}

fn run_program(rt: &mut Runtime, options: &Options) -> Result<i32> {
    if let Some(what) = &options.compile {
        compile::compile(rt, what, options)?;
        return Ok(0);
    }
    for include in &options.includes {
        let (path, text) = read_program(include);
        run_script(rt, &path, text)?;
    }
    match &options.program {
        Program::None | Program::Interactive => return Ok(0),
        Program::Embedded(bytes) => {
            if let Some(code) = run_bytecode(rt, bytes)? {
                return Ok(code);
            }
        }
        Program::Code(text) => {
            if let Some(code) = run_text(rt, EVAL, text.clone().into_bytes(), options)? {
                return Ok(code);
            }
        }
        Program::Stdin => {
            let text = host(rt).stdin.borrow_mut().read_up_to(usize::MAX);
            if let Some(code) = run_text(rt, STDIN, text, options)? {
                return Ok(code);
            }
        }
        Program::File(name) => {
            if let Some(code) = run_file(rt, name, options.goal)? {
                return Ok(code);
            }
        }
    }
    event_loop::run_event_loop(rt)?;
    Ok(0)
}

/// Finds and reads a program's file, or ends the process. Returns the path
/// without links, as the module loader knows it.
pub fn read_program(name: &str) -> (String, Vec<u8>) {
    let given = key_of(name);
    let path = Path::new(&given);
    let with_extension = |e: &str| std::path::PathBuf::from(format!("{given}{e}"));
    let found = if path.is_dir() {
        let package = opon_std::package::Package::read(path).and_then(|p| p.ok());
        let main = package.as_ref().and_then(|p| p.text("main")).unwrap_or("");
        module_loader::main_file(path, main)
    } else if path.exists() {
        Some(path.to_path_buf())
    } else {
        [".js", ".json"]
            .map(with_extension)
            .into_iter()
            .find(|p| p.is_file())
    };
    let Some(found) = found else {
        eprintln!("Error: Cannot find module '{given}'");
        std::process::exit(1);
    };
    let real = found.canonicalize().unwrap_or(found);
    match std::fs::read(&real) {
        Ok(text) => (real.to_string_lossy().into_owned(), text),
        Err(error) => {
            eprintln!("Error: Cannot read '{}': {error}", real.display());
            std::process::exit(1);
        }
    }
}

fn run_script(rt: &mut Runtime, path: &str, text: Vec<u8>) -> Result {
    let options = module_loader::options_for(rt, path);
    let source = Source::new(path, module_loader::to_source(text));
    rt.eval_script(&source, &options)
}

/// Runs a module as the main one. Returns an exit code if it never ends.
fn run_main_module(rt: &mut Runtime, module: Module) -> Result<Option<i32>> {
    module_loader::set_main(rt, Some(module.key.clone()));
    let promise = script::run_module(rt, module)?;
    if event_loop::wait_for(rt, promise)?.is_some() {
        return Ok(None);
    }
    write_stderr(rt, b"Warning: Detected unsettled top-level await\n");
    Ok(Some(UNSETTLED))
}

fn compile_and_run_module(rt: &mut Runtime, path: &str, text: Vec<u8>) -> Result<Option<i32>> {
    let options = module_loader::options_for(rt, path);
    let source = Source::new(path, module_loader::to_source(text));
    let module = rt.compile_module(&source, &options)?;
    run_main_module(rt, module)
}

fn run_bytecode(rt: &mut Runtime, bytes: &[u8]) -> Result<Option<i32>> {
    use opon_std::script::CompiledCode;
    let code = script::read_compiled(rt, bytes)?;
    let code = code
        .as_object()
        .and_then(|o| o.data::<CompiledCode>())
        .expect("just made");
    match &*code {
        CompiledCode::Module(module) => run_main_module(rt, *module),
        CompiledCode::Script(code) => {
            commonjs::define_globals(rt);
            let this = rt.realm.global_this;
            rt.run_code(*code, Value::NULL, this)?;
            Ok(None)
        }
    }
}

fn run_file(rt: &mut Runtime, name: &str, goal: Goal) -> Result<Option<i32>> {
    let (path, text) = read_program(name);
    if compile::is_bytecode(&text) {
        return run_bytecode(rt, &text);
    }
    match goal {
        Goal::Module => return compile_and_run_module(rt, &path, text),
        Goal::Script => return run_script(rt, &path, text).map(|_| None),
        Goal::Detect => {}
    }
    module_loader::check_types_allowed(rt, &path)?;
    let format = module_loader::current(rt).format_of(rt, &path)?;
    match format {
        Format::Module => compile_and_run_module(rt, &path, text),
        Format::Json => commonjs::json_module(rt, &path, &path, text).map(|_| None),
        Format::CommonJs | Format::Detect => {
            let text = module_loader::to_source(text);
            if commonjs::run_main(rt, &path, &text, format == Format::Detect)? {
                return Ok(None);
            }
            compile_and_run_module(rt, &path, text)
        }
    }
}

/// Whether to compile a file as a module or as a script.
pub fn detect_goal(rt: &mut Runtime, path: &str, text: &[u8], goal: Goal) -> Result<Goal> {
    if goal != Goal::Detect {
        return Ok(goal);
    }
    let options = module_loader::options_for(rt, path);
    let is_module = match module_loader::current(rt).format_of(rt, path)? {
        Format::Module => true,
        Format::CommonJs | Format::Json => false,
        Format::Detect => module_loader::is_module(text, &options),
    };
    Ok(if is_module {
        Goal::Module
    } else {
        Goal::Script
    })
}

/// Runs code that is in no file. It sees `require`, and imports are relative
/// to the working directory.
fn run_text(rt: &mut Runtime, name: &str, text: Vec<u8>, options: &Options) -> Result<Option<i32>> {
    let text = module_loader::to_source(text);
    let mut script_options = module_loader::options_for(rt, name);
    script_options.typescript = true;
    host(rt)
        .sources
        .insert(name.into(), String::from_utf8_lossy(&text).into_owned());
    if options.goal != Goal::Module {
        commonjs::define_globals(rt);
    }
    let is_module = match options.goal {
        Goal::Module => true,
        Goal::Script => false,
        Goal::Detect if options.print => false,
        Goal::Detect => module_loader::is_module(&text, &script_options),
    };
    let source = Source::new(name, text);
    if is_module {
        let module = rt.compile_module(&source, &script_options)?;
        return run_main_module(rt, module);
    }
    let value = if options.print && top_level_await::needs_rewrite(&source.text, &script_options) {
        let promise = top_level_await::eval_async(rt, &source, &script_options)?;
        let promise = promise.as_object().expect("a promise");
        match event_loop::wait_for(rt, promise)?.and_then(|v| v.as_object()) {
            Some(result) => rt.get_str(result, "value")?,
            None => return Ok(Some(UNSETTLED)),
        }
    } else {
        rt.eval_script(&source, &script_options)?
    };
    if options.print {
        let colors = host(rt).stdout.borrow_mut().is_terminal() && allows_colors();
        let mut text = match value.as_string() {
            Some(s) => s.to_rust_string(),
            None => inspect(
                rt,
                value,
                &InspectOptions {
                    colors,
                    ..Default::default()
                },
            ),
        };
        text.push('\n');
        write_stdout(rt, text.as_bytes());
    }
    Ok(None)
}
