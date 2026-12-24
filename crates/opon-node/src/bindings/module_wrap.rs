//! `module_wrap`: ES modules, on the engine's module records.

use crate::bindings::contextify::{Limits, realm_arg, with_limits};
use crate::compile::{Referrer, decorate_pending, magic_value, text_of};
use crate::env::env;
use crate::support::{
    Binding, bool_arg, int_arg, methods, new_target_prototype, number_arg, object_arg, set,
    set_number, symbol_key, throw_code,
};
use opon_syntax::ast::ImportPhase;
use opon_vm::cell::Kind;
use opon_vm::code::Source;
use opon_vm::error::ErrorKind;
use opon_vm::eval::ScriptOptions;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::module::{ImportRequest, Loaded, Module, ModuleHost, ModuleStatus};
use opon_vm::object::{Data, Internal, NativeData};
use opon_vm::promise::{PromiseData, PromiseState};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::rc::Rc;

pub static BINDING: Binding = Binding {
    name: "module_wrap",
    init,
};

mod status {
    pub const UNINSTANTIATED: i32 = 0;
    pub const INSTANTIATING: i32 = 1;
    pub const INSTANTIATED: i32 = 2;
    pub const EVALUATING: i32 = 3;
    pub const EVALUATED: i32 = 4;
    pub const ERRORED: i32 = 5;
}
const SOURCE_PHASE: i32 = 1;
const EVALUATION_PHASE: i32 = 2;

struct Wrap {
    module: Module,
    /// Runs when a module without source is evaluated.
    steps: Value,
    is_linked: bool,
    source_object: Value,
}
impl NativeData for Wrap {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.module.as_cell());
        marker.values(&[self.steps, self.source_object]);
    }
}
fn this(rt: &mut Runtime, args: &Args) -> Result<Data<Wrap>> {
    match args.this.as_object().and_then(|o| o.data::<Wrap>()) {
        Some(wrap) => Ok(wrap),
        None => rt.throw_type("Illegal invocation"),
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    rt.hooks.modules = Some(Rc::new(Host));
    let class = crate::support::class(
        rt,
        "ModuleWrap",
        None,
        construct,
        &[
            ("link", link),
            ("getModuleRequests", module_requests),
            ("instantiate", |rt, args| {
                let wrap = this(rt, args)?;
                instantiate(rt, wrap)?;
                Ok(Value::UNDEFINED)
            }),
            ("evaluate", evaluate),
            ("evaluateSync", evaluate_sync),
            ("getNamespace", |rt, args| {
                let wrap = this(rt, args)?;
                if status_of(wrap.module) < status::INSTANTIATED {
                    return throw_code(
                        rt,
                        ErrorKind::Error,
                        "ERR_MODULE_NOT_INSTANTIATED",
                        "Module is not instantiated",
                    );
                }
                Ok(rt.module_namespace(wrap.module)?.into())
            }),
            ("getStatus", |rt, args| {
                Ok(status_of(this(rt, args)?.module).into())
            }),
            ("getError", |rt, args| {
                Ok(this(rt, args)?.module.error().unwrap_or(Value::UNDEFINED))
            }),
            ("setExport", |rt, args| {
                let wrap = this(rt, args)?;
                let name = rt.to_string(args.get(0))?.to_rust_string();
                rt.set_module_export(wrap.module, &name, args.get(1))?;
                Ok(Value::UNDEFINED)
            }),
            ("setModuleSourceObject", |rt, args| {
                let mut wrap = this(rt, args)?;
                wrap.source_object = args.get(0);
                if let Some(source) = args.get(0).as_object() {
                    rt.set_module_source(wrap.module, source);
                }
                Ok(Value::UNDEFINED)
            }),
            ("getModuleSourceObject", |rt, args| {
                Ok(this(rt, args)?.source_object)
            }),
            ("createCachedData", |rt, _| {
                Ok(crate::support::new_buffer(rt, b"opon")?.into())
            }),
        ],
    );
    let proto = crate::support::prototype_of(rt, class);
    let key = rt.key("hasAsyncGraph");
    let is_async: NativeFn = |rt, args| {
        let wrap = this(rt, args)?;
        if status_of(wrap.module) < status::INSTANTIATED {
            return throw_code(
                rt,
                ErrorKind::Error,
                "ERR_MODULE_NOT_INSTANTIATED",
                "Module is not instantiated",
            );
        }
        Ok(wrap.module.is_graph_async().into())
    };
    rt.define_accessor(proto, key, Some(is_async), None, 0);
    set(rt, target, "ModuleWrap", class.into());
    methods(
        rt,
        target,
        &[
            ("setImportModuleDynamicallyCallback", |rt, args| {
                env(rt).callbacks.import_dynamically = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("setInitializeImportMetaObjectCallback", |rt, args| {
                env(rt).callbacks.import_meta = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("createRequiredModuleFacade", required_facade),
            ("throwIfPromiseRejected", |rt, args| {
                let data = args
                    .get(0)
                    .as_object()
                    .and_then(|o| o.data::<PromiseData>());
                match data {
                    Some(data) if data.state == PromiseState::Rejected => rt.throw(data.value),
                    _ => Ok(Value::UNDEFINED),
                }
            }),
        ],
    );
    for (name, value) in [
        ("kUninstantiated", status::UNINSTANTIATED),
        ("kInstantiating", status::INSTANTIATING),
        ("kInstantiated", status::INSTANTIATED),
        ("kEvaluating", status::EVALUATING),
        ("kEvaluated", status::EVALUATED),
        ("kErrored", status::ERRORED),
        ("kSourcePhase", SOURCE_PHASE),
        ("kEvaluationPhase", EVALUATION_PHASE),
    ] {
        set_number(rt, target, name, value as f64);
    }
    Ok(())
}

fn status_of(module: Module) -> i32 {
    if module.error().is_some() {
        return status::ERRORED;
    }
    match module.status() {
        ModuleStatus::New | ModuleStatus::Unlinked => status::UNINSTANTIATED,
        ModuleStatus::Linking => status::INSTANTIATING,
        ModuleStatus::Linked => status::INSTANTIATED,
        ModuleStatus::Evaluating => status::EVALUATING,
        // For V8, a module that waits has been evaluated.
        ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated => status::EVALUATED,
    }
}

/// (url, context, source, lineOffset, columnOffset, cachedData or id), or
/// (url, context, names, steps) for one made by JavaScript.
fn construct(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "ModuleWrap")?;
    let url = rt.to_string(args.get(0))?.to_rust_string();
    let realm = realm_arg(rt, args.get(1))?;
    let proto = new_target_prototype(rt, args)?;
    let environment = env(rt);
    let (mut id, mut steps) = (Value::UNDEFINED, Value::UNDEFINED);
    let mut text = None;
    let module = match args.get(2).as_string() {
        Some(source) => {
            id = args.get(5);
            let offset = (int_arg(args, 3), int_arg(args, 4));
            let source = Source::with_offset(&*url, text_of(source), 0, offset);
            text = Some(source.clone());
            match rt.in_realm(realm, |rt| {
                rt.compile_module(&source, &ScriptOptions::default())
            }) {
                Ok(module) => module,
                Err(throw) => {
                    decorate_pending(rt, false);
                    return Err(throw);
                }
            }
        }
        None => {
            steps = args.get(3);
            let mut names = Vec::new();
            for &name in rt.list_from_array_like(args.get(2))?.iter() {
                names.push(rt.to_string(name)?.to_rust_string());
            }
            let names: Vec<&str> = names.iter().map(|n| &**n).collect();
            rt.in_realm(realm, |rt| {
                rt.new_native_module(&url, &names, Rc::new(run_steps))
            })
        }
    };
    let is_synthetic = text.is_none();
    let wrap = Wrap {
        module,
        steps,
        is_linked: is_synthetic,
        source_object: Value::UNDEFINED,
    };
    let object = rt.new_native(Some(proto), wrap);
    { module }.host = object.into();
    if !id.is_symbol() {
        let description = rt.new_string(&url);
        id = rt.new_symbol(Some(description), 0).into();
    }
    let key = symbol_key(environment.private("host_defined_option_symbol"));
    rt.put_own(object, key, id, opon_vm::shape::attr::ALL);
    if let Some(source) = text {
        set(
            rt,
            object,
            "hasTopLevelAwait",
            module.has_top_level_await().into(),
        );
        for (name, comment) in [
            ("sourceURL", "sourceURL"),
            ("sourceMapURL", "sourceMappingURL"),
        ] {
            let value = magic_value(rt, &source.text, comment);
            set(rt, object, name, value);
        }
    }
    set(rt, object, "synthetic", is_synthetic.into());
    set(rt, object, "url", args.get(0));
    Ok(object.into())
}

/// Evaluates a module made by JavaScript: its steps call `setExport`.
fn run_steps(rt: &mut Runtime, module: Module) -> Result<()> {
    let Some(object) = module.host.as_object() else {
        return Ok(());
    };
    let steps = object.data::<Wrap>().map_or(Value::UNDEFINED, |w| w.steps);
    if is_callable(steps) {
        rt.call(steps, object.into(), &[object.into()])?;
    }
    Ok(())
}

fn module_requests(rt: &mut Runtime, args: &Args) -> Result {
    let module = this(rt, args)?.module;
    let list = rt.new_array();
    let Some((unit, _)) = module.compiled() else {
        return Ok(list.into());
    };
    let record = module.record().expect("it has source");
    let text = |rt: &mut Runtime, name: opon_syntax::names::Name| {
        let units = opon_syntax::names::wtf8_to_utf16(&unit.names.get(name));
        Value::from(rt.new_utf16(&units))
    };
    for request in &record.requests {
        let object = rt.new_object_with_proto(None);
        let specifier = text(rt, request.specifier);
        set(rt, object, "specifier", specifier);
        let attributes = rt.new_object_with_proto(None);
        for &(key, value) in &request.attributes {
            let (key, value) = (text(rt, key), text(rt, value));
            let key = rt.to_property_key(key)?;
            rt.put_own(attributes, key, value, opon_vm::shape::attr::ALL);
        }
        set(rt, object, "attributes", attributes.into());
        set(rt, object, "phase", phase_number(request.phase).into());
        crate::support::push(rt, list, object.into());
    }
    Ok(list.into())
}
fn phase_number(phase: ImportPhase) -> i32 {
    if phase == ImportPhase::Source {
        SOURCE_PHASE
    } else {
        EVALUATION_PHASE
    }
}

/// `link(modules)`: one for each request.
fn link(rt: &mut Runtime, args: &Args) -> Result {
    let mut wrap = this(rt, args)?;
    let list = rt.list_from_array_like(args.get(0))?;
    let count = wrap.module.record().map_or(0, |r| r.requests.len());
    if list.len() != count {
        let message = format!("Expected {count} modules, got {}", list.len());
        return throw_code(rt, ErrorKind::Type, "ERR_VM_MODULE_LINK_FAILURE", &message);
    }
    let mut modules = Vec::new();
    for value in list.iter() {
        match value.as_object().and_then(|o| o.data::<Wrap>()) {
            Some(wrap) => modules.push(wrap.module),
            None => {
                let message = "linking error, expected a valid module object";
                return throw_code(rt, ErrorKind::Error, "ERR_VM_MODULE_LINK_FAILURE", message);
            }
        }
    }
    rt.set_requested_modules(wrap.module, &modules)?;
    wrap.is_linked = true;
    Ok(Value::UNDEFINED)
}

/// Finds a module of the graph that nobody has linked.
fn find_unlinked(module: Module, seen: &mut Vec<Module>) -> bool {
    if seen.contains(&module) {
        return false;
    }
    seen.push(module);
    let is_linked = module
        .host
        .as_object()
        .and_then(|o| o.data::<Wrap>())
        .is_none_or(|w| w.is_linked);
    !is_linked || module.requested().any(|m| find_unlinked(m, seen))
}

fn instantiate(rt: &mut Runtime, wrap: Data<Wrap>) -> Result<()> {
    if find_unlinked(wrap.module, &mut Vec::new()) {
        let message = "module is not linked";
        return throw_code(rt, ErrorKind::Error, "ERR_VM_MODULE_LINK_FAILURE", message);
    }
    let result = rt.link_module(wrap.module);
    if result.is_err() {
        decorate_pending(rt, false);
    }
    result
}

/// (timeout, breakOnSigint): a promise for the end of evaluation.
fn evaluate(rt: &mut Runtime, args: &Args) -> Result {
    let wrap = this(rt, args)?;
    let limits = Limits {
        timeout: number_arg(args, 0),
        sigint: bool_arg(args, 1),
    };
    with_limits(rt, limits, |rt| {
        rt.evaluate_module(wrap.module).map(Value::from)
    })
}

/// (filename, parentFilename): runs the module to its end and returns its
/// namespace, for `require`.
fn evaluate_sync(rt: &mut Runtime, args: &Args) -> Result {
    let wrap = this(rt, args)?;
    let promise = rt.evaluate_module(wrap.module)?;
    let data = promise.data::<PromiseData>().expect("a promise");
    if data.state == PromiseState::Rejected {
        rt.promise_handled(promise);
        return rt.throw(data.value);
    }
    if wrap.module.is_graph_async() {
        let name = |i: usize| args.get(i).as_string().map(|s| s.to_rust_string());
        let mut message = "require() cannot be used on an ESM graph with top-level await. Use import() instead. To \
                           see where the top-level await comes from, use --experimental-print-required-tla."
            .to_string();
        if let Some(parent) = name(1) {
            message.push_str(&format!("\n  From {parent} "));
        }
        if let Some(file) = name(0) {
            message.push_str(&format!("\n  Requiring {file} "));
        }
        return throw_code(rt, ErrorKind::Error, "ERR_REQUIRE_ASYNC_MODULE", &message);
    }
    Ok(rt.module_namespace(wrap.module)?.into())
}

/// A module that has everything of another and `__esModule`:
/// `export * from 'original'; export { default } from 'original'; export const
/// __esModule = true;`
fn required_facade(rt: &mut Runtime, args: &Args) -> Result {
    let wrap = object_arg(rt, args, 0)?;
    let Some(original) = wrap.data::<Wrap>().map(|w| w.module) else {
        return rt.throw_type("argument must be a ModuleWrap");
    };
    let text = "export * from 'original'; export { default } from 'original'; export const __esModule = true;";
    let source = Source::new("node:internal/require_module_default_facade", text);
    let facade = rt.compile_module(&source, &ScriptOptions::default())?;
    let count = facade.record().map_or(0, |r| r.requests.len());
    rt.set_requested_modules(facade, &vec![original; count])?;
    rt.link_module(facade)?;
    rt.evaluate_module(facade)?;
    Ok(rt.module_namespace(facade)?.into())
}

// ---------------------------------------------------------------------------
// What the engine asks

struct Host;

impl ModuleHost for Host {
    // The library loads modules itself and links them with `link`.
    fn resolve(&self, rt: &mut Runtime, request: &ImportRequest) -> Result<String> {
        rt.throw_type(&format!("Cannot load module '{}' here", request.specifier))
    }
    fn load(&self, rt: &mut Runtime, key: &str, _: &[(String, String)]) -> Result<Loaded> {
        rt.throw_type(&format!("Cannot load module '{key}' here"))
    }

    /// (id, meta, wrap)
    fn import_meta(&self, rt: &mut Runtime, module: Module, meta: Object) -> Result<()> {
        let env = env(rt);
        let callback = env.callbacks.import_meta;
        let Some(wrap) = module.host.as_object().filter(|_| is_callable(callback)) else {
            return Ok(());
        };
        let key = symbol_key(env.private("host_defined_option_symbol"));
        let id = rt.get(wrap, key)?;
        rt.call(callback, Value::UNDEFINED, &[id, meta.into(), wrap.into()])
            .map(drop)
    }

    fn supports_attribute(&self, _: &str) -> bool {
        // The library checks them, with errors of its own.
        true
    }

    /// (id, specifier, phase, attributes, name of the referrer)
    fn import_dynamically(
        &self,
        rt: &mut Runtime,
        referrer: Value,
        specifier: &str,
        attributes: &[(String, String)],
        phase: ImportPhase,
    ) -> Option<Result<Object>> {
        let env = env(rt);
        let callback = env.callbacks.import_dynamically;
        let hidden = symbol_key(env.private("host_defined_option_symbol"));
        Some((|| {
            let (id, name) = if let Some(module) = Module::from_value(referrer) {
                let id = match module.host.as_object() {
                    Some(wrap) => rt.get(wrap, hidden)?,
                    None => Value::UNDEFINED,
                };
                (id, module.key.clone())
            } else if let Some(referrer) = Internal::<Referrer>::from_value(referrer) {
                (referrer.id, referrer.name.clone())
            } else {
                // Code from `eval` and `new Function` in a context.
                let global = rt.realm.global;
                (rt.get(global, hidden)?, String::new())
            };
            if !is_callable(callback) {
                return rt.throw_type("import() cannot be used yet");
            }
            let object = rt.new_object_with_proto(None);
            for (key, value) in attributes {
                crate::support::set_string(rt, object, key, value);
            }
            let specifier = rt.string_value(specifier);
            let name = if name.is_empty() {
                Value::UNDEFINED
            } else {
                rt.string_value(&name)
            };
            let args = [
                id,
                specifier,
                phase_number(phase).into(),
                object.into(),
                name,
            ];
            let promise = rt.call(callback, Value::UNDEFINED, &args)?;
            match promise.as_object().filter(|o| o.kind() == Kind::Promise) {
                Some(promise) => Ok(promise),
                None => rt.throw_type("import() needs a promise"),
            }
        })())
    }
}

/// Tells that the program ended while its main module still waited.
pub fn warn_about_unsettled_await(rt: &mut Runtime) {
    let env = env(rt);
    let key = symbol_key(env.private("entry_point_module_private_symbol"));
    let global = rt.realm.global;
    let module = rt
        .ordinary_property(global, key)
        .and_then(|p| p.value.as_object());
    let mut text = String::from("Warning: Detected unsettled top-level await");
    if let Some(wrap) = module.and_then(|o| o.data::<Wrap>())
        && let Some((unit, source)) = wrap.module.compiled()
        && let Some(offset) = first_await(unit)
        && let Some(arrow) = crate::stack::arrow_at(source, offset, offset)
    {
        text.push_str(&format!(" at {arrow}\n\n"));
    }
    text.push('\n');
    crate::stdio::write_stderr(rt, text.as_bytes());
}

/// Where in the source a module's code awaits something first.
fn first_await(unit: &opon_bytecode::unit::Unit) -> Option<u32> {
    let code = &unit.functions[0];
    let at = unit
        .functions
        .whole(0)
        .take_code()
        .iter()
        .position(|i| i.op() == opon_bytecode::isa::Op::Await)?;
    let next = code.positions.partition_point(|p| p.0 as usize <= at);
    Some(code.positions.get(next.checked_sub(1)?)?.1)
}
