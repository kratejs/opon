//! Object internal methods (`[[Get]]` and so on), for every kind of object.
//!
//! These are the slow, complete paths. The interpreter's inline caches cover
//! the common cases before they get here.

use crate::cell::{Kind, flag};
use crate::heap::Marker;
use crate::object::{Accessor, List, Object};
use crate::proxy;
use crate::runtime::{Result, Runtime};
use crate::shape::{ShapeTable, attr};
use crate::string::JsString;
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;
use crate::{arguments, host, module, typed_array};

/// A property descriptor. `None` is an absent field.
#[derive(Clone, Copy, Debug, Default)]
pub struct Descriptor {
    pub value: Option<Value>,
    pub get: Option<Value>,
    pub set: Option<Value>,
    pub writable: Option<bool>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
}

impl Descriptor {
    pub fn data(value: Value, attrs: u8) -> Descriptor {
        Descriptor {
            value: Some(value),
            writable: Some(attrs & attr::WRITABLE != 0),
            enumerable: Some(attrs & attr::ENUMERABLE != 0),
            configurable: Some(attrs & attr::CONFIGURABLE != 0),
            ..Descriptor::default()
        }
    }
    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }
    pub fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }
    /// Attribute bits, absent fields counting as false.
    fn attrs(&self) -> u8 {
        let bit = |b: Option<bool>, a| if b == Some(true) { a } else { 0 };
        bit(self.writable, attr::WRITABLE)
            | bit(self.enumerable, attr::ENUMERABLE)
            | bit(self.configurable, attr::CONFIGURABLE)
            | if self.is_accessor() {
                attr::ACCESSOR
            } else {
                0
            }
    }
}

/// An own property as found: a value or, with the `ACCESSOR` attribute, an
/// accessor cell.
#[derive(Clone, Copy, Debug)]
pub struct Property {
    pub value: Value,
    pub attrs: u8,
}

impl Property {
    pub fn new(value: Value, attrs: u8) -> Property {
        Property { value, attrs }
    }
    pub fn accessor(self) -> Option<Accessor> {
        // SAFETY: the attribute says what the slot holds.
        (self.attrs & attr::ACCESSOR != 0).then(|| unsafe { Accessor::from_slot(self.value) })
    }
    pub fn is_enumerable(self) -> bool {
        self.attrs & attr::ENUMERABLE != 0
    }
    pub fn is_configurable(self) -> bool {
        self.attrs & attr::CONFIGURABLE != 0
    }
    pub fn is_writable(self) -> bool {
        self.attrs & attr::WRITABLE != 0
    }
    pub fn descriptor(self) -> Descriptor {
        match self.accessor() {
            Some(a) => Descriptor {
                get: Some(a.get()),
                set: Some(a.set()),
                enumerable: Some(self.is_enumerable()),
                configurable: Some(self.is_configurable()),
                ..Descriptor::default()
            },
            None => Descriptor::data(self.value, self.attrs),
        }
    }
}

/// Which keys `own_keys_filtered` returns.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyFilter {
    All,
    Strings,
    Symbols,
}

#[inline]
fn is_proxy(o: Object) -> bool {
    matches!(o.kind(), Kind::Proxy | Kind::CallableProxy)
}

/// Whether a key is one of those a lazy function does not have yet.
#[inline]
fn is_lazy_key(rt: &Runtime, o: Object, key: PropertyKey) -> bool {
    o.has_flag(flag::LAZY_FUNCTION)
        && (key == rt.names.length || key == rt.names.name || key == rt.names.prototype)
}

impl Runtime {
    // --- [[GetOwnProperty]] -------------------------------------------------------

    pub fn get_own_property(&mut self, o: Object, key: PropertyKey) -> Result<Option<Property>> {
        const SPECIAL: u16 = flag::EXOTIC | flag::LAZY_FUNCTION | flag::LAZY_PROPERTIES;
        if o.has_flag(SPECIAL) {
            self.make_lazy_property(o, key);
            if let Some(result) = self.exotic_own_property(o, key)? {
                return Ok(result);
            }
        }
        Ok(self.ordinary_own_property(o, key))
    }

    /// Looks only at slots and elements.
    #[inline]
    pub(crate) fn ordinary_own_property(&self, o: Object, key: PropertyKey) -> Option<Property> {
        if let Some(i) = key.as_index() {
            return o.element(i).map(|(v, a)| Property::new(v, a));
        }
        let shape = o.shape(self);
        shape
            .lookup(key)
            .map(|(slot, attrs)| Property::new(o.slot(shape, slot), attrs))
    }

    /// An own property that is really stored in the object, found without
    /// running any code: for debuggers and stack traces.
    pub fn ordinary_property(&self, o: Object, key: PropertyKey) -> Option<Property> {
        self.ordinary_own_property(o, key)
    }
    /// The names and symbols of such properties, without indexes.
    pub fn ordinary_keys(&self, o: Object) -> Vec<PropertyKey> {
        o.shape(self)
            .entries()
            .iter()
            .map(|e| e.key)
            .filter(|k| *k != PropertyKey::NONE)
            .collect()
    }

    /// The outer `None` means "treat it as ordinary".
    fn exotic_own_property(
        &mut self,
        o: Object,
        key: PropertyKey,
    ) -> Result<Option<Option<Property>>> {
        Ok(match o.kind() {
            Kind::Array if key == self.names.length => {
                let writable = !o.has_flag(flag::LENGTH_READONLY);
                let attrs = if writable { attr::WRITABLE } else { 0 };
                Some(Some(Property::new(o.array_length().into(), attrs)))
            }
            Kind::StringObject => {
                let s = self.primitive_value(o).as_string().expect("holds a string");
                match key.get() {
                    Key::Index(i) if (i as usize) < s.len() => {
                        let c = self.char_string(s.text().at(i as usize));
                        Some(Some(Property::new(c.into(), attr::ENUMERABLE)))
                    }
                    _ if key == self.names.length => Some(Some(Property::new(s.len().into(), 0))),
                    _ => None,
                }
            }
            Kind::Arguments => key.as_index().and_then(|i| {
                let value = arguments::mapped(o, i)?;
                o.element(i)
                    .map(|(_, attrs)| Some(Property::new(value, attrs)))
            }),
            Kind::TypedArray => typed_array::own_property(self, o, key),
            Kind::ModuleNamespace => module::own_property(self, o, key)?,
            Kind::Proxy | Kind::CallableProxy => Some(proxy::get_own_property(self, o, key)?),
            Kind::Native if !key.is_private() => match host::exotic(o) {
                Some(ops) if self.ordinary_own_property(o, key).is_none() => {
                    let found = (ops.get_own)(self, o, key)?;
                    Some(found.map(|desc| self.property_of(&desc)))
                }
                _ => None,
            },
            _ if is_lazy_key(self, o, key) => {
                self.materialize_function(o);
                None
            }
            _ => None,
        })
    }

    /// The property that a complete descriptor describes.
    fn property_of(&mut self, desc: &Descriptor) -> Property {
        let undefined = Value::UNDEFINED;
        let value = if desc.is_accessor() {
            self.new_accessor(desc.get.unwrap_or(undefined), desc.set.unwrap_or(undefined))
                .to_slot()
        } else {
            desc.value.unwrap_or(undefined)
        };
        Property::new(value, desc.attrs())
    }

    /// The hooks to use for a key of an embedder's exotic object: none if the
    /// object has a real property of that name.
    #[inline]
    fn exotic_ops(&self, o: Object, key: PropertyKey) -> Option<&'static host::ExoticOps> {
        let ops = host::exotic(o)?;
        (!key.is_private() && self.ordinary_own_property(o, key).is_none()).then_some(ops)
    }

    /// Whether an object has a named property itself, if its shape alone can
    /// tell. Nothing is run or made then.
    #[inline]
    fn in_shape(&self, o: Object, key: PropertyKey) -> Option<bool> {
        let special = flag::EXOTIC | flag::LAZY_FUNCTION | flag::LAZY_PROPERTIES;
        if key.is_index() || o.has_flag(special) {
            return None;
        }
        // `access::is_cacheable` answers for all objects of a shape. This is
        // about one, whose kind is known.
        let by_shape = match o.kind() {
            Kind::Proxy | Kind::CallableProxy | Kind::ModuleNamespace | Kind::TypedArray => false,
            Kind::Array | Kind::StringObject => key != self.names.length,
            Kind::Object => true,
            _ => key != self.names.caller && key != self.names.arguments,
        };
        by_shape.then(|| o.shape(self).lookup(key).is_some())
    }

    pub fn has_own_property(&mut self, o: Object, key: PropertyKey) -> Result<bool> {
        if let Some(has) = self.in_shape(o, key) {
            return Ok(has);
        }
        Ok(self.get_own_property(o, key)?.is_some())
    }

    // --- [[DefineOwnProperty]] ----------------------------------------------------

    /// Returns false where the specification does; see `define_or_throw`.
    pub fn define_own_property(
        &mut self,
        o: Object,
        key: PropertyKey,
        desc: &Descriptor,
    ) -> Result<bool> {
        if o.has_flag(flag::EXOTIC | flag::LAZY_FUNCTION | flag::LAZY_PROPERTIES) {
            self.make_lazy_property(o, key);
            match o.kind() {
                Kind::Array => return self.array_define(o, key, desc),
                Kind::Proxy | Kind::CallableProxy => {
                    return proxy::define_own_property(self, o, key, desc);
                }
                Kind::TypedArray => {
                    if let Some(done) = typed_array::define(self, o, key, desc) {
                        return done;
                    }
                }
                Kind::ModuleNamespace => return module::define(self, o, key, desc),
                Kind::Arguments => {
                    if let Some(i) = key.as_index()
                        && arguments::mapped(o, i).is_some()
                    {
                        return self.arguments_define(o, i, desc);
                    }
                }
                Kind::StringObject => {
                    if let Some(Some(current)) = self.exotic_own_property(o, key)? {
                        return Ok(is_compatible(Some(current), false, desc));
                    }
                }
                Kind::Native if !key.is_private() => {
                    if let Some(define) = host::exotic(o).and_then(|ops| ops.define) {
                        return define(self, o, key, desc);
                    }
                }
                // Any other name comes after `length` and `name`.
                _ if !key.is_symbol() => self.materialize_function(o),
                _ => {}
            }
        }
        Ok(self.ordinary_define(o, key, desc))
    }

    /// `ValidateAndApplyPropertyDescriptor` over slots and elements.
    pub(crate) fn ordinary_define(
        &mut self,
        o: Object,
        key: PropertyKey,
        desc: &Descriptor,
    ) -> bool {
        let current = self.ordinary_own_property(o, key);
        let extensible = !o.has_flag(flag::NON_EXTENSIBLE);
        if !is_compatible(current, extensible, desc) {
            return false;
        }
        let Some(current) = current else {
            let value = if desc.is_accessor() {
                let undefined = Value::UNDEFINED;
                self.new_accessor(desc.get.unwrap_or(undefined), desc.set.unwrap_or(undefined))
                    .to_slot()
            } else {
                desc.value.unwrap_or(Value::UNDEFINED)
            };
            self.put_own(o, key, value, desc.attrs());
            return true;
        };
        // Fields that are absent keep their value, except that a change
        // between data and accessor resets the others.
        let keep = |field: Option<bool>, bit| match field {
            Some(true) => bit,
            Some(false) => 0,
            None => current.attrs & bit,
        };
        let mut attrs =
            keep(desc.enumerable, attr::ENUMERABLE) | keep(desc.configurable, attr::CONFIGURABLE);
        let value = if desc.is_accessor() {
            attrs |= attr::ACCESSOR;
            let old = current.accessor();
            let get = desc
                .get
                .or(old.map(Accessor::get))
                .unwrap_or(Value::UNDEFINED);
            let set = desc
                .set
                .or(old.map(Accessor::set))
                .unwrap_or(Value::UNDEFINED);
            self.new_accessor(get, set).to_slot()
        } else if desc.is_data() && current.accessor().is_some() {
            attrs |= if desc.writable == Some(true) {
                attr::WRITABLE
            } else {
                0
            };
            desc.value.unwrap_or(Value::UNDEFINED)
        } else {
            attrs |= keep(desc.writable, attr::WRITABLE) | current.attrs & attr::ACCESSOR;
            desc.value.unwrap_or(current.value)
        };
        self.put_own(o, key, value, attrs);
        true
    }

    /// Creates or replaces an own property without any check.
    pub fn put_own(&mut self, o: Object, key: PropertyKey, value: Value, attrs: u8) {
        if let Some(i) = key.as_index() {
            return self.put_element(o, i, value, attrs);
        }
        self.note_patch(o, key);
        let shape = o.shape(self);
        match shape.lookup(key) {
            Some((slot, _)) => {
                self.set_slot_attrs(o, slot, attrs);
                o.set_slot(o.shape(self), slot, value);
            }
            None => self.add_slot(o, key, value, attrs),
        }
    }

    /// Notices changes to the methods that iterate arrays.
    #[inline]
    fn note_patch(&mut self, o: Object, key: PropertyKey) {
        if o.has_flag(flag::IS_PROTOTYPE)
            && (key == self.names.next
                || key == self.names.return_
                || key == PropertyKey::symbol(self.symbols.iterator))
        {
            self.array_iteration_patched |= crate::iterate::is_array_iteration(self, o);
        }
    }

    fn array_define(&mut self, o: Object, key: PropertyKey, desc: &Descriptor) -> Result<bool> {
        if key == self.names.length {
            return self.array_define_length(o, desc);
        }
        if let Some(i) = key.as_index() {
            let length = o.array_length();
            if i >= length && o.has_flag(flag::LENGTH_READONLY) {
                return Ok(false);
            }
            if !self.ordinary_define(o, key, desc) {
                return Ok(false);
            }
            if i >= length {
                o.set_array_length(i + 1);
            }
            return Ok(true);
        }
        Ok(self.ordinary_define(o, key, desc))
    }

    /// `ArraySetLength`
    fn array_define_length(&mut self, o: Object, desc: &Descriptor) -> Result<bool> {
        let mut new_length = None;
        if let Some(value) = desc.value {
            // Converted twice, visibly, as the specification says.
            let n = self.to_uint32(value)?;
            if n as f64 != self.to_number(value)? {
                return self.throw_range("Invalid array length");
            }
            new_length = Some(n);
        }
        let read_only = o.has_flag(flag::LENGTH_READONLY);
        if desc.configurable == Some(true)
            || desc.enumerable == Some(true)
            || desc.is_accessor()
            || read_only && desc.writable == Some(true)
        {
            return Ok(false);
        }
        if let Some(n) = new_length
            && n != o.array_length()
        {
            if read_only {
                return Ok(false);
            }
            let done = self.set_array_length_checked(o, n);
            if desc.writable == Some(false) {
                o.set_flag(flag::LENGTH_READONLY);
            }
            return Ok(done);
        }
        if desc.writable == Some(false) {
            o.set_flag(flag::LENGTH_READONLY);
        }
        Ok(true)
    }

    /// Sets the length of an array, deleting elements past it. Returns false
    /// if one cannot be deleted; the length then ends just after it.
    fn set_array_length_checked(&mut self, o: Object, new: u32) -> bool {
        if new >= o.array_length() {
            o.set_array_length(new);
            return true;
        }
        if o.has_flag(flag::ELEMENTS_READONLY) && new < o.elements().len() as u32 {
            self.make_sparse(o);
        }
        if let Some(map) = o.sparse() {
            while let Some(k) = map.last_before(u64::MAX).filter(|&k| k >= new) {
                if map.get(k).is_some_and(|(_, a)| a & attr::CONFIGURABLE == 0) {
                    o.set_array_length(k + 1);
                    return false;
                }
                map.remove(k);
            }
        } else {
            o.truncate_dense(new as usize);
        }
        o.set_array_length(new);
        true
    }

    fn arguments_define(&mut self, o: Object, i: u32, desc: &Descriptor) -> Result<bool> {
        let mapped = arguments::mapped(o, i).expect("the caller checked");
        let mut desc = *desc;
        // The element's own copy may be out of date.
        if !desc.is_accessor() && desc.value.is_none() && desc.writable == Some(false) {
            desc.value = Some(mapped);
        } else {
            let (_, attrs) = o.element(i).expect("a mapped element exists");
            self.put_element(o, i, mapped, attrs);
        }
        if !self.ordinary_define(o, PropertyKey::index(i), &desc) {
            return Ok(false);
        }
        if desc.is_accessor() {
            arguments::unmap(o, i);
        } else {
            if let Some(value) = desc.value {
                arguments::set_mapped(o, i, value);
            }
            if desc.writable == Some(false) {
                arguments::unmap(o, i);
            }
        }
        Ok(true)
    }

    // --- [[HasProperty]] ------------------------------------------------------------

    pub fn has_property(&mut self, o: Object, key: PropertyKey) -> Result<bool> {
        let mut o = o;
        while let Some(has) = self.in_shape(o, key) {
            match o.shape(self).proto() {
                Some(proto) if !has => o = proto,
                _ => return Ok(has),
            }
        }
        loop {
            match o.kind() {
                Kind::Proxy | Kind::CallableProxy => return proxy::has(self, o, key),
                Kind::ModuleNamespace => return module::has(self, o, key),
                Kind::TypedArray => {
                    if let Some(found) = typed_array::has(self, o, key) {
                        return Ok(found);
                    }
                }
                Kind::Native if o.has_flag(flag::EXOTIC) => {
                    if let Some(ops) = self.exotic_ops(o, key) {
                        return (ops.has)(self, o, key);
                    }
                }
                _ => {}
            }
            if self.get_own_property(o, key)?.is_some() {
                return Ok(true);
            }
            match o.shape(self).proto() {
                Some(proto) => o = proto,
                None => return Ok(false),
            }
        }
    }

    // --- [[Get]] --------------------------------------------------------------------

    #[inline]
    pub fn get(&mut self, o: Object, key: PropertyKey) -> Result {
        self.get_with_receiver(o, key, o.into())
    }

    pub fn get_with_receiver(&mut self, o: Object, key: PropertyKey, receiver: Value) -> Result {
        let mut o = o;
        loop {
            let special = flag::EXOTIC | flag::LAZY_FUNCTION | flag::LAZY_PROPERTIES;
            let found = if o.has_flag(special) {
                match o.kind() {
                    Kind::Proxy | Kind::CallableProxy => {
                        return proxy::get(self, o, key, receiver);
                    }
                    Kind::TypedArray => {
                        if let Some(value) = typed_array::get(self, o, key) {
                            return Ok(value);
                        }
                    }
                    Kind::ModuleNamespace => return module::get(self, o, key),
                    Kind::Native => {
                        if let Some(ops) = self.exotic_ops(o, key) {
                            return (ops.get)(self, o, key, receiver);
                        }
                    }
                    _ => {}
                }
                self.get_own_property(o, key)?
            } else {
                self.ordinary_own_property(o, key)
            };
            if let Some(property) = found {
                return match property.accessor() {
                    None => Ok(property.value),
                    Some(accessor) => {
                        if (key == self.names.caller || key == self.names.arguments)
                            && let Some(value) = self.activation_of(accessor, receiver, key)
                        {
                            return Ok(value);
                        }
                        self.call_getter(accessor, receiver)
                    }
                };
            }
            match o.shape(self).proto() {
                Some(proto) => o = proto,
                None => return Ok(Value::UNDEFINED),
            }
        }
    }

    pub fn call_getter(&mut self, accessor: Accessor, receiver: Value) -> Result {
        match accessor.get().as_object() {
            Some(getter) => self.call(getter.into(), receiver, &[]),
            None => Ok(Value::UNDEFINED),
        }
    }

    pub fn get_index(&mut self, o: Object, i: u64) -> Result {
        if let Ok(i) = u32::try_from(i)
            && let Some(value) = o.dense(i)
            && !o.has_flag(flag::EXOTIC)
        {
            return Ok(value);
        }
        if o.is_array_kind()
            && let Ok(i) = u32::try_from(i)
            && let Some(value) = o.dense(i)
        {
            return Ok(value);
        }
        let key = self.index_key(i);
        self.get(o, key)
    }

    /// The key for a non-negative integer, which may be past the array
    /// indexes.
    #[inline]
    pub fn index_key(&mut self, i: u64) -> PropertyKey {
        if i < PropertyKey::INDEX_END as u64 {
            return PropertyKey::index(i as u32);
        }
        self.key(&i.to_string())
    }

    /// `GetV`: a property of any value but null and undefined.
    pub fn get_v(&mut self, value: Value, key: PropertyKey) -> Result {
        if let Some(o) = value.as_object() {
            return self.get(o, key);
        }
        if let Some(s) = value.as_string() {
            if key == self.names.length {
                return Ok(s.len().into());
            }
            if let Some(i) = key.as_index()
                && (i as usize) < s.len()
            {
                return Ok(self.char_string(s.text().at(i as usize)).into());
            }
        }
        if value.is_nullish() {
            let what = if value.is_null() { "null" } else { "undefined" };
            let message = format!(
                "Cannot read properties of {what} (reading '{}')",
                key.display()
            );
            return self.throw_type(&message);
        }
        let proto = self.prototype_of_primitive(value);
        self.get_with_receiver(proto, key, value)
    }

    /// `GetMethod`: `None` when the property is null or undefined.
    pub fn get_method(&mut self, value: Value, key: PropertyKey) -> Result<Option<Value>> {
        let method = self.get_v(value, key)?;
        if method.is_nullish() {
            return Ok(None);
        }
        if !crate::function::is_callable(method) {
            return self.throw_not_callable(method, Some(key));
        }
        Ok(Some(method))
    }

    /// `Invoke`
    pub fn invoke(&mut self, value: Value, key: PropertyKey, args: &[Value]) -> Result {
        let method = self.get_v(value, key)?;
        if !crate::function::is_callable(method) {
            return self.throw_not_callable(method, Some(key));
        }
        self.call(method, value, args)
    }

    #[cold]
    pub fn throw_not_callable<T>(&mut self, value: Value, key: Option<PropertyKey>) -> Result<T> {
        let what = match key {
            Some(key) => key.display(),
            None => self.describe(value),
        };
        self.throw_type(&format!("{what} is not a function"))
    }

    // --- [[Set]] --------------------------------------------------------------------

    /// `Set(o, key, value, true)`: assigns or throws a TypeError.
    pub fn set(&mut self, o: Object, key: PropertyKey, value: Value) -> Result<()> {
        if self.set_with_receiver(o, key, value, o.into())? {
            return Ok(());
        }
        self.throw_read_only(o.into(), key)
    }

    #[cold]
    pub fn throw_read_only<T>(&mut self, target: Value, key: PropertyKey) -> Result<T> {
        let target = self.describe(target);
        let message = format!("Cannot assign to property '{}' of {target}", key.display());
        self.throw_type(&message)
    }

    pub fn set_index(&mut self, o: Object, i: u64, value: Value) -> Result<()> {
        let key = self.index_key(i);
        self.set(o, key, value)
    }

    pub fn set_with_receiver(
        &mut self,
        o: Object,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> Result<bool> {
        let mut holder = o;
        let property = loop {
            if holder.has_flag(flag::EXOTIC) {
                match holder.kind() {
                    Kind::Proxy | Kind::CallableProxy => {
                        return proxy::set(self, holder, key, value, receiver);
                    }
                    Kind::TypedArray => {
                        if let Some(done) = typed_array::set(self, holder, key, value, receiver) {
                            return done;
                        }
                    }
                    Kind::ModuleNamespace => return Ok(false),
                    Kind::Native => {
                        if let Some(ops) = self.exotic_ops(holder, key) {
                            return (ops.set)(self, holder, key, value, receiver);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(property) = self.get_own_property(holder, key)? {
                break Some(property);
            }
            match holder.shape(self).proto() {
                Some(proto) => holder = proto,
                None => break None,
            }
        };
        if let Some(property) = property {
            if let Some(accessor) = property.accessor() {
                let setter = accessor.set();
                if setter.is_undefined() {
                    return Ok(false);
                }
                self.call(setter, receiver, &[value])?;
                return Ok(true);
            }
            if !property.is_writable() {
                return Ok(false);
            }
        }
        let Some(receiver) = receiver.as_object() else {
            return Ok(false);
        };
        if property.is_some() && holder == receiver {
            // The property just found is the one to change.
            return self.write_own(receiver, key, value);
        }
        let special = flag::EXOTIC | flag::LAZY_FUNCTION | flag::NON_EXTENSIBLE;
        if property.is_none() && receiver == o && !o.has_flag(special) && !key.is_index() {
            // It was looked for just now.
            self.note_patch(o, key);
            self.add_slot(o, key, value, attr::ALL);
            return Ok(true);
        }
        // `OrdinarySetWithOwnDescriptor`, from where the receiver matters.
        match self.get_own_property(receiver, key)? {
            Some(own) => {
                if own.accessor().is_some() || !own.is_writable() {
                    return Ok(false);
                }
                let desc = Descriptor {
                    value: Some(value),
                    ..Descriptor::default()
                };
                self.define_own_property(receiver, key, &desc)
            }
            None => self.define_own_property(receiver, key, &Descriptor::data(value, attr::ALL)),
        }
    }

    /// Changes the value of an existing, writable own data property.
    fn write_own(&mut self, o: Object, key: PropertyKey, value: Value) -> Result<bool> {
        let exotic = o.has_flag(flag::EXOTIC) && o.kind() != Kind::Native;
        if exotic && !(o.is_array_kind() && key != self.names.length) {
            let desc = Descriptor {
                value: Some(value),
                ..Descriptor::default()
            };
            return self.define_own_property(o, key, &desc);
        }
        match key.as_index() {
            Some(i) => {
                let attrs = o.element(i).map_or(attr::ALL, |e| e.1);
                self.put_element(o, i, value, attrs);
            }
            None => {
                self.note_patch(o, key);
                let shape = o.shape(self);
                let (slot, _) = shape.lookup(key).expect("the property exists");
                o.set_slot(shape, slot, value);
            }
        }
        Ok(true)
    }

    // --- [[Delete]] -------------------------------------------------------------------

    pub fn delete_property(&mut self, o: Object, key: PropertyKey) -> Result<bool> {
        if o.has_flag(flag::EXOTIC) {
            match o.kind() {
                Kind::Proxy | Kind::CallableProxy => return proxy::delete(self, o, key),
                Kind::TypedArray => {
                    if let Some(done) = typed_array::delete(self, o, key) {
                        return Ok(done);
                    }
                }
                Kind::ModuleNamespace => return module::delete(self, o, key),
                Kind::Native => {
                    if let Some(ops) = self.exotic_ops(o, key) {
                        return (ops.delete)(self, o, key);
                    }
                }
                _ => {}
            }
        }
        const SPECIAL: u16 =
            flag::EXOTIC | flag::LAZY_FUNCTION | flag::LAZY_PROPERTIES | flag::IS_PROTOTYPE;
        if !key.is_index() && !o.has_flag(SPECIAL) {
            return Ok(match o.shape(self).lookup(key) {
                None => true,
                Some((_, attrs)) if attrs & attr::CONFIGURABLE == 0 => false,
                Some((slot, _)) => {
                    self.remove_slot(o, slot);
                    true
                }
            });
        }
        // A property that is made on first use need not be made to go away.
        let is_plain = o.flags() & (flag::EXOTIC | flag::LAZY_FUNCTION) == 0;
        let property = match self.ordinary_own_property(o, key) {
            Some(property) if is_plain => Some(property),
            _ => self.get_own_property(o, key)?,
        };
        let Some(property) = property else {
            return Ok(true);
        };
        if !property.is_configurable() {
            return Ok(false);
        }
        match key.as_index() {
            Some(i) => {
                self.remove_element(o, i);
                if o.kind() == Kind::Arguments {
                    arguments::unmap(o, i);
                }
            }
            None => {
                self.note_patch(o, key);
                let (slot, _) = o.shape(self).lookup(key).expect("the property exists");
                self.remove_slot(o, slot);
            }
        }
        Ok(true)
    }

    /// `DeletePropertyOrThrow`
    pub fn delete_or_throw(&mut self, o: Object, key: PropertyKey) -> Result<()> {
        if self.delete_property(o, key)? {
            return Ok(());
        }
        let message = format!("Cannot delete property '{}'", key.display());
        self.throw_type(&message)
    }

    // --- [[OwnPropertyKeys]] ------------------------------------------------------------

    /// The own keys in specification order, as string and symbol values.
    /// Private names are left out.
    pub fn own_keys(&mut self, o: Object, filter: KeyFilter) -> Result<List> {
        let mut out = List::new(self);
        match o.kind() {
            Kind::Proxy | Kind::CallableProxy => {
                let keys = proxy::own_keys(self, o)?;
                for &key in keys.iter() {
                    let wanted = match filter {
                        KeyFilter::All => true,
                        KeyFilter::Strings => key.is_string(),
                        KeyFilter::Symbols => key.is_symbol(),
                    };
                    if wanted {
                        out.push(self, key);
                    }
                }
                return Ok(out);
            }
            Kind::ModuleNamespace => module::push_names(self, o, &mut out, filter)?,
            _ => {}
        }
        self.materialize_function(o);
        if filter != KeyFilter::Symbols {
            let virtual_count = match o.kind() {
                Kind::StringObject => self.primitive_value(o).as_string().unwrap().len() as u64,
                Kind::TypedArray => typed_array::length(o).unwrap_or(0) as u64,
                _ => 0,
            };
            for i in 0..virtual_count {
                self.tick()?;
                let key = self.index_key(i).to_value(self);
                out.push(self, key);
            }
            for i in self.element_keys(o) {
                self.tick()?;
                let key = self.index_string(i);
                out.push(self, key.into());
            }
            if matches!(o.kind(), Kind::Array | Kind::StringObject) {
                let length = self.names.length.to_value(self);
                out.push(self, length);
            }
        }
        // Nothing below changes a shape, so its entries stay where they are.
        let entries = o.shape(self).entries();
        let mut has_symbols = false;
        for entry in entries.iter().filter(|e| e.key != PropertyKey::NONE) {
            match entry.key.get() {
                Key::String(s) if filter != KeyFilter::Symbols => out.push(self, s.into()),
                Key::Symbol(s) => has_symbols |= !s.is_private(),
                _ => {}
            }
        }
        if has_symbols && filter != KeyFilter::Strings {
            for entry in entries.iter().filter(|e| e.key != PropertyKey::NONE) {
                if let Key::Symbol(s) = entry.key.get()
                    && !s.is_private()
                {
                    out.push(self, s.into());
                }
            }
        }
        // It holds the shape, and that the entries.
        crate::heap::keep_alive(o);
        self.push_exotic_keys(o, &mut out, filter, false)?;
        Ok(out)
    }

    /// Appends the keys that an embedder's exotic object reports.
    fn push_exotic_keys(
        &mut self,
        o: Object,
        out: &mut List,
        filter: KeyFilter,
        only_enumerable: bool,
    ) -> Result<()> {
        let Some(ops) = host::exotic(o) else {
            return Ok(());
        };
        let mut keys = List::new(self);
        (ops.keys)(self, o, &mut keys, only_enumerable)?;
        for &key in keys.iter() {
            let property_key = self.to_property_key(key)?;
            let wanted = match filter {
                KeyFilter::All => true,
                KeyFilter::Strings => !key.is_symbol(),
                KeyFilter::Symbols => key.is_symbol(),
            };
            if wanted && self.ordinary_own_property(o, property_key).is_none() {
                out.push(self, key);
            }
        }
        Ok(())
    }

    /// The names of own enumerable string-keyed properties.
    pub fn enumerable_own_names(&mut self, o: Object) -> Result<List> {
        let has_other_keys = matches!(
            o.kind(),
            Kind::Proxy
                | Kind::CallableProxy
                | Kind::TypedArray
                | Kind::StringObject
                | Kind::ModuleNamespace
        );
        if !has_other_keys {
            // A name is made for every element.
            self.work(o.elements().len().saturating_mul(8))?;
            let mut out = self.enumerable_names_of_ordinary(o);
            self.push_exotic_keys(o, &mut out, KeyFilter::Strings, true)?;
            return Ok(out);
        }
        let keys = self.own_keys(o, KeyFilter::Strings)?;
        let mut out = List::with_capacity(self, keys.len());
        for &key in keys.iter() {
            let property_key = self.to_property_key(key)?;
            if self
                .get_own_property(o, property_key)?
                .is_some_and(Property::is_enumerable)
            {
                out.push(self, key);
            }
        }
        Ok(out)
    }

    /// The enumerable names of an object that has nothing but ordinary named
    /// properties. They are the same for all objects of its shape, and kept, so
    /// the list must not be changed.
    pub(crate) fn names_by_shape(&mut self, o: Object) -> Option<List> {
        if !is_listed_by_shape(o) {
            return None;
        }
        let shape = o.shape(self);
        let place = shape.id() as usize % NAMES_KEPT;
        if let Some(kept) = self.names_of_shapes.0[place]
            && kept.shape == shape.id()
        {
            return Some(kept.names);
        }
        let names = self.enumerable_names_of_ordinary(o);
        if shape.is_settled() {
            self.names_of_shapes.0[place] = Some(KeptNames {
                shape: shape.cache_id(),
                alone: 0,
                names,
            });
        }
        Some(names)
    }

    /// `names_by_shape` if `for`-`in` visits no others: no prototype has an
    /// enumerable property.
    pub(crate) fn names_for_in(&mut self, o: Object) -> Option<List> {
        let names = self.names_by_shape(o)?;
        let shape = o.shape(self);
        let place = shape.id() as usize % NAMES_KEPT;
        let epoch = self.proto_epoch;
        let kept = |rt: &Self| rt.names_of_shapes.0[place].filter(|k| k.shape == shape.id());
        if self.indexed_prototypes {
            return None;
        }
        if kept(self).is_some_and(|k| k.alone == epoch) {
            return Some(names);
        }
        if !self.inherits_no_names(o) {
            return None;
        }
        if let Some(mut k) = kept(self) {
            k.alone = epoch;
            self.names_of_shapes.0[place] = Some(k);
        }
        Some(names)
    }

    /// Whether no prototype of an object has an enumerable property with a
    /// string for a key, as far as shapes tell.
    pub(crate) fn inherits_no_names(&self, o: Object) -> bool {
        let mut next = o.shape(self).proto();
        while let Some(proto) = next {
            let shape = proto.shape(self);
            let visible = |e: &crate::shape::Entry| {
                e.attrs & attr::ENUMERABLE != 0 && e.key != PropertyKey::NONE && !e.key.is_symbol()
            };
            if !is_listed_by_shape(proto) || shape.entries().iter().any(visible) {
                return false;
            }
            next = shape.proto();
        }
        true
    }

    /// `enumerable_own_names` where all properties are slots and elements. (The
    /// `length` of an array is not enumerable.)
    pub(crate) fn enumerable_names_of_ordinary(&mut self, o: Object) -> List {
        // What a lazy function lacks is not enumerable either.
        let entries = o.shape(self).entries();
        let mut out = List::with_capacity(self, entries.len() + o.elements().len());
        if o.elements_ptr() != crate::object::empty_elements() {
            for i in self.element_keys(o) {
                if o.element(i)
                    .is_some_and(|(_, attrs)| attrs & attr::ENUMERABLE != 0)
                {
                    let key = self.index_string(i);
                    out.push(self, key.into());
                }
            }
        }
        for entry in entries {
            if entry.attrs & attr::ENUMERABLE != 0
                && entry.key != PropertyKey::NONE
                && let Key::String(s) = entry.key.get()
            {
                out.push(self, s.into());
            }
        }
        crate::heap::keep_alive(o);
        out
    }

    // --- Prototypes and extensibility -------------------------------------------------------

    pub fn get_prototype_of(&mut self, o: Object) -> Result<Option<Object>> {
        if is_proxy(o) {
            proxy::get_prototype_of(self, o)
        } else {
            Ok(o.shape(self).proto())
        }
    }

    pub fn set_prototype_of(&mut self, o: Object, proto: Option<Object>) -> Result<bool> {
        if is_proxy(o) {
            return proxy::set_prototype_of(self, o, proto);
        }
        if o.shape(self).proto() == proto {
            return Ok(true);
        }
        let immutable = o.kind() == Kind::ModuleNamespace
            || self
                .all_realms()
                .any(|r| r.try_get(crate::realm::Intrinsic::ObjectPrototype) == Some(o));
        if immutable || o.has_flag(flag::NON_EXTENSIBLE) {
            return Ok(false);
        }
        let mut next = proto;
        while let Some(p) = next {
            if p == o {
                return Ok(false);
            }
            if is_proxy(p) {
                break;
            }
            next = p.shape(self).proto();
        }
        if crate::iterate::is_array_iteration(self, o) {
            self.array_iteration_patched = true;
        }
        if o.kind() == Kind::Array {
            // Iterating this array may find another `Symbol.iterator`.
            self.array_iteration_patched |=
                proto != self.realm.try_get(crate::realm::Intrinsic::ArrayPrototype);
        }
        self.set_proto_unchecked(o, proto);
        Ok(true)
    }

    pub fn is_extensible(&mut self, o: Object) -> Result<bool> {
        if is_proxy(o) {
            proxy::is_extensible(self, o)
        } else {
            Ok(!o.has_flag(flag::NON_EXTENSIBLE))
        }
    }

    pub fn prevent_extensions(&mut self, o: Object) -> Result<bool> {
        if is_proxy(o) {
            return proxy::prevent_extensions(self, o);
        }
        if o.kind() == Kind::TypedArray && !typed_array::can_prevent_extensions(o) {
            return Ok(false);
        }
        if !o.has_flag(flag::NON_EXTENSIBLE) {
            self.materialize_function(o);
            o.set_flag(flag::NON_EXTENSIBLE);
            // Cached additions check only the shape, so give the object one
            // that no extensible object has.
            let shape = o.shape(self);
            let shape = self.shape_without_extensions(shape, attr::NONE);
            o.set_shape(shape);
        }
        Ok(true)
    }

    // --- Conveniences ---------------------------------------------------------------------

    /// `CreateDataProperty`
    pub fn create_data_property(
        &mut self,
        o: Object,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool> {
        // An array that grows at its end is what most callers have.
        if o.is_array_kind()
            && let Some(i) = key.as_index()
            && i == o.array_length()
            && o.flags() & (flag::NON_EXTENSIBLE | flag::LENGTH_READONLY) == 0
        {
            self.put_element(o, i, value, attr::ALL);
            o.set_array_length(i + 1);
            return Ok(true);
        }
        self.define_own_property(o, key, &Descriptor::data(value, attr::ALL))
    }

    /// `CreateDataPropertyOrThrow`
    pub fn create_data(&mut self, o: Object, key: PropertyKey, value: Value) -> Result<()> {
        if self.create_data_property(o, key, value)? {
            return Ok(());
        }
        self.throw_cannot_define(key)
    }

    #[cold]
    pub fn throw_cannot_define<T>(&mut self, key: PropertyKey) -> Result<T> {
        let message = format!("Cannot define property '{}'", key.display());
        self.throw_type(&message)
    }

    /// `DefinePropertyOrThrow`
    pub fn define_or_throw(
        &mut self,
        o: Object,
        key: PropertyKey,
        desc: &Descriptor,
    ) -> Result<()> {
        if self.define_own_property(o, key, desc)? {
            return Ok(());
        }
        let message = format!("Cannot redefine property: {}", key.display());
        self.throw_type(&message)
    }

    /// `ToPropertyDescriptor`
    pub fn to_descriptor(&mut self, value: Value) -> Result<Descriptor> {
        let Some(o) = value.as_object() else {
            let what = self.describe(value);
            return self.throw_type(&format!("Property description must be an object: {what}"));
        };
        let field = |rt: &mut Runtime, key| -> Result<Option<Value>> {
            // Most descriptors are plain objects: find it in one walk.
            let mut next = Some(o);
            while let Some(o) = next.filter(|o| o.kind() == Kind::Object) {
                match rt.ordinary_own_property(o, key) {
                    Some(p) if p.accessor().is_none() => return Ok(Some(p.value)),
                    Some(_) => break,
                    None => next = o.shape(rt).proto(),
                }
            }
            if next.is_none() {
                return Ok(None);
            }
            Ok(if rt.has_property(o, key)? {
                Some(rt.get(o, key)?)
            } else {
                None
            })
        };
        let truthy = |v: Option<Value>| v.map(crate::convert::to_boolean);
        let enumerable = truthy(field(self, self.names.enumerable)?);
        let configurable = truthy(field(self, self.names.configurable)?);
        let value = field(self, self.names.value)?;
        let writable = truthy(field(self, self.names.writable)?);
        let get = field(self, self.names.get)?;
        if get.is_some_and(|g| !g.is_undefined() && !crate::function::is_callable(g)) {
            return self.throw_type("Getter must be a function");
        }
        let set = field(self, self.names.set)?;
        if set.is_some_and(|s| !s.is_undefined() && !crate::function::is_callable(s)) {
            return self.throw_type("Setter must be a function");
        }
        let desc = Descriptor {
            value,
            get,
            set,
            writable,
            enumerable,
            configurable,
        };
        if desc.is_accessor() && desc.is_data() {
            return self.throw_type(
                "Invalid property descriptor. Cannot both specify accessors and a value or writable attribute",
            );
        }
        Ok(desc)
    }

    /// `FromPropertyDescriptor`
    pub fn from_descriptor(&mut self, desc: &Descriptor) -> Object {
        let o = self.new_object();
        let bool = |b: Option<bool>| b.map(Value::from);
        let fields = [
            (self.names.value, desc.value),
            (self.names.writable, bool(desc.writable)),
            (self.names.get, desc.get),
            (self.names.set, desc.set),
            (self.names.enumerable, bool(desc.enumerable)),
            (self.names.configurable, bool(desc.configurable)),
        ];
        for (key, value) in fields {
            if let Some(value) = value {
                self.add_slot(o, key, value, attr::ALL);
            }
        }
        o
    }

    /// Defines a property of a built-in object. Not for user objects.
    pub fn define_builtin(&mut self, o: Object, key: &str, value: Value, attrs: u8) {
        let key = self.key(key);
        self.put_own(o, key, value, attrs);
    }

    pub fn get_str(&mut self, o: Object, key: &str) -> Result {
        let key = self.key(key);
        self.get(o, key)
    }
    pub fn set_str(&mut self, o: Object, key: &str, value: Value) -> Result<()> {
        let key = self.key(key);
        self.set(o, key, value)
    }

    /// A string-keyed property's string, for `ToString`-like conveniences.
    pub fn string_value(&mut self, text: &str) -> Value {
        let s: JsString = self.new_string(text);
        s.into()
    }
}

/// `IsCompatiblePropertyDescriptor`
pub fn is_compatible(current: Option<Property>, extensible: bool, desc: &Descriptor) -> bool {
    let Some(current) = current else {
        return extensible;
    };
    if current.is_configurable() {
        return true;
    }
    if desc.configurable == Some(true)
        || desc
            .enumerable
            .is_some_and(|e| e != current.is_enumerable())
    {
        return false;
    }
    match current.accessor() {
        Some(accessor) => {
            !desc.is_data()
                && desc.get.is_none_or(|g| g == accessor.get())
                && desc.set.is_none_or(|s| s == accessor.set())
        }
        None => {
            !desc.is_accessor()
                && (current.is_writable()
                    || desc.writable != Some(true)
                        && desc
                            .value
                            .is_none_or(|v| crate::convert::same_value(v, current.value)))
        }
    }
}

/// How many shapes `NamesOfShapes` knows. Its memory is part of every runtime.
const NAMES_KEPT: usize = 16;
#[derive(Clone, Copy)]
struct KeptNames {
    shape: u32,
    /// The prototype epoch in which prototypes were found to have nothing
    /// enumerable. Epochs start at 1.
    alone: u32,
    names: List,
}
/// Lists of enumerable names, by shape.
#[derive(Default)]
pub(crate) struct NamesOfShapes([Option<KeptNames>; NAMES_KEPT]);
impl NamesOfShapes {
    /// Keeps short lists. Long ones are only good until the next collection.
    pub(crate) fn trace(&self, marker: &mut Marker) {
        const SHORT: usize = 64;
        let short = self.0.iter().flatten().filter(|k| k.names.len() <= SHORT);
        short.for_each(|k| marker.mark(k.names.as_cell()));
    }
    /// Forgets lists of shapes that are gone, and those that are.
    pub(crate) fn sweep(&mut self, shapes: &ShapeTable, marker: &Marker) {
        for kept in &mut self.0 {
            let is_alive =
                |k: &KeptNames| shapes.is_live(k.shape) && marker.is_marked(k.names.as_cell());
            if !kept.as_ref().is_some_and(is_alive) {
                *kept = None;
            }
        }
    }
}

/// Whether all properties of an object that can be enumerated are in its shape.
fn is_listed_by_shape(o: Object) -> bool {
    let special = matches!(
        o.kind(),
        Kind::Proxy
            | Kind::CallableProxy
            | Kind::TypedArray
            | Kind::StringObject
            | Kind::ModuleNamespace
            | Kind::Global
    );
    !special
        && o.elements_ptr() == crate::object::empty_elements()
        && (!o.has_flag(flag::EXOTIC) || o.is_array_kind())
        && !o.has_flag(flag::LAZY_PROPERTIES)
}
