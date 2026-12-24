//! Function objects.

use crate::cell::{Kind, flag};
use crate::code::Code;
use crate::heap::Marker;
use crate::object::{Internal, List, Object, ObjectCell};
use crate::realm::{Intrinsic, Realm};
use crate::runtime::{Result, Runtime};
use crate::shape::{Shape, Sort, attr};
use crate::string::JsString;
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;

/// A function written in JavaScript. Compiled code relies on this layout.
#[repr(C)]
pub struct FunctionCell {
    pub object: ObjectCell,
    pub code: Internal<Code>,
    /// A scope or null.
    pub scope: Value,
    /// `[[HomeObject]]`, or undefined.
    pub home: Value,
}

/// The arguments of a call to a native function.
pub struct Args<'a> {
    pub this: Value,
    pub list: &'a [Value],
    /// Undefined unless called with `new`.
    pub new_target: Value,
    /// The function being called.
    pub callee: Object,
}

impl Args<'_> {
    /// Argument `i`, undefined if it was not passed.
    #[inline(always)]
    pub fn get(&self, i: usize) -> Value {
        self.list.get(i).copied().unwrap_or(Value::UNDEFINED)
    }
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.list.len()
    }
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
    pub fn is_construct(&self) -> bool {
        !self.new_target.is_undefined()
    }
    /// What `new_native_closure` stored in the function.
    #[inline(always)]
    pub fn data(&self, i: usize) -> Value {
        native(self.callee).data[i]
    }
    pub fn set_data(&self, i: usize, value: Value) {
        // SAFETY: a live native function; no reference to the field is held.
        unsafe { (*(self.callee.as_ptr() as *mut NativeFunctionCell)).data[i] = value };
    }
    /// The number the function was registered with.
    #[inline(always)]
    pub fn magic(&self) -> i32 {
        native(self.callee).magic
    }
}

pub type NativeFn = fn(&mut Runtime, &Args) -> Result;

#[repr(C)]
pub struct NativeFunctionCell {
    pub object: ObjectCell,
    pub function: NativeFn,
    pub realm: Realm,
    pub data: [Value; 2],
    /// A string.
    name: Value,
    length: u32,
    pub magic: i32,
}

#[repr(C)]
pub struct BoundFunctionCell {
    pub object: ObjectCell,
    pub target: Object,
    pub this: Value,
    pub args: List,
}

/// The function's cell. Only for objects of the kind.
#[inline(always)]
pub fn js<'a>(f: Object) -> &'a FunctionCell {
    debug_assert!(f.kind() == Kind::Function);
    // SAFETY: the kind proves the layout.
    unsafe { &*(f.as_ptr() as *const FunctionCell) }
}
#[inline(always)]
pub fn native<'a>(f: Object) -> &'a NativeFunctionCell {
    debug_assert!(f.kind() == Kind::NativeFunction);
    // SAFETY: the kind proves the layout.
    unsafe { &*(f.as_ptr() as *const NativeFunctionCell) }
}
#[inline(always)]
pub fn bound<'a>(f: Object) -> &'a BoundFunctionCell {
    debug_assert!(f.kind() == Kind::BoundFunction);
    // SAFETY: the kind proves the layout.
    unsafe { &*(f.as_ptr() as *const BoundFunctionCell) }
}

/// A native function's name when it was made: a string.
pub(crate) fn native_name(f: Object) -> Value {
    native(f).name
}

pub(crate) fn set_native_realm(f: Object, realm: Realm) {
    debug_assert!(f.kind() == Kind::NativeFunction);
    // SAFETY: the kind proves the layout; no reference to the field is held.
    unsafe { (*(f.as_ptr() as *mut NativeFunctionCell)).realm = realm };
}

/// Changes what `Args::magic` gives.
pub(crate) fn set_magic(f: Object, magic: i32) {
    debug_assert!(f.kind() == Kind::NativeFunction);
    // SAFETY: as above.
    unsafe { (*(f.as_ptr() as *mut NativeFunctionCell)).magic = magic };
}

pub(crate) fn set_native_data(f: Object, data: [Value; 2]) {
    debug_assert!(f.kind() == Kind::NativeFunction);
    // SAFETY: as above.
    unsafe { (*(f.as_ptr() as *mut NativeFunctionCell)).data = data };
}

pub(crate) fn set_home(f: Object, home: Value) {
    debug_assert!(f.kind() == Kind::Function);
    // SAFETY: as above.
    unsafe { (*(f.as_ptr() as *mut FunctionCell)).home = home };
}

/// Visits what a function refers to besides what every object does.
pub(crate) fn trace(f: Object, marker: &mut Marker) {
    match f.kind() {
        Kind::Function => {
            let cell = js(f);
            marker.mark(cell.code.as_cell());
            marker.value(cell.scope);
            marker.value(cell.home);
        }
        Kind::NativeFunction => {
            let cell = native(f);
            marker.mark(cell.realm.as_cell());
            marker.values(&cell.data);
            marker.value(cell.name);
        }
        _ => {
            let cell = bound(f);
            marker.value(cell.target.into());
            marker.value(cell.this);
            marker.mark(cell.args.as_cell());
        }
    }
}

impl Runtime {
    #[inline]
    pub fn new_closure(&mut self, code: Internal<Code>, scope: Value) -> Object {
        let flags = flag::LAZY_FUNCTION | code.function_flags;
        let shape = match code.prototype {
            None => self.realm.function_shape,
            Some(which) => {
                let proto = self.intrinsic(which);
                self.root_shape_of(Sort::lazy(Kind::Function), Some(proto), 0)
            }
        };
        let f = self.alloc_object(size_of::<FunctionCell>(), Kind::Function, flags, shape);
        let cell = f.as_ptr() as *mut FunctionCell;
        // SAFETY: fresh cell of the right size.
        unsafe {
            (&raw mut (*cell).code).write(code);
            (*cell).scope = scope;
            (*cell).home = Value::UNDEFINED;
        }
        f
    }

    pub(crate) fn new_bare_native_function(
        &mut self,
        proto: Option<Object>,
        function: NativeFn,
    ) -> Object {
        let sort = Sort::lazy(Kind::NativeFunction);
        let shape = self.root_shape_of(sort, proto, 0);
        self.new_native_function_with_shape(shape, function)
    }

    fn new_native_function_with_shape(&mut self, shape: Shape, function: NativeFn) -> Object {
        let size = size_of::<NativeFunctionCell>();
        let f = self.alloc_object(size, Kind::NativeFunction, flag::LAZY_FUNCTION, shape);
        let cell = f.as_ptr() as *mut NativeFunctionCell;
        // SAFETY: fresh cell of the right size.
        unsafe {
            (&raw mut (*cell).function).write(function);
            (&raw mut (*cell).realm).write(self.realm);
            (*cell).data = [Value::UNDEFINED; 2];
            (*cell).name = self.empty.into();
            (*cell).length = 0;
            (*cell).magic = 0;
        }
        f
    }

    /// A native function. `magic` lets several share one Rust function.
    pub fn new_native_function(
        &mut self,
        name: PropertyKey,
        length: u32,
        function: NativeFn,
        magic: i32,
    ) -> Object {
        let name = self.function_name(name, None);
        self.new_native_function_named(name, length, function, magic)
    }
    pub(crate) fn new_native_function_named(
        &mut self,
        name: JsString,
        length: u32,
        function: NativeFn,
        magic: i32,
    ) -> Object {
        let f = self.new_native_function_with_shape(self.realm.native_function_shape, function);
        let cell = f.as_ptr() as *mut NativeFunctionCell;
        // SAFETY: the kind proves the layout.
        unsafe {
            (*cell).name = name.into();
            (*cell).length = length;
            (*cell).magic = magic;
        }
        f
    }

    /// A nameless native function that carries two values, for `Args::data`.
    pub fn new_native_closure(
        &mut self,
        function: NativeFn,
        length: u32,
        data: [Value; 2],
    ) -> Object {
        let empty = self.names.empty;
        let f = self.new_native_function(empty, length, function, 0);
        // SAFETY: the kind proves the layout.
        unsafe { (*(f.as_ptr() as *mut NativeFunctionCell)).data = data };
        f
    }

    pub fn new_bound_function(
        &mut self,
        target: Object,
        this: Value,
        args: &[Value],
    ) -> Result<Object> {
        let args = List::from_slice(self, args);
        let proto = self.get_prototype_of(target)?;
        let shape = self.root_shape_of(Sort::of(Kind::BoundFunction), proto, 0);
        let flags = target.flags() & flag::CONSTRUCTOR;
        let size = size_of::<BoundFunctionCell>();
        let f = self.alloc_object(size, Kind::BoundFunction, flags, shape);
        let cell = f.as_ptr() as *mut BoundFunctionCell;
        // SAFETY: fresh cell of the right size.
        unsafe {
            (&raw mut (*cell).target).write(target);
            (*cell).this = this;
            (&raw mut (*cell).args).write(args);
        }
        Ok(f)
    }

    /// The `name` property for a function defined under `key`: symbols go in
    /// brackets, private names keep their `#`.
    pub fn function_name(&mut self, key: PropertyKey, prefix: Option<&str>) -> JsString {
        let name = match key.get() {
            Key::Symbol(s) if !s.is_private() => match s.description().as_string() {
                Some(d) => {
                    let mut b = crate::string::StringBuilder::new();
                    b.push_str("[");
                    b.push_text(d.text());
                    b.push_str("]");
                    b.finish(self)
                }
                None => self.empty_string(),
            },
            Key::Symbol(s) => {
                let hash = self.new_string("#");
                let text = s.description().as_string().unwrap_or(self.empty);
                self.concat_strings(hash, text)
            }
            Key::String(s) => s,
            Key::Index(n) => self.index_string(n),
        };
        match prefix {
            Some(prefix) => {
                let prefix = self.new_string(prefix);
                let space = self.char_string(b' ' as u16);
                let prefix = self.concat_strings(prefix, space);
                self.concat_strings(prefix, name)
            }
            None => name,
        }
    }

    /// Gives a function its `length`, `name` and `prototype` properties, which
    /// most functions live without.
    #[cold]
    pub fn materialize_function(&mut self, f: Object) {
        if !f.has_flag(flag::LAZY_FUNCTION) {
            return;
        }
        // Its shape changes with what it is.
        let shape = self.shape_of_sort(f.shape(self), Sort::of(f.kind()));
        f.clear_flag(flag::LAZY_FUNCTION);
        f.set_shape(shape);
        let (length, name) = match f.kind() {
            Kind::Function => {
                let code = js(f).code;
                (code.length, self.code_name(code).into())
            }
            _ => (native(f).length, native(f).name),
        };
        self.add_slot(f, self.names.length, length.into(), attr::CONFIGURABLE);
        self.add_slot(f, self.names.name, name, attr::CONFIGURABLE);
        if f.kind() != Kind::Function {
            return;
        }
        let code = js(f).code;
        if code.flags.is_generator {
            let which = if code.flags.is_async {
                Intrinsic::AsyncGeneratorPrototype
            } else {
                Intrinsic::GeneratorPrototype
            };
            let parent = self.intrinsic_of(code.realm, which);
            let proto = self.new_object_with_proto(Some(parent));
            self.add_slot(f, self.names.prototype, proto.into(), attr::WRITABLE);
        } else if f.has_flag(flag::CONSTRUCTOR) && !f.has_flag(flag::CLASS) {
            let parent = self.intrinsic_of(code.realm, Intrinsic::ObjectPrototype);
            let proto = self.new_object_with_proto(Some(parent));
            self.add_slot(proto, self.names.constructor, f.into(), attr::HIDDEN);
            self.add_slot(f, self.names.prototype, proto.into(), attr::WRITABLE);
        }
    }

    /// `SetFunctionName` for a name known only at run time.
    pub fn set_function_name(&mut self, f: Object, key: PropertyKey, prefix: Option<&str>) {
        self.materialize_function(f);
        let name = self.function_name(key, prefix);
        let shape = f.shape(self);
        match shape.lookup(self.names.name) {
            Some((slot, attrs))
                if attrs & attr::ACCESSOR == 0
                // A class's own static `name` wins over the inferred one.
                && f.slot(shape, slot)
                    .as_string()
                    .is_some_and(|s| s.is_empty()) =>
            {
                f.set_slot(shape, slot, name.into());
            }
            _ => {}
        }
    }

    /// The realm a function belongs to.
    pub fn function_realm(&mut self, f: Object) -> Result<Realm> {
        match f.kind() {
            Kind::Function => Ok(js(f).code.realm),
            Kind::NativeFunction => Ok(native(f).realm),
            Kind::BoundFunction => self.function_realm(bound(f).target),
            Kind::CallableProxy | Kind::Proxy => match crate::proxy::target(f) {
                Some(target) => self.function_realm(target),
                None => self.throw_type("Cannot perform operation on a revoked proxy"),
            },
            _ => Ok(self.realm),
        }
    }

    /// `GetPrototypeFromConstructor`: the prototype for an object made by
    /// `new_target`, whose own realm supplies the default.
    pub fn prototype_for(&mut self, new_target: Value, default: Intrinsic) -> Result<Object> {
        let Some(f) = new_target.as_object() else {
            return Ok(self.intrinsic(default));
        };
        let proto = match self.get_known(f, self.names.prototype) {
            Some(proto) => proto,
            None => self.get(f, self.names.prototype)?,
        };
        match proto.as_object() {
            Some(proto) => Ok(proto),
            None => {
                let realm = self.function_realm(f)?;
                Ok(self.intrinsic_of(realm, default))
            }
        }
    }
}

pub fn is_callable(value: Value) -> bool {
    value.kind().is_some_and(Kind::is_callable)
}

/// `IsConstructor`
pub fn is_constructor(value: Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.is_callable() && o.has_flag(flag::CONSTRUCTOR))
}
