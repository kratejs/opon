//! `LoadRequestedModules` and the host's part in it.

use super::{Module, ModuleStatus};
use crate::cell::Kind;
use crate::code::Source;
use crate::eval::ScriptOptions;
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::runtime::{Result, Runtime};
use crate::typed_array::{BufferData, TypedArrayData};
use crate::value::Value;
use opon_syntax::ast::ImportPhase;
use opon_syntax::names::FxHashMap;
use std::collections::HashSet;

/// One `import`, as the host sees it.
#[derive(Clone, Copy, Debug)]
pub struct ImportRequest<'a> {
    pub specifier: &'a str,
    /// Key of the importing module, or name of the importing script.
    pub referrer: Option<&'a str>,
    /// Names and values, sorted by name.
    pub attributes: &'a [(String, String)],
}

/// What an embedder provides to load modules.
///
/// Errors are thrown in the usual way and reject the import.
pub trait ModuleHost {
    /// Which module a request means. Requests with the same key and
    /// attributes share one module.
    fn resolve(&self, rt: &mut Runtime, request: &ImportRequest) -> Result<String>;

    /// Fetches a module that is not there yet. How text is understood depends
    /// on the `type` attribute: JavaScript without one, or `json`, `text` or
    /// `bytes`.
    fn load(&self, rt: &mut Runtime, key: &str, attributes: &[(String, String)]) -> Result<Loaded>;

    /// Fills in a new `import.meta` object.
    fn import_meta(&self, rt: &mut Runtime, module: Module, meta: Object) -> Result<()> {
        let _ = (rt, module, meta);
        Ok(())
    }

    /// Does all of an `import()`, if the embedder loads modules itself: returns
    /// a promise for the namespace. `referrer` is a module, the name of a
    /// script, or what the embedder gave its code as referrer.
    fn import_dynamically(
        &self,
        rt: &mut Runtime,
        referrer: Value,
        specifier: &str,
        attributes: &[(String, String)],
        phase: ImportPhase,
    ) -> Option<Result<Object>> {
        let _ = (rt, referrer, specifier, attributes, phase);
        None
    }

    /// Whether an import attribute of this name is allowed.
    fn supports_attribute(&self, name: &str) -> bool {
        name == "type"
    }
}

/// What `ModuleHost::load` returns.
pub enum Loaded {
    Source {
        text: Vec<u8>,
        options: ScriptOptions,
    },
    /// A module the host made, such as a native one.
    Module(Module),
    /// A promise for the source: a string or a buffer.
    Later {
        promise: Object,
        options: ScriptOptions,
    },
}

type Attributes = Vec<(String, String)>;

/// Who waits for a module.
#[derive(Clone, Copy)]
pub(super) enum Waiter {
    /// Request number `index` of a module in a graph being loaded.
    Graph {
        graph: Internal<Graph>,
        referrer: Module,
        index: usize,
    },
    /// `import()`
    Import { promise: Object, phase: ImportPhase },
}
impl Waiter {
    fn trace(&self, marker: &mut Marker) {
        match self {
            Waiter::Graph {
                graph, referrer, ..
            } => {
                marker.mark(graph.as_cell());
                marker.mark(referrer.as_cell());
            }
            Waiter::Import { promise, .. } => marker.value((*promise).into()),
        }
    }
}

enum Entry {
    Ready(Module),
    Loading(Vec<Waiter>),
}

/// A realm's modules.
#[derive(Default)]
pub(crate) struct ModuleMap {
    entries: FxHashMap<(String, Attributes), Entry>,
    pub(super) async_count: u64,
}
impl ModuleMap {
    pub(crate) fn trace(&self, marker: &mut Marker) {
        for entry in self.entries.values() {
            match entry {
                Entry::Ready(module) => marker.mark(module.as_cell()),
                Entry::Loading(waiters) => waiters.iter().for_each(|w| w.trace(marker)),
            }
        }
    }
}

/// `GraphLoadingState`
pub(super) struct Graph {
    promise: Object,
    is_loading: bool,
    pending: usize,
    visited: Vec<Module>,
    /// Addresses of `visited`.
    seen: HashSet<u64>,
}
impl NativeData for Graph {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.promise.into());
        self.visited.iter().for_each(|m| marker.mark(m.as_cell()));
    }
}

/// A source the host has promised.
struct Pending {
    key: String,
    attributes: Attributes,
    options: ScriptOptions,
    realm: crate::realm::Realm,
}
impl NativeData for Pending {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.realm.as_cell());
    }
}

/// A module, or the value that was thrown instead.
type Outcome = std::result::Result<Module, Value>;

impl Runtime {
    /// Puts a module into the current realm's module map, so that imports
    /// that resolve to `key` find it without asking the host to load it.
    pub fn register_module(&mut self, key: &str, module: Module) {
        let mut realm = self.realm;
        realm
            .modules
            .entries
            .insert((key.to_string(), Vec::new()), Entry::Ready(module));
    }

    /// `LoadRequestedModules`: a promise for everything the module needs.
    pub fn load_requested_modules(&mut self, module: Module) -> Result<Object> {
        self.enter(|rt| {
            let promise = rt.new_promise();
            let graph = Graph {
                promise,
                is_loading: true,
                pending: 1,
                visited: Vec::new(),
                seen: HashSet::new(),
            };
            let graph = rt.new_internal(graph);
            rt.load_module_graph(graph, module)?;
            Ok(promise)
        })
    }

    /// `InnerModuleLoading`
    fn load_module_graph(&mut self, mut graph: Internal<Graph>, module: Module) -> Result<()> {
        if let Err(throw) = self.check_stack() {
            let error = self.catch(Err::<(), _>(throw))?.unwrap_err();
            return self.graph_failed(graph, error);
        }
        if module.status == ModuleStatus::New && graph.seen.insert(module.to_value().0) {
            graph.visited.push(module);
            graph.pending += module.request_count();
            for index in 0..module.request_count() {
                let waiter = Waiter::Graph {
                    graph,
                    referrer: module,
                    index,
                };
                match module.loaded[index] {
                    Some(loaded) => self.module_ready(waiter, Ok(loaded))?,
                    None => self.request_of(module, index, waiter)?,
                }
                if !graph.is_loading {
                    return Ok(());
                }
            }
        }
        self.graph_step(graph)
    }

    /// One less thing to wait for.
    fn graph_step(&mut self, mut graph: Internal<Graph>) -> Result<()> {
        graph.pending -= 1;
        if graph.pending > 0 {
            return Ok(());
        }
        graph.is_loading = false;
        for module in &graph.visited {
            let mut module = *module;
            if module.status == ModuleStatus::New {
                module.status = ModuleStatus::Unlinked;
            }
        }
        self.resolve_promise(graph.promise, Value::UNDEFINED);
        Ok(())
    }

    fn graph_failed(&mut self, mut graph: Internal<Graph>, error: Value) -> Result<()> {
        graph.is_loading = false;
        self.reject_promise(graph.promise, error);
        Ok(())
    }

    /// Asks for what a module's request `index` names.
    fn request_of(&mut self, module: Module, index: usize, waiter: Waiter) -> Result<()> {
        let (specifier, mut attributes) = {
            let unit = &module
                .record()
                .expect("only source modules have requests")
                .requests[index];
            let super::Body::Source(code) = &module.body else {
                unreachable!()
            };
            let text = |name: opon_syntax::names::Name| {
                String::from_utf8_lossy(&code.unit.unit.names.get(name)).into_owned()
            };
            let attributes: Attributes = unit
                .attributes
                .iter()
                .map(|&(k, v)| (text(k), text(v)))
                .collect();
            (text(unit.specifier), attributes)
        };
        attributes.sort();
        if let Some(name) = self.unsupported_attribute(&attributes) {
            let failed = self.throw_syntax(&format!("Import attribute '{name}' is not supported"));
            let error = self.catch::<()>(failed)?.unwrap_err();
            return self.module_ready(waiter, Err(error));
        }
        self.request_module(module.to_value(), &specifier, attributes, waiter)
    }

    /// The first attribute the host does not know.
    pub(super) fn unsupported_attribute(&self, attributes: &[(String, String)]) -> Option<String> {
        let host = self.hooks.modules.as_ref();
        let known = |name: &str| host.map_or(name == "type", |h| h.supports_attribute(name));
        attributes
            .iter()
            .find(|(name, _)| !known(name))
            .map(|(name, _)| name.clone())
    }

    /// `HostLoadImportedModule`. `referrer` is a module, a script's name or
    /// undefined.
    pub(super) fn request_module(
        &mut self,
        referrer: Value,
        specifier: &str,
        attributes: Attributes,
        waiter: Waiter,
    ) -> Result<()> {
        let found = self.find_module(referrer, specifier, attributes, waiter);
        match self.catch(found)? {
            Ok(None) => Ok(()),
            Ok(Some(module)) => self.module_ready(waiter, Ok(module)),
            Err(error) => self.module_ready(waiter, Err(error)),
        }
    }

    /// Returns nothing if the waiter has to wait.
    fn find_module(
        &mut self,
        referrer: Value,
        specifier: &str,
        attributes: Attributes,
        waiter: Waiter,
    ) -> Result<Option<Module>> {
        let Some(host) = self.hooks.modules.clone() else {
            return self.throw_type(&format!(
                "Cannot load module '{specifier}': there is no loader"
            ));
        };
        let referrer = match Module::from_value(referrer) {
            Some(module) => Some(module.key.clone()),
            None => referrer.as_string().map(|s| s.to_rust_string()),
        };
        let request = ImportRequest {
            specifier,
            referrer: referrer.as_deref(),
            attributes: &attributes,
        };
        let key = host.resolve(self, &request)?;
        let mut realm = self.realm;
        let id = (key, attributes);
        match realm.modules.entries.get_mut(&id) {
            Some(Entry::Ready(module)) => return Ok(Some(*module)),
            Some(Entry::Loading(waiters)) => {
                waiters.push(waiter);
                return Ok(None);
            }
            None => {}
        }
        let module = match host.load(self, &id.0, &id.1)? {
            Loaded::Module(module) => module,
            Loaded::Source { text, options } => {
                self.module_from_source(&id.0, &id.1, text, &options)?
            }
            Loaded::Later { promise, options } => {
                let (key, attributes) = id.clone();
                let pending = self.new_internal(Pending {
                    key,
                    attributes,
                    options,
                    realm,
                });
                realm
                    .modules
                    .entries
                    .insert(id, Entry::Loading(vec![waiter]));
                self.promise_callback(promise, source_arrived, pending.to_value());
                return Ok(None);
            }
        };
        realm.modules.entries.insert(id, Entry::Ready(module));
        Ok(Some(module))
    }

    /// The module of a key that `ModuleHost::resolve` returned, without
    /// attributes. `None` if its text has yet to arrive.
    pub(super) fn module_now(&mut self, key: &str) -> Result<Option<Module>> {
        let mut realm = self.realm;
        let id = (key.to_string(), Vec::new());
        match realm.modules.entries.get(&id) {
            Some(Entry::Ready(module)) => return Ok(Some(*module)),
            Some(Entry::Loading(_)) => return Ok(None),
            None => {}
        }
        let Some(host) = self.hooks.modules.clone() else {
            return self.throw_type(&format!("Cannot load module '{key}': there is no loader"));
        };
        let module = match host.load(self, key, &id.1)? {
            Loaded::Module(module) => module,
            Loaded::Source { text, options } => {
                self.module_from_source(key, &id.1, text, &options)?
            }
            Loaded::Later { .. } => return Ok(None),
        };
        realm.modules.entries.insert(id, Entry::Ready(module));
        Ok(Some(module))
    }

    fn module_from_source(
        &mut self,
        key: &str,
        attributes: &[(String, String)],
        text: Vec<u8>,
        options: &ScriptOptions,
    ) -> Result<Module> {
        let kind = attributes
            .iter()
            .find(|(name, _)| name == "type")
            .map(|(_, value)| &**value);
        let value = match kind {
            None => return self.compile_module(&Source::new(key, text), options),
            Some("json") => {
                let text = self.decode_text(&text);
                self.parse_json(text.as_string().expect("just decoded"))?
            }
            Some("text") => self.decode_text(&text),
            Some("bytes") => self.immutable_bytes(&text)?,
            Some(kind) => {
                return self
                    .throw_type(&format!("'{kind}' is not a valid type for module '{key}'"));
            }
        };
        let module = self.new_synthetic(key, &["default"], None);
        self.set_module_export(module, "default", value)?;
        Ok(module)
    }

    /// UTF-8 decoded as on the web: without a byte order mark.
    fn decode_text(&mut self, bytes: &[u8]) -> Value {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        self.new_string(&String::from_utf8_lossy(bytes)).into()
    }

    fn immutable_bytes(&mut self, bytes: &[u8]) -> Result {
        let array = self.new_uint8_array(bytes)?;
        let buffer = crate::typed_array::view(array).expect("just made").buffer;
        buffer
            .data::<BufferData>()
            .expect("not a shared one")
            .make_immutable();
        Ok(array.into())
    }

    /// `FinishLoadingImportedModule`
    fn module_ready(&mut self, waiter: Waiter, outcome: Outcome) -> Result<()> {
        match waiter {
            Waiter::Import { promise, phase } => self.continue_import(promise, phase, outcome),
            Waiter::Graph {
                graph,
                mut referrer,
                index,
            } => {
                if let Ok(module) = outcome {
                    referrer.loaded[index] = Some(module);
                }
                // `ContinueModuleLoading`
                if !graph.is_loading {
                    return Ok(());
                }
                match outcome {
                    // Only the module itself is needed for its source.
                    Ok(_) if referrer.phase(index) == ImportPhase::Source => self.graph_step(graph),
                    Ok(module) => self.load_module_graph(graph, module),
                    Err(error) => self.graph_failed(graph, error),
                }
            }
        }
    }
}

/// The promise of `Loaded::Later` has settled.
fn source_arrived(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let pending = Internal::<Pending>::from_value(data).expect("made by `find_module`");
    let mut realm = pending.realm;
    rt.in_realm(realm, |rt| {
        let result = if rejected {
            rt.throw(value)
        } else {
            arrived_module(rt, pending, value)
        };
        let outcome = rt.catch(result)?;
        let id = (pending.key.clone(), pending.attributes.clone());
        // Failures are not kept: the next import tries again.
        let entry = match outcome {
            Ok(module) => realm.modules.entries.insert(id, Entry::Ready(module)),
            Err(_) => realm.modules.entries.remove(&id),
        };
        let Some(Entry::Loading(waiters)) = entry else {
            return Ok(());
        };
        // Out of the map the collector does not see them.
        let list = rt.new_internal(WaiterList(waiters));
        for i in 0..list.0.len() {
            rt.module_ready(list.0[i], outcome)?;
        }
        Ok(())
    })
}

struct WaiterList(Vec<Waiter>);
impl NativeData for WaiterList {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.0.iter().for_each(|w| w.trace(marker));
    }
}

fn arrived_module(rt: &mut Runtime, pending: Internal<Pending>, value: Value) -> Result<Module> {
    let text = if let Some(s) = value.as_string() {
        crate::eval::to_wtf8(s)
    } else if let Some(bytes) = value.as_object().and_then(bytes_of) {
        bytes
    } else {
        return rt.throw_type("The source of a module must be a string or a buffer");
    };
    rt.module_from_source(&pending.key, &pending.attributes, text, &pending.options)
}

fn bytes_of(o: Object) -> Option<Vec<u8>> {
    let (ptr, len) = if let Some(data) = o.data::<TypedArrayData>() {
        let len = crate::typed_array::length(o)? * data.element.size();
        if len == 0 {
            return Some(Vec::new());
        }
        (crate::typed_array::element_ptr(o, 0)?.0, len)
    } else if matches!(o.kind(), Kind::ArrayBuffer | Kind::SharedArrayBuffer) {
        let (ptr, len, _) = crate::typed_array::buffer_bytes(o);
        (ptr, len)
    } else {
        return None;
    };
    if len == 0 {
        return Some(Vec::new());
    }
    // SAFETY: the buffer is alive and has `len` bytes from there on.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
}
