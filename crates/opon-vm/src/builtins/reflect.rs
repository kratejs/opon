//! `Reflect` and the `Proxy` constructor.

use crate::cell::{Kind, flag};
use crate::function::{Args, is_callable, is_constructor};
use crate::object::Object;
use crate::props::KeyFilter;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 2] = {
    use crate::simple::Simple;
    [
        (own_keys, Simple::PlainObject),
        (get_prototype_of, Simple::PlainObject),
    ]
};

pub(crate) fn identify(f: crate::function::NativeFn) -> Option<crate::native::Builtin> {
    use crate::native::Builtin;
    let is = |other: crate::function::NativeFn| std::ptr::fn_addr_eq(f, other);
    if is(get) {
        Some(Builtin::ReflectGet)
    } else if is(has) {
        Some(Builtin::ReflectHas)
    } else {
        None
    }
}

pub(crate) fn init(rt: &mut Runtime) {
    let reflect = rt.new_object();
    rt.expect_properties(reflect, 14);
    rt.define_methods(
        reflect,
        &[
            ("apply", 3, apply),
            ("construct", 2, construct),
            ("defineProperty", 3, define_property),
            ("deleteProperty", 2, delete_property),
            ("get", 2, get),
            ("getOwnPropertyDescriptor", 2, get_own_property_descriptor),
            ("getPrototypeOf", 1, get_prototype_of),
            ("has", 2, has),
            ("isExtensible", 1, is_extensible),
            ("ownKeys", 1, own_keys),
            ("preventExtensions", 1, prevent_extensions),
            ("set", 3, set),
            ("setPrototypeOf", 2, set_prototype_of),
        ],
    );
    rt.define_tag(reflect, "Reflect");
    rt.realm.set(Intrinsic::Reflect, reflect);
}

pub(crate) fn init_proxy(rt: &mut Runtime) {
    let name = rt.key("Proxy");
    let proxy = rt.new_native_function(name, 2, proxy, 0);
    proxy.set_flag(flag::CONSTRUCTOR);
    rt.define_methods(proxy, &[("revocable", 2, revocable)]);
    rt.realm.set(Intrinsic::ProxyConstructor, proxy);
}

fn target(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    match args.get(0).as_object() {
        Some(o) => Ok(o),
        None => rt.throw_type(&format!("Reflect.{method} called on non-object")),
    }
}

fn apply(rt: &mut Runtime, args: &Args) -> Result {
    let f = args.get(0);
    if !is_callable(f) {
        return rt.throw_not_callable(f, None);
    }
    super::function::call_with_list(rt, f, args.get(1), args.get(2), None)
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    let f = args.get(0);
    let new_target = if args.len() > 2 { args.get(2) } else { f };
    for value in [f, new_target] {
        if !is_constructor(value) {
            let what = rt.describe(value);
            return rt.throw_type(&format!("{what} is not a constructor"));
        }
    }
    super::function::call_with_list(rt, f, Value::EMPTY, args.get(1), Some(new_target))
}

fn define_property(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "defineProperty")?;
    let key = rt.to_property_key(args.get(1))?;
    let desc = rt.to_descriptor(args.get(2))?;
    Ok(rt.define_own_property(o, key, &desc)?.into())
}
fn delete_property(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "deleteProperty")?;
    let key = rt.to_property_key(args.get(1))?;
    Ok(rt.delete_property(o, key)?.into())
}
fn get(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "get")?;
    let key = rt.to_property_key(args.get(1))?;
    let receiver = if args.len() > 2 {
        args.get(2)
    } else {
        o.into()
    };
    rt.get_with_receiver(o, key, receiver)
}
fn set(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "set")?;
    let key = rt.to_property_key(args.get(1))?;
    let receiver = if args.len() > 3 {
        args.get(3)
    } else {
        o.into()
    };
    Ok(rt.set_with_receiver(o, key, args.get(2), receiver)?.into())
}
fn get_own_property_descriptor(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "getOwnPropertyDescriptor")?;
    let key = rt.to_property_key(args.get(1))?;
    Ok(match rt.get_own_property(o, key)? {
        Some(p) => rt.from_descriptor(&p.descriptor()).into(),
        None => Value::UNDEFINED,
    })
}
fn get_prototype_of(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "getPrototypeOf")?;
    Ok(rt.get_prototype_of(o)?.into())
}
fn set_prototype_of(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "setPrototypeOf")?;
    let proto = args.get(1);
    if !proto.is_object() && !proto.is_null() {
        let what = rt.describe(proto);
        let message = format!("Object prototype may only be an Object or null: {what}");
        return rt.throw_type(&message);
    }
    Ok(rt.set_prototype_of(o, proto.as_object())?.into())
}
fn has(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "has")?;
    let key = rt.to_property_key(args.get(1))?;
    Ok(rt.has_property(o, key)?.into())
}
fn is_extensible(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "isExtensible")?;
    Ok(rt.is_extensible(o)?.into())
}
fn prevent_extensions(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "preventExtensions")?;
    Ok(rt.prevent_extensions(o)?.into())
}
fn own_keys(rt: &mut Runtime, args: &Args) -> Result {
    let o = target(rt, args, "ownKeys")?;
    // The names that are kept for a shape are all there is if nothing is hidden,
    // as the `length` of an array is.
    let entries = o.shape(rt).entries();
    let shown = |e: &crate::shape::Entry| {
        e.key != PropertyKey::NONE && e.attrs & attr::ENUMERABLE != 0 && !e.key.is_symbol()
    };
    if o.kind() == Kind::Object
        && entries.iter().all(shown)
        && let Some(names) = rt.names_by_shape(o)
        && names.len() == o.shape(rt).count()
    {
        return Ok(rt.new_array_from(&names).into());
    }
    let keys = rt.own_keys(o, KeyFilter::All)?;
    Ok(keys.into_array(rt).into())
}

// ---------------------------------------------------------------------------
// Proxy

fn proxy(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Proxy")?;
    Ok(rt.new_proxy(args.get(0), args.get(1))?.into())
}

fn revocable(rt: &mut Runtime, args: &Args) -> Result {
    let proxy = rt.new_proxy(args.get(0), args.get(1))?;
    let revoke = rt.new_native_closure(revoke, 0, [proxy.into(), Value::UNDEFINED]);
    let result = rt.new_object();
    let (proxy_key, revoke_key) = (rt.key("proxy"), rt.key("revoke"));
    rt.add_slot(result, proxy_key, proxy.into(), attr::ALL);
    rt.add_slot(result, revoke_key, revoke.into(), attr::ALL);
    Ok(result.into())
}

fn revoke(_: &mut Runtime, args: &Args) -> Result {
    if let Some(proxy) = args.data(0).as_object() {
        args.set_data(0, Value::UNDEFINED);
        crate::proxy::revoke(proxy);
    }
    Ok(Value::UNDEFINED)
}
