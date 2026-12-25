//! Operations the compiler asks for by number: see `RuntimeFn`.

use crate::cell::Kind;
use crate::code::Code;
use crate::code::Ic;
use crate::convert::to_boolean;
use crate::error::ErrorKind;
use crate::function::Args;
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::props::{Descriptor, KeyFilter};
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::{PropertyKey, sym_flag};
use crate::value::Value;
use opon_bytecode::isa::{RuntimeFn, method_flag};

/// Key, function and `method_flag` kind.
pub type PrivateMethod = (Value, Value, u8);

/// What a class constructor remembers for making instances.
pub(crate) struct ClassData {
    methods: Vec<PrivateMethod>,
    /// Runs the field initialisers with the new object as `this`.
    fields: Value,
}
impl NativeData for ClassData {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.methods.iter().for_each(|m| marker.values(&[m.0, m.1]));
        marker.value(self.fields);
    }
}

/// Resources of `using` declarations, last one first out.
#[derive(Default)]
pub struct Disposables {
    pub list: Vec<Disposable>,
    /// An `await using` of null or undefined still awaits once.
    pub needs_await: bool,
    pub has_awaited: bool,
}
#[derive(Clone, Copy)]
pub struct Disposable {
    pub value: Value,
    pub method: Value,
    pub is_async: bool,
}
impl NativeData for Disposables {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.list
            .iter()
            .for_each(|d| marker.values(&[d.value, d.method]));
    }
}

/// Completion kinds of the compiler's `finally` blocks.
pub(crate) const THROW: i32 = 0;

/// Calls a method that takes no arguments and drops its result: how a
/// synchronous dispose method serves an `await using`.
fn dispose_sync(rt: &mut Runtime, args: &Args) -> Result {
    let result = rt.call(args.data(0), args.this, &[]);
    let promise = rt.new_promise();
    match rt.catch(result)? {
        Ok(_) => rt.resolve_promise(promise, Value::UNDEFINED),
        Err(error) => rt.reject_promise(promise, error),
    }
    Ok(promise.into())
}

fn auto_getter(rt: &mut Runtime, args: &Args) -> Result {
    rt.get_private(args.this, args.data(0), &mut Ic::new(PropertyKey::NONE))
}
fn auto_setter(rt: &mut Runtime, args: &Args) -> Result {
    rt.put_private(
        args.this,
        args.data(0),
        args.get(0),
        &mut Ic::new(PropertyKey::NONE),
    )?;
    Ok(Value::UNDEFINED)
}

impl Runtime {
    pub(crate) fn runtime_function(
        &mut self,
        number: u8,
        code: Internal<Code>,
        args: &mut [Value],
    ) -> Result {
        // The compiler only emits valid numbers.
        debug_assert!(number <= RuntimeFn::AsyncGeneratorReturn as u8);
        // SAFETY: as above; the enum is `repr(u8)` without gaps.
        let f = unsafe { std::mem::transmute::<u8, RuntimeFn>(number) };
        match f {
            RuntimeFn::TemplateObject => Ok(self.template_object(code, args[0].as_int() as usize)),
            RuntimeFn::NewRegExp => crate::builtins::regexp::literal(self, args[0], args[1]),
            RuntimeFn::ImportCall => {
                crate::module::import_call(self, code, args[0], args[1], args[2].as_int())
            }
            RuntimeFn::ImportMeta => crate::module::import_meta(self, code),
            RuntimeFn::CopyDataProperties => {
                let target = args[0].as_object().expect("a new object");
                self.copy_data_properties(target, args[1], &args[2..])?;
                Ok(args[0])
            }
            RuntimeFn::NewPrivateName => {
                let description = args[0].as_string();
                Ok(self.new_symbol(description, sym_flag::PRIVATE).into())
            }
            RuntimeFn::SetFieldInitializer => {
                let mut data = self.class_data(args[0]);
                data.fields = args[1];
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::AddPrivateMethod => {
                self.add_private_method(args[0], args[1], args[2], args[3].as_int() as u8);
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::FieldInitializer => self.field_initializer(args[0], args[1]),
            RuntimeFn::DefineAutoAccessor => self.define_auto_accessor(args),
            RuntimeFn::CheckStaticKey => {
                if self.to_property_key(args[0])? == self.names.prototype {
                    return self
                        .throw_type("Classes may not have a static property named 'prototype'");
                }
                Ok(args[0])
            }
            RuntimeFn::NewDisposables => Ok(self.new_internal(Disposables::default()).to_value()),
            RuntimeFn::AddDisposable => {
                let list = Internal::<Disposables>::from_value(args[0]).expect("a list");
                self.add_disposable(list, args[1], to_boolean(args[2]), None)?;
                Ok(args[0])
            }
            RuntimeFn::DisposeNext => {
                let list = Internal::<Disposables>::from_value(args[0]).expect("a list");
                self.dispose_next(list, &mut args[1..])
            }
            RuntimeFn::DisposeFailed => {
                let error = args[0];
                self.fold_error(error, &mut args[1..]);
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::GlobalThis => Ok(self.realm.global_this),
            RuntimeFn::NewDecorations => Ok(self.new_decorations()),
            RuntimeFn::AddDecorator => {
                self.add_decorator(args);
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::AddDecorated => {
                self.add_decorated(args)?;
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::ApplyDecorators => self.apply_decorators(args),
            RuntimeFn::InitDecorated => self.init_decorated(args),
            RuntimeFn::FinishDecorated => {
                self.finish_decorated(args)?;
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::DeclareGlobals => {
                self.declare_globals(code, args[0])?;
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::DeclareEvalVars => {
                self.declare_eval_vars(code, args[0])?;
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::AssignEvalVar => {
                self.assign_eval_var(args[0], args[1])?;
                Ok(Value::UNDEFINED)
            }
            RuntimeFn::RequireObject => {
                if !args[0].is_object() {
                    let what = self.describe(args[0]);
                    return self.throw_type(&format!("Iterator result {what} is not an object"));
                }
                Ok(args[0])
            }
            RuntimeFn::RequireObjectCoercible => {
                if args[0].is_nullish() {
                    let what = self.describe(args[0]);
                    let message =
                        format!("Cannot destructure '{what}' as it is undefined or null.");
                    return self.throw_type(&message);
                }
                Ok(args[0])
            }
            RuntimeFn::AsyncGeneratorReturn => Ok(Value::UNDEFINED),
        }
    }

    /// `CopyDataProperties`
    pub fn copy_data_properties(
        &mut self,
        target: Object,
        source: Value,
        excluded: &[Value],
    ) -> Result<()> {
        if source.is_nullish() {
            return Ok(());
        }
        let source = self.to_object(source)?;
        if excluded.is_empty() && self.copy_plain_object(target, source) {
            return Ok(());
        }
        let mut skip = Vec::with_capacity(excluded.len());
        for &key in excluded {
            skip.push(self.to_property_key(key)?);
        }
        if self.copy_named(target, source, &skip) {
            return Ok(());
        }
        let keys = self.own_keys(source, KeyFilter::All)?;
        for &key in keys.iter() {
            let key = self.to_property_key(key)?;
            if skip.contains(&key) {
                continue;
            }
            if self
                .get_own_property(source, key)?
                .is_some_and(|p| p.is_enumerable())
            {
                let value = self.get(source, key)?;
                self.create_data(target, key, value)?;
            }
        }
        Ok(())
    }

    /// Defines the properties of `from` on `to`, a new object, but for some.
    /// Returns false, having done nothing, unless all are ordinary named ones.
    fn copy_named(&mut self, to: Object, from: Object, skip: &[PropertyKey]) -> bool {
        use crate::object::empty_elements;
        let shape = from.shape(self);
        let plain = from.kind() == Kind::Object
            && from.elements_ptr() == empty_elements()
            && !shape.is_dictionary()
            && to.kind() == Kind::Object
            && to.flags() == 0
            && to.shape(self).count() == 0;
        let ordinary = |e: &crate::shape::Entry| e.attrs == attr::ALL && !e.key.is_symbol();
        if !plain || !shape.entries().iter().all(ordinary) {
            return false;
        }
        for i in 0..shape.count() {
            // The table that holds the entries can move.
            let key = shape.entries()[i].key;
            if !skip.contains(&key) {
                self.add_slot(to, key, from.slot(shape, i), attr::ALL);
            }
        }
        crate::heap::keep_alive(shape);
        true
    }

    /// Makes `to`, a plain object without properties, a copy of `from`. Returns
    /// false, having done nothing, unless that is just copying slots.
    pub(crate) fn copy_plain_object(&mut self, to: Object, from: Object) -> bool {
        use crate::object::empty_elements;
        let (old, shape) = (to.shape(self), from.shape(self));
        if shape.copied_in().get() == self.proto_epoch
            && old.count() == 0
            && old.proto() == shape.proto()
            && old.inline_cap() == shape.inline_cap()
            && to.flags() == 0
            && to.kind() == Kind::Object
            && from.kind() == Kind::Object
            && from.elements_ptr() == empty_elements()
            && to.elements_ptr() == empty_elements()
        {
            // As found below, the last time.
            self.reserve_slots(to, old.inline_cap(), shape.count());
            to.set_shape(shape);
            to.copy_slots(from, shape);
            crate::heap::keep_alive(shape);
            return true;
        }
        let is_plain = |o: Object| o.kind() == Kind::Object && o.elements_ptr() == empty_elements();
        if !is_plain(to)
            || !is_plain(from)
            || old.count() != 0
            || shape.is_dictionary()
            || to.flags() != 0
            || shape
                .entries()
                .iter()
                .any(|e| e.attrs != attr::ALL || e.key.is_symbol())
        {
            return false;
        }
        // An assignment would call a setter or find a read-only property.
        // `Object.prototype` has one of those, and objects rarely the key.
        let object_proto = self.intrinsic(crate::realm::Intrinsic::ObjectPrototype);
        let is_hidden = |e: &crate::shape::Entry| {
            object_proto
                .shape(self)
                .lookup(e.key)
                .is_some_and(|(_, a)| a & attr::WRITABLE == 0)
        };
        if old.proto() != Some(object_proto) || shape.entries().iter().any(is_hidden) {
            return false;
        }
        self.reserve_slots(to, old.inline_cap(), shape.count());
        // The same names lead to the same shape, unless `to` differs in what
        // fits inside or in its prototype.
        if shape.proto() == Some(object_proto) && shape.inline_cap() == old.inline_cap() {
            to.set_shape(shape);
            to.copy_slots(from, shape);
            shape.copied_in().set(self.proto_epoch);
        } else {
            for i in 0..shape.count() {
                let key = shape.entries()[i].key;
                self.add_slot(to, key, from.slot(shape, i), attr::ALL);
            }
        }
        crate::heap::keep_alive(shape);
        true
    }

    // --- Classes ----------------------------------------------------------------------

    fn class_data(&mut self, constructor: Value) -> Internal<ClassData> {
        let key = self.class_key();
        let ctor = constructor.as_object().expect("a class");
        if let Some(p) = self.ordinary_own_property(ctor, key) {
            return Internal::from_value(p.value).expect("only this function writes it");
        }
        let data = self.new_internal(ClassData {
            methods: Vec::new(),
            fields: Value::UNDEFINED,
        });
        self.add_slot(ctor, key, data.to_value(), attr::NONE);
        data
    }

    pub(crate) fn add_private_method(&mut self, class: Value, key: Value, f: Value, kind: u8) {
        self.class_data(class).methods.push((key, f, kind));
    }

    /// The getter and the setter of an `accessor` field.
    pub(crate) fn auto_accessor_functions(&mut self, storage: Value) -> [Object; 2] {
        let get = self.new_native_closure(auto_getter, 0, [storage, Value::UNDEFINED]);
        let set = self.new_native_closure(auto_setter, 1, [storage, Value::UNDEFINED]);
        [get, set]
    }

    /// The private symbol under which constructors keep their `ClassData`.
    fn class_key(&self) -> PropertyKey {
        PropertyKey::symbol(self.symbols.class_data)
    }

    /// What a class does to a new instance: the function that initialises its
    /// fields, or undefined, and the private methods to add before, by key and
    /// `method_flag` kind. As long as the class has its shape, that stays so.
    pub fn instance_parts(
        &self,
        constructor: crate::object::Object,
    ) -> Option<(Value, &[PrivateMethod])> {
        let shape = constructor.shape(self);
        if shape.is_dictionary() {
            return None;
        }
        let Some((slot, _)) = shape.lookup(self.class_key()) else {
            return Some((Value::UNDEFINED, &[]));
        };
        let data = Internal::<ClassData>::from_value(constructor.slot(shape, slot))?;
        let methods: *const [_] = &raw const *data.methods;
        // SAFETY: a class keeps its data, which does not change once the class is
        // made; the borrow of the runtime keeps the collector away.
        Some((data.fields, unsafe { &*methods }))
    }

    fn field_initializer(&mut self, constructor: Value, this: Value) -> Result {
        let ctor = constructor.as_object().expect("a class");
        let key = self.class_key();
        let Some(p) = self.ordinary_own_property(ctor, key) else {
            return Ok(Value::UNDEFINED);
        };
        let data = Internal::<ClassData>::from_value(p.value).expect("only `class_data` writes it");
        for i in 0..data.methods.len() {
            let (key, f, kind) = data.methods[i];
            self.define_private(this, key, f, kind, std::ptr::null_mut())?;
        }
        Ok(data.fields)
    }

    /// (target, key, storage, constructor, is static)
    fn define_auto_accessor(&mut self, args: &[Value]) -> Result {
        let (target, key, storage) = (args[0], args[1], args[2]);
        let private = PropertyKey(key.0);
        let is_private = key.is_symbol() && private.is_private();
        let [get, set] = self.auto_accessor_functions(storage);
        if is_private {
            for (f, kind) in [(get, method_flag::GETTER), (set, method_flag::SETTER)] {
                if args[4].as_bool() {
                    self.define_private(target, key, f.into(), kind, std::ptr::null_mut())?;
                } else {
                    self.add_private_method(args[3], key, f.into(), kind);
                }
            }
            return Ok(Value::UNDEFINED);
        }
        let key = self.to_property_key(key)?;
        self.set_function_name(get, key, Some("get"));
        self.set_function_name(set, key, Some("set"));
        let desc = Descriptor {
            get: Some(get.into()),
            set: Some(set.into()),
            enumerable: Some(false),
            configurable: Some(true),
            ..Descriptor::default()
        };
        self.define_or_throw(target.as_object().expect("a class"), key, &desc)?;
        Ok(Value::UNDEFINED)
    }

    // --- Explicit resource management ---------------------------------------------------

    /// `AddDisposableResource`. `method` overrides looking one up.
    pub fn add_disposable(
        &mut self,
        mut list: Internal<Disposables>,
        value: Value,
        is_async: bool,
        method: Option<Value>,
    ) -> Result<()> {
        if let Some(method) = method {
            list.list.push(Disposable {
                value,
                method,
                is_async,
            });
            return Ok(());
        }
        if value.is_nullish() {
            if is_async {
                let (value, method) = (Value::UNDEFINED, Value::UNDEFINED);
                list.list.push(Disposable {
                    value,
                    method,
                    is_async,
                });
            }
            return Ok(());
        }
        if !value.is_object() {
            let what = self.describe(value);
            return self.throw_type(&format!(
                "{what} is not an object and cannot be disposed of"
            ));
        }
        let mut method = None;
        if is_async {
            method = self.get_method(value, PropertyKey::symbol(self.symbols.async_dispose))?;
        }
        if method.is_none() {
            method = self.get_method(value, PropertyKey::symbol(self.symbols.dispose))?;
            if is_async && let Some(sync) = method {
                let wrapper = self.new_native_closure(dispose_sync, 0, [sync, Value::UNDEFINED]);
                method = Some(wrapper.into());
            }
        }
        let Some(method) = method else {
            return self.throw_type("The value has no dispose method");
        };
        list.list.push(Disposable {
            value,
            method,
            is_async,
        });
        Ok(())
    }

    /// Runs dispose methods until one returns something to await, which is
    /// the result, or none is left, when it is empty. `completion` is the kind
    /// and value of the block's completion.
    pub fn dispose_next(
        &mut self,
        mut list: Internal<Disposables>,
        completion: &mut [Value],
    ) -> Result {
        loop {
            let Some(d) = list.list.last().copied() else {
                if std::mem::take(&mut list.needs_await) && !list.has_awaited {
                    return Ok(Value::UNDEFINED);
                }
                return Ok(Value::EMPTY);
            };
            // A synchronous resource after a skipped asynchronous one waits.
            if !d.is_async && std::mem::take(&mut list.needs_await) && !list.has_awaited {
                return Ok(Value::UNDEFINED);
            }
            list.list.pop();
            if d.method.is_undefined() {
                list.needs_await = true;
                continue;
            }
            let result = self.call(d.method, d.value, &[]);
            match self.catch(result)? {
                Ok(value) if d.is_async => {
                    list.has_awaited = true;
                    return Ok(if value.is_empty() {
                        Value::UNDEFINED
                    } else {
                        value
                    });
                }
                Ok(_) => {}
                Err(error) => self.fold_error(error, completion),
            }
        }
    }

    /// Makes `error` the completion, wrapping an earlier error.
    pub fn fold_error(&mut self, error: Value, completion: &mut [Value]) {
        completion[1] = if completion[0] == Value::int(THROW) {
            self.new_suppressed_error(error, completion[1])
        } else {
            error
        };
        completion[0] = Value::int(THROW);
    }

    pub fn new_suppressed_error(&mut self, error: Value, suppressed: Value) -> Value {
        let proto = self.intrinsic(ErrorKind::Suppressed.prototype());
        let object = self.new_error_object(Some(proto));
        self.add_slot(object, self.names.error, error, attr::HIDDEN);
        self.add_slot(object, self.names.suppressed, suppressed, attr::HIDDEN);
        object.into()
    }
}
