//! `Map`, `Set` and their iterators.

mod set_methods;
pub(crate) mod table;

use crate::caller::Caller;
use crate::cell::Kind;
use crate::function::{Args, is_callable, native};
use crate::heap::Marker;
use crate::object::{Data, List, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;
use table::{Cursor, Table, normalize};

#[repr(transparent)]
pub struct MapData(pub(crate) Table<OrUndefined>);
#[repr(transparent)]
pub struct SetData(pub(crate) Table<()>);

/// A map's value; a removed entry has undefined.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub(crate) struct OrUndefined(pub Value);
impl Default for OrUndefined {
    fn default() -> Self {
        OrUndefined(Value::UNDEFINED)
    }
}

impl NativeData for MapData {
    const KIND: Kind = Kind::Map;
    fn trace(&self, marker: &mut Marker) {
        // SAFETY: an entry starts with its key and its value, and the table does
        // not change while things are marked.
        unsafe { marker.rows(self.0.all(), 2) };
        marker.external += self.0.bytes();
    }
}
impl NativeData for SetData {
    const KIND: Kind = Kind::Set;
    fn trace(&self, marker: &mut Marker) {
        // SAFETY: as for a map; the key alone is a value.
        unsafe { marker.rows(self.0.all(), 1) };
        marker.external += self.0.bytes();
    }
}

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 11] = {
    use crate::simple::Simple;
    [
        (map_get, Simple::Any),
        (map_has, Simple::Any),
        (map_set, Simple::Any),
        (map_delete, Simple::Any),
        (map_clear, Simple::Any),
        (map_size, Simple::Any),
        (set_has, Simple::Any),
        (set_add, Simple::Any),
        (set_delete, Simple::Any),
        (set_clear, Simple::Any),
        (set_size, Simple::Any),
    ]
};

pub(crate) fn init_map(rt: &mut Runtime) {
    let species = PropertyKey::symbol(rt.symbols.species);
    let iterator = PropertyKey::symbol(rt.symbols.iterator);
    let proto = rt.new_prototype(Intrinsic::MapPrototype, Intrinsic::ObjectPrototype, 15);
    let which = Intrinsic::MapConstructor;
    let ctor = rt.new_builtin_class(which, "Map", 0, construct_map, proto, 2);
    rt.define_methods(ctor, &[("groupBy", 2, group_by)]);
    rt.define_accessor(ctor, species, Some(super::species_getter), None, 0);
    rt.define_methods(
        proto,
        &[
            ("get", 1, map_get),
            ("set", 2, map_set),
            ("has", 1, map_has),
            ("delete", 1, map_delete),
            ("clear", 0, map_clear),
            ("forEach", 1, map_for_each),
            ("getOrInsert", 2, map_get_or_insert),
            ("getOrInsertComputed", 2, map_get_or_insert_computed),
        ],
    );
    let entries = rt.define_method_fn(proto, "entries", 0, map_iterator, ENTRIES);
    rt.define_method_fn(proto, "keys", 0, map_iterator, KEYS);
    rt.define_method_fn(proto, "values", 0, map_iterator, VALUES);
    rt.put_own(proto, iterator, entries.into(), attr::HIDDEN);
    rt.define_getter(proto, "size", map_size);
    rt.define_tag(proto, "Map");
}

pub(crate) fn init_set(rt: &mut Runtime) {
    let species = PropertyKey::symbol(rt.symbols.species);
    let iterator = PropertyKey::symbol(rt.symbols.iterator);
    let proto = rt.new_prototype(Intrinsic::SetPrototype, Intrinsic::ObjectPrototype, 19);
    let which = Intrinsic::SetConstructor;
    let ctor = rt.new_builtin_class(which, "Set", 0, construct_set, proto, 1);
    rt.define_accessor(ctor, species, Some(super::species_getter), None, 0);
    rt.define_methods(
        proto,
        &[
            ("has", 1, set_has),
            ("add", 1, set_add),
            ("delete", 1, set_delete),
            ("clear", 0, set_clear),
            ("forEach", 1, set_for_each),
        ],
    );
    rt.define_method_fn(proto, "entries", 0, set_iterator, ENTRIES);
    let values = rt.define_method_fn(proto, "values", 0, set_iterator, VALUES);
    rt.define_builtin(proto, "keys", values.into(), attr::HIDDEN);
    rt.put_own(proto, iterator, values.into(), attr::HIDDEN);
    rt.define_getter(proto, "size", set_size);
    rt.define_tag(proto, "Set");
    set_methods::init(rt, proto);
}

pub(crate) fn init_map_iterator(rt: &mut Runtime) {
    let which = Intrinsic::MapIteratorPrototype;
    let proto = rt.new_prototype(which, Intrinsic::IteratorPrototype, 2);
    let next = rt.define_method_fn(proto, "next", 0, map_iterator_next, 0);
    rt.realm.set(Intrinsic::MapIteratorNext, next);
    rt.define_tag(proto, "Map Iterator");
}

pub(crate) fn init_set_iterator(rt: &mut Runtime) {
    let which = Intrinsic::SetIteratorPrototype;
    let proto = rt.new_prototype(which, Intrinsic::IteratorPrototype, 2);
    let next = rt.define_method_fn(proto, "next", 0, set_iterator_next, 0);
    rt.realm.set(Intrinsic::SetIteratorNext, next);
    rt.define_tag(proto, "Set Iterator");
}

#[cold]
fn incompatible<T>(rt: &mut Runtime, args: &Args, method: &str) -> Result<T> {
    let what = rt.describe(args.this);
    rt.throw_type(&format!(
        "Method {method} called on incompatible receiver {what}"
    ))
}
#[inline(always)]
fn this_map(rt: &mut Runtime, args: &Args, method: &str) -> Result<Data<MapData>> {
    match args.this.as_object().and_then(Object::data::<MapData>) {
        Some(data) => Ok(data),
        None => incompatible(rt, args, &format!("Map.prototype.{method}")),
    }
}
#[inline(always)]
fn this_set(rt: &mut Runtime, args: &Args, method: &str) -> Result<Data<SetData>> {
    match args.this.as_object().and_then(Object::data::<SetData>) {
        Some(data) => Ok(data),
        None => incompatible(rt, args, &format!("Set.prototype.{method}")),
    }
}

/// Tells the collector that a table has grown.
#[inline(always)]
fn note(rt: &mut Runtime, grown: usize) {
    if grown > 0 {
        rt.note_external(grown);
    }
}

// --- Constructors ----------------------------------------------------------------------

/// The method constructors add entries with, and whether it is the original.
fn adder(
    rt: &mut Runtime,
    o: Object,
    (key, name): (PropertyKey, &str),
    original: crate::function::NativeFn,
) -> Result<(Value, bool)> {
    let method = match rt.get_known(o, key) {
        Some(method) => method,
        None => rt.get(o, key)?,
    };
    if !is_callable(method) {
        return rt.throw_type(&format!(
            "'{name}' returned for property '{name}' is not a function"
        ));
    }
    let is_original = method.as_object().is_some_and(|f| {
        f.kind() == Kind::NativeFunction
            && native(f).function as usize == original as *const () as usize
    });
    Ok((method, is_original))
}

fn construct_map(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Map")?;
    let proto = rt.prototype_for(args.new_target, Intrinsic::MapPrototype)?;
    let map = rt.new_native(Some(proto), MapData(Table::new()));
    if args.get(0).is_nullish() {
        return Ok(map.into());
    }
    let (set, is_original) = adder(rt, map, (rt.names.set, "set"), map_set)?;
    let mut data = map.data::<MapData>().expect("just made");
    rt.iterate(args.get(0), |rt, item| {
        let Some(entry) = item.as_object() else {
            let what = rt.describe(item);
            return rt.throw_type(&format!("Iterator value {what} is not an entry object"));
        };
        let key = rt.get_index(entry, 0)?;
        let value = rt.get_index(entry, 1)?;
        if is_original {
            let grown = data.0.set(key, OrUndefined(value));
            note(rt, grown);
        } else {
            rt.call(set, map.into(), &[key, value])?;
        }
        Ok(())
    })?;
    Ok(map.into())
}

fn construct_set(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Set")?;
    let proto = rt.prototype_for(args.new_target, Intrinsic::SetPrototype)?;
    let set = rt.new_native(Some(proto), SetData(Table::new()));
    if args.get(0).is_nullish() {
        return Ok(set.into());
    }
    let (add, is_original) = adder(rt, set, (rt.names.add, "add"), set_add)?;
    let mut data = set.data::<SetData>().expect("just made");
    rt.iterate(args.get(0), |rt, value| {
        if is_original {
            let grown = data.0.set(value, ());
            note(rt, grown);
        } else {
            rt.call(add, set.into(), &[value])?;
        }
        Ok(())
    })?;
    Ok(set.into())
}

/// `Map.groupBy`
fn group_by(rt: &mut Runtime, args: &Args) -> Result {
    let (items, f) = (args.get(0), args.get(1));
    if items.is_nullish() {
        let what = rt.describe(items);
        return rt.throw_type(&format!("{what} is not iterable"));
    }
    if !is_callable(f) {
        return rt.throw_not_callable(f, None);
    }
    let proto = rt.intrinsic(Intrinsic::MapPrototype);
    let map = rt.new_native(Some(proto), MapData(Table::new()));
    let mut data = map.data::<MapData>().expect("just made");
    let f = Caller::new(f);
    let mut k = 0usize;
    rt.iterate(items, |rt, value| {
        let key = f.call(rt, Value::UNDEFINED, [value, k.into()])?;
        k += 1;
        // Nothing else can see the groups yet.
        let group = match data.0.get(key) {
            Some(OrUndefined(group)) => group.as_object().expect("a group"),
            None => {
                let group = rt.new_array();
                let grown = data.0.set(key, OrUndefined(group.into()));
                note(rt, grown);
                group
            }
        };
        rt.push_element(group, value);
        group.set_array_length(group.elements().len() as u32);
        Ok(())
    })?;
    Ok(map.into())
}

// --- Map.prototype ---------------------------------------------------------------------------

fn map_get(rt: &mut Runtime, args: &Args) -> Result {
    let map = this_map(rt, args, "get")?;
    Ok(map.0.get(args.get(0)).unwrap_or_default().0)
}
fn map_set(rt: &mut Runtime, args: &Args) -> Result {
    let mut map = this_map(rt, args, "set")?;
    let grown = map.0.set(args.get(0), OrUndefined(args.get(1)));
    note(rt, grown);
    Ok(args.this)
}
fn map_has(rt: &mut Runtime, args: &Args) -> Result {
    let map = this_map(rt, args, "has")?;
    Ok(map.0.has(args.get(0)).into())
}
fn map_delete(rt: &mut Runtime, args: &Args) -> Result {
    let mut map = this_map(rt, args, "delete")?;
    Ok(map.0.remove(args.get(0)).into())
}
fn map_clear(rt: &mut Runtime, args: &Args) -> Result {
    this_map(rt, args, "clear")?.0.clear();
    Ok(Value::UNDEFINED)
}
fn map_size(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_map(rt, args, "size")?.0.len().into())
}

fn map_for_each(rt: &mut Runtime, args: &Args) -> Result {
    let map = this_map(rt, args, "forEach")?;
    if !is_callable(args.get(0)) {
        return rt.throw_not_callable(args.get(0), None);
    }
    let f = Caller::new(args.get(0));
    let mut cursor = Cursor::new(&map.0);
    if rt.has_jit() {
        // Compiled callbacks are called one by one.
        while let Some((key, OrUndefined(value))) = cursor.next(&map.0) {
            f.call(rt, args.get(1), [value, key, args.this])?;
        }
        return Ok(Value::UNDEFINED);
    }
    f.each(rt, args.get(1), |_, _| {
        let next = cursor.next(&map.0);
        Ok(next.map(|(key, OrUndefined(value))| [value, key, args.this]))
    })?;
    Ok(Value::UNDEFINED)
}

fn map_get_or_insert(rt: &mut Runtime, args: &Args) -> Result {
    let mut map = this_map(rt, args, "getOrInsert")?;
    if let Some(OrUndefined(value)) = map.0.get(args.get(0)) {
        return Ok(value);
    }
    let grown = map.0.add(normalize(args.get(0)), OrUndefined(args.get(1)));
    note(rt, grown);
    Ok(args.get(1))
}

fn map_get_or_insert_computed(rt: &mut Runtime, args: &Args) -> Result {
    let mut map = this_map(rt, args, "getOrInsertComputed")?;
    if !is_callable(args.get(1)) {
        return rt.throw_not_callable(args.get(1), None);
    }
    let key = normalize(args.get(0));
    if let Some(OrUndefined(value)) = map.0.get(key) {
        return Ok(value);
    }
    let value = rt.call(args.get(1), Value::UNDEFINED, &[key])?;
    // The function may have added the key itself.
    let grown = map.0.set(key, OrUndefined(value));
    note(rt, grown);
    Ok(value)
}

// --- Set.prototype -----------------------------------------------------------------------------

fn set_has(rt: &mut Runtime, args: &Args) -> Result {
    let set = this_set(rt, args, "has")?;
    Ok(set.0.has(args.get(0)).into())
}
fn set_add(rt: &mut Runtime, args: &Args) -> Result {
    let mut set = this_set(rt, args, "add")?;
    let grown = set.0.set(args.get(0), ());
    note(rt, grown);
    Ok(args.this)
}
fn set_delete(rt: &mut Runtime, args: &Args) -> Result {
    let mut set = this_set(rt, args, "delete")?;
    Ok(set.0.remove(args.get(0)).into())
}
fn set_clear(rt: &mut Runtime, args: &Args) -> Result {
    this_set(rt, args, "clear")?.0.clear();
    Ok(Value::UNDEFINED)
}
fn set_size(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_set(rt, args, "size")?.0.len().into())
}
fn set_for_each(rt: &mut Runtime, args: &Args) -> Result {
    let set = this_set(rt, args, "forEach")?;
    if !is_callable(args.get(0)) {
        return rt.throw_not_callable(args.get(0), None);
    }
    let f = Caller::new(args.get(0));
    let mut cursor = Cursor::new(&set.0);
    if rt.has_jit() {
        while let Some((value, ())) = cursor.next(&set.0) {
            f.call(rt, args.get(1), [value, value, args.this])?;
        }
        return Ok(Value::UNDEFINED);
    }
    f.each(rt, args.get(1), |_, _| {
        let next = cursor.next(&set.0);
        Ok(next.map(|(value, ())| [value, value, args.this]))
    })?;
    Ok(Value::UNDEFINED)
}

// --- Iterators ------------------------------------------------------------------------------------

const KEYS: i32 = 0;
const VALUES: i32 = 1;
const ENTRIES: i32 = 2;

#[repr(transparent)]
struct MapIterator(CollectionIterator);
#[repr(transparent)]
struct SetIterator(CollectionIterator);
#[repr(C)]
struct CollectionIterator {
    /// The map or set; undefined once the iterator is done.
    target: Value,
    cursor: Cursor,
    kind: i32,
}
impl NativeData for MapIterator {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.target);
    }
}
impl NativeData for SetIterator {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.target);
    }
}

fn map_iterator(rt: &mut Runtime, args: &Args) -> Result {
    let map = this_map(
        rt,
        args,
        ["keys", "values", "entries"][args.magic() as usize],
    )?;
    let cursor = Cursor::new(&map.0);
    let proto = rt.intrinsic(Intrinsic::MapIteratorPrototype);
    let data = CollectionIterator {
        target: args.this,
        cursor,
        kind: args.magic(),
    };
    Ok(rt.new_native(Some(proto), MapIterator(data)).into())
}
fn set_iterator(rt: &mut Runtime, args: &Args) -> Result {
    let set = this_set(
        rt,
        args,
        ["keys", "values", "entries"][args.magic() as usize],
    )?;
    let cursor = Cursor::new(&set.0);
    let proto = rt.intrinsic(Intrinsic::SetIteratorPrototype);
    let data = CollectionIterator {
        target: args.this,
        cursor,
        kind: args.magic(),
    };
    Ok(rt.new_native(Some(proto), SetIterator(data)).into())
}

#[inline]
fn advance_map(rt: &mut Runtime, data: &mut CollectionIterator) -> Option<Value> {
    let map = data.target.as_object().and_then(Object::data::<MapData>)?;
    let Some((key, OrUndefined(value))) = data.cursor.next(&map.0) else {
        data.target = Value::UNDEFINED;
        return None;
    };
    Some(match data.kind {
        KEYS => key,
        VALUES => value,
        _ => rt.new_array_from(&[key, value]).into(),
    })
}
#[inline]
fn advance_set(rt: &mut Runtime, data: &mut CollectionIterator) -> Option<Value> {
    let set = data.target.as_object().and_then(Object::data::<SetData>)?;
    let Some((value, ())) = data.cursor.next(&set.0) else {
        data.target = Value::UNDEFINED;
        return None;
    };
    Some(if data.kind == ENTRIES {
        rt.new_array_from(&[value, value]).into()
    } else {
        value
    })
}

/// Moves a map iterator on, for `for`-`of` and the like. The outer `None`
/// means it is something else.
pub(crate) fn step_map(rt: &mut Runtime, iterator: Object) -> Option<Result<Option<Value>>> {
    iterator
        .data::<MapIterator>()
        .map(|mut data| Ok(advance_map(rt, &mut data.0)))
}
pub(crate) fn step_set(rt: &mut Runtime, iterator: Object) -> Option<Result<Option<Value>>> {
    iterator
        .data::<SetIterator>()
        .map(|mut data| Ok(advance_set(rt, &mut data.0)))
}

/// Moves a map's iterator on that gives entries or, without `pairs`, single
/// values, which then are in the first place. The outer `None` means that it is
/// no such iterator, and nothing was done.
#[inline(always)]
pub(crate) fn step_map_parts(iterator: Object, pairs: bool) -> Option<Option<[Value; 2]>> {
    let mut data = iterator.data::<MapIterator>()?;
    let data = &mut data.0;
    if (data.kind == ENTRIES) != pairs {
        return None;
    }
    let Some(map) = data.target.as_object().and_then(Object::data::<MapData>) else {
        return Some(None);
    };
    let Some((key, OrUndefined(value))) = data.cursor.next(&map.0) else {
        data.target = Value::UNDEFINED;
        return Some(None);
    };
    let first = if data.kind == VALUES { value } else { key };
    Some(Some([first, value]))
}
/// The same for a set.
#[inline(always)]
pub(crate) fn step_set_parts(iterator: Object, pairs: bool) -> Option<Option<[Value; 2]>> {
    let mut data = iterator.data::<SetIterator>()?;
    let data = &mut data.0;
    if (data.kind == ENTRIES) != pairs {
        return None;
    }
    let Some(set) = data.target.as_object().and_then(Object::data::<SetData>) else {
        return Some(None);
    };
    let Some((value, ())) = data.cursor.next(&set.0) else {
        data.target = Value::UNDEFINED;
        return Some(None);
    };
    Some(Some([value, value]))
}

/// Where things are that stepping an iterator needs, for machine code.
pub mod layout {
    use super::*;
    use crate::object::{NATIVE_DATA, NATIVE_OPS, ops_of};
    use std::mem::offset_of;
    /// From the iterator: what tells its type, the map or set, the kind.
    pub const OPS: usize = NATIVE_OPS;
    pub const TARGET: usize = NATIVE_DATA + offset_of!(CollectionIterator, target);
    pub const KIND: usize = NATIVE_DATA + offset_of!(CollectionIterator, kind);
    const CURSOR: usize = NATIVE_DATA + offset_of!(CollectionIterator, cursor);
    pub const AT: usize = CURSOR + table::layout::CURSOR_AT;
    pub const SERIAL: usize = CURSOR + table::layout::CURSOR_SERIAL;
    pub const EPOCH: usize = CURSOR + table::layout::CURSOR_EPOCH;
    /// From the map or set.
    pub const TABLE_DATA: usize = NATIVE_DATA + table::layout::DATA;
    pub const TABLE_COUNT: usize = NATIVE_DATA + table::layout::COUNT;
    pub const TABLE_FIRST: usize = NATIVE_DATA + table::layout::FIRST;
    pub const TABLE_EPOCH: usize = NATIVE_DATA + table::layout::EPOCH;
    pub const SERIAL_IN_MAP: usize = table::layout::SERIAL_IN_MAP;
    pub const SERIAL_IN_SET: usize = table::layout::SERIAL_IN_SET;
    pub const MAP_ENTRY: usize = size_of::<table::Entry<OrUndefined>>();
    pub const SET_ENTRY: usize = size_of::<table::Entry<()>>();
    pub const ENTRIES: i32 = super::ENTRIES;
    pub const VALUES: i32 = super::VALUES;
    /// What the words at `OPS` are for iterators of maps and of sets.
    pub fn ops() -> [usize; 2] {
        [ops_of::<MapIterator>(), ops_of::<SetIterator>()]
    }
}

/// Which function of these compiled code knows.
pub(crate) fn identify(f: crate::function::NativeFn) -> Option<crate::native::Builtin> {
    use crate::native::Builtin;
    let known: [(crate::function::NativeFn, Builtin); 5] = [
        (map_get, Builtin::MapGet),
        (map_has, Builtin::MapHas),
        (map_set, Builtin::MapSet),
        (set_has, Builtin::SetHas),
        (set_add, Builtin::SetAdd),
    ];
    known
        .into_iter()
        .find(|k| std::ptr::fn_addr_eq(f, k.0))
        .map(|k| k.1)
}

/// `map.get(key)`, or empty if this is no map.
pub(crate) fn get_of(map: Value, key: Value) -> Value {
    match map.as_object().and_then(Object::data::<MapData>) {
        Some(map) => map.0.get(key).unwrap_or_default().0,
        None => Value::EMPTY,
    }
}
/// Whether a map or, if `in_set`, a set has a key. `None` for something else.
pub(crate) fn has_in(o: Value, key: Value, in_set: bool) -> Option<bool> {
    let o = o.as_object()?;
    if in_set {
        return Some(o.data::<SetData>()?.0.has(key));
    }
    Some(o.data::<MapData>()?.0.has(key))
}
/// `map.set(key, value)`. Answers whether this is a map.
pub(crate) fn set_in(rt: &mut Runtime, map: Value, key: Value, value: Value) -> bool {
    let Some(mut map) = map.as_object().and_then(Object::data::<MapData>) else {
        return false;
    };
    let grown = map.0.set(key, OrUndefined(value));
    note(rt, grown);
    true
}
/// `set.add(value)`. Answers whether this is a set.
pub(crate) fn add_to(rt: &mut Runtime, set: Value, value: Value) -> bool {
    let Some(mut set) = set.as_object().and_then(Object::data::<SetData>) else {
        return false;
    };
    let grown = set.0.set(value, ());
    note(rt, grown);
    true
}

fn map_iterator_next(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut data) = args.this.as_object().and_then(Object::data::<MapIterator>) else {
        return incompatible(rt, args, "Map Iterator.prototype.next");
    };
    let value = advance_map(rt, &mut data.0);
    Ok(rt
        .iter_result(value.unwrap_or(Value::UNDEFINED), value.is_none())
        .into())
}
fn set_iterator_next(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut data) = args.this.as_object().and_then(Object::data::<SetIterator>) else {
        return incompatible(rt, args, "Set Iterator.prototype.next");
    };
    let value = advance_set(rt, &mut data.0);
    Ok(rt
        .iter_result(value.unwrap_or(Value::UNDEFINED), value.is_none())
        .into())
}

/// `Kind::Map` or `Kind::Set` for an iterator of one.
pub fn iterated_kind(iterator: Object) -> Option<Kind> {
    if iterator.data::<MapIterator>().is_some() {
        return Some(Kind::Map);
    }
    iterator.data::<SetIterator>().map(|_| Kind::Set)
}

/// What an iterator of a map or set has yet to visit, for whoever shows it:
/// single values, or keys and values in turn if the second result says so.
pub fn remaining(rt: &mut Runtime, iterator: Object) -> Option<(List, bool)> {
    let mut out = List::new(rt);
    if let Some(data) = iterator.data::<MapIterator>() {
        let mut cursor = data.0.cursor;
        let map = data.0.target.as_object().and_then(Object::data::<MapData>);
        while let Some((key, OrUndefined(value))) = map.and_then(|m| cursor.next(&m.0)) {
            if data.0.kind != VALUES {
                out.push(rt, key);
            }
            if data.0.kind != KEYS {
                out.push(rt, value);
            }
        }
        return Some((out, data.0.kind == ENTRIES));
    }
    let data = iterator.data::<SetIterator>()?;
    let mut cursor = data.0.cursor;
    let set = data.0.target.as_object().and_then(Object::data::<SetData>);
    while let Some((key, ())) = set.and_then(|s| cursor.next(&s.0)) {
        out.push(rt, key);
        if data.0.kind == ENTRIES {
            out.push(rt, key);
        }
    }
    Some((out, data.0.kind == ENTRIES))
}

pub(crate) fn new_map(rt: &mut Runtime) -> Object {
    let proto = rt.intrinsic(Intrinsic::MapPrototype);
    rt.new_native(Some(proto), MapData(Table::new()))
}
pub(crate) fn new_set(rt: &mut Runtime) -> Object {
    let proto = rt.intrinsic(Intrinsic::SetPrototype);
    rt.new_native(Some(proto), SetData(Table::new()))
}
/// Adds to a map or, without a value, to a set. Ignores other objects.
pub(crate) fn insert(rt: &mut Runtime, o: Object, key: Value, value: Option<Value>) {
    let grown = if let Some(mut map) = o.data::<MapData>() {
        map.0
            .set(key, OrUndefined(value.unwrap_or(Value::UNDEFINED)))
    } else if let Some(mut set) = o.data::<SetData>() {
        set.0.set(key, ())
    } else {
        0
    };
    note(rt, grown);
}

/// The keys of a set, or keys and values of a map, for whoever shows or
/// copies them.
pub fn contents(rt: &mut Runtime, o: Object) -> Option<List> {
    let mut out = List::new(rt);
    if let Some(map) = o.data::<MapData>() {
        for entry in map.0.iter() {
            out.push(rt, entry.key);
            out.push(rt, entry.value.0);
        }
    } else {
        o.data::<SetData>()?
            .0
            .iter()
            .for_each(|entry| out.push(rt, entry.key));
    }
    Some(out)
}
