//! Weak collections and references, and what the collector asks of them.

use crate::cell::Kind;
use crate::function::{Args, NativeFn, is_callable};
use crate::heap::Marker;
use crate::object::{NativeData, Object};
use crate::promise::Job;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::collections::VecDeque;
use std::ptr::NonNull;

/// Entries by the key's word. Keys are not kept alive; a value is kept alive
/// by the map and its key together.
#[derive(Default)]
pub struct WeakMapData {
    pub entries: FxHashMap<u64, Value>,
}
impl NativeData for WeakMapData {
    const KIND: Kind = Kind::WeakMap;
    fn trace(&self, marker: &mut Marker) {
        marker.weak.push(cell_of(self));
        marker.external += self.entries.capacity() * 16;
    }
}

#[derive(Default)]
pub struct WeakSetData {
    pub entries: std::collections::HashSet<u64, opon_syntax::names::FxBuild>,
}
impl NativeData for WeakSetData {
    const KIND: Kind = Kind::WeakSet;
    fn trace(&self, marker: &mut Marker) {
        marker.weak.push(cell_of(self));
        marker.external += self.entries.capacity() * 8;
    }
}

pub struct WeakRefData {
    /// Undefined once the target is gone.
    pub target: Value,
}
impl NativeData for WeakRefData {
    const KIND: Kind = Kind::WeakRef;
    fn trace(&self, marker: &mut Marker) {
        marker.weak.push(cell_of(self));
    }
}

pub struct RegistryData {
    pub cleanup: Value,
    pub realm: crate::realm::Realm,
    pub entries: Vec<RegistryEntry>,
    /// Entries whose target is dead, for the job that is on its way. Until it
    /// runs, they can still be unregistered.
    pub pending: VecDeque<RegistryEntry>,
}
#[derive(Clone, Copy)]
pub struct RegistryEntry {
    /// Weak.
    pub target: Value,
    pub held: Value,
    /// Weak; undefined when there is none.
    pub token: Value,
}
impl NativeData for RegistryData {
    const KIND: Kind = Kind::FinalizationRegistry;
    fn trace(&self, marker: &mut Marker) {
        marker.weak.push(cell_of(self));
        marker.value(self.cleanup);
        marker.mark(self.realm.as_cell());
        let entries = self.entries.iter().chain(&self.pending);
        entries.for_each(|e| marker.value(e.held));
    }
}

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 7] = {
    use crate::simple::Simple;
    [
        (map_get, Simple::Any),
        (map_has, Simple::Any),
        (map_set, Simple::Any),
        (map_delete, Simple::Any),
        (set_has, Simple::Any),
        (set_add, Simple::Any),
        (set_delete, Simple::Any),
    ]
};

/// The cell that holds an object's data, which starts 32 bytes in.
fn cell_of<T: NativeData>(data: &T) -> NonNull<crate::cell::Cell> {
    let cell = data as *const T as usize - 32;
    // SAFETY: data is inside a cell, so the address is not null.
    unsafe { NonNull::new_unchecked(cell as *mut _) }
}

/// Values of weak maps that wait for their key to be marked, by key.
pub(crate) type Ephemerons = FxHashMap<u64, Vec<Value>>;

/// Marks the values of a weak map whose keys are marked, and notes the others
/// in `waiting`.
pub(crate) fn trace_ephemerons(map: Object, marker: &mut Marker, waiting: &mut Ephemerons) {
    let data = map.data::<WeakMapData>().expect("a weak map");
    for (&key, &value) in &data.entries {
        if value.as_cell().is_none_or(|c| marker.is_marked(c)) {
            continue;
        }
        if marker.is_marked(Value(key).as_cell().expect("keys are cells")) {
            marker.value(value);
        } else {
            waiting.entry(key).or_default().push(value);
        }
    }
}

/// Forgets dead keys and targets.
pub(crate) fn clear_dead(rt: &mut Runtime, o: Object, marker: &Marker) {
    let is_live = |v: Value| v.as_cell().is_none_or(|c| marker.is_marked(c));
    if let Some(mut data) = o.data::<WeakMapData>() {
        data.entries.retain(|&key, _| is_live(Value(key)));
    } else if let Some(mut data) = o.data::<WeakSetData>() {
        data.entries.retain(|&key| is_live(Value(key)));
    } else if let Some(mut data) = o.data::<WeakRefData>() {
        if !is_live(data.target) {
            data.target = Value::UNDEFINED;
        }
    } else if let Some(mut data) = o.data::<RegistryData>() {
        let data = &mut *data;
        for e in data.entries.iter_mut().chain(&mut data.pending) {
            if !is_live(e.token) {
                e.token = Value::UNDEFINED;
            }
        }
        let had_pending = !data.pending.is_empty();
        data.entries.retain(|e| {
            let is_live = is_live(e.target);
            if !is_live {
                data.pending.push_back(RegistryEntry {
                    target: Value::UNDEFINED,
                    ..*e
                });
            }
            is_live
        });
        if !had_pending && !data.pending.is_empty() {
            rt.jobs.push_back(Job::Cleanup(o));
        }
    }
}

/// What a weak map or set holds now, for debuggers: keys, or keys and values
/// in turn.
pub fn contents(rt: &mut Runtime, o: Object) -> Option<crate::object::List> {
    let mut out = crate::object::List::new(rt);
    if let Some(data) = o.data::<WeakMapData>() {
        let entries: Vec<(u64, Value)> = data.entries.iter().map(|(&k, &v)| (k, v)).collect();
        // The map keeps them alive while the list grows.
        for (key, value) in entries {
            out.push(rt, Value(key));
            out.push(rt, value);
        }
    } else {
        let entries: Vec<u64> = o.data::<WeakSetData>()?.entries.iter().copied().collect();
        entries.into_iter().for_each(|key| out.push(rt, Value(key)));
    }
    Some(out)
}

pub(crate) fn init_map(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::WeakMapPrototype, Intrinsic::ObjectPrototype, 8);
    let which = Intrinsic::WeakMapConstructor;
    rt.new_builtin_class(which, "WeakMap", 0, weak_map, proto, 0);
    rt.define_methods(
        proto,
        &[
            ("delete", 1, map_delete),
            ("get", 1, map_get),
            ("getOrInsert", 2, map_get_or_insert),
            ("getOrInsertComputed", 2, map_get_or_insert_computed),
            ("has", 1, map_has),
            ("set", 2, map_set),
        ],
    );
    rt.define_tag(proto, "WeakMap");
}

pub(crate) fn init_set(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::WeakSetPrototype, Intrinsic::ObjectPrototype, 5);
    let which = Intrinsic::WeakSetConstructor;
    rt.new_builtin_class(which, "WeakSet", 0, weak_set, proto, 0);
    rt.define_methods(
        proto,
        &[
            ("add", 1, set_add),
            ("delete", 1, set_delete),
            ("has", 1, set_has),
        ],
    );
    rt.define_tag(proto, "WeakSet");
}

pub(crate) fn init_ref(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::WeakRefPrototype, Intrinsic::ObjectPrototype, 3);
    let which = Intrinsic::WeakRefConstructor;
    rt.new_builtin_class(which, "WeakRef", 1, weak_ref, proto, 0);
    rt.define_methods(proto, &[("deref", 0, deref)]);
    rt.define_tag(proto, "WeakRef");
}

pub(crate) fn init_registry(rt: &mut Runtime) {
    let proto = rt.new_prototype(
        Intrinsic::FinalizationRegistryPrototype,
        Intrinsic::ObjectPrototype,
        4,
    );
    let which = Intrinsic::FinalizationRegistryConstructor;
    rt.new_builtin_class(
        which,
        "FinalizationRegistry",
        1,
        finalization_registry,
        proto,
        0,
    );
    rt.define_methods(
        proto,
        &[("register", 2, register), ("unregister", 1, unregister)],
    );
    rt.define_tag(proto, "FinalizationRegistry");
}

/// `CanBeHeldWeakly`
pub fn can_be_held_weakly(value: Value) -> bool {
    value.is_object() || value.as_symbol().is_some_and(|s| !s.is_registered())
}

/// The data of `this`, or a TypeError.
fn receiver<T: NativeData>(
    rt: &mut Runtime,
    args: &Args,
    method: &str,
) -> Result<crate::object::Data<T>> {
    match args.this.as_object().and_then(|o| o.data::<T>()) {
        Some(data) => Ok(data),
        None => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!(
                "Method {method} called on incompatible receiver {what}"
            ))
        }
    }
}

/// Fills a new collection by calling its `set` or `add`.
fn fill(rt: &mut Runtime, o: Object, items: Value, is_map: bool, original: NativeFn) -> Result {
    if items.is_nullish() {
        return Ok(o.into());
    }
    let key = if is_map { rt.names.set } else { rt.names.add };
    let adder = rt.get(o, key)?;
    if !is_callable(adder) {
        return rt.throw_not_callable(adder, Some(key));
    }
    let direct = adder.as_object().filter(|f| {
        f.kind() == Kind::NativeFunction
            && std::ptr::fn_addr_eq(crate::function::native(*f).function, original)
    });
    rt.iterate(items, |rt, item| {
        let mut args = [item, Value::UNDEFINED];
        if is_map {
            let Some(pair) = item.as_object() else {
                let what = rt.describe(item);
                return rt.throw_type(&format!("Iterator value {what} is not an entry object"));
            };
            args = [rt.get_index(pair, 0)?, rt.get_index(pair, 1)?];
        }
        let list = &args[..if is_map { 2 } else { 1 }];
        match direct {
            Some(callee) => original(
                rt,
                &Args {
                    this: o.into(),
                    list,
                    new_target: Value::UNDEFINED,
                    callee,
                },
            )?,
            None => rt.call(adder, o.into(), list)?,
        };
        Ok(())
    })?;
    Ok(o.into())
}

// ---------------------------------------------------------------------------
// WeakMap

fn weak_map(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "WeakMap")?;
    let proto = rt.prototype_for(args.new_target, Intrinsic::WeakMapPrototype)?;
    let map = rt.new_native(Some(proto), WeakMapData::default());
    fill(rt, map, args.get(0), true, map_set)
}

fn insert(rt: &mut Runtime, mut map: crate::object::Data<WeakMapData>, key: Value, value: Value) {
    let before = map.entries.capacity();
    map.entries.insert(key.0, value);
    rt.note_external((map.entries.capacity() - before) * 16);
}

fn invalid_key<T>(rt: &mut Runtime, key: Value, what: &str) -> Result<T> {
    let key = rt.describe(key);
    rt.throw_type(&format!("Invalid value {key} used {what}"))
}

fn map_get(rt: &mut Runtime, args: &Args) -> Result {
    let map = receiver::<WeakMapData>(rt, args, "WeakMap.prototype.get")?;
    Ok(map
        .entries
        .get(&args.get(0).0)
        .copied()
        .unwrap_or(Value::UNDEFINED))
}
fn map_has(rt: &mut Runtime, args: &Args) -> Result {
    let map = receiver::<WeakMapData>(rt, args, "WeakMap.prototype.has")?;
    Ok(map.entries.contains_key(&args.get(0).0).into())
}
fn map_delete(rt: &mut Runtime, args: &Args) -> Result {
    let mut map = receiver::<WeakMapData>(rt, args, "WeakMap.prototype.delete")?;
    Ok(map.entries.remove(&args.get(0).0).is_some().into())
}
fn map_set(rt: &mut Runtime, args: &Args) -> Result {
    let map = receiver::<WeakMapData>(rt, args, "WeakMap.prototype.set")?;
    let key = args.get(0);
    if !can_be_held_weakly(key) {
        return invalid_key(rt, key, "as weak map key");
    }
    insert(rt, map, key, args.get(1));
    Ok(args.this)
}
fn map_get_or_insert(rt: &mut Runtime, args: &Args) -> Result {
    let map = receiver::<WeakMapData>(rt, args, "WeakMap.prototype.getOrInsert")?;
    let key = args.get(0);
    if !can_be_held_weakly(key) {
        return invalid_key(rt, key, "as weak map key");
    }
    if let Some(&value) = map.entries.get(&key.0) {
        return Ok(value);
    }
    insert(rt, map, key, args.get(1));
    Ok(args.get(1))
}
fn map_get_or_insert_computed(rt: &mut Runtime, args: &Args) -> Result {
    let map = receiver::<WeakMapData>(rt, args, "WeakMap.prototype.getOrInsertComputed")?;
    let (key, callback) = (args.get(0), args.get(1));
    if !can_be_held_weakly(key) {
        return invalid_key(rt, key, "as weak map key");
    }
    if !is_callable(callback) {
        return rt.throw_not_callable(callback, None);
    }
    if let Some(&value) = map.entries.get(&key.0) {
        return Ok(value);
    }
    let value = rt.call(callback, Value::UNDEFINED, &[key])?;
    // The callback may have set the key too. The value it returned wins.
    insert(rt, map, key, value);
    Ok(value)
}

// ---------------------------------------------------------------------------
// WeakSet

fn weak_set(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "WeakSet")?;
    let proto = rt.prototype_for(args.new_target, Intrinsic::WeakSetPrototype)?;
    let set = rt.new_native(Some(proto), WeakSetData::default());
    fill(rt, set, args.get(0), false, set_add)
}
fn set_add(rt: &mut Runtime, args: &Args) -> Result {
    let mut set = receiver::<WeakSetData>(rt, args, "WeakSet.prototype.add")?;
    let value = args.get(0);
    if !can_be_held_weakly(value) {
        return invalid_key(rt, value, "in weak set");
    }
    let before = set.entries.capacity();
    set.entries.insert(value.0);
    rt.note_external((set.entries.capacity() - before) * 8);
    Ok(args.this)
}
fn set_has(rt: &mut Runtime, args: &Args) -> Result {
    let set = receiver::<WeakSetData>(rt, args, "WeakSet.prototype.has")?;
    Ok(set.entries.contains(&args.get(0).0).into())
}
fn set_delete(rt: &mut Runtime, args: &Args) -> Result {
    let mut set = receiver::<WeakSetData>(rt, args, "WeakSet.prototype.delete")?;
    Ok(set.entries.remove(&args.get(0).0).into())
}

// ---------------------------------------------------------------------------
// WeakRef

/// `AddToKeptObjects`: `value` lives until the end of the current job.
fn keep_during_job(rt: &mut Runtime, value: Value) {
    if rt.kept_alive.last() == Some(&value) {
        return;
    }
    // A job that looks at the same few references again and again must not
    // fill the memory.
    if rt.kept_alive.len() >= 1024 && rt.kept_alive.len().is_power_of_two() {
        rt.kept_alive.sort_unstable_by_key(|v| v.0);
        rt.kept_alive.dedup();
    }
    rt.kept_alive.push(value);
}

fn weak_ref(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "WeakRef")?;
    let target = args.get(0);
    if !can_be_held_weakly(target) {
        return rt.throw_type("WeakRef: target must be an object or a non-registered symbol");
    }
    let proto = rt.prototype_for(args.new_target, Intrinsic::WeakRefPrototype)?;
    keep_during_job(rt, target);
    Ok(rt.new_native(Some(proto), WeakRefData { target }).into())
}

fn deref(rt: &mut Runtime, args: &Args) -> Result {
    let target = receiver::<WeakRefData>(rt, args, "WeakRef.prototype.deref")?.target;
    if !target.is_undefined() {
        keep_during_job(rt, target);
    }
    Ok(target)
}

// ---------------------------------------------------------------------------
// FinalizationRegistry

fn finalization_registry(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "FinalizationRegistry")?;
    let cleanup = args.get(0);
    if !is_callable(cleanup) {
        return rt.throw_type("FinalizationRegistry: cleanup must be callable");
    }
    let proto = rt.prototype_for(args.new_target, Intrinsic::FinalizationRegistryPrototype)?;
    let data = RegistryData {
        cleanup,
        realm: rt.realm,
        entries: Vec::new(),
        pending: VecDeque::new(),
    };
    Ok(rt.new_native(Some(proto), data).into())
}

fn register(rt: &mut Runtime, args: &Args) -> Result {
    let mut registry =
        receiver::<RegistryData>(rt, args, "FinalizationRegistry.prototype.register")?;
    let (target, held, token) = (args.get(0), args.get(1), args.get(2));
    if !can_be_held_weakly(target) {
        return rt.throw_type("FinalizationRegistry.prototype.register: invalid target");
    }
    if crate::convert::same_value(target, held) {
        return rt.throw_type(
            "FinalizationRegistry.prototype.register: target and holdings must not be same",
        );
    }
    if !can_be_held_weakly(token) && !token.is_undefined() {
        return invalid_token(rt, token);
    }
    registry.entries.push(RegistryEntry {
        target,
        held,
        token,
    });
    rt.note_external(size_of::<RegistryEntry>());
    Ok(Value::UNDEFINED)
}

fn invalid_token(rt: &mut Runtime, token: Value) -> Result {
    let token = rt.describe(token);
    rt.throw_type(&format!("Invalid unregisterToken ('{token}')"))
}

fn unregister(rt: &mut Runtime, args: &Args) -> Result {
    let mut registry =
        receiver::<RegistryData>(rt, args, "FinalizationRegistry.prototype.unregister")?;
    let token = args.get(0);
    if !can_be_held_weakly(token) {
        return invalid_token(rt, token);
    }
    let before = registry.entries.len() + registry.pending.len();
    registry.entries.retain(|e| e.token != token);
    registry.pending.retain(|e| e.token != token);
    Ok((registry.entries.len() + registry.pending.len() != before).into())
}
