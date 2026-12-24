//! `Object` and `%Object.prototype%`.

use crate::cell::{Kind, flag};
use crate::function::{Args, is_callable};
use crate::object::{List, Object};
use crate::props::{Descriptor, KeyFilter, Property};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 10] = {
    use crate::simple::Simple;
    [
        (is, Simple::Any),
        (keys, Simple::Keys),
        (values, Simple::PlainObject),
        (entries, Simple::PlainObject),
        (has_own, Simple::HasOwn),
        (has_own_property, Simple::HasOwnThis),
        (get_own_property_names, Simple::PlainObject),
        (property_is_enumerable, Simple::PlainThis),
        (get_prototype_of, Simple::PlainObject),
        (is_frozen, Simple::PlainObject),
    ]
};

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.intrinsic(Intrinsic::ObjectPrototype);
    rt.expect_properties(proto, 12);
    let ctor = rt.new_builtin_class(
        Intrinsic::ObjectConstructor,
        "Object",
        1,
        constructor,
        proto,
        23,
    );
    rt.define_methods(
        ctor,
        &[
            ("assign", 2, assign),
            ("create", 2, create),
            ("defineProperties", 2, define_properties),
            ("defineProperty", 3, define_property),
            ("entries", 1, entries),
            ("freeze", 1, freeze),
            ("fromEntries", 1, from_entries),
            ("getOwnPropertyDescriptor", 2, get_own_property_descriptor),
            ("getOwnPropertyDescriptors", 1, get_own_property_descriptors),
            ("getOwnPropertyNames", 1, get_own_property_names),
            ("getOwnPropertySymbols", 1, get_own_property_symbols),
            ("getPrototypeOf", 1, get_prototype_of),
            ("groupBy", 2, group_by),
            ("hasOwn", 2, has_own),
            ("is", 2, is),
            ("isExtensible", 1, is_extensible),
            ("isFrozen", 1, is_frozen),
            ("isSealed", 1, is_sealed),
            ("keys", 1, keys),
            ("preventExtensions", 1, prevent_extensions),
            ("seal", 1, seal),
            ("setPrototypeOf", 2, set_prototype_of),
            ("values", 1, values),
        ],
    );
    rt.define_methods(
        proto,
        &[
            ("__defineGetter__", 2, define_getter),
            ("__defineSetter__", 2, define_setter),
            ("hasOwnProperty", 1, has_own_property),
            ("__lookupGetter__", 1, lookup_getter),
            ("__lookupSetter__", 1, lookup_setter),
            ("isPrototypeOf", 1, is_prototype_of),
            ("propertyIsEnumerable", 1, property_is_enumerable),
            ("valueOf", 0, value_of),
            ("toLocaleString", 0, to_locale_string),
        ],
    );
    let to_string = rt.define_method_fn(proto, "toString", 0, to_string, 0);
    rt.realm.set(Intrinsic::ObjectToString, to_string);
    rt.define_accessor(
        proto,
        rt.names.proto,
        Some(proto_getter),
        Some(proto_setter),
        0,
    );
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    if args.is_construct() && args.new_target != args.callee.into() {
        let proto = rt.prototype_for(args.new_target, Intrinsic::ObjectPrototype)?;
        return Ok(rt.new_object_with_proto(Some(proto)).into());
    }
    let value = args.get(0);
    if value.is_nullish() {
        return Ok(rt.new_object().into());
    }
    Ok(rt.to_object(value)?.into())
}

// ---------------------------------------------------------------------------
// Copying and listing properties

/// Whether reading the object's own properties, but for accessors, can be
/// neither noticed nor changed by user code.
fn is_ordinary(o: Object) -> bool {
    match o.kind() {
        Kind::Proxy
        | Kind::CallableProxy
        | Kind::TypedArray
        | Kind::StringObject
        | Kind::ModuleNamespace => false,
        Kind::Arguments => !o.has_flag(flag::EXOTIC),
        _ => true,
    }
}

fn assign(rt: &mut Runtime, args: &Args) -> Result {
    let to = rt.to_object(args.get(0))?;
    for &source in args.list.iter().skip(1) {
        if source.is_nullish() {
            continue;
        }
        let from = rt.to_object(source)?;
        if assign_plain(rt, to, from)? {
            continue;
        }
        let keys = rt.own_keys(from, KeyFilter::All)?;
        for &key in keys.iter() {
            let key = rt.to_property_key(key)?;
            if rt
                .get_own_property(from, key)?
                .is_some_and(Property::is_enumerable)
            {
                let value = rt.get(from, key)?;
                rt.set(to, key, value)?;
            }
        }
    }
    Ok(to.into())
}

/// `Object.assign` from an object with only plain named properties. Returns
/// false, having done nothing, for others.
fn assign_plain(rt: &mut Runtime, to: Object, from: Object) -> Result<bool> {
    let shape = from.shape(rt);
    if from.kind() != Kind::Object
        || shape.is_dictionary()
        || from.elements_ptr() != crate::object::empty_elements()
        || from == to
    {
        return Ok(false);
    }
    if rt.copy_plain_object(to, from) {
        return Ok(true);
    }
    let mut has_symbols = false;
    for entry in shape.entries() {
        if entry.attrs & attr::ACCESSOR != 0 {
            return Ok(false);
        }
        has_symbols |= entry.key.is_symbol();
    }
    for symbols in [false, true] {
        if symbols && !has_symbols {
            break;
        }
        for i in 0..shape.count() {
            // A shared shape's entries never change, but the table that holds
            // them can move.
            let entry = shape.entries()[i];
            if has_symbols && (entry.key.is_symbol() != symbols || entry.key.is_private()) {
                continue;
            }
            // A setter on the target may have changed the source.
            let value = if from.shape_id() == shape.id() {
                if entry.attrs & attr::ENUMERABLE == 0 {
                    continue;
                }
                from.slot(shape, i)
            } else {
                match rt.get_own_property(from, entry.key)? {
                    Some(p) if p.is_enumerable() => rt.get(from, entry.key)?,
                    _ => continue,
                }
            };
            rt.set(to, entry.key, value)?;
        }
    }
    Ok(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    Values,
    Entries,
}

/// `EnumerableOwnProperties`, for values and entries.
fn own_properties(rt: &mut Runtime, value: Value, what: Listing) -> Result {
    let o = rt.to_object(value)?;
    let add = |rt: &mut Runtime, out: &mut List, name: Value, value: Value| {
        if what == Listing::Values {
            return out.push(rt, value);
        }
        let pair = rt.new_array_from(&[name, value]);
        out.push(rt, pair.into());
    };
    let shape = o.shape(rt);
    // Without accessors nothing can change between listing and reading.
    if is_ordinary(o)
        && !o.is_sparse()
        && !shape
            .entries()
            .iter()
            .any(|e| e.attrs & attr::ACCESSOR != 0)
    {
        let mut out = List::with_capacity(rt, o.elements().len() + shape.count());
        for i in 0..o.elements().len() as u32 {
            // A mapped arguments object is not ordinary, so this is the value.
            rt.tick()?;
            if let Some(value) = o.dense(i) {
                let name = if what == Listing::Entries {
                    rt.index_string(i).into()
                } else {
                    Value::UNDEFINED
                };
                add(rt, &mut out, name, value);
            }
        }
        for (slot, entry) in shape.entries().iter().enumerate() {
            if entry.attrs & attr::ENUMERABLE != 0
                && entry.key != PropertyKey::NONE
                && let Key::String(name) = entry.key.get()
            {
                add(rt, &mut out, name.into(), o.slot(shape, slot));
            }
        }
        crate::heap::keep_alive(o);
        return Ok(out.into_array(rt).into());
    }
    let names = rt.own_keys(o, KeyFilter::Strings)?;
    let mut out = List::with_capacity(rt, names.len());
    for &name in names.iter() {
        let key = rt.to_property_key(name)?;
        if rt
            .get_own_property(o, key)?
            .is_some_and(Property::is_enumerable)
        {
            let value = rt.get(o, key)?;
            add(rt, &mut out, name, value);
        }
    }
    Ok(out.into_array(rt).into())
}

fn keys(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.get(0))?;
    if let Some(names) = rt.names_by_shape(o) {
        return Ok(rt.new_array_from(&names).into());
    }
    let names = rt.enumerable_own_names(o)?;
    Ok(names.into_array(rt).into())
}
fn values(rt: &mut Runtime, args: &Args) -> Result {
    own_properties(rt, args.get(0), Listing::Values)
}
fn entries(rt: &mut Runtime, args: &Args) -> Result {
    own_properties(rt, args.get(0), Listing::Entries)
}

fn get_own_property_names(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.get(0))?;
    let keys = rt.own_keys(o, KeyFilter::Strings)?;
    Ok(keys.into_array(rt).into())
}
fn get_own_property_symbols(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.get(0))?;
    let keys = rt.own_keys(o, KeyFilter::Symbols)?;
    Ok(keys.into_array(rt).into())
}

fn from_entries(rt: &mut Runtime, args: &Args) -> Result {
    let iterable = args.get(0);
    if iterable.is_nullish() {
        let what = rt.describe(iterable);
        return rt.throw_type(&format!("{what} is not iterable"));
    }
    let o = rt.new_object();
    rt.iterate(iterable, |rt, item| {
        let Some(item) = item.as_object() else {
            let what = rt.describe(item);
            return rt.throw_type(&format!("Iterator value {what} is not an entry object"));
        };
        let key = rt.get_index(item, 0)?;
        let value = rt.get_index(item, 1)?;
        let key = rt.to_property_key(key)?;
        // Nobody else has seen the object, so it is as plain as it was made.
        if key.is_index() {
            return rt.create_data(o, key, value);
        }
        let shape = o.shape(rt);
        match shape.lookup(key) {
            Some((slot, _)) => o.set_slot(shape, slot, value),
            None => rt.add_slot(o, key, value, attr::ALL),
        }
        Ok(())
    })?;
    Ok(o.into())
}

fn group_by(rt: &mut Runtime, args: &Args) -> Result {
    let (items, callback) = (args.get(0), args.get(1));
    rt.require_coercible(items, "Object.groupBy")?;
    if !is_callable(callback) {
        return rt.throw_not_callable(callback, None);
    }
    // Nobody else sees this object before the end, so it can be the list of
    // groups too.
    let groups = rt.new_object_with_proto(None);
    let mut i = 0usize;
    rt.iterate(items, |rt, item| {
        let key = rt.call(callback, Value::UNDEFINED, &[item, i.into()])?;
        let key = rt.to_property_key(key)?;
        let group = match rt.ordinary_own_property(groups, key) {
            Some(p) => p.value.as_object().expect("groups are arrays"),
            None => {
                let group = rt.new_array();
                rt.put_own(groups, key, group.into(), attr::ALL);
                group
            }
        };
        let length = group.array_length();
        rt.push_element(group, item);
        group.set_array_length(length + 1);
        i += 1;
        Ok(())
    })?;
    Ok(groups.into())
}

// ---------------------------------------------------------------------------
// Prototypes

/// Whether this is `Object.create`.
pub(crate) fn is_create(f: Object) -> bool {
    let is = |f| identify(f) == Some(crate::native::Builtin::ObjectCreate);
    f.kind() == Kind::NativeFunction && is(crate::function::native(f).function)
}
pub(crate) fn identify(f: crate::function::NativeFn) -> Option<crate::native::Builtin> {
    use crate::native::Builtin;
    let known: [(crate::function::NativeFn, Builtin); 3] = [
        (create, Builtin::ObjectCreate),
        (has_own, Builtin::HasOwn),
        (has_own_property, Builtin::HasOwnProperty),
    ];
    let mut known = known.into_iter();
    let found = known.find(|k| std::ptr::fn_addr_eq(f, k.0));
    found.map(|k| k.1)
}
/// If `f` tells whether an object has a property of its own: where in the window
/// of the call its key is. The object is right before it.
pub(crate) fn asks_own(f: Object, argc: usize) -> Option<usize> {
    if !(1..=2).contains(&argc) || f.kind() != Kind::NativeFunction {
        return None;
    }
    let f = crate::function::native(f).function;
    let is = |known: crate::function::NativeFn| std::ptr::fn_addr_eq(f, known);
    if argc == 1 {
        is(has_own_property).then_some(2)
    } else {
        is(has_own).then_some(3)
    }
}

fn create(rt: &mut Runtime, args: &Args) -> Result {
    let proto = args.get(0);
    if !proto.is_object() && !proto.is_null() {
        let what = rt.describe(proto);
        let message = format!("Object prototype may only be an Object or null: {what}");
        return rt.throw_type(&message);
    }
    let o = rt.new_object_with_proto(proto.as_object());
    if !args.get(1).is_undefined() {
        define_all(rt, o, args.get(1))?;
    }
    Ok(o.into())
}

fn get_prototype_of(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.get(0))?;
    Ok(rt.get_prototype_of(o)?.into())
}

/// `[[SetPrototypeOf]]` that throws when refused.
fn change_prototype(rt: &mut Runtime, o: Object, proto: Option<Object>) -> Result<()> {
    if rt.set_prototype_of(o, proto)? {
        return Ok(());
    }
    if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) {
        return rt.throw_type("'setPrototypeOf' on proxy: trap returned falsish");
    }
    if rt.is_extensible(o)? {
        let message = if o == rt.intrinsic(Intrinsic::ObjectPrototype) {
            "Immutable prototype object 'Object.prototype' cannot have their prototype set"
        } else {
            "Cyclic __proto__ value"
        };
        return rt.throw_type(message);
    }
    let what = rt.describe(o.into());
    rt.throw_type(&format!("{what} is not extensible"))
}

fn set_prototype_of(rt: &mut Runtime, args: &Args) -> Result {
    let (value, proto) = (args.get(0), args.get(1));
    rt.require_coercible(value, "Object.setPrototypeOf")?;
    if !proto.is_object() && !proto.is_null() {
        let what = rt.describe(proto);
        let message = format!("Object prototype may only be an Object or null: {what}");
        return rt.throw_type(&message);
    }
    if let Some(o) = value.as_object() {
        change_prototype(rt, o, proto.as_object())?;
    }
    Ok(value)
}

fn proto_getter(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.this)?;
    Ok(rt.get_prototype_of(o)?.into())
}
fn proto_setter(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_coercible(args.this, "Object.prototype.__proto__")?;
    let proto = args.get(0);
    if (proto.is_object() || proto.is_null())
        && let Some(o) = args.this.as_object()
    {
        change_prototype(rt, o, proto.as_object())?;
    }
    Ok(Value::UNDEFINED)
}

fn is_prototype_of(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut o) = args.get(0).as_object() else {
        return Ok(Value::FALSE);
    };
    let this = rt.to_object(args.this)?;
    while let Some(proto) = rt.get_prototype_of(o)? {
        if proto == this {
            return Ok(Value::TRUE);
        }
        o = proto;
    }
    Ok(Value::FALSE)
}

// ---------------------------------------------------------------------------
// Descriptors

fn define_property(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.get(0).as_object() else {
        return rt.throw_type("Object.defineProperty called on non-object");
    };
    let key = rt.to_property_key(args.get(1))?;
    let desc = rt.to_descriptor(args.get(2))?;
    define(rt, o, key, &desc)?;
    Ok(o.into())
}

/// `DefinePropertyOrThrow`, telling a refused new property from a refused
/// change.
fn define(rt: &mut Runtime, o: Object, key: PropertyKey, desc: &Descriptor) -> Result<()> {
    if rt.define_own_property(o, key, desc)? {
        return Ok(());
    }
    let name = key.display();
    let message = if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) {
        format!("'defineProperty' on proxy: trap returned falsish for property '{name}'")
    } else if !rt.has_own_property(o, key)? {
        format!("Cannot define property {name}, object is not extensible")
    } else {
        format!("Cannot redefine property: {name}")
    };
    rt.throw_type(&message)
}

fn define_properties(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.get(0).as_object() else {
        return rt.throw_type("Object.defineProperties called on non-object");
    };
    define_all(rt, o, args.get(1))?;
    Ok(o.into())
}

/// `ObjectDefineProperties`
fn define_all(rt: &mut Runtime, o: Object, props: Value) -> Result<()> {
    let props = rt.to_object(props)?;
    let keys = rt.own_keys(props, KeyFilter::All)?;
    // Every descriptor is read before any is used. They are kept as pairs of
    // words where the collector sees them.
    let mut list = List::with_capacity(rt, keys.len() * 5);
    for &name in keys.iter() {
        let key = rt.to_property_key(name)?;
        if !rt
            .get_own_property(props, key)?
            .is_some_and(Property::is_enumerable)
        {
            continue;
        }
        let value = rt.get(props, key)?;
        let desc = rt.to_descriptor(value)?;
        list.push(rt, name);
        for field in [desc.value, desc.get, desc.set] {
            list.push(rt, field.unwrap_or(Value::EMPTY));
        }
        let bits = [desc.writable, desc.enumerable, desc.configurable]
            .iter()
            .fold(0, |bits, field| {
                bits << 2 | field.map_or(0, |f| 2 | f as i32)
            });
        list.push(rt, Value::int(bits));
    }
    for item in list.chunks(5) {
        let field = |v: Value| (!v.is_empty()).then_some(v);
        let bits = item[4].as_int();
        let bit = |shift: i32| (bits >> shift & 2 != 0).then_some(bits >> shift & 1 != 0);
        let desc = Descriptor {
            value: field(item[1]),
            get: field(item[2]),
            set: field(item[3]),
            writable: bit(4),
            enumerable: bit(2),
            configurable: bit(0),
        };
        let key = rt.to_property_key(item[0])?;
        define(rt, o, key, &desc)?;
    }
    Ok(())
}

fn get_own_property_descriptor(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.get(0))?;
    let key = rt.to_property_key(args.get(1))?;
    Ok(match rt.get_own_property(o, key)? {
        Some(p) => rt.from_descriptor(&p.descriptor()).into(),
        None => Value::UNDEFINED,
    })
}

fn get_own_property_descriptors(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.get(0))?;
    let keys = rt.own_keys(o, KeyFilter::All)?;
    let result = rt.new_object();
    for &key in keys.iter() {
        let key = rt.to_property_key(key)?;
        if let Some(p) = rt.get_own_property(o, key)? {
            let desc = rt.from_descriptor(&p.descriptor());
            rt.create_data(result, key, desc.into())?;
        }
    }
    Ok(result.into())
}

fn has_own(rt: &mut Runtime, args: &Args) -> Result {
    let o = rt.to_object(args.get(0))?;
    let key = rt.to_property_key(args.get(1))?;
    Ok(rt.has_own_property(o, key)?.into())
}
fn has_own_property(rt: &mut Runtime, args: &Args) -> Result {
    let key = rt.to_property_key(args.get(0))?;
    let o = rt.to_object(args.this)?;
    Ok(rt.has_own_property(o, key)?.into())
}
fn property_is_enumerable(rt: &mut Runtime, args: &Args) -> Result {
    let key = rt.to_property_key(args.get(0))?;
    let o = rt.to_object(args.this)?;
    Ok(rt
        .get_own_property(o, key)?
        .is_some_and(Property::is_enumerable)
        .into())
}

fn define_legacy(rt: &mut Runtime, args: &Args, is_getter: bool) -> Result {
    let o = rt.to_object(args.this)?;
    let f = args.get(1);
    if !is_callable(f) {
        let name = if is_getter {
            "__defineGetter__"
        } else {
            "__defineSetter__"
        };
        return rt.throw_type(&format!("Object.prototype.{name}: Expecting function"));
    }
    let mut desc = Descriptor {
        enumerable: Some(true),
        configurable: Some(true),
        ..Descriptor::default()
    };
    if is_getter {
        desc.get = Some(f);
    } else {
        desc.set = Some(f);
    }
    let key = rt.to_property_key(args.get(0))?;
    define(rt, o, key, &desc)?;
    Ok(Value::UNDEFINED)
}
fn define_getter(rt: &mut Runtime, args: &Args) -> Result {
    define_legacy(rt, args, true)
}
fn define_setter(rt: &mut Runtime, args: &Args) -> Result {
    define_legacy(rt, args, false)
}

fn lookup_legacy(rt: &mut Runtime, args: &Args, is_getter: bool) -> Result {
    let mut next = Some(rt.to_object(args.this)?);
    let key = rt.to_property_key(args.get(0))?;
    while let Some(o) = next {
        if let Some(p) = rt.get_own_property(o, key)? {
            return Ok(match p.accessor() {
                Some(a) if is_getter => a.get(),
                Some(a) => a.set(),
                None => Value::UNDEFINED,
            });
        }
        next = rt.get_prototype_of(o)?;
    }
    Ok(Value::UNDEFINED)
}
fn lookup_getter(rt: &mut Runtime, args: &Args) -> Result {
    lookup_legacy(rt, args, true)
}
fn lookup_setter(rt: &mut Runtime, args: &Args) -> Result {
    lookup_legacy(rt, args, false)
}

// ---------------------------------------------------------------------------
// Extensibility

fn is(_: &mut Runtime, args: &Args) -> Result {
    Ok(crate::convert::same_value(args.get(0), args.get(1)).into())
}

fn is_extensible(rt: &mut Runtime, args: &Args) -> Result {
    Ok(match args.get(0).as_object() {
        Some(o) => rt.is_extensible(o)?.into(),
        None => Value::FALSE,
    })
}

fn prevent_extensions(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(o) = args.get(0).as_object()
        && !rt.prevent_extensions(o)?
    {
        return rt.throw_type("Cannot prevent extensions");
    }
    Ok(args.get(0))
}

fn freeze(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(o) = args.get(0).as_object() {
        if freeze_ordinary(rt, o)? {
            return Ok(o.into());
        }
        if !set_integrity(rt, o, true)? {
            return rt.throw_type("Cannot freeze");
        }
    }
    Ok(args.get(0))
}
fn seal(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(o) = args.get(0).as_object()
        && !seal_ordinary(rt, o)
        && !set_integrity(rt, o, false)?
    {
        return rt.throw_type("Cannot seal");
    }
    Ok(args.get(0))
}

/// Freezes in place an object without exotic properties, or an array. Returns
/// false, having done nothing, for others.
fn freeze_ordinary(rt: &mut Runtime, o: Object) -> Result<bool> {
    if !o.is_array_kind() && o.has_flag(flag::EXOTIC) || o.is_sparse() {
        return Ok(false);
    }
    rt.materialize_function(o);
    let shape = o.shape(rt);
    if shape.is_dictionary() {
        rt.prevent_extensions(o)?;
        for slot in 0..o.shape(rt).count() {
            let entry = o.shape(rt).entries()[slot];
            if entry.key != PropertyKey::NONE && !entry.key.is_private() {
                rt.set_slot_attrs(
                    o,
                    slot,
                    entry.attrs & !(attr::WRITABLE | attr::CONFIGURABLE),
                );
            }
        }
    } else {
        // Objects made and frozen alike share a shape.
        let shape = rt.shape_without_extensions(shape, attr::WRITABLE | attr::CONFIGURABLE);
        o.set_shape(shape);
        o.set_flag(flag::NON_EXTENSIBLE);
    }
    if o.elements_ptr() != crate::object::empty_elements() {
        o.set_flag(flag::ELEMENTS_READONLY);
    }
    if o.is_array_kind() {
        o.set_flag(flag::LENGTH_READONLY);
    }
    Ok(true)
}

/// Seals an object that has only named properties, by its shape. Returns false,
/// having done nothing, for others.
fn seal_ordinary(rt: &mut Runtime, o: Object) -> bool {
    let shape = o.shape(rt);
    if o.kind() != Kind::Object
        || o.has_flag(flag::EXOTIC | flag::LAZY_PROPERTIES | flag::IS_PROTOTYPE)
        || o.elements_ptr() != crate::object::empty_elements()
        || shape.is_dictionary()
    {
        return false;
    }
    let shape = rt.shape_without_extensions(shape, attr::CONFIGURABLE);
    o.set_shape(shape);
    o.set_flag(flag::NON_EXTENSIBLE);
    true
}

/// `SetIntegrityLevel`
pub(crate) fn set_integrity(rt: &mut Runtime, o: Object, frozen: bool) -> Result<bool> {
    if !rt.prevent_extensions(o)? {
        return Ok(false);
    }
    let keys = rt.own_keys(o, KeyFilter::All)?;
    for &key in keys.iter() {
        let key = rt.to_property_key(key)?;
        let mut desc = Descriptor {
            configurable: Some(false),
            ..Descriptor::default()
        };
        if frozen {
            let Some(current) = rt.get_own_property(o, key)? else {
                continue;
            };
            if current.accessor().is_none() {
                desc.writable = Some(false);
            }
        }
        define(rt, o, key, &desc)?;
    }
    Ok(true)
}

/// `TestIntegrityLevel`
fn has_integrity(rt: &mut Runtime, value: Value, frozen: bool) -> Result {
    let Some(o) = value.as_object() else {
        return Ok(Value::TRUE);
    };
    if rt.is_extensible(o)? {
        return Ok(Value::FALSE);
    }
    let keys = rt.own_keys(o, KeyFilter::All)?;
    for &key in keys.iter() {
        let key = rt.to_property_key(key)?;
        if let Some(p) = rt.get_own_property(o, key)?
            && (p.is_configurable() || frozen && p.accessor().is_none() && p.is_writable())
        {
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}
fn is_frozen(rt: &mut Runtime, args: &Args) -> Result {
    has_integrity(rt, args.get(0), true)
}
fn is_sealed(rt: &mut Runtime, args: &Args) -> Result {
    has_integrity(rt, args.get(0), false)
}

// ---------------------------------------------------------------------------
// Conversions

fn value_of(rt: &mut Runtime, args: &Args) -> Result {
    Ok(rt.to_object(args.this)?.into())
}

fn to_locale_string(rt: &mut Runtime, args: &Args) -> Result {
    rt.invoke(args.this, rt.names.to_string, &[])
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    match args.this {
        Value::UNDEFINED => return Ok(rt.string_value("[object Undefined]")),
        Value::NULL => return Ok(rt.string_value("[object Null]")),
        _ => {}
    }
    let o = rt.to_object(args.this)?;
    let default = if rt.is_array(o.into())? {
        "Array"
    } else {
        match o.kind() {
            Kind::Arguments => "Arguments",
            Kind::Error => "Error",
            Kind::Boolean => "Boolean",
            Kind::Number => "Number",
            Kind::StringObject => "String",
            Kind::Date => "Date",
            Kind::RegExp => "RegExp",
            kind if kind.is_callable() => "Function",
            _ => "Object",
        }
    };
    let tag = rt.get(o, PropertyKey::symbol(rt.symbols.to_string_tag))?;
    let Some(tag) = tag.as_string() else {
        return Ok(match default {
            "Object" => rt.names.object_tag.to_value(rt),
            "Array" => rt.names.array_tag.to_value(rt),
            "Function" => rt.names.function_tag.to_value(rt),
            _ => rt.string_value(&format!("[object {default}]")),
        });
    };
    let mut out = crate::string::StringBuilder::new();
    out.push_str("[object ");
    out.push_text(tag.text());
    out.push_str("]");
    Ok(out.finish(rt).into())
}
