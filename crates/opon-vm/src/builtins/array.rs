//! `Array`, `%Array.prototype%` and array iterators.
//!
//! Every method has the specification's general algorithm, which works on any
//! object, and most have a fast path in front of it for dense arrays. Fast
//! paths rely on two facts: an array's dense elements are plain data
//! properties, and a hole reads as undefined unless `rt.indexed_prototypes`.

pub(crate) mod callback;
pub(crate) mod copy;
mod from_async;
pub(crate) mod iter;
mod mutate;
pub(crate) mod search;
pub(crate) mod sort;

pub(crate) use iter::{step, step_parts};

use crate::caller::Caller;
use crate::cell::{Kind, flag};
use crate::function::{Args, is_callable, is_constructor};
use crate::object::{MAX_ELEMENTS, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::{Sort, attr};
use crate::symbol::PropertyKey;
use crate::value::Value;

/// 2^53 - 1
pub(crate) const MAX_LENGTH: u64 = (1 << 53) - 1;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 1] = {
    use crate::simple::Simple;
    [(is_array, Simple::Any)]
};

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.intrinsic(Intrinsic::ArrayPrototype);
    rt.expect_properties(proto, 41);
    let which = Intrinsic::ArrayConstructor;
    let ctor = rt.new_builtin_class(which, "Array", 1, construct, proto, 5);
    rt.define_methods(
        ctor,
        &[
            ("from", 1, from),
            ("fromAsync", 1, from_async::from_async),
            ("isArray", 1, is_array),
            ("of", 0, of),
        ],
    );
    let species = PropertyKey::symbol(rt.symbols.species);
    rt.define_accessor(ctor, species, Some(super::species_getter), None, 0);
    mutate::init(rt, proto);
    copy::init(rt, proto);
    callback::init(rt, proto);
    search::init(rt, proto);
    sort::init(rt, proto);
    iter::init(rt, proto);
    init_unscopables(rt, proto);
}

fn init_unscopables(rt: &mut Runtime, proto: Object) {
    let list = rt.new_object_with_proto(None);
    rt.expect_properties(list, 16);
    let names = "at copyWithin entries fill find findIndex findLast findLastIndex flat flatMap \
                 includes keys toReversed toSorted toSpliced values";
    for name in names.split_whitespace() {
        rt.define_builtin(list, name, Value::TRUE, attr::ALL);
    }
    let key = PropertyKey::symbol(rt.symbols.unscopables);
    rt.put_own(proto, key, list.into(), attr::CONFIGURABLE);
}

// --- Helpers for all of `array` ---------------------------------------------------

/// `ToObject(this value)`
fn this_object(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    match args.this.as_object() {
        Some(o) => Ok(o),
        None if args.this.is_nullish() => rt.throw_type(&format!(
            "Array.prototype.{method} called on null or undefined"
        )),
        None => rt.to_object(args.this),
    }
}

/// The callback argument of a method.
fn callback(rt: &mut Runtime, value: Value) -> Result<Value> {
    if is_callable(value) {
        Ok(value)
    } else {
        rt.throw_not_callable(value, None)
    }
}

/// A length or index as a value.
#[inline(always)]
fn number(n: u64) -> Value {
    if n <= i32::MAX as u64 {
        Value::int(n as i32)
    } else {
        Value::double(n as f64)
    }
}

/// The element at `k` if finding it takes no more than looking.
#[inline(always)]
fn dense_get(o: Object, k: u64) -> Option<Value> {
    if k < u32::MAX as u64 && (o.is_array_kind() || !o.has_flag(flag::EXOTIC)) {
        o.dense(k as u32)
    } else {
        None
    }
}

/// `HasProperty` and then `Get`: `None` for a hole.
#[inline(always)]
fn get_present(rt: &mut Runtime, o: Object, k: u64) -> Result<Option<Value>> {
    if let Some(value) = dense_get(o, k) {
        return Ok(Some(value));
    }
    get_present_slow(rt, o, k)
}
fn get_present_slow(rt: &mut Runtime, o: Object, k: u64) -> Result<Option<Value>> {
    if o.is_array_kind() && !o.is_sparse() && !rt.indexed_prototypes {
        return Ok(None);
    }
    // Array-like objects can claim any length.
    rt.tick()?;
    let key = rt.index_key(k);
    if rt.has_property(o, key)? {
        rt.get(o, key).map(Some)
    } else {
        Ok(None)
    }
}

/// `Get(o, k)`
#[inline]
fn get(rt: &mut Runtime, o: Object, k: u64) -> Result {
    match dense_get(o, k) {
        Some(value) => Ok(value),
        None => {
            rt.tick()?;
            if let Ok(i) = u32::try_from(k)
                && i != u32::MAX
                && let Some(value) = rt.own_element(o, i)
            {
                return Ok(value);
            }
            rt.get_index(o, k)
        }
    }
}

/// Where to look next for a property at or after `k`, which was a hole: a
/// sparse array can be almost nothing but holes.
fn skip_holes(rt: &Runtime, o: Object, k: u64, length: u64) -> u64 {
    if !o.is_array_kind() || rt.indexed_prototypes {
        return k;
    }
    let Some(map) = o.sparse() else {
        return if k >= o.elements().len() as u64 {
            length
        } else {
            k
        };
    };
    let next = u32::try_from(k).ok().and_then(|k| map.next_from(k));
    next.map_or(length, |i| (i as u64).min(length))
}
/// The same, going down: the result is one past the next index to look at.
fn skip_holes_down(rt: &Runtime, o: Object, end: u64) -> u64 {
    if !o.is_array_kind() || rt.indexed_prototypes {
        return end;
    }
    let Some(map) = o.sparse() else {
        return end.min(o.elements().len() as u64);
    };
    map.last_before(end).map_or(0, |i| i as u64 + 1)
}

/// A dense array where holes are undefined and every element may be read
/// straight from `elements`, which end where trailing holes begin.
#[inline(always)]
fn is_dense(rt: &Runtime, o: Object) -> bool {
    o.is_array_kind() && !o.is_sparse() && !rt.indexed_prototypes
}

/// An array whose elements and length may be changed in place, within
/// `MAX_ELEMENTS`.
#[inline(always)]
fn is_plain_mutable(rt: &Runtime, o: Object) -> bool {
    const FROZEN: u16 = flag::NON_EXTENSIBLE | flag::ELEMENTS_READONLY | flag::LENGTH_READONLY;
    is_dense(rt, o) && o.flags() & FROZEN == 0
}

/// As `is_plain_mutable`, and no trailing holes: `elements` are all there is.
#[inline(always)]
fn is_packed_mutable(rt: &Runtime, o: Object) -> bool {
    is_plain_mutable(rt, o) && o.elements().len() == o.array_length() as usize
}

/// `Set(o, "length", length, true)`
fn set_length(rt: &mut Runtime, o: Object, length: u64) -> Result<()> {
    if o.is_array_kind()
        && !o.is_sparse()
        && o.flags() & (flag::LENGTH_READONLY | flag::ELEMENTS_READONLY) == 0
        && let Ok(length) = u32::try_from(length)
    {
        o.truncate_dense(length as usize);
        o.set_array_length(length);
        return Ok(());
    }
    rt.set(o, rt.names.length, number(length))
}

/// `CreateDataPropertyOrThrow(a, k, value)`, quick when `a` is being filled
/// from its start.
#[inline]
fn create(rt: &mut Runtime, a: Object, k: u64, value: Value) -> Result<()> {
    if a.is_array_kind()
        && k == a.elements().len() as u64
        && k < MAX_ELEMENTS as u64
        && !a.is_sparse()
        && a.flags() & (flag::NON_EXTENSIBLE | flag::ELEMENTS_READONLY | flag::LENGTH_READONLY) == 0
    {
        rt.push_element(a, value);
        if k >= a.array_length() as u64 {
            a.set_array_length(k as u32 + 1);
        }
        return Ok(());
    }
    let key = rt.index_key(k);
    rt.create_data(a, key, value)
}

/// `ArrayCreate(length)`
pub(crate) fn array_create(rt: &mut Runtime, length: u64, proto: Option<Object>) -> Result<Object> {
    let Ok(length) = u32::try_from(length) else {
        return rt.throw_range("Invalid array length");
    };
    let shape = match proto {
        Some(proto) => rt.root_shape_of(Sort::of(Kind::Array), Some(proto), 0),
        None => rt.realm.array_shape,
    };
    let a = rt.new_array_with_shape(shape);
    a.set_array_length(length);
    Ok(a)
}

/// Whether `ArraySpeciesCreate(o)` would make an ordinary array, without
/// running user code.
pub(crate) fn has_default_species(rt: &Runtime, o: Object) -> bool {
    o.shape_id() == rt.realm.array_shape.id() && makes_default_arrays(rt)
}
/// The part of `has_default_species` that is about `%Array%`.
pub(crate) fn makes_default_arrays(rt: &Runtime) -> bool {
    let (Some(ctor), Some(proto)) = (
        rt.realm.try_get(Intrinsic::ArrayConstructor),
        rt.realm.try_get(Intrinsic::ArrayPrototype),
    ) else {
        return false;
    };
    // Shapes say where the two properties are, but not what they hold.
    let known = rt.default_arrays.get();
    if known.shapes == [proto.shape_id(), ctor.shape_id()] {
        let [constructor, species] = known.slots;
        return proto.slot(proto.shape(rt), constructor) == ctor.into()
            && ctor.slot(ctor.shape(rt), species) == known.species;
    }
    looks_default(rt, ctor, proto)
}
#[cold]
fn looks_default(rt: &Runtime, ctor: Object, proto: Object) -> bool {
    let plain = |o: Object, key| {
        let shape = o.shape(rt);
        shape
            .lookup(key)
            .map(|(slot, attrs)| (o.slot(shape, slot), attrs, slot))
    };
    let Some((value, attrs, constructor)) = plain(proto, rt.names.constructor) else {
        return false;
    };
    if value != ctor.into() || attrs & attr::ACCESSOR != 0 {
        return false;
    }
    match plain(ctor, PropertyKey::symbol(rt.symbols.species)) {
        Some((slot, attrs, species)) if attrs & attr::ACCESSOR != 0 => {
            // SAFETY: the attribute says what the slot holds.
            let getter = unsafe { crate::object::Accessor::from_slot(slot) }.get();
            let is_default = getter.as_object().is_some_and(|g| {
                g.kind() == Kind::NativeFunction
                    && crate::function::native(g).function as usize
                        == super::species_getter as *const () as usize
            });
            if is_default {
                rt.default_arrays.set(DefaultArrays {
                    shapes: [proto, ctor].map(|o| o.shape(rt).cache_id()),
                    slots: [constructor, species],
                    species: slot,
                });
            }
            is_default
        }
        _ => false,
    }
}

/// Where `%Array.prototype%.constructor` and `%Array%[Symbol.species]` were
/// found as they were made. Forgotten by every collection, as the ids of shapes
/// are used again.
#[derive(Clone, Copy)]
pub(crate) struct DefaultArrays {
    /// Of the prototype and the constructor: 0 is no shape of theirs.
    shapes: [u32; 2],
    slots: [usize; 2],
    /// The accessor.
    species: Value,
}
impl Default for DefaultArrays {
    fn default() -> DefaultArrays {
        DefaultArrays {
            shapes: [0; 2],
            slots: [0; 2],
            species: Value::EMPTY,
        }
    }
}

/// `ArraySpeciesCreate(o, length)`
fn species_create(rt: &mut Runtime, o: Object, length: u64) -> Result<Object> {
    if has_default_species(rt, o) || !rt.is_array(o.into())? {
        return array_create(rt, length, None);
    }
    let mut ctor = rt.get(o, rt.names.constructor)?;
    if is_constructor(ctor)
        && let Some(f) = ctor.as_object()
    {
        // Another realm's `Array` counts as this one's.
        let realm = rt.function_realm(f)?;
        if realm != rt.realm && realm.try_get(Intrinsic::ArrayConstructor) == Some(f) {
            ctor = Value::UNDEFINED;
        }
    }
    if let Some(f) = ctor.as_object() {
        ctor = rt.get(f, PropertyKey::symbol(rt.symbols.species))?;
        if ctor.is_null() {
            ctor = Value::UNDEFINED;
        }
    }
    if ctor.is_undefined() {
        return array_create(rt, length, None);
    }
    if !is_constructor(ctor) {
        return rt.throw_type("object.constructor[Symbol.species] is not a constructor");
    }
    let a = rt.construct(ctor, &[number(length)], ctor)?;
    Ok(a.as_object().expect("constructors return objects"))
}

/// `Construct(c, args)` when `c` is a constructor, or a new array.
fn construct_or_array(rt: &mut Runtime, c: Value, length: Option<u64>) -> Result<Object> {
    if c == rt.intrinsic(Intrinsic::ArrayConstructor).into() {
        return array_create(rt, length.unwrap_or(0), None);
    }
    if is_constructor(c) {
        let length = length.map(number);
        let a = rt.construct(c, length.as_slice(), c)?;
        return Ok(a.as_object().expect("constructors return objects"));
    }
    array_create(rt, length.unwrap_or(0), None)
}

// --- The constructor ----------------------------------------------------------------

/// `Array(...)`
fn construct(rt: &mut Runtime, args: &Args) -> Result {
    let is_plain = args.new_target.is_undefined() || args.new_target == args.callee.into();
    let proto = if is_plain {
        None
    } else {
        Some(rt.prototype_for(args.new_target, Intrinsic::ArrayPrototype)?)
    };
    let a = array_create(rt, 0, proto)?;
    if let [length] = args.list
        && length.is_number()
    {
        let n = length.as_number();
        if n < 0.0 || n > u32::MAX as f64 || n.fract() != 0.0 || n.is_nan() {
            return rt.throw_range("Invalid array length");
        }
        a.set_array_length(n as u32);
        // What is asked for is usually filled, but do not trust large numbers.
        if n <= 1024.0 {
            rt.reserve_elements(a, n as usize);
        }
        return Ok(a.into());
    }
    rt.reserve_elements(a, args.len());
    for &value in args.list {
        rt.push_element(a, value);
    }
    a.set_array_length(args.len() as u32);
    Ok(a.into())
}

fn is_array(rt: &mut Runtime, args: &Args) -> Result {
    Ok(rt.is_array(args.get(0))?.into())
}

fn of(rt: &mut Runtime, args: &Args) -> Result {
    let a = construct_or_array(rt, args.this, Some(args.len() as u64))?;
    for (k, &value) in args.list.iter().enumerate() {
        create(rt, a, k as u64, value)?;
    }
    set_length(rt, a, args.len() as u64)?;
    Ok(a.into())
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let (items, map, this_arg) = (args.get(0), args.get(1), args.get(2));
    let mut mapper = None;
    if !map.is_undefined() {
        mapper = Some(Caller::new(callback(rt, map)?));
    }
    let apply = |rt: &mut Runtime, value, k: u64| match &mapper {
        Some(f) => f.call(rt, this_arg, [value, number(k)]),
        None => Ok(value),
    };
    if let Some(source) = rt.is_plain_array(items)
        && mapper.is_none()
        && args.this == rt.intrinsic(Intrinsic::ArrayConstructor).into()
        && is_dense(rt, source)
        // Many holes at the end take memory, which the long way watches.
        && source.array_length() as usize <= source.elements().len() + 1024
    {
        // Nothing can run in between, so this is a copy without holes.
        let (elements, length) = (source.elements(), source.array_length() as usize);
        rt.work(length)?;
        let a = rt.new_array_from(elements);
        rt.reserve_elements(a, length);
        rt.push_repeated(a, Value::UNDEFINED, length.saturating_sub(elements.len()));
        let copied = a.elements_mut().iter_mut();
        copied
            .filter(|v| v.is_empty())
            .for_each(|v| *v = Value::UNDEFINED);
        a.set_array_length(length as u32);
        return Ok(a.into());
    }
    if rt.is_plain_array(items).is_some() {
        // As below, but there is no iterator to close.
        let a = construct_or_array(rt, args.this, None)?;
        let mut k = 0;
        rt.iterate(items, |rt, value| {
            let value = apply(rt, value, k)?;
            create(rt, a, k, value)?;
            k += 1;
            Ok(())
        })?;
        set_length(rt, a, k)?;
        return Ok(a.into());
    }
    let iterator = PropertyKey::symbol(rt.symbols.iterator);
    let using = if items.is_nullish() {
        let what = rt.describe(items);
        return rt.throw_type(&format!("{what} is not iterable"));
    } else {
        rt.get_method(items, iterator)?
    };
    if let Some(method) = using {
        let a = construct_or_array(rt, args.this, None)?;
        let record = rt.iterator_from_method(items, method)?;
        let mut k = 0;
        // The values of maps, sets and the like go straight into an array that
        // nobody else has seen, as long as nothing else can run.
        if mapper.is_none()
            && is_packed_mutable(rt, a)
            && args.this == rt.intrinsic(Intrinsic::ArrayConstructor).into()
            && let Some(stepper) = rt.stepper(record.next)
        {
            let mut finished = false;
            while let Some(step) = rt.step_parts(stepper, record.iterator.into(), false) {
                rt.tick()?;
                let Some([value, _]) = step else {
                    finished = true;
                    break;
                };
                rt.push_element(a, value);
                k += 1;
            }
            a.set_array_length(k as u32);
            if finished {
                return Ok(a.into());
            }
        }
        while let Some(value) = record.step(rt)? {
            let result = apply(rt, value, k).and_then(|value| create(rt, a, k, value));
            record.close_with(rt, result)?;
            k += 1;
        }
        set_length(rt, a, k)?;
        return Ok(a.into());
    }
    let items = rt.to_object(items)?;
    let length = rt.length_of(items)?;
    let a = construct_or_array(rt, args.this, Some(length))?;
    for k in 0..length {
        let value = get(rt, items, k)?;
        let value = apply(rt, value, k)?;
        create(rt, a, k, value)?;
    }
    set_length(rt, a, length)?;
    Ok(a.into())
}

pub(crate) use mutate::identify;
