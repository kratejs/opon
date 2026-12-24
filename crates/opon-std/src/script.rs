//! Compiled code as a value, `std.evalScript` and `std.loadScript`.

use crate::event_loop::{is_pending, take_pending};
use crate::host::{bool_option, class, host, prototype, to_bytes};
use crate::{module_loader, top_level_await};
use opon_bytecode::serialize;
use opon_vm::cell::Kind;
use opon_vm::code::{Code, Source};
use opon_vm::eval::ScriptOptions;
use opon_vm::heap::Marker;
use opon_vm::module::Module;
use opon_vm::object::{Internal, NativeData, Object};
use opon_vm::{Args, Result, Runtime, Value};

/// What `evalScript` with `compile_only` returns.
pub enum CompiledCode {
    Script(Internal<Code>),
    Module(Module),
}
impl NativeData for CompiledCode {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        match self {
            CompiledCode::Script(code) => marker.mark(code.as_cell()),
            CompiledCode::Module(module) => marker.mark(module.as_cell()),
        }
    }
}

fn new_compiled(rt: &mut Runtime, code: CompiledCode) -> Object {
    let proto = prototype::<class::Code>(rt, |rt, proto| {
        rt.define_methods(proto, &[("toString", 0, compiled_to_string)]);
    });
    rt.new_native(Some(proto), code)
}

fn compiled_to_string(rt: &mut Runtime, args: &Args) -> Result {
    let code = args.this.as_object().and_then(|o| o.data::<CompiledCode>());
    let text = match code.as_deref() {
        Some(CompiledCode::Module(_)) => "[module]",
        _ => "[function bytecode]",
    };
    Ok(rt.string_value(text))
}

/// Whether bytes are what `write_compiled` returns.
pub fn is_compiled(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OPBC")
}

pub fn write_compiled(code: &CompiledCode, strip_source: bool, strip_positions: bool) -> Vec<u8> {
    let options = serialize::Options {
        strip_source,
        strip_positions,
    };
    let (unit, source) = match code {
        CompiledCode::Script(code) => (&code.unit.unit, &code.unit.source),
        CompiledCode::Module(module) => module.compiled().expect("made from text"),
    };
    serialize::write(unit, &source.name, &source.text, &options)
}

pub fn read_compiled(rt: &mut Runtime, bytes: &[u8]) -> Result {
    let program = match serialize::read(bytes) {
        Ok(program) => program,
        Err(error) => return rt.throw_syntax(&error.to_string()),
    };
    let source = Source::of_program(program.name, program.source, program.lines);
    let code = if program.unit.module.is_some() {
        CompiledCode::Module(rt.module_from_unit(program.unit, &source))
    } else {
        let referrer = rt.string_value(&source.name);
        CompiledCode::Script(rt.load_unit(program.unit, source, referrer))
    };
    Ok(new_compiled(rt, code).into())
}

/// Loads what a module imports, links and runs it. Returns the promise for
/// its evaluation.
pub fn run_module(rt: &mut Runtime, module: Module) -> Result<Object> {
    let key = module.key.clone();
    rt.register_module(&key, module);
    let loaded = rt.load_requested_modules(module)?;
    if crate::event_loop::wait_for(rt, loaded)?.is_none() {
        return rt.throw_type("the module's imports were never loaded");
    }
    rt.link_module(module)?;
    rt.evaluate_module(module)
}

pub fn load_script(rt: &mut Runtime, args: &Args) -> Result {
    let name = rt.to_string(args.get(0))?.to_rust_string();
    let Ok(text) = std::fs::read(&name) else {
        return rt.throw_reference(&format!("could not load '{name}'"));
    };
    let options = module_loader::options_for(rt, &name);
    let source = Source::new(name, module_loader::to_source(text));
    rt.eval_script(&source, &options)
}

pub fn eval_script(rt: &mut Runtime, args: &Args) -> Result {
    let options = args.get(1);
    // Makes no difference here: stack traces show what called the script.
    bool_option(rt, options, "backtrace_barrier", false)?;
    let eval_function = bool_option(rt, options, "eval_function", false)?;
    let eval_module = bool_option(rt, options, "eval_module", false)?;
    let compile_only = bool_option(rt, options, "compile_only", false)?;
    let compile_module = bool_option(rt, options, "compile_module", false)?;
    let is_async = bool_option(rt, options, "async", false)?;
    if eval_function || eval_module {
        let code = args
            .get(0)
            .as_object()
            .and_then(|o| o.data::<CompiledCode>());
        return match code.as_deref() {
            Some(CompiledCode::Module(module)) => Ok(run_module(rt, *module)?.into()),
            Some(CompiledCode::Script(code)) if !eval_module => {
                let (code, this) = (*code, rt.realm.global_this);
                interruptible(rt, |rt| rt.run_code(code, Value::NULL, this))
            }
            _ if eval_module => rt.throw_type("not a module"),
            // As quickjs-ng: a value that is no code is its own result.
            _ => Ok(args.get(0)),
        };
    }
    let text = to_bytes(rt, args.get(0))?;
    let source = Source::new("<evalScript>", text);
    let options = ScriptOptions::default();
    if compile_module {
        let module = rt.compile_module(&source, &options)?;
        if compile_only {
            return Ok(new_compiled(rt, CompiledCode::Module(module)).into());
        }
        return Ok(run_module(rt, module)?.into());
    }
    if is_async {
        return top_level_await::eval_async(rt, &source, &options);
    }
    let code = rt.compile_script(&source, &options)?;
    if compile_only {
        return Ok(new_compiled(rt, CompiledCode::Script(code)).into());
    }
    let this = rt.realm.global_this;
    interruptible(rt, |rt| rt.run_code(code, Value::NULL, this))
}

/// Runs code that an interrupt signal ends, if the program has asked for that
/// signal. The code that called `evalScript` can catch it.
pub fn interruptible(rt: &mut Runtime, f: impl FnOnce(&mut Runtime) -> Result) -> Result {
    let listens = host(rt).signals.iter().any(|s| s.0 == libc::SIGINT);
    if !listens {
        return f(rt);
    }
    let saved = rt.hooks.interrupt.take();
    rt.hooks.interrupt = Some(Box::new(|| is_pending(libc::SIGINT)));
    let result = f(rt);
    rt.hooks.interrupt = saved;
    if result.is_err() && rt.is_uncatchable() && take_pending(libc::SIGINT) {
        rt.catch_any();
        return rt.throw_error(opon_vm::error::ErrorKind::Internal, "interrupted");
    }
    result
}
