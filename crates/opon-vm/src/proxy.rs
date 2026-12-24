//! Proxy objects' internal methods.

use crate::caller::Caller;
use crate::cell::{Kind, flag};
use crate::convert::{same_value, to_boolean};
use crate::heap::Marker;
use crate::object::{List, NativeData, Object};
use crate::props::{Descriptor, KeyFilter, Property, is_compatible};
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;

/// Target and handler; both null once revoked.
pub struct ProxyData {
    target: Value,
    handler: Value,
}
impl NativeData for ProxyData {
    const KIND: Kind = Kind::Proxy;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.target);
        marker.value(self.handler);
    }
}
/// The same for a proxy of a callable target, which has a kind of its own.
#[repr(transparent)]
pub struct CallableProxyData(ProxyData);
impl NativeData for CallableProxyData {
    const KIND: Kind = Kind::CallableProxy;
    fn trace(&self, marker: &mut Marker) {
        self.0.trace(marker);
    }
}

fn parts(o: Object) -> (Value, Value) {
    if let Some(data) = o.data::<ProxyData>() {
        return (data.target, data.handler);
    }
    let data = o.data::<CallableProxyData>().expect("a proxy");
    (data.0.target, data.0.handler)
}

/// The target, unless the proxy has been revoked.
pub fn target(o: Object) -> Option<Object> {
    parts(o).0.as_object()
}

/// The handler, unless the proxy has been revoked.
pub fn handler(o: Object) -> Option<Object> {
    parts(o).1.as_object()
}

pub fn revoke(o: Object) {
    if let Some(mut data) = o.data::<ProxyData>() {
        (data.target, data.handler) = (Value::NULL, Value::NULL);
    } else if let Some(mut data) = o.data::<CallableProxyData>() {
        (data.0.target, data.0.handler) = (Value::NULL, Value::NULL);
    }
}

impl Runtime {
    /// `ProxyCreate`
    pub fn new_proxy(&mut self, target: Value, handler: Value) -> Result<Object> {
        let (Some(t), true) = (target.as_object(), handler.is_object()) else {
            return self.throw_type("Cannot create proxy with a non-object as target or handler");
        };
        let data = ProxyData { target, handler };
        let proxy = if t.is_callable() {
            let proxy = self.new_native(None, CallableProxyData(data));
            proxy.set_flag(t.flags() & flag::CONSTRUCTOR);
            proxy
        } else {
            self.new_native(None, data)
        };
        proxy.set_flag(flag::EXOTIC);
        Ok(proxy)
    }
}

/// Handler, target and trap. `None` for the trap means "ask the target".
fn trap(rt: &mut Runtime, o: Object, name: PropertyKey) -> Result<(Value, Object, Option<Value>)> {
    // Proxies of proxies recurse natively.
    rt.check_stack()?;
    let (target, handler) = parts(o);
    let Some(target) = target.as_object() else {
        let message = format!(
            "Cannot perform '{}' on a proxy that has been revoked",
            name.display()
        );
        return rt.throw_type(&message);
    };
    if let Some(o) = handler.as_object()
        && let Some(trap) = rt.get_known(o, name)
        && (trap.is_undefined() || crate::function::is_callable(trap))
    {
        return Ok((handler, target, (!trap.is_undefined()).then_some(trap)));
    }
    let trap = rt.get_method(handler, name)?;
    Ok((handler, target, trap))
}

#[cold]
fn violation<T>(rt: &mut Runtime, trap: &str, key: Option<PropertyKey>, why: &str) -> Result<T> {
    let key = key
        .map(|k| format!(" for property '{}'", k.display()))
        .unwrap_or_default();
    rt.throw_type(&format!(
        "'{trap}' on proxy: trap result{key} is not allowed: {why}"
    ))
}

pub(crate) fn get_prototype_of(rt: &mut Runtime, o: Object) -> Result<Option<Object>> {
    let (handler, target, trap) = trap(rt, o, rt.names.get_prototype_of)?;
    let Some(trap) = trap else {
        return rt.get_prototype_of(target);
    };
    let proto = rt.call(trap, handler, &[target.into()])?;
    if !proto.is_object() && !proto.is_null() {
        return violation(rt, "getPrototypeOf", None, "it is neither object nor null");
    }
    let proto = proto.as_object();
    if !rt.is_extensible(target)? && rt.get_prototype_of(target)? != proto {
        return violation(rt, "getPrototypeOf", None, "the target is not extensible");
    }
    Ok(proto)
}

pub(crate) fn set_prototype_of(rt: &mut Runtime, o: Object, proto: Option<Object>) -> Result<bool> {
    let (handler, target, trap) = trap(rt, o, rt.names.set_prototype_of)?;
    let Some(trap) = trap else {
        return rt.set_prototype_of(target, proto);
    };
    if !to_boolean(rt.call(trap, handler, &[target.into(), proto.into()])?) {
        return Ok(false);
    }
    if !rt.is_extensible(target)? && rt.get_prototype_of(target)? != proto {
        return violation(rt, "setPrototypeOf", None, "the target is not extensible");
    }
    Ok(true)
}

pub(crate) fn is_extensible(rt: &mut Runtime, o: Object) -> Result<bool> {
    let (handler, target, trap) = trap(rt, o, rt.names.is_extensible)?;
    let Some(trap) = trap else {
        return rt.is_extensible(target);
    };
    let result = to_boolean(rt.call(trap, handler, &[target.into()])?);
    if result != rt.is_extensible(target)? {
        return violation(rt, "isExtensible", None, "it differs from the target's");
    }
    Ok(result)
}

pub(crate) fn prevent_extensions(rt: &mut Runtime, o: Object) -> Result<bool> {
    let (handler, target, trap) = trap(rt, o, rt.names.prevent_extensions)?;
    let Some(trap) = trap else {
        return rt.prevent_extensions(target);
    };
    let result = to_boolean(rt.call(trap, handler, &[target.into()])?);
    if result && rt.is_extensible(target)? {
        return violation(
            rt,
            "preventExtensions",
            None,
            "the target is still extensible",
        );
    }
    Ok(result)
}

pub(crate) fn get_own_property(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
) -> Result<Option<Property>> {
    if key.is_private() {
        return Ok(rt.ordinary_own_property(o, key));
    }
    let (handler, target, trap) = trap(rt, o, rt.names.get_own_property_descriptor)?;
    let Some(trap) = trap else {
        return rt.get_own_property(target, key);
    };
    let key_value = key.to_value(rt);
    let result = rt.call(trap, handler, &[target.into(), key_value])?;
    if !result.is_object() && !result.is_undefined() {
        return violation(
            rt,
            "getOwnPropertyDescriptor",
            Some(key),
            "it is neither object nor undefined",
        );
    }
    let current = rt.get_own_property(target, key)?;
    if result.is_undefined() {
        let Some(current) = current else {
            return Ok(None);
        };
        if !current.is_configurable() || !rt.is_extensible(target)? {
            return violation(
                rt,
                "getOwnPropertyDescriptor",
                Some(key),
                "the target has the property",
            );
        }
        return Ok(None);
    }
    let extensible = rt.is_extensible(target)?;
    let mut desc = rt.to_descriptor(result)?;
    // `CompletePropertyDescriptor`
    if desc.is_accessor() {
        desc.get.get_or_insert(Value::UNDEFINED);
        desc.set.get_or_insert(Value::UNDEFINED);
    } else {
        desc.value.get_or_insert(Value::UNDEFINED);
        desc.writable.get_or_insert(false);
    }
    desc.enumerable.get_or_insert(false);
    desc.configurable.get_or_insert(false);
    if !is_compatible(current, extensible, &desc) {
        return violation(
            rt,
            "getOwnPropertyDescriptor",
            Some(key),
            "it does not fit the target's",
        );
    }
    if desc.configurable == Some(false) {
        let conflict = match current {
            None => true,
            Some(c) => c.is_configurable() || desc.writable == Some(false) && c.is_writable(),
        };
        if conflict {
            return violation(
                rt,
                "getOwnPropertyDescriptor",
                Some(key),
                "it is reported non-configurable",
            );
        }
    }
    let bit = |b: Option<bool>, a| if b == Some(true) { a } else { 0 };
    let attrs = bit(desc.writable, attr::WRITABLE)
        | bit(desc.enumerable, attr::ENUMERABLE)
        | bit(desc.configurable, attr::CONFIGURABLE);
    Ok(Some(match (desc.get, desc.set) {
        (Some(get), Some(set)) => {
            Property::new(rt.new_accessor(get, set).to_slot(), attrs | attr::ACCESSOR)
        }
        _ => Property::new(desc.value.unwrap_or(Value::UNDEFINED), attrs),
    }))
}

pub(crate) fn define_own_property(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
    desc: &Descriptor,
) -> Result<bool> {
    if key.is_private() {
        return Ok(rt.ordinary_define(o, key, desc));
    }
    let (handler, target, trap) = trap(rt, o, rt.names.define_property)?;
    let Some(trap) = trap else {
        return rt.define_own_property(target, key, desc);
    };
    let desc_object = rt.from_descriptor(desc);
    let key_value = key.to_value(rt);
    let result = rt.call(
        trap,
        handler,
        &[target.into(), key_value, desc_object.into()],
    )?;
    if !to_boolean(result) {
        return Ok(false);
    }
    let current = rt.get_own_property(target, key)?;
    let extensible = rt.is_extensible(target)?;
    let fixed = desc.configurable == Some(false);
    let bad = match current {
        None => !extensible || fixed,
        Some(c) => {
            !is_compatible(current, extensible, desc)
                || fixed && c.is_configurable()
                || c.accessor().is_none()
                    && !c.is_configurable()
                    && c.is_writable()
                    && desc.writable == Some(false)
        }
    };
    if bad {
        return violation(
            rt,
            "defineProperty",
            Some(key),
            "it does not fit the target's property",
        );
    }
    Ok(true)
}

pub(crate) fn has(rt: &mut Runtime, o: Object, key: PropertyKey) -> Result<bool> {
    let (handler, target, trap) = trap(rt, o, rt.names.has)?;
    let Some(trap) = trap else {
        return rt.has_property(target, key);
    };
    let key_value = key.to_value(rt);
    let result = to_boolean(rt.call(trap, handler, &[target.into(), key_value])?);
    if !result
        && let Some(current) = rt.get_own_property(target, key)?
        && (!current.is_configurable() || !rt.is_extensible(target)?)
    {
        return violation(rt, "has", Some(key), "the target has the property");
    }
    Ok(result)
}

pub(crate) fn get(rt: &mut Runtime, o: Object, key: PropertyKey, receiver: Value) -> Result {
    let (handler, target, trap) = trap(rt, o, rt.names.get)?;
    let Some(trap) = trap else {
        return match rt.get_known(target, key) {
            Some(value) => Ok(value),
            None => rt.get_with_receiver(target, key, receiver),
        };
    };
    let key_value = key.to_value(rt);
    let value = Caller::new(trap).call(rt, handler, [target.into(), key_value, receiver])?;
    if let Some(current) = rt.get_own_property(target, key)?
        && !current.is_configurable()
    {
        let bad = match current.accessor() {
            Some(a) => a.get().is_undefined() && !value.is_undefined(),
            None => !current.is_writable() && !same_value(value, current.value),
        };
        if bad {
            return violation(rt, "get", Some(key), "the target's property is fixed");
        }
    }
    Ok(value)
}

pub(crate) fn set(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
    value: Value,
    receiver: Value,
) -> Result<bool> {
    let (handler, target, trap) = trap(rt, o, rt.names.set)?;
    let Some(trap) = trap else {
        return rt.set_with_receiver(target, key, value, receiver);
    };
    let key_value = key.to_value(rt);
    let result =
        Caller::new(trap).call(rt, handler, [target.into(), key_value, value, receiver])?;
    if !to_boolean(result) {
        return Ok(false);
    }
    if let Some(current) = rt.get_own_property(target, key)?
        && !current.is_configurable()
    {
        let bad = match current.accessor() {
            Some(a) => a.set().is_undefined(),
            None => !current.is_writable() && !same_value(value, current.value),
        };
        if bad {
            return violation(rt, "set", Some(key), "the target's property is fixed");
        }
    }
    Ok(true)
}

pub(crate) fn delete(rt: &mut Runtime, o: Object, key: PropertyKey) -> Result<bool> {
    let (handler, target, trap) = trap(rt, o, rt.names.delete_property)?;
    let Some(trap) = trap else {
        return rt.delete_property(target, key);
    };
    let key_value = key.to_value(rt);
    if !to_boolean(rt.call(trap, handler, &[target.into(), key_value])?) {
        return Ok(false);
    }
    if let Some(current) = rt.get_own_property(target, key)?
        && (!current.is_configurable() || !rt.is_extensible(target)?)
    {
        return violation(
            rt,
            "deleteProperty",
            Some(key),
            "the target's property cannot go",
        );
    }
    Ok(true)
}

pub(crate) fn own_keys(rt: &mut Runtime, o: Object) -> Result<List> {
    let (handler, target, trap) = trap(rt, o, rt.names.own_keys)?;
    let Some(trap) = trap else {
        return rt.own_keys(target, KeyFilter::All);
    };
    let result = rt.call(trap, handler, &[target.into()])?;
    let Some(array) = result.as_object() else {
        return rt.throw_type("CreateListFromArrayLike called on non-object");
    };
    let mut keys = List::new(rt);
    let mut seen = std::collections::HashSet::new();
    for i in 0..rt.length_of(array)? {
        let key = rt.get_index(array, i)?;
        if !key.is_string() && !key.is_symbol() {
            return violation(rt, "ownKeys", None, "it holds something that is no key");
        }
        // Equal strings intern to one key, which the list keeps alive.
        if !seen.insert(rt.to_property_key(key)?) {
            return violation(rt, "ownKeys", None, "it holds duplicates");
        }
        keys.push(rt, key);
    }
    let extensible = rt.is_extensible(target)?;
    let target_keys = rt.own_keys(target, KeyFilter::All)?;
    let mut fixed = List::new(rt);
    let mut loose = List::new(rt);
    for &key in target_keys.iter() {
        let property_key = rt.to_property_key(key)?;
        let current = rt.get_own_property(target, property_key)?;
        if current.is_some_and(|p| !p.is_configurable()) {
            fixed.push(rt, key);
        } else {
            loose.push(rt, key);
        }
    }
    if extensible && fixed.is_empty() {
        return Ok(keys);
    }
    for &key in fixed.iter() {
        if !seen.remove(&rt.to_property_key(key)?) {
            return violation(rt, "ownKeys", None, "it lacks a non-configurable key");
        }
    }
    if extensible {
        return Ok(keys);
    }
    for &key in loose.iter() {
        if !seen.remove(&rt.to_property_key(key)?) {
            return violation(rt, "ownKeys", None, "the target is not extensible");
        }
    }
    if !seen.is_empty() {
        return violation(rt, "ownKeys", None, "the target is not extensible");
    }
    Ok(keys)
}

pub(crate) fn call(rt: &mut Runtime, o: Object, this: Value, args: &[Value]) -> Result {
    let (handler, target, trap) = trap(rt, o, rt.names.apply)?;
    let Some(trap) = trap else {
        return rt.call(target.into(), this, args);
    };
    let array = rt.new_array_from(args);
    rt.call(trap, handler, &[target.into(), this, array.into()])
}

pub(crate) fn construct(rt: &mut Runtime, o: Object, args: &[Value], new_target: Value) -> Result {
    let (handler, target, trap) = trap(rt, o, rt.names.construct)?;
    let Some(trap) = trap else {
        return rt.construct(target.into(), args, new_target);
    };
    let array = rt.new_array_from(args);
    let result = rt.call(trap, handler, &[target.into(), array.into(), new_target])?;
    if !result.is_object() {
        return rt.throw_type("proxy [[Construct]] must return an object");
    }
    Ok(result)
}
