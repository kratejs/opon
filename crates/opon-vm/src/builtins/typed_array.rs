//! `%TypedArray%`, its twelve constructors, and the prototype's accessors and
//! callback methods. Methods that move elements in bulk are in
//! `typed_array_bulk`.

use super::array::iter::ArrayIterKind;
use super::array_buffer::{own_prototype, throw_detached, throw_immutable, to_length_index};
use super::typed_array_bulk as bulk;
use crate::caller::Caller;
use crate::cell::Kind;
use crate::convert::to_boolean;
use crate::function::{Args, NativeFn, is_callable, is_constructor};
use crate::object::Object;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::typed_array::{
    Element, buffer_bytes, element_ptr, is_buffer, is_immutable, is_resizable, length, view,
};
use crate::value::Value;

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(
        Intrinsic::TypedArrayPrototype,
        Intrinsic::ObjectPrototype,
        39,
    );
    let which = Intrinsic::TypedArrayConstructor;
    let base = rt.new_builtin_class(which, "TypedArray", 0, abstract_constructor, proto, 3);
    rt.define_methods(base, &[("from", 1, from), ("of", 0, of)]);
    rt.define_species(base);

    rt.define_getter(proto, "buffer", buffer);
    rt.define_getter(proto, "byteLength", byte_length);
    rt.define_getter(proto, "byteOffset", byte_offset);
    rt.define_getter(proto, "length", length_getter);
    let key = rt.names.length;
    let getter = rt
        .ordinary_own_property(proto, key)
        .and_then(|p| p.accessor());
    let getter = getter
        .and_then(|a| a.get().as_object())
        .expect("just defined");
    rt.realm.set(Intrinsic::TypedArrayLength, getter);
    let tag = PropertyKey::symbol(rt.symbols.to_string_tag);
    rt.define_accessor(proto, tag, Some(to_string_tag), None, 0);
    rt.define_methods(
        proto,
        &[
            ("at", 1, at),
            ("copyWithin", 2, bulk::copy_within),
            ("every", 1, every),
            ("fill", 1, bulk::fill),
            ("filter", 1, filter),
            ("forEach", 1, for_each),
            ("includes", 1, bulk::includes),
            ("indexOf", 1, bulk::index_of),
            ("join", 1, bulk::join),
            ("lastIndexOf", 1, bulk::last_index_of),
            ("map", 1, map),
            ("reverse", 0, bulk::reverse),
            ("set", 1, bulk::set),
            ("slice", 2, bulk::slice),
            ("some", 1, some),
            ("sort", 1, bulk::sort),
            ("subarray", 2, subarray),
            ("toLocaleString", 0, to_locale_string),
            ("toReversed", 0, bulk::to_reversed),
            ("toSorted", 1, bulk::to_sorted),
            ("with", 2, bulk::with),
        ],
    );
    for (name, f, magic) in [
        ("find", find as NativeFn, 0),
        ("findIndex", find, FIND_INDEX),
        ("findLast", find, FROM_END),
        ("findLastIndex", find, FIND_INDEX | FROM_END),
        ("reduce", reduce, 0),
        ("reduceRight", reduce, FROM_END),
    ] {
        rt.define_method_fn(proto, name, 1, f, magic);
    }
    for (name, kind) in [("entries", 2), ("keys", 0), ("values", 1)] {
        let f = rt.define_method_fn(proto, name, 0, iterator, kind);
        if name == "values" {
            let key = PropertyKey::symbol(rt.symbols.iterator);
            rt.put_own(proto, key, f.into(), attr::HIDDEN);
        }
    }
    // The same function as `Array.prototype.toString`.
    let to_string = rt.intrinsic(Intrinsic::ArrayToString);
    rt.put_own(proto, rt.names.to_string, to_string.into(), attr::HIDDEN);
}

/// Makes the class for one type of element.
pub(crate) fn init_element(rt: &mut Runtime, element: Element) {
    let proto = rt.new_prototype(element.prototype(), Intrinsic::TypedArrayPrototype, 2);
    let which = element.constructor();
    let ctor = rt.new_builtin_class(which, element.name(), 3, construct, proto, 1);
    crate::function::set_magic(ctor, element as i32);
    let base = rt.intrinsic(Intrinsic::TypedArrayConstructor);
    rt.set_proto_unchecked(ctor, Some(base));
    let size = Value::int(element.size() as i32);
    rt.define_constant(ctor, "BYTES_PER_ELEMENT", size);
    rt.define_constant(proto, "BYTES_PER_ELEMENT", size);
    if element == Element::Uint8 {
        super::base64::init(rt);
    }
}

// ---------------------------------------------------------------------------
// Helpers

/// `ValidateTypedArray`: the array and its length. `writes` is for methods
/// that change it, which an immutable buffer forbids.
#[inline]
pub(super) fn validate(
    rt: &mut Runtime,
    value: Value,
    writes: bool,
    method: &str,
) -> Result<(Object, usize)> {
    let Some((o, view)) = value.as_object().and_then(|o| Some((o, view(o)?))) else {
        return rt.throw_type("this is not a typed array.");
    };
    if writes && is_immutable(view.buffer) {
        return throw_immutable(rt, &format!("%TypedArray%.prototype.{method}"));
    }
    match view.current_length() {
        Some(length) => Ok((o, length)),
        None => throw_out_of_bounds(rt, o, method),
    }
}

#[cold]
pub(super) fn throw_out_of_bounds<T>(rt: &mut Runtime, o: Object, method: &str) -> Result<T> {
    let method = format!("%TypedArray%.prototype.{method}");
    if view(o).is_some_and(|v| buffer_bytes(v.buffer).2) {
        return throw_detached(rt, &method);
    }
    rt.throw_type(&format!(
        "Cannot perform {method} on an out-of-bounds typed array"
    ))
}

pub(super) fn element_of(o: Object) -> Element {
    view(o).expect("a typed array").element
}

/// `Get(o, i)`: undefined if the array has shrunk.
#[inline(always)]
pub(super) fn get_at(rt: &mut Runtime, o: Object, i: usize) -> Value {
    match element_ptr(o, i) {
        // SAFETY: `element_ptr` checked the range.
        Some((ptr, element)) => unsafe { element.read(rt, ptr) },
        None => Value::UNDEFINED,
    }
}

/// `Set(o, i, value, true)` for a typed array that may be written.
#[inline(always)]
pub(super) fn set_at(rt: &mut Runtime, o: Object, i: usize, value: Value) -> Result<()> {
    let value = rt.to_element(element_of(o), value)?;
    if let Some((ptr, element)) = element_ptr(o, i) {
        // SAFETY: `element_ptr` checked the range.
        unsafe { element.write(ptr, value) };
    }
    Ok(())
}

#[cold]
pub(super) fn throw_content_type<T>(rt: &mut Runtime) -> Result<T> {
    rt.throw_type("Cannot mix BigInt and other types, use explicit conversions")
}

/// `TypedArrayCreateFromCtor` with a length.
fn create_with_length(
    rt: &mut Runtime,
    ctor: Value,
    length: usize,
    method: &str,
) -> Result<Object> {
    let new = rt.construct(ctor, &[length.into()], ctor)?;
    let (new, actual) = validate(rt, new, true, method)?;
    if actual < length {
        return rt
            .throw_type("Derived TypedArray constructor created an array which was too small");
    }
    Ok(new)
}

/// Whether `SpeciesConstructor` would find the default constructor without
/// calling anything but the original getter.
fn has_default_species(rt: &Runtime, o: Object, element: Element) -> bool {
    // They are there unless the array is from another realm.
    let (Some(proto), Some(ctor), Some(base)) = (
        rt.realm.try_get(element.prototype()),
        rt.realm.try_get(element.constructor()),
        rt.realm.try_get(Intrinsic::TypedArrayConstructor),
    ) else {
        return false;
    };
    let shape = o.shape(rt);
    let species = PropertyKey::symbol(rt.symbols.species);
    shape.count() == 0
        && shape.proto() == Some(proto)
        && rt
            .ordinary_own_property(proto, rt.names.constructor)
            .is_some_and(|p| p.accessor().is_none() && p.value == ctor.into())
        && rt.ordinary_own_property(ctor, species).is_none()
        && ctor.shape(rt).proto() == Some(base)
        && rt
            .ordinary_own_property(base, species)
            .and_then(|p| p.accessor()?.get().as_object())
            .is_some_and(|f| {
                // Were two functions merged into one address, they would do the
                // same.
                let original = super::species_getter as NativeFn as usize;
                f.kind() == Kind::NativeFunction
                    && crate::function::native(f).function as usize == original
            })
}

/// `SpeciesConstructor` for typed arrays; `None` is the default one.
fn species(rt: &mut Runtime, o: Object, element: Element) -> Result<Option<Value>> {
    if has_default_species(rt, o, element) {
        return Ok(None);
    }
    let default = rt.intrinsic(element.constructor());
    let ctor = rt.species_constructor(o, default)?;
    Ok((ctor != default.into()).then_some(ctor))
}

/// `TypedArraySpeciesCreate` with a length.
pub(super) fn species_create(
    rt: &mut Runtime,
    o: Object,
    length: usize,
    method: &str,
) -> Result<Object> {
    let element = element_of(o);
    let Some(ctor) = species(rt, o, element)? else {
        return rt.new_zeroed_array(element, length);
    };
    let new = create_with_length(rt, ctor, length, method)?;
    if element_of(new).is_bigint() != element.is_bigint() {
        return throw_content_type(rt);
    }
    Ok(new)
}

fn callback(rt: &mut Runtime, args: &Args) -> Result<Caller> {
    let f = args.get(0);
    if is_callable(f) {
        Ok(Caller::new(f))
    } else {
        rt.throw_not_callable(f, None)
    }
}

// ---------------------------------------------------------------------------
// Constructors

fn abstract_constructor(rt: &mut Runtime, _: &Args) -> Result {
    rt.throw_type("Abstract class TypedArray not directly constructable")
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    let element = Element::ALL[args.magic() as usize];
    rt.require_new(args, element.name())?;
    let Some(source) = args.get(0).as_object() else {
        let length = to_length_index(rt, args.get(0), "typed array")?;
        let proto = own_prototype(rt, args, element.prototype())?;
        return Ok(rt
            .new_zeroed_array_with_proto(proto, element, length as usize)?
            .into());
    };
    let proto = own_prototype(rt, args, element.prototype())?;
    if is_buffer(source) {
        return from_buffer(rt, proto, element, source, args.get(1), args.get(2));
    }
    if source.kind() == Kind::TypedArray {
        let Some(count) = length(source) else {
            return throw_out_of_bounds(rt, source, "constructor");
        };
        let new = rt.new_zeroed_array_with_proto(proto, element, count)?;
        if element_of(source).is_bigint() != element.is_bigint() {
            return throw_content_type(rt);
        }
        rt.work(count)?;
        bulk::copy_elements(source, 0, new, 0, count);
        return Ok(new.into());
    }
    // An array of numbers needs none of the ceremony.
    if let Some(array) = rt.is_plain_array(source.into())
        && let Some(new) = bulk::from_numbers(rt, proto, element, array)?
    {
        return Ok(new.into());
    }
    let key = PropertyKey::symbol(rt.symbols.iterator);
    match rt.get_method(source.into(), key)? {
        Some(method) => {
            let values = iterate_with(rt, source.into(), method)?;
            let new = rt.new_zeroed_array_with_proto(proto, element, values.len())?;
            for (i, &value) in values.iter().enumerate() {
                set_at(rt, new, i, value)?;
            }
            Ok(new.into())
        }
        None => {
            let length = rt.length_of(source)?;
            let new = rt.new_zeroed_array_with_proto(proto, element, length as usize)?;
            for i in 0..length {
                rt.tick()?;
                let value = rt.get_index(source, i)?;
                set_at(rt, new, i as usize, value)?;
            }
            Ok(new.into())
        }
    }
}

/// `IteratorToList(GetIteratorFromMethod(value, method))`
fn iterate_with(rt: &mut Runtime, value: Value, method: Value) -> Result<crate::List> {
    if method == rt.intrinsic(Intrinsic::ArrayValues).into()
        && let Some(array) = rt.is_plain_array(value)
        && !rt.indexed_prototypes
        && array.elements().len() == array.array_length() as usize
    {
        rt.work(array.elements().len())?;
        let mut values = crate::List::from_slice(rt, array.elements());
        for value in values.iter_mut().filter(|v| v.is_empty()) {
            *value = Value::UNDEFINED;
        }
        return Ok(values);
    }
    let record = rt.iterator_from_method(value, method)?;
    let mut values = crate::List::new(rt);
    while let Some(value) = record.step(rt)? {
        rt.tick()?;
        values.push(rt, value);
    }
    Ok(values)
}

/// `InitializeTypedArrayFromArrayBuffer`
fn from_buffer(
    rt: &mut Runtime,
    proto: Object,
    element: Element,
    buffer: Object,
    offset: Value,
    length: Value,
) -> Result {
    let size = element.size() as u64;
    let offset = rt.to_index(offset)?;
    if !offset.is_multiple_of(size) {
        let name = element.name();
        return rt.throw_range(&format!(
            "start offset of {name} should be a multiple of {size}"
        ));
    }
    let length = match length {
        Value::UNDEFINED => None,
        value => Some(rt.to_index(value)?),
    };
    let (_, bytes, detached) = buffer_bytes(buffer);
    let bytes = bytes as u64;
    if detached {
        return throw_detached(rt, "Construct");
    }
    let length = match length {
        None if is_resizable(buffer) => {
            if offset > bytes {
                return rt.throw_range(&format!(
                    "Start offset {offset} is outside the bounds of the buffer"
                ));
            }
            None
        }
        None => {
            if !bytes.is_multiple_of(size) {
                let name = element.name();
                return rt.throw_range(&format!(
                    "byte length of {name} should be a multiple of {size}"
                ));
            }
            if offset > bytes {
                return rt.throw_range(&format!(
                    "Start offset {offset} is outside the bounds of the buffer"
                ));
            }
            Some((bytes - offset) / size)
        }
        // No overflow: both are below 2^53 and the size is at most 8.
        Some(length) if offset + length * size > bytes => {
            return rt.throw_range(&format!("Invalid typed array length: {length}"));
        }
        length => length,
    };
    Ok(rt
        .new_typed_array(
            proto,
            element,
            buffer,
            offset as usize,
            length.map(|n| n as usize),
        )
        .into())
}

fn from(rt: &mut Runtime, args: &Args) -> Result {
    let ctor = args.this;
    if !is_constructor(ctor) {
        let what = rt.describe(ctor);
        return rt.throw_type(&format!("{what} is not a constructor"));
    }
    let map = args.get(1);
    if !map.is_undefined() && !is_callable(map) {
        return rt.throw_not_callable(map, None);
    }
    let map = (!map.is_undefined()).then(|| Caller::new(map));
    let mapped = |rt: &mut Runtime, value: Value, i: usize| match map {
        None => Ok(value),
        Some(map) => map.call(rt, args.get(2), [value, i.into()]),
    };
    let source = args.get(0);
    let key = PropertyKey::symbol(rt.symbols.iterator);
    // `GetMethod` on undefined and null throws, as it should.
    if let Some(method) = rt.get_method(source, key)? {
        let values = iterate_with(rt, source, method)?;
        let new = create_with_length(rt, ctor, values.len(), "from")?;
        for (i, &value) in values.iter().enumerate() {
            rt.tick()?;
            let value = mapped(rt, value, i)?;
            set_at(rt, new, i, value)?;
        }
        return Ok(new.into());
    }
    let source = rt.to_object(source)?;
    let length = rt.length_of(source)? as usize;
    let new = create_with_length(rt, ctor, length, "from")?;
    for i in 0..length {
        rt.tick()?;
        let value = rt.get_index(source, i as u64)?;
        let value = mapped(rt, value, i)?;
        set_at(rt, new, i, value)?;
    }
    Ok(new.into())
}

fn of(rt: &mut Runtime, args: &Args) -> Result {
    if !is_constructor(args.this) {
        let what = rt.describe(args.this);
        return rt.throw_type(&format!("{what} is not a constructor"));
    }
    let new = create_with_length(rt, args.this, args.len(), "of")?;
    for (i, &value) in args.list.iter().enumerate() {
        set_at(rt, new, i, value)?;
    }
    Ok(new.into())
}

// ---------------------------------------------------------------------------
// Accessors

fn this_array(rt: &mut Runtime, args: &Args) -> Result<Object> {
    match args.this.as_object() {
        Some(o) if o.kind() == Kind::TypedArray => Ok(o),
        _ => rt.throw_type("this is not a typed array."),
    }
}
fn buffer(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_array(rt, args)?;
    Ok(view(o).expect("checked").buffer.into())
}
fn byte_length(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_array(rt, args)?;
    Ok((length(o).unwrap_or(0) * element_of(o).size()).into())
}
fn byte_offset(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_array(rt, args)?;
    let offset = view(o).expect("checked").offset;
    Ok(length(o).map_or(0, |_| offset).into())
}
fn length_getter(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_array(rt, args)?;
    Ok(length(o).unwrap_or(0).into())
}
fn to_string_tag(rt: &mut Runtime, args: &Args) -> Result {
    match args.this.as_object().and_then(view) {
        Some(view) => Ok(rt.string_value(view.element.name())),
        None => Ok(Value::UNDEFINED),
    }
}

// ---------------------------------------------------------------------------
// Methods

fn at(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, false, "at")?;
    let i = rt.to_integer(args.get(0))?;
    let i = if i < 0.0 { length as f64 + i } else { i };
    if i < 0.0 || i >= length as f64 {
        return Ok(Value::UNDEFINED);
    }
    Ok(get_at(rt, o, i as usize))
}

fn iterator(rt: &mut Runtime, args: &Args) -> Result {
    let (method, kind) = match args.magic() {
        0 => ("keys", ArrayIterKind::Keys),
        1 => ("values", ArrayIterKind::Values),
        _ => ("entries", ArrayIterKind::Entries),
    };
    let (o, _) = validate(rt, args.this, false, method)?;
    Ok(rt.new_array_iterator(o, kind).into())
}

/// Calls the callback with every element until `f` returns something.
#[inline(always)]
fn each(
    rt: &mut Runtime,
    args: &Args,
    method: &str,
    mut f: impl FnMut(&mut Runtime, usize, Value, Value) -> Result<Option<Value>>,
) -> Result<Option<Value>> {
    let (o, length) = validate(rt, args.this, false, method)?;
    let callback = callback(rt, args)?;
    let (mut i, mut value, mut answer) = (0, Value::UNDEFINED, None);
    callback.each(rt, args.get(1), |rt, result| {
        if let Some(result) = result {
            answer = f(rt, i, value, result)?;
            if answer.is_some() {
                return Ok(None);
            }
            i += 1;
        }
        if i >= length {
            return Ok(None);
        }
        value = get_at(rt, o, i);
        Ok(Some([value, i.into(), o.into()]))
    })?;
    Ok(answer)
}

fn every(rt: &mut Runtime, args: &Args) -> Result {
    let stopped = each(rt, args, "every", |_, _, _, r| {
        Ok((!to_boolean(r)).then_some(Value::FALSE))
    })?;
    Ok(stopped.unwrap_or(Value::TRUE))
}
fn some(rt: &mut Runtime, args: &Args) -> Result {
    let stopped = each(rt, args, "some", |_, _, _, r| {
        Ok(to_boolean(r).then_some(Value::TRUE))
    })?;
    Ok(stopped.unwrap_or(Value::FALSE))
}
fn for_each(rt: &mut Runtime, args: &Args) -> Result {
    each(rt, args, "forEach", |_, _, _, _| Ok(None))?;
    Ok(Value::UNDEFINED)
}

fn filter(rt: &mut Runtime, args: &Args) -> Result {
    let mut kept = crate::List::new(rt);
    each(rt, args, "filter", |rt, _, value, r| {
        if to_boolean(r) {
            kept.push(rt, value);
        }
        Ok(None)
    })?;
    let o = args.this.as_object().expect("validated");
    let new = species_create(rt, o, kept.len(), "filter")?;
    for (i, &value) in kept.iter().enumerate() {
        set_at(rt, new, i, value)?;
    }
    Ok(new.into())
}

fn map(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, false, "map")?;
    let callback = callback(rt, args)?;
    let new = species_create(rt, o, length, "map")?;
    let mut i = 0;
    callback.each(rt, args.get(1), |rt, result| {
        if let Some(value) = result {
            set_at(rt, new, i, value)?;
            i += 1;
        }
        Ok((i < length).then(|| [get_at(rt, o, i), i.into(), o.into()]))
    })?;
    Ok(new.into())
}

const FIND_INDEX: i32 = 1;
const FROM_END: i32 = 2;

fn find(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, false, "find")?;
    let callback = callback(rt, args)?;
    let magic = args.magic();
    let (mut done, mut i, mut value, mut found) = (0, 0, Value::UNDEFINED, false);
    callback.each(rt, args.get(1), |rt, result| {
        found = result.is_some_and(to_boolean);
        if found || done == length {
            return Ok(None);
        }
        i = if magic & FROM_END != 0 {
            length - 1 - done
        } else {
            done
        };
        done += 1;
        value = get_at(rt, o, i);
        Ok(Some([value, i.into(), o.into()]))
    })?;
    Ok(match (magic & FIND_INDEX != 0, found) {
        (true, true) => i.into(),
        (true, false) => Value::int(-1),
        (false, true) => value,
        (false, false) => Value::UNDEFINED,
    })
}

fn reduce(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, false, "reduce")?;
    let callback = callback(rt, args)?;
    let mut order = 0..length;
    let mut next = || {
        if args.magic() & FROM_END != 0 {
            order.next_back()
        } else {
            order.next()
        }
    };
    let mut result = if args.len() > 1 {
        args.get(1)
    } else {
        match next() {
            Some(i) => get_at(rt, o, i),
            None => return rt.throw_type("Reduce of empty array with no initial value"),
        }
    };
    callback.each(rt, Value::UNDEFINED, |rt, returned| {
        result = returned.unwrap_or(result);
        Ok(next().map(|i| [result, get_at(rt, o, i), i.into(), o.into()]))
    })?;
    Ok(result)
}

fn subarray(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_array(rt, args)?;
    let source_length = length(o).unwrap_or(0) as u64;
    let (element, buffer, offset, follows) = {
        let view = view(o).expect("checked");
        (
            view.element,
            view.buffer,
            view.offset,
            view.fixed_length.is_none(),
        )
    };
    let start = rt.relative_index(args.get(0), source_length, 0)?;
    let new_length = if follows && args.get(1).is_undefined() {
        None
    } else {
        let end = rt.relative_index(args.get(1), source_length, source_length)?;
        Some(end.saturating_sub(start))
    };
    let offset = offset + start as usize * element.size();
    let new_length = new_length.map(|n| Value::from(n as usize));
    let Some(ctor) = species(rt, o, element)? else {
        let proto = rt.intrinsic(element.prototype());
        let new_length = new_length.unwrap_or(Value::UNDEFINED);
        return from_buffer(rt, proto, element, buffer, offset.into(), new_length);
    };
    let arguments = [
        buffer.into(),
        offset.into(),
        new_length.unwrap_or(Value::UNDEFINED),
    ];
    let count = 2 + new_length.is_some() as usize;
    let new = rt.construct(ctor, &arguments[..count], ctor)?;
    let (new, _) = validate(rt, new, false, "subarray")?;
    if element_of(new).is_bigint() != element.is_bigint() {
        return throw_content_type(rt);
    }
    Ok(new.into())
}

fn to_locale_string(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, false, "toLocaleString")?;
    let key = rt.key("toLocaleString");
    let mut out = crate::string::StringBuilder::new();
    for i in 0..length {
        if i > 0 {
            out.push_str(",");
        }
        let value = get_at(rt, o, i);
        if !value.is_nullish() {
            // ECMA-402 passes locales and options on.
            let text = rt.invoke(value, key, &[args.get(0), args.get(1)])?;
            let text = rt.to_string(text)?;
            bulk::check_string_length(rt, out.len() + text.len())?;
            out.push_text(text.text());
        }
    }
    Ok(out.finish(rt).into())
}
