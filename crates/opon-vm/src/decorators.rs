//! Decorators of classes and their members (the TC39 proposal of 2023-11, in
//! the order in which TypeScript and Babel do things too).
//!
//! A decorated class has a hidden variable with a [`Decorations`]. While the
//! class is made, `add_decorator` collects the decorators of the next element
//! and `add_decorated` the element itself; `apply_decorators` then calls them
//! all. What they leave for later, initial values and `addInitializer`, is
//! asked for by the functions that initialise fields.

use crate::cell::Kind;
use crate::code::Ic;
use crate::function::{Args, is_callable};
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::props::Descriptor;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_bytecode::isa::{decorated, method_flag};

/// A decorator and the `this` to call it with.
type Decorator = (Value, Value);

pub(crate) struct Decorations {
    /// Those of the element that comes next.
    pending: Vec<Decorator>,
    class: Vec<Decorator>,
    elements: Vec<Element>,
    /// What `addInitializer` was given for methods, getters and setters: of
    /// instances and of the class, and for the class itself.
    initializers: [Vec<Value>; 3],
    metadata: Value,
}

struct Element {
    /// Its number among the members of the class.
    index: i32,
    /// See `decorated`.
    kind: i32,
    is_static: bool,
    target: Value,
    /// A string, a symbol or a private name.
    key: Value,
    decorators: Vec<Decorator>,
    /// The function; the getter and the setter of an accessor.
    functions: [Value; 2],
    /// Functions that take the initial value of a field and return another.
    init: Vec<Value>,
    initializers: Vec<Value>,
}

impl NativeData for Decorations {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        let pairs = |list: &[Decorator], marker: &mut Marker| {
            list.iter().for_each(|d| marker.values(&[d.0, d.1]));
        };
        pairs(&self.pending, marker);
        pairs(&self.class, marker);
        for e in &self.elements {
            marker.values(&[e.target, e.key]);
            pairs(&e.decorators, marker);
            marker.values(&e.functions);
            marker.values(&e.init);
            marker.values(&e.initializers);
        }
        self.initializers.iter().for_each(|l| marker.values(l));
        marker.value(self.metadata);
    }
}

/// What `addInitializer` was given during one call of a decorator.
struct Collector {
    is_done: bool,
    list: Vec<Value>,
}
impl NativeData for Collector {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&self.list);
    }
}

fn add_initializer(rt: &mut Runtime, args: &Args) -> Result {
    let mut to = Internal::<Collector>::from_value(args.data(0)).expect("made with one");
    if to.is_done {
        return rt.throw_type("Cannot add initializers after decoration has completed");
    }
    let f = args.get(0);
    if !is_callable(f) {
        return rt.throw_type("An initializer must be a function");
    }
    to.list.push(f);
    Ok(Value::UNDEFINED)
}

fn is_private(key: Value) -> bool {
    key.is_symbol() && PropertyKey(key.0).is_private()
}

fn access_has(rt: &mut Runtime, args: &Args) -> Result {
    let key = args.data(0);
    let Some(o) = args.get(0).as_object() else {
        return rt.throw_type("Cannot look for a class member in a value that is not an object");
    };
    if is_private(key) {
        let found = rt.ordinary_own_property(o, PropertyKey(key.0)).is_some();
        return Ok(Value::bool(found));
    }
    let key = rt.to_property_key(key)?;
    Ok(Value::bool(rt.has_property(o, key)?))
}
fn access_get(rt: &mut Runtime, args: &Args) -> Result {
    let (from, key) = (args.get(0), args.data(0));
    if is_private(key) {
        return rt.get_private(from, key, &mut Ic::new(PropertyKey::NONE));
    }
    let key = rt.to_property_key(key)?;
    rt.get_v(from, key)
}
fn access_set(rt: &mut Runtime, args: &Args) -> Result {
    let (to, key, value) = (args.get(0), args.data(0), args.get(1));
    if is_private(key) {
        rt.put_private(to, key, value, &mut Ic::new(PropertyKey::NONE))?;
        return Ok(Value::UNDEFINED);
    }
    let key = rt.to_property_key(key)?;
    let to = rt.to_object(to)?;
    rt.set(to, key, value)?;
    Ok(Value::UNDEFINED)
}

impl Runtime {
    fn decorations(value: Value) -> Internal<Decorations> {
        Internal::from_value(value).expect("the hidden variable of a decorated class")
    }

    pub(crate) fn new_decorations(&mut self) -> Value {
        let data = Decorations {
            pending: Vec::new(),
            class: Vec::new(),
            elements: Vec::new(),
            initializers: Default::default(),
            metadata: Value::UNDEFINED,
        };
        self.new_internal(data).to_value()
    }

    /// (record, decorator, its `this`)
    pub(crate) fn add_decorator(&mut self, args: &[Value]) {
        let mut all = Self::decorations(args[0]);
        all.pending.push((args[1], args[2]));
    }

    /// (record, target, key, value, kind and number): the decorators so far
    /// are those of this element, which is defined as it is.
    pub(crate) fn add_decorated(&mut self, args: &[Value]) -> Result<()> {
        let mut all = Self::decorations(args[0]);
        let decorators = std::mem::take(&mut all.pending);
        let (target, key, value) = (args[1], args[2], args[3]);
        let what = args[4].as_int();
        let kind = what & decorated::KIND;
        if kind == decorated::CLASS {
            all.class = decorators;
            return Ok(());
        }
        let mut functions = [value, Value::UNDEFINED];
        let is_field = kind == decorated::FIELD;
        // In the record at once, which keeps it all alive.
        all.elements.push(Element {
            index: what >> decorated::INDEX_SHIFT,
            kind,
            is_static: what & decorated::STATIC != 0,
            target,
            key,
            decorators,
            functions,
            init: Vec::new(),
            initializers: Vec::new(),
        });
        let last = all.elements.len() - 1;
        if kind == decorated::ACCESSOR {
            functions = self.auto_accessor_functions(value).map(Value::from);
            all.elements[last].functions = functions;
        }
        if is_field {
            return Ok(());
        }
        let private = is_private(key);
        let key = match private {
            true => PropertyKey(key.0),
            false => self.to_property_key(key)?,
        };
        let names: &[Option<&str>] = match kind {
            decorated::METHOD => &[None],
            decorated::GETTER => &[Some("get")],
            decorated::SETTER => &[Some("set")],
            _ if private => &[],
            _ => &[Some("get"), Some("set")],
        };
        for (f, prefix) in functions.iter().zip(names) {
            self.set_function_name(f.as_object().expect("a function"), key, *prefix);
        }
        if !private {
            let to = target.as_object().expect("a class or its prototype");
            self.define_or_throw(to, key, &descriptor(kind, functions))?;
        }
        Ok(())
    }

    /// (record, class, name) → the class, or what its decorators made of it.
    pub(crate) fn apply_decorators(&mut self, args: &[Value]) -> Result {
        let mut all = Self::decorations(args[0]);
        let class = args[1].as_object().expect("a class");
        let metadata_key = self.metadata_key();
        let mut inherited = None;
        if let Some(key) = metadata_key
            && let Some(parent) = class.shape(self).proto()
        {
            inherited = self.get(parent, key)?.as_object();
        }
        all.metadata = self.new_object_with_proto(inherited).into();

        let is_field = |kind| kind == decorated::FIELD;
        for (field, is_static) in [(false, true), (false, false), (true, true), (true, false)] {
            for i in 0..all.elements.len() {
                let e = &all.elements[i];
                if is_field(e.kind) == field && e.is_static == is_static {
                    self.decorate_element(all, i)?;
                }
            }
        }
        // Private methods of instances are added when those are made.
        self.add_private_elements(all, class.into(), false)?;

        let mut made = args[1];
        for i in (0..all.class.len()).rev() {
            let (f, this) = all.class[i];
            let (context, collector) = self.decorator_context(all, "class", args[2], None)?;
            let result = self.call_decorator(f, this, made, context, collector)?;
            all.initializers[decorated::OF_CLASS as usize].extend(&collector.list);
            if is_callable(result) {
                made = result;
            } else if !result.is_undefined() {
                return self.throw_type("Class decorators must return a function or undefined");
            }
        }
        self.add_private_elements(all, made, true)?;
        if let Some(key) = metadata_key {
            let desc = Descriptor::data(all.metadata, attr::CONFIGURABLE);
            self.define_or_throw(made.as_object().expect("a function"), key, &desc)?;
        }
        Ok(made)
    }

    /// (record, `this`, value, number) → the initial value of a field.
    pub(crate) fn init_decorated(&mut self, args: &[Value]) -> Result {
        let all = Self::decorations(args[0]);
        let mut value = args[2];
        let Some(at) = element(&all, args[3].as_int()) else {
            return Ok(value);
        };
        for i in 0..all.elements[at].init.len() {
            value = self.call(all.elements[at].init[i], args[1], &[value])?;
        }
        Ok(value)
    }

    /// (record, `this`, number, or one of `decorated::OF_*`, negated)
    pub(crate) fn finish_decorated(&mut self, args: &[Value]) -> Result<()> {
        let all = Self::decorations(args[0]);
        let which = args[2].as_int();
        let at = element(&all, which);
        // The lists do not change any more, but the calls can do anything.
        let get = |i: usize| match (which, at) {
            (..0, _) => all.initializers[(-which - 1) as usize].get(i).copied(),
            (_, Some(at)) => all.elements[at].initializers.get(i).copied(),
            _ => None,
        };
        let mut i = 0;
        while let Some(f) = get(i) {
            self.call(f, args[1], &[])?;
            i += 1;
        }
        Ok(())
    }

    /// `Symbol.metadata`, if the program or its host has it.
    fn metadata_key(&mut self) -> Option<PropertyKey> {
        let symbol = self.intrinsic(Intrinsic::SymbolConstructor);
        let name = self.key("metadata");
        let found = self.ordinary_own_property(symbol, name)?;
        let is_plain = found.accessor().is_none() && found.value.is_symbol();
        is_plain.then_some(PropertyKey(found.value.0))
    }

    fn decorate_element(&mut self, mut all: Internal<Decorations>, at: usize) -> Result<()> {
        let e = &all.elements[at];
        let (kind, key, target, is_static) = (e.kind, e.key, e.target, e.is_static);
        let before = e.functions;
        let name = match kind {
            decorated::METHOD => "method",
            decorated::GETTER => "getter",
            decorated::SETTER => "setter",
            decorated::FIELD => "field",
            _ => "accessor",
        };
        for i in (0..all.elements[at].decorators.len()).rev() {
            let (f, this) = all.elements[at].decorators[i];
            let (context, collector) = self.decorator_context(all, name, key, Some(at))?;
            let [function, setter] = all.elements[at].functions;
            let value = match kind {
                decorated::FIELD => Value::UNDEFINED,
                decorated::ACCESSOR => {
                    let pair = self.new_object();
                    self.create_data(pair, self.names.get, function)?;
                    self.create_data(pair, self.names.set, setter)?;
                    pair.into()
                }
                _ => function,
            };
            let result = self.call_decorator(f, this, value, context, collector)?;
            // Those of methods are for all of the class, in the order of calls.
            let of = match is_static {
                true => decorated::OF_STATICS,
                false => decorated::OF_INSTANCES,
            };
            if matches!(kind, decorated::FIELD | decorated::ACCESSOR) {
                all.elements[at].initializers.extend(&collector.list);
            } else {
                all.initializers[of as usize].extend(&collector.list);
            }
            if result.is_undefined() {
                continue;
            }
            if kind == decorated::ACCESSOR {
                let Some(result) = result.as_object() else {
                    let message = "Accessor decorators must return an object or undefined";
                    return self.throw_type(message);
                };
                let init = self.key("init");
                for (n, key) in [self.names.get, self.names.set, init]
                    .into_iter()
                    .enumerate()
                {
                    let part = self.get(result, key)?;
                    if part.is_undefined() {
                        continue;
                    }
                    if !is_callable(part) {
                        let message = format!("'{}' must be a function", key.display());
                        return self.throw_type(&message);
                    }
                    match n {
                        2 => all.elements[at].init.insert(0, part),
                        _ => all.elements[at].functions[n] = part,
                    }
                }
            } else if !is_callable(result) {
                return self.throw_type("Decorators must return a function or undefined");
            } else if kind == decorated::FIELD {
                // The last decorator called is the first to see the value.
                all.elements[at].init.insert(0, result);
            } else {
                all.elements[at].functions[0] = result;
            }
        }
        let after = all.elements[at].functions;
        if kind == decorated::FIELD || after == before || is_private(key) {
            return Ok(());
        }
        // Unless another member with the same key has taken its place.
        let to = target.as_object().expect("a class or its prototype");
        let key = self.to_property_key(key)?;
        let Some(now) = self.ordinary_own_property(to, key) else {
            return Ok(());
        };
        let is_there = match (kind, now.accessor()) {
            (decorated::METHOD, None) => now.value == before[0],
            (decorated::GETTER, Some(now)) => now.get() == before[0],
            (decorated::SETTER, Some(now)) => now.set() == before[0],
            (decorated::ACCESSOR, Some(now)) => [now.get(), now.set()] == before,
            _ => false,
        };
        if is_there {
            self.define_or_throw(to, key, &descriptor(kind, after))?;
        }
        Ok(())
    }

    fn add_private_elements(
        &mut self,
        all: Internal<Decorations>,
        class: Value,
        is_static: bool,
    ) -> Result<()> {
        for e in 0..all.elements.len() {
            let e = &all.elements[e];
            if e.is_static != is_static || !is_private(e.key) || e.kind == decorated::FIELD {
                continue;
            }
            let (key, [f, setter]) = (e.key, e.functions);
            let parts: &[(Value, u8)] = match e.kind {
                decorated::METHOD => &[(f, method_flag::METHOD)],
                decorated::GETTER => &[(f, method_flag::GETTER)],
                decorated::SETTER => &[(f, method_flag::SETTER)],
                _ => &[(f, method_flag::GETTER), (setter, method_flag::SETTER)],
            };
            for &(f, kind) in parts {
                if is_static {
                    self.define_private(class, key, f, kind, std::ptr::null_mut())?;
                } else {
                    self.add_private_method(class, key, f, kind);
                }
            }
        }
        Ok(())
    }

    /// The second argument of a decorator, and where its `addInitializer` puts
    /// what it gets.
    fn decorator_context(
        &mut self,
        all: Internal<Decorations>,
        kind: &str,
        name: Value,
        at: Option<usize>,
    ) -> Result<(Object, Internal<Collector>)> {
        let collector = self.new_internal(Collector {
            is_done: false,
            list: Vec::new(),
        });
        let context = self.new_object();
        let kind = self.string_value(kind);
        self.define_context(context, "kind", kind)?;
        let private = is_private(name);
        let shown = match (private, at) {
            (true, _) => {
                let text = PropertyKey(name.0).display();
                self.string_value(&text)
            }
            (false, Some(_)) => {
                let key = self.to_property_key(name)?;
                key.to_value(self)
            }
            (false, None) => name,
        };
        self.define_context(context, "name", shown)?;
        if let Some(at) = at {
            let e = &all.elements[at];
            let (kind, is_static) = (e.kind, e.is_static);
            self.define_context(context, "static", Value::bool(is_static))?;
            self.define_context(context, "private", Value::bool(private))?;
            let access = self.new_object();
            let can_get = kind != decorated::SETTER;
            let can_set = !matches!(kind, decorated::METHOD | decorated::GETTER);
            let parts: [(bool, PropertyKey, u32, crate::function::NativeFn); 3] = [
                (true, self.names.has, 1, access_has),
                (can_get, self.names.get, 1, access_get),
                (can_set, self.names.set, 2, access_set),
            ];
            for (_, key, length, f) in parts.into_iter().filter(|p| p.0) {
                let f = self.new_native_closure(f, length, [name, Value::UNDEFINED]);
                self.set_function_name(f, key, None);
                self.create_data(access, key, f.into())?;
            }
            self.define_context(context, "access", access.into())?;
        }
        let data = [collector.to_value(), Value::UNDEFINED];
        let add = self.new_native_closure(add_initializer, 1, data);
        let key = self.key("addInitializer");
        self.set_function_name(add, key, None);
        self.create_data(context, key, add.into())?;
        self.define_context(context, "metadata", all.metadata)?;
        Ok((context, collector))
    }

    fn define_context(&mut self, context: Object, name: &str, value: Value) -> Result<()> {
        let key = self.key(name);
        self.create_data(context, key, value)
    }

    fn call_decorator(
        &mut self,
        f: Value,
        this: Value,
        value: Value,
        context: Object,
        mut collector: Internal<Collector>,
    ) -> Result {
        let result = self.call(f, this, &[value, context.into()]);
        collector.is_done = true;
        result
    }
}

fn element(all: &Decorations, index: i32) -> Option<usize> {
    all.elements.iter().position(|e| e.index == index)
}

fn descriptor(kind: i32, [f, setter]: [Value; 2]) -> Descriptor {
    let accessor = |get, set| Descriptor {
        get,
        set,
        enumerable: Some(false),
        configurable: Some(true),
        ..Descriptor::default()
    };
    match kind {
        decorated::METHOD => Descriptor::data(f, attr::HIDDEN),
        decorated::GETTER => accessor(Some(f), None),
        decorated::SETTER => accessor(None, Some(f)),
        _ => accessor(Some(f), Some(setter)),
    }
}
