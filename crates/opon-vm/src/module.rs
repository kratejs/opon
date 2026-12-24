//! Modules: records, what an embedder provides, and `import()`.
//!
//! The parts follow the specification's Cyclic Module Records: `load` fetches
//! a graph, `link` resolves names and makes scopes, `evaluate` runs bodies,
//! `namespace` has the exotic objects of `import * as`.
//!
//! An embedder implements [`ModuleHost`] and puts it in `Runtime::hooks`. To
//! run a module: `compile_module`, `load_requested_modules`, `link_module`,
//! `evaluate_module`; or `import_module`, which does it all.

mod evaluate;
mod import;
mod link;
mod load;
mod namespace;

pub use import::ModuleSource;
pub(crate) use import::{import_call, import_meta, init};
pub(crate) use load::ModuleMap;
pub use load::{ImportRequest, Loaded, ModuleHost};
pub(crate) use namespace::{define, delete, get, has, own_property, push_names};

use crate::cell::Kind;
use crate::code::{Code, ScopeInfo, Source};
use crate::eval::ScriptOptions;
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::realm::Realm;
use crate::runtime::{Result, Runtime};
use crate::scope::Scope;
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_bytecode::compile::UnitKind;
use opon_bytecode::unit::ModuleRecord;
use opon_syntax::ParseOptions;
use opon_syntax::ast::{ImportName, SourceKind};
use opon_syntax::names::FxHashMap;
use std::rc::Rc;

/// What an import's slot holds: another module's scope and slot.
pub struct Binding {
    pub scope: Scope,
    pub slot: usize,
}
impl NativeData for Binding {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.scope.to_value());
    }
}

/// Follows an import. An import of a namespace holds the object itself.
#[inline]
pub(crate) fn read_binding(reference: Value) -> Value {
    match Internal::<Binding>::from_value(reference) {
        Some(binding) => binding.scope.get(binding.slot),
        None => reference,
    }
}

pub type Module = Internal<ModuleData>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleStatus {
    New,
    Unlinked,
    Linking,
    Linked,
    Evaluating,
    EvaluatingAsync,
    Evaluated,
}

/// `[[AsyncEvaluationOrder]]`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AsyncOrder {
    Unset,
    At(u64),
    Done,
}

/// Runs when a native module is evaluated; sets its exports with
/// `Runtime::set_module_export`. Values it captures must be held by handles.
pub type NativeEvaluate = Rc<dyn Fn(&mut Runtime, Module) -> Result<()>>;

enum Body {
    /// JavaScript: the module's top-level code.
    Source(Internal<Code>),
    /// Exports made by Rust. Position in `names` is the slot.
    Synthetic {
        names: Vec<PropertyKey>,
        evaluate: Option<NativeEvaluate>,
    },
}

/// What an exported name stands for, when it is not a re-export by name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Slot(u32),
    Namespace,
    DeferredNamespace,
    /// The module source object.
    Source,
}

/// A module record. See `Runtime::compile_module` and `new_native_module`.
pub struct ModuleData {
    /// What `ModuleHost::resolve` returned for it.
    pub key: String,
    pub realm: Realm,
    status: ModuleStatus,
    body: Body,
    /// Whether the two below are complete. Those of JavaScript modules are made
    /// when someone looks for an export: see `Runtime::know_exports`.
    knows_exports: bool,
    local_exports: FxHashMap<PropertyKey, u32>,
    /// Index into the record's `indirect_exports`.
    indirect_exports: FxHashMap<PropertyKey, u32>,
    /// The module for each of the record's requests, once loaded.
    loaded: Vec<Option<Module>>,
    /// Null until linked.
    scope: Value,
    /// The error that ended evaluation.
    error: Option<Value>,
    dfs_index: u32,
    dfs_ancestor: u32,
    cycle_root: Option<Module>,
    async_order: AsyncOrder,
    async_parents: Vec<Module>,
    pending_dependencies: u32,
    /// The promise of `Evaluate`, or empty.
    promise: Value,
    // Made on first use; empty before.
    namespace: Value,
    deferred_namespace: Value,
    meta: Value,
    /// What `import source` gives, or empty.
    source_object: Value,
    /// Whatever the embedder keeps with the module.
    pub host: Value,
}
impl NativeData for ModuleData {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.realm.as_cell());
        match &self.body {
            // The code keeps the export names alive.
            Body::Source(code) => marker.mark(code.as_cell()),
            Body::Synthetic { names, .. } => {
                names
                    .iter()
                    .filter_map(|n| n.cell())
                    .for_each(|c| marker.mark(c));
            }
        }
        self.loaded
            .iter()
            .flatten()
            .for_each(|m| marker.mark(m.as_cell()));
        self.cycle_root
            .iter()
            .for_each(|m| marker.mark(m.as_cell()));
        self.async_parents
            .iter()
            .for_each(|m| marker.mark(m.as_cell()));
        marker.values(&[
            self.scope,
            self.error.unwrap_or(Value::EMPTY),
            self.promise,
            self.namespace,
            self.deferred_namespace,
            self.meta,
            self.source_object,
            self.host,
        ]);
    }
}

impl ModuleData {
    pub fn status(&self) -> ModuleStatus {
        self.status
    }
    /// The error that ended evaluation, if one did.
    pub fn error(&self) -> Option<Value> {
        self.error
    }
    pub fn has_top_level_await(&self) -> bool {
        self.record().is_some_and(|r| r.has_top_level_await)
    }
    /// The compiled code and the text of a JavaScript module.
    pub fn compiled(&self) -> Option<(&opon_bytecode::unit::Unit, &Rc<Source>)> {
        match &self.body {
            Body::Source(code) => Some((&code.unit.unit, &code.unit.source)),
            Body::Synthetic { .. } => None,
        }
    }
    /// The import and export tables of a JavaScript module.
    pub fn record(&self) -> Option<&ModuleRecord> {
        match &self.body {
            Body::Source(code) => code.unit.unit.module.as_ref(),
            Body::Synthetic { .. } => None,
        }
    }
    /// The modules that were found for the requests so far.
    pub fn requested(&self) -> impl Iterator<Item = Module> {
        self.loaded.iter().flatten().copied()
    }
    /// Whether this or something it imports has a top-level `await`. Everything
    /// must be loaded.
    pub fn is_graph_async(&self) -> bool {
        fn look(module: &ModuleData, seen: &mut Vec<*const ModuleData>) -> bool {
            if seen.contains(&(module as *const ModuleData)) {
                return false;
            }
            seen.push(module);
            module.has_top_level_await()
                || module.loaded.iter().enumerate().any(|(i, m)| {
                    module.phase(i) == opon_syntax::ast::ImportPhase::Evaluation
                        && m.as_ref().is_some_and(|m| look(m, seen))
                })
        }
        look(self, &mut Vec::new())
    }
    fn is_synthetic(&self) -> bool {
        matches!(self.body, Body::Synthetic { .. })
    }
    fn request_count(&self) -> usize {
        self.loaded.len()
    }
    fn phase(&self, request: usize) -> opon_syntax::ast::ImportPhase {
        self.record()
            .expect("only source modules have requests")
            .requests[request]
            .phase
    }
    /// `GetImportedModule`. Linking starts only when everything is loaded.
    fn imported(&self, request: usize) -> Module {
        self.loaded[request].expect("the graph was loaded")
    }
}

impl Runtime {
    /// Says which modules the requests of `module` mean, in order, for an
    /// embedder that loads modules itself instead of through a `ModuleHost`.
    /// Once that is done for a whole graph, it can be linked.
    pub fn set_requested_modules(
        &mut self,
        mut module: Module,
        requested: &[Module],
    ) -> Result<()> {
        if requested.len() != module.loaded.len() {
            return self.throw_type("There must be one module for each request");
        }
        for (slot, &requested) in module.loaded.iter_mut().zip(requested) {
            *slot = Some(requested);
        }
        if module.status == ModuleStatus::New {
            module.status = ModuleStatus::Unlinked;
        }
        Ok(())
    }

    fn new_module(&mut self, key: &str, body: Body) -> Module {
        let requests = match &body {
            Body::Source(code) => code
                .unit
                .unit
                .module
                .as_ref()
                .map_or(0, |r| r.requests.len()),
            Body::Synthetic { .. } => 0,
        };
        let is_source = matches!(body, Body::Source(_));
        let status = if is_source {
            ModuleStatus::New
        } else {
            ModuleStatus::Linked
        };
        let module = ModuleData {
            key: key.to_string(),
            realm: self.realm,
            status,
            body,
            knows_exports: !is_source,
            local_exports: FxHashMap::default(),
            indirect_exports: FxHashMap::default(),
            loaded: vec![None; requests],
            scope: Value::NULL,
            error: None,
            dfs_index: 0,
            dfs_ancestor: 0,
            cycle_root: None,
            async_order: AsyncOrder::Unset,
            async_parents: Vec::new(),
            pending_dependencies: 0,
            promise: Value::EMPTY,
            namespace: Value::EMPTY,
            deferred_namespace: Value::EMPTY,
            meta: Value::EMPTY,
            source_object: Value::EMPTY,
            host: Value::UNDEFINED,
        };
        self.new_internal(module)
    }

    /// Parses and compiles a module into the current realm. `source.name` is
    /// its key: what the host resolves its imports against.
    pub fn compile_module(
        &mut self,
        source: &Rc<Source>,
        options: &ScriptOptions,
    ) -> Result<Module> {
        self.enter(|rt| {
            let parse = ParseOptions {
                kind: SourceKind::Module,
                typescript: options.typescript,
                transform_types: options.transform_types,
                defer: Some(opon_bytecode::scope::find_escapes),
                ..rt.parse_options()
            };
            let unit = rt.compile_source(source, &parse, UnitKind::Module)?;
            Ok(rt.module_from_unit(unit, source))
        })
    }

    /// A module from compiled code, as `compile_module` makes one from text.
    /// `unit` was compiled as a module.
    pub fn module_from_unit(
        &mut self,
        unit: opon_bytecode::unit::Unit,
        source: &Rc<Source>,
    ) -> Module {
        self.enter(|rt| {
            let code = rt.load_unit(unit, source.clone(), Value::UNDEFINED);
            let module = rt.new_module(&source.name, Body::Source(code));
            code.unit.referrer.set(module.to_value());
            module
        })
    }

    /// Fills in the export tables of a module.
    #[inline]
    fn know_exports(&mut self, module: Module) {
        if !module.knows_exports {
            self.find_exports(module);
        }
    }
    #[cold]
    fn find_exports(&mut self, mut module: Module) {
        let Body::Source(code) = &module.body else {
            unreachable!("native modules say what they export")
        };
        // The unit keeps the keys alive.
        let unit = code.unit.clone();
        let record = unit.unit.module.as_ref().expect("compiled as a module");
        module.local_exports.reserve(record.local_exports.len());
        for &(name, slot) in &record.local_exports {
            let key = unit.key(self, name);
            module.local_exports.insert(key, slot);
        }
        for (i, &(_, _, name)) in record.indirect_exports.iter().enumerate() {
            let key = unit.key(self, name);
            module.indirect_exports.insert(key, i as u32);
        }
        module.knows_exports = true;
    }

    /// The names of a scope that can be searched. A module's scope refers to
    /// the module until someone asks, which only `eval` does.
    pub(crate) fn names_in_scope(&mut self, scope: Scope) -> Option<Internal<ScopeInfo>> {
        if let Some(module) = Module::from_value(scope.info()) {
            let info = self.module_scope_info(module);
            scope.set_info(info.to_value());
        }
        Internal::from_value(scope.info())
    }

    /// A module written in Rust. Its exports are undefined until `evaluate`,
    /// which runs once, sets them.
    pub fn new_native_module(
        &mut self,
        key: &str,
        exports: &[&str],
        evaluate: NativeEvaluate,
    ) -> Module {
        self.enter(|rt| rt.new_synthetic(key, exports, Some(evaluate)))
    }

    fn new_synthetic(
        &mut self,
        key: &str,
        exports: &[&str],
        evaluate: Option<NativeEvaluate>,
    ) -> Module {
        let scope = self.new_scope(None, exports.len(), Value::UNDEFINED);
        let mut module = self.new_module(
            key,
            Body::Synthetic {
                names: Vec::new(),
                evaluate,
            },
        );
        module.scope = scope.to_value();
        for name in exports {
            let key = self.key(name);
            if let Body::Synthetic { names, .. } = &mut module.body
                && !names.contains(&key)
            {
                names.push(key);
                let slot = names.len() as u32 - 1;
                module.local_exports.insert(key, slot);
            }
        }
        module
    }

    /// Gives a native module that nobody has imported yet another export.
    pub fn add_module_export(&mut self, mut module: Module, name: &str) -> Result<()> {
        let key = self.key(name);
        let Body::Synthetic { names, .. } = &mut module.body else {
            return self.throw_type("Exports can only be added to native modules");
        };
        if names.contains(&key) {
            return Ok(());
        }
        names.push(key);
        let count = names.len();
        module.local_exports.insert(key, count as u32 - 1);
        // SAFETY: synthetic modules are made with a scope.
        let old = unsafe { Scope::from_value(module.scope) };
        let scope = self.new_scope(None, count, Value::UNDEFINED);
        (0..count - 1).for_each(|slot| scope.set(slot, old.get(slot)));
        module.scope = scope.to_value();
        Ok(())
    }

    /// Sets an export of a native module, now or at any later time. Importers
    /// see the change.
    pub fn set_module_export(&mut self, module: Module, name: &str, value: Value) -> Result<()> {
        let key = self.key(name);
        match module.local_exports.get(&key) {
            Some(&slot) if module.is_synthetic() => {
                // SAFETY: synthetic modules are made with a scope.
                unsafe { Scope::from_value(module.scope) }.set(slot as usize, value);
                Ok(())
            }
            _ => self.throw_reference(&format!(
                "The module '{}' does not export '{name}'",
                module.key
            )),
        }
    }

    /// Makes `import source` of the module give `source`: see
    /// `new_module_source`.
    pub fn set_module_source(&mut self, mut module: Module, source: Object) {
        module.source_object = source.into();
    }

    /// The module that `import()` in the running code belongs to, or the name
    /// of its script.
    pub(crate) fn active_referrer(&self) -> Value {
        let mut frame = self.frame;
        // SAFETY: frames up to the running one are initialised; the first
        // has no code.
        unsafe {
            while frame > self.frames.base() {
                if let Some(code) = (*frame).code {
                    let referrer = code.unit.referrer.get();
                    if !referrer.is_undefined() {
                        return referrer;
                    }
                }
                frame = frame.sub(1);
            }
        }
        Value::UNDEFINED
    }

    /// The key of the module or the name of the script whose code is running.
    pub fn caller_name(&self) -> Option<String> {
        let referrer = self.active_referrer();
        match Module::from_value(referrer) {
            Some(module) => Some(module.key.clone()),
            None => referrer.as_string().map(|s| s.to_rust_string()),
        }
    }

    /// `GetModuleSource`
    fn module_source_object(&mut self, module: Module) -> Result {
        if module.source_object.is_empty() {
            return self.throw_syntax(&format!("The module '{}' has no source object", module.key));
        }
        Ok(module.source_object)
    }
}

fn target_of(import: ImportName, phase: opon_syntax::ast::ImportPhase) -> Option<Target> {
    match import {
        ImportName::Named(_) => None,
        ImportName::Source => Some(Target::Source),
        ImportName::Namespace if phase == opon_syntax::ast::ImportPhase::Defer => {
            Some(Target::DeferredNamespace)
        }
        ImportName::Namespace => Some(Target::Namespace),
    }
}
