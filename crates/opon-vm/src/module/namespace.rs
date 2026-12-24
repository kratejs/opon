//! Module namespace exotic objects.

use super::{Body, Module, Target};
use crate::cell::{Kind, flag};
use crate::heap::Marker;
use crate::module::link::Resolution;
use crate::object::{Data, List, NativeData, Object};
use crate::props::{Descriptor, KeyFilter, Property};
use crate::runtime::{Result, Runtime};
use crate::scope::Scope;
use crate::shape::attr;
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::collections::HashSet;

struct Namespace {
    module: Module,
    /// The first look at an export evaluates the module.
    deferred: bool,
    /// Sorted by name.
    exports: Vec<(PropertyKey, Module, Target)>,
    index: FxHashMap<PropertyKey, u32>,
}
impl NativeData for Namespace {
    const KIND: Kind = Kind::ModuleNamespace;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.module.as_cell());
        for (key, module, _) in &self.exports {
            key.cell().into_iter().for_each(|c| marker.mark(c));
            marker.mark(module.as_cell());
        }
    }
}

impl Runtime {
    /// `GetExportedNames`, without duplicates.
    fn exported_names(
        &mut self,
        module: Module,
        seen: &mut Vec<Module>,
        names: &mut Vec<PropertyKey>,
        known: &mut HashSet<PropertyKey>,
    ) -> Result<()> {
        self.check_stack()?;
        if seen.contains(&module) {
            return Ok(());
        }
        let is_root = seen.is_empty();
        seen.push(module);
        let mut add = |rt: &Runtime, key: PropertyKey| {
            // `export *` leaves out the default export.
            if (is_root || key != rt.names.default) && known.insert(key) {
                names.push(key);
            }
        };
        let code = match &module.body {
            Body::Synthetic { names, .. } => {
                names.iter().for_each(|&name| add(self, name));
                return Ok(());
            }
            Body::Source(code) => *code,
        };
        self.know_exports(module);
        module
            .local_exports
            .keys()
            .for_each(|&name| add(self, name));
        module
            .indirect_exports
            .keys()
            .for_each(|&name| add(self, name));
        let unit = code.unit.clone();
        for &request in &unit
            .unit
            .module
            .as_ref()
            .expect("a module's unit")
            .star_exports
        {
            self.exported_names(module.imported(request as usize), seen, names, known)?;
        }
        Ok(())
    }

    /// `GetModuleNamespace(module, evaluation)`. The module's graph must be
    /// loaded.
    pub fn module_namespace(&mut self, mut module: Module) -> Result<Object> {
        if let Some(namespace) = module.namespace.as_object() {
            return Ok(namespace);
        }
        let namespace = self.new_namespace(module, false)?;
        module.namespace = namespace.into();
        Ok(namespace)
    }

    /// `GetModuleNamespace(module, defer)`
    pub fn deferred_module_namespace(&mut self, mut module: Module) -> Result<Object> {
        if let Some(namespace) = module.deferred_namespace.as_object() {
            return Ok(namespace);
        }
        let namespace = self.new_namespace(module, true)?;
        module.deferred_namespace = namespace.into();
        Ok(namespace)
    }

    fn new_namespace(&mut self, module: Module, deferred: bool) -> Result<Object> {
        let mut names = Vec::new();
        self.exported_names(module, &mut Vec::new(), &mut names, &mut HashSet::new())?;
        let mut sorted: Vec<(Vec<u16>, PropertyKey)> = names
            .into_iter()
            .map(|key| {
                let text = match key.get() {
                    Key::Index(n) => n.to_string().encode_utf16().collect(),
                    Key::String(s) => s.text().to_vec(),
                    Key::Symbol(_) => unreachable!("exports have string names"),
                };
                (text, key)
            })
            .collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        let mut exports = Vec::with_capacity(sorted.len());
        for (_, key) in sorted {
            // Ambiguous names are left out.
            if let Resolution::Found(from, target) = self.resolve_export(module, key)? {
                exports.push((key, from, target));
            }
        }
        let index = exports
            .iter()
            .enumerate()
            .map(|(i, e)| (e.0, i as u32))
            .collect();
        let namespace = self.new_native(
            None,
            Namespace {
                module,
                deferred,
                exports,
                index,
            },
        );
        self.define_tag(
            namespace,
            if deferred {
                "Deferred Module"
            } else {
                "Module"
            },
        );
        let tag = PropertyKey::symbol(self.symbols.to_string_tag);
        let (slot, _) = namespace.shape(self).lookup(tag).expect("just defined");
        self.set_slot_attrs(namespace, slot, attr::NONE);
        // This also gives it a shape that no ordinary object shares, so
        // inline caches cannot mistake one for the other.
        self.prevent_extensions(namespace)?;
        namespace.set_flag(flag::EXOTIC);
        Ok(namespace)
    }

    /// The value of an export, which is empty before it is initialised.
    fn export_value(&mut self, module: Module, target: Target) -> Result {
        match target {
            Target::Slot(_) if !module.scope.is_cell() => Ok(Value::EMPTY),
            // SAFETY: a module's scope is null or a scope.
            Target::Slot(slot) => Ok(unsafe { Scope::from_value(module.scope) }.get(slot as usize)),
            Target::Namespace => Ok(self.module_namespace(module)?.into()),
            Target::DeferredNamespace => Ok(self.deferred_module_namespace(module)?.into()),
            Target::Source => Ok(module.source_object),
        }
    }
}

fn data(o: Object) -> Data<Namespace> {
    o.data::<Namespace>().expect("the kind says so")
}

/// `IsSymbolLikeNamespaceKey`: keys that work as on an ordinary object.
fn is_symbol_like(rt: &Runtime, o: Object, key: PropertyKey) -> bool {
    !key.is_index() && (key.is_symbol() || key == rt.names.then && data(o).deferred)
}

/// `GetModuleExportsList`, looking for one name.
fn find(rt: &mut Runtime, o: Object, key: PropertyKey) -> Result<Option<(Module, Target)>> {
    let namespace = data(o);
    if namespace.deferred {
        rt.evaluate_deferred(namespace.module)?;
    }
    Ok(namespace.index.get(&key).map(|&i| {
        let (_, module, target) = namespace.exports[i as usize];
        (module, target)
    }))
}

#[cold]
fn throw_uninitialized(rt: &mut Runtime, key: PropertyKey) -> Result {
    rt.throw_reference(&format!(
        "Cannot access '{}' before initialization",
        key.display()
    ))
}

/// The outer `None` means "treat it as ordinary".
pub(crate) fn own_property(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
) -> Result<Option<Option<Property>>> {
    if is_symbol_like(rt, o, key) {
        return Ok(None);
    }
    let Some((module, target)) = find(rt, o, key)? else {
        return Ok(Some(None));
    };
    let mut value = rt.export_value(module, target)?;
    if value.is_empty() {
        value = throw_uninitialized(rt, key)?;
    }
    Ok(Some(Some(Property::new(
        value,
        attr::WRITABLE | attr::ENUMERABLE,
    ))))
}

pub(crate) fn define(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
    desc: &Descriptor,
) -> Result<bool> {
    let Some(current) = own_property(rt, o, key)? else {
        return Ok(rt.ordinary_define(o, key, desc));
    };
    let Some(current) = current else {
        return Ok(false);
    };
    Ok(desc.configurable != Some(true)
        && desc.enumerable != Some(false)
        && !desc.is_accessor()
        && desc.writable != Some(false)
        && desc
            .value
            .is_none_or(|v| crate::convert::same_value(v, current.value)))
}

pub(crate) fn has(rt: &mut Runtime, o: Object, key: PropertyKey) -> Result<bool> {
    if is_symbol_like(rt, o, key) {
        return Ok(rt.ordinary_own_property(o, key).is_some());
    }
    Ok(find(rt, o, key)?.is_some())
}

pub(crate) fn get(rt: &mut Runtime, o: Object, key: PropertyKey) -> Result {
    if is_symbol_like(rt, o, key) {
        return Ok(rt
            .ordinary_own_property(o, key)
            .map_or(Value::UNDEFINED, |p| p.value));
    }
    let Some((module, target)) = find(rt, o, key)? else {
        return Ok(Value::UNDEFINED);
    };
    let value = rt.export_value(module, target)?;
    if value.is_empty() {
        throw_uninitialized(rt, key)
    } else {
        Ok(value)
    }
}

pub(crate) fn delete(rt: &mut Runtime, o: Object, key: PropertyKey) -> Result<bool> {
    // The only ordinary property is not configurable.
    Ok(!has(rt, o, key)?)
}

pub(crate) fn push_names(
    rt: &mut Runtime,
    o: Object,
    out: &mut List,
    filter: KeyFilter,
) -> Result<()> {
    let namespace = data(o);
    if namespace.deferred {
        rt.evaluate_deferred(namespace.module)?;
    }
    if filter != KeyFilter::Symbols {
        for i in 0..namespace.exports.len() {
            let name = namespace.exports[i].0.to_value(rt);
            out.push(rt, name);
        }
    }
    Ok(())
}
