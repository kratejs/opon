//! `import()`, `import.meta` and module source objects.

use super::load::Waiter;
use super::{Module, ModuleStatus, evaluate};
use crate::Args;
use crate::cell::{Kind, flag};
use crate::code::Code;
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::promise::{PromiseData, PromiseState};
use crate::props::KeyFilter;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_syntax::ast::ImportPhase;

/// `import(specifier, options)`. `phase` is an `ImportPhase` as a number.
pub(crate) fn import_call(
    rt: &mut Runtime,
    code: Internal<Code>,
    specifier: Value,
    options: Value,
    phase: i32,
) -> Result {
    const DEFER: i32 = ImportPhase::Defer as i32;
    const SOURCE: i32 = ImportPhase::Source as i32;
    let phase = match phase {
        DEFER => ImportPhase::Defer,
        SOURCE => ImportPhase::Source,
        _ => ImportPhase::Evaluation,
    };
    let mut referrer = code.unit.referrer.get();
    if referrer.is_undefined() {
        referrer = rt.active_referrer();
    }
    let promise = rt.new_promise();
    let request = read_request(rt, specifier, options);
    match rt.catch(request)? {
        Err(error) => rt.reject_promise(promise, error),
        Ok((specifier, attributes)) => {
            if let Some(host) = rt.hooks.modules.clone()
                && let Some(promise) =
                    host.import_dynamically(rt, referrer, &specifier, &attributes, phase)
            {
                return promise.map(Value::from);
            }
            rt.request_module(
                referrer,
                &specifier,
                attributes,
                Waiter::Import { promise, phase },
            )?;
        }
    }
    Ok(promise.into())
}

type Request = (String, Vec<(String, String)>);

/// The part of `EvaluateImportCall` whose errors reject the promise.
fn read_request(rt: &mut Runtime, specifier: Value, options: Value) -> Result<Request> {
    let specifier = rt.to_string(specifier)?.to_rust_string();
    let mut attributes = Vec::new();
    if options.is_undefined() {
        return Ok((specifier, attributes));
    }
    let Some(options) = options.as_object() else {
        return rt.throw_type("The second argument of import() must be an object");
    };
    let with = rt.get(options, rt.names.with)?;
    if with.is_undefined() {
        return Ok((specifier, attributes));
    }
    let Some(with) = with.as_object() else {
        return rt.throw_type("The 'with' option must be an object");
    };
    // `EnumerableOwnProperties(with, key+value)`: the values are read before
    // any of them is checked.
    let keys = rt.own_keys(with, KeyFilter::Strings)?;
    let mut entries = crate::List::new(rt);
    for &key in keys.iter() {
        let property_key = rt.to_property_key(key)?;
        if rt
            .get_own_property(with, property_key)?
            .is_some_and(|p| p.is_enumerable())
        {
            let value = rt.get(with, property_key)?;
            entries.push(rt, key);
            entries.push(rt, value);
        }
    }
    for entry in entries.chunks(2) {
        let name = entry[0]
            .as_string()
            .expect("keys are strings")
            .to_rust_string();
        let Some(value) = entry[1].as_string() else {
            return rt.throw_type(&format!("Import attribute '{name}' must be a string"));
        };
        attributes.push((name, value.to_rust_string()));
    }
    if let Some(name) = rt.unsupported_attribute(&attributes) {
        return rt.throw_type(&format!("Import attribute '{name}' is not supported"));
    }
    attributes.sort();
    Ok((specifier, attributes))
}

/// An `import()` whose module was found.
struct Importing {
    module: Module,
    promise: Object,
    phase: ImportPhase,
}
impl NativeData for Importing {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.module.as_cell());
        marker.value(self.promise.into());
    }
}

/// Waits for several promises: `SafePerformPromiseAll`, whose values nobody
/// needs.
struct All {
    promise: Object,
    remaining: usize,
}
impl NativeData for All {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.promise.into());
    }
}

impl Runtime {
    /// Loads, links and evaluates what `specifier` names, as `import()` does
    /// in the script or module called `referrer`. Returns the promise for its
    /// namespace.
    pub fn import_module(&mut self, specifier: &str, referrer: Option<&str>) -> Result<Object> {
        self.enter(|rt| {
            let referrer = match referrer {
                Some(name) => rt.string_value(name),
                None => Value::UNDEFINED,
            };
            let promise = rt.new_promise();
            let waiter = Waiter::Import {
                promise,
                phase: ImportPhase::Evaluation,
            };
            rt.request_module(referrer, specifier, Vec::new(), waiter)?;
            Ok(promise)
        })
    }

    /// Loads, links and evaluates the module `key` without running any jobs,
    /// for `require`. Returns the module and the promise of its evaluation, or
    /// `None` if loading or an evaluation around this one has yet to end.
    pub fn import_now(&mut self, key: &str) -> Result<Option<(Module, Object)>> {
        self.enter(|rt| {
            let Some(module) = rt.module_now(key)? else {
                return Ok(None);
            };
            let loaded = rt.load_requested_modules(module)?;
            rt.promise_handled(loaded);
            let data = loaded.data::<PromiseData>().expect("a promise");
            match data.state {
                PromiseState::Pending => return Ok(None),
                PromiseState::Rejected => return rt.throw(data.value),
                PromiseState::Fulfilled => {}
            }
            if matches!(
                module.status(),
                ModuleStatus::Linking | ModuleStatus::Evaluating
            ) {
                return Ok(None);
            }
            rt.link_module(module)?;
            Ok(Some((module, rt.evaluate_module(module)?)))
        })
    }

    /// `ContinueDynamicImport`
    pub(super) fn continue_import(
        &mut self,
        promise: Object,
        phase: ImportPhase,
        outcome: std::result::Result<Module, Value>,
    ) -> Result<()> {
        let module = match outcome {
            Ok(module) => module,
            Err(error) => {
                self.reject_promise(promise, error);
                return Ok(());
            }
        };
        if phase == ImportPhase::Source {
            let source = self.module_source_object(module);
            match self.catch(source)? {
                Ok(source) => self.resolve_promise(promise, source),
                Err(error) => self.reject_promise(promise, error),
            }
            return self.check_terminated();
        }
        let loaded = self.load_requested_modules(module)?;
        let importing = self.new_internal(Importing {
            module,
            promise,
            phase,
        });
        self.promise_callback(loaded, link_and_evaluate, importing.to_value());
        Ok(())
    }

    fn finish_import(&mut self, importing: Internal<Importing>) -> Result<()> {
        let namespace = if importing.phase == ImportPhase::Defer {
            self.deferred_module_namespace(importing.module)
        } else {
            self.module_namespace(importing.module)
        };
        match self.catch(namespace)? {
            Ok(namespace) => self.resolve_promise(importing.promise, namespace.into()),
            Err(error) => self.reject_promise(importing.promise, error),
        }
        self.check_terminated()
    }

    /// Links the module and starts what has to run. `None` means nothing has.
    fn start_import(&mut self, importing: Internal<Importing>) -> Result<Option<Object>> {
        let module = importing.module;
        self.link_module(module)?;
        if importing.phase != ImportPhase::Defer {
            return self.evaluate_module(module).map(Some);
        }
        let dependencies = evaluate::async_dependencies(module);
        if dependencies.is_empty() {
            return Ok(None);
        }
        let promise = self.new_promise();
        let all = self.new_internal(All {
            promise,
            remaining: dependencies.len(),
        });
        // The importing module keeps its dependencies alive.
        for dependency in dependencies {
            let evaluated = self.evaluate_module(dependency)?;
            self.promise_callback(evaluated, one_evaluated, all.to_value());
        }
        Ok(Some(promise))
    }

    /// A new `%AbstractModuleSource%` instance, for `set_module_source`.
    /// `proto` should inherit from `%AbstractModuleSource.prototype%`, which
    /// it is by default.
    pub fn new_module_source(
        &mut self,
        class_name: &str,
        proto: Option<Object>,
        data: Box<dyn std::any::Any>,
    ) -> Object {
        let default = self.intrinsic(Intrinsic::AbstractModuleSourcePrototype);
        let source = ModuleSource {
            class_name: class_name.to_string(),
            data,
        };
        self.new_native(Some(proto.unwrap_or(default)), source)
    }
}

fn one_evaluated(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let mut all = Internal::<All>::from_value(data).expect("made by `start_import`");
    if all.remaining == 0 {
        return Ok(());
    }
    if rejected {
        all.remaining = 0;
        rt.reject_promise(all.promise, value);
        return Ok(());
    }
    all.remaining -= 1;
    if all.remaining == 0 {
        rt.resolve_promise(all.promise, Value::UNDEFINED);
    }
    Ok(())
}

fn link_and_evaluate(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let importing = Internal::<Importing>::from_value(data).expect("made by `continue_import`");
    if rejected {
        rt.reject_promise(importing.promise, value);
        return Ok(());
    }
    let realm = importing.module.realm;
    let started = rt.in_realm(realm, |rt| rt.start_import(importing));
    match rt.catch(started)? {
        Ok(Some(evaluated)) => rt.promise_callback(evaluated, imported, data),
        Ok(None) => rt.finish_import(importing)?,
        Err(error) => rt.reject_promise(importing.promise, error),
    }
    Ok(())
}

fn imported(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let importing = Internal::<Importing>::from_value(data).expect("made by `continue_import`");
    if rejected {
        rt.reject_promise(importing.promise, value);
        return Ok(());
    }
    rt.finish_import(importing)
}

/// `import.meta`
pub(crate) fn import_meta(rt: &mut Runtime, code: Internal<Code>) -> Result {
    let Some(module) = Module::from_value(code.unit.referrer.get()) else {
        return rt.throw_syntax("Cannot use 'import.meta' outside a module");
    };
    rt.module_meta(module).map(Value::from)
}

impl Runtime {
    /// The object that `import.meta` is in the module.
    pub fn module_meta(&mut self, mut module: Module) -> Result<Object> {
        if let Some(meta) = module.meta.as_object() {
            return Ok(meta);
        }
        let meta = self.new_object_with_proto(None);
        if let Some(host) = self.hooks.modules.clone() {
            host.import_meta(self, module, meta)?;
        }
        module.meta = meta.into();
        Ok(meta)
    }
}

// ---------------------------------------------------------------------------
// %AbstractModuleSource%

/// Data of a module source object, such as a `WebAssembly.Module`.
pub struct ModuleSource {
    pub class_name: String,
    /// The embedder's.
    pub data: Box<dyn std::any::Any>,
}
impl NativeData for ModuleSource {
    const KIND: Kind = Kind::Native;
}

pub(crate) fn init(rt: &mut Runtime) {
    let parent = rt.intrinsic(Intrinsic::ObjectPrototype);
    let proto = rt.new_object_with_proto(Some(parent));
    rt.realm
        .set(Intrinsic::AbstractModuleSourcePrototype, proto);
    let construct = |rt: &mut Runtime, _: &Args| -> Result {
        rt.throw_type("AbstractModuleSource is not a constructor")
    };
    let ctor = rt.new_constructor("AbstractModuleSource", 0, construct, proto);
    ctor.set_flag(flag::CONSTRUCTOR);
    let tag = PropertyKey::symbol(rt.symbols.to_string_tag);
    let get_tag = |rt: &mut Runtime, args: &Args| -> Result {
        match args.this.as_object().and_then(|o| o.data::<ModuleSource>()) {
            Some(source) => {
                let name = source.class_name.clone();
                Ok(rt.string_value(&name))
            }
            None => Ok(Value::UNDEFINED),
        }
    };
    rt.define_accessor(proto, tag, Some(get_tag), None, 0);
    rt.put_own(proto, rt.names.constructor, ctor.into(), attr::HIDDEN);
}
