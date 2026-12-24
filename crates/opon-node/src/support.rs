//! What bindings are written with.

use crate::env::env;
use opon_vm::cell::flag;
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::props::Descriptor;
use opon_vm::shape::attr;
use opon_vm::string::{JsString, Text};
use opon_vm::symbol::{PropertyKey, Symbol};
use opon_vm::typed_array::{self, Element};
use opon_vm::{Args, Object, Result, Runtime, Value};

/// What `internalBinding(name)` returns: `init` fills in a new object.
pub struct Binding {
    pub name: &'static str,
    pub init: fn(&mut Runtime, Object) -> Result<()>,
}

/// Adds functions as ordinary properties, as Node's bindings have them.
pub fn methods(rt: &mut Runtime, target: Object, list: &[(&str, NativeFn)]) {
    for &(name, f) in list {
        let key = rt.key(name);
        let f = rt.new_native_function(key, 0, f, 0);
        rt.put_own(target, key, f.into(), attr::ALL);
    }
}

/// Defines an ordinary property.
pub fn set(rt: &mut Runtime, target: Object, name: &str, value: Value) {
    let key = rt.key(name);
    rt.put_own(target, key, value, attr::ALL);
}
pub fn set_number(rt: &mut Runtime, target: Object, name: &str, value: f64) {
    set(rt, target, name, Value::number(value));
}
pub fn set_string(rt: &mut Runtime, target: Object, name: &str, value: &str) {
    let value = rt.string_value(value);
    set(rt, target, name, value);
}
/// Defines a property nobody can change.
pub fn set_constant(rt: &mut Runtime, target: Object, name: &str, value: Value) {
    let key = rt.key(name);
    let _ = rt.define_or_throw(target, key, &Descriptor::data(value, attr::ENUMERABLE));
}
/// An object without a prototype that maps names to numbers.
pub fn numbers(rt: &mut Runtime, list: crate::tables::Numbers) -> Object {
    let object = rt.new_object_with_proto(None);
    for &(name, value) in list {
        set_number(rt, object, name, value);
    }
    object
}

/// A constructor whose instances have `methods`. With `parent`, both the
/// constructor and its prototype inherit.
pub fn class(
    rt: &mut Runtime,
    name: &str,
    parent: Option<Object>,
    construct: NativeFn,
    list: &[(&str, NativeFn)],
) -> Object {
    let parent_proto = match parent {
        Some(parent) => prototype_of(rt, parent),
        None => rt.intrinsic(opon_vm::realm::Intrinsic::ObjectPrototype),
    };
    let proto = rt.new_object_with_proto(Some(parent_proto));
    let ctor = rt.new_constructor(name, 0, construct, proto);
    ctor.set_flag(flag::CONSTRUCTOR);
    if let Some(parent) = parent {
        rt.set_proto_unchecked(ctor, Some(parent));
    }
    // As V8's function templates: `prototype` can be replaced.
    let key = rt.names.prototype;
    rt.define_own_property(ctor, key, &Descriptor::data(proto.into(), attr::NONE))
        .ok();
    methods(rt, proto, list);
    ctor
}
pub fn prototype_of(rt: &mut Runtime, ctor: Object) -> Object {
    let key = rt.names.prototype;
    rt.get(ctor, key)
        .ok()
        .and_then(|p| p.as_object())
        .expect("constructors have a prototype")
}

/// The prototype for `this` in a constructor of a class made by `class`.
pub fn new_target_prototype(rt: &mut Runtime, args: &Args) -> Result<Object> {
    let target = if args.is_construct() {
        args.new_target
    } else {
        args.callee.into()
    };
    rt.prototype_for(target, opon_vm::realm::Intrinsic::ObjectPrototype)
}

/// The error for `new` that was left out.
pub fn illegal<T>(rt: &mut Runtime) -> Result<T> {
    throw_code(
        rt,
        ErrorKind::Type,
        "ERR_ILLEGAL_CONSTRUCTOR",
        "Illegal constructor",
    )
}

// ---------------------------------------------------------------------------
// Errors

/// Throws an error with a `code`, as Node's native side does.
#[cold]
pub fn throw_code<T>(rt: &mut Runtime, kind: ErrorKind, code: &str, message: &str) -> Result<T> {
    let error = error_with_code(rt, kind, code, message);
    rt.throw(error)
}
pub fn error_with_code(rt: &mut Runtime, kind: ErrorKind, code: &str, message: &str) -> Value {
    let error = rt.new_error(kind, message);
    set_string(rt, error, "code", code);
    error.into()
}
#[cold]
pub fn throw_plain<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    rt.throw_error(ErrorKind::Error, message)
}

/// Throws what a function that nobody has written yet is.
#[cold]
pub fn not_implemented<T>(rt: &mut Runtime, what: &str) -> Result<T> {
    throw_code(
        rt,
        ErrorKind::Error,
        "ERR_OPON_NOT_IMPLEMENTED",
        &format!("{what} is not implemented in opon"),
    )
}

/// `UVException`: the error of a failed system call.
pub fn uv_exception(
    rt: &mut Runtime,
    errno: i32,
    syscall: &str,
    path: Option<&[u8]>,
    dest: Option<&[u8]>,
) -> Value {
    let (code, text) = crate::uv::describe(errno);
    let mut message = format!("{code}: {text}, {syscall}");
    for (part, arrow) in [(path, ""), (dest, " ->")] {
        if let Some(part) = part {
            message.push_str(&format!("{arrow} '{}'", String::from_utf8_lossy(part)));
        }
    }
    let error = rt.new_error(ErrorKind::Error, &message);
    set(rt, error, "errno", Value::int(errno));
    set_string(rt, error, "code", code);
    set_string(rt, error, "syscall", syscall);
    for (name, part) in [("path", path), ("dest", dest)] {
        if let Some(part) = part {
            let value = path_value(rt, part);
            set(rt, error, name, value);
        }
    }
    error.into()
}
#[cold]
pub fn throw_uv<T>(rt: &mut Runtime, errno: i32, syscall: &str) -> Result<T> {
    let error = uv_exception(rt, errno, syscall, None, None);
    rt.throw(error)
}
/// Bytes of a path as a string.
pub fn path_value(rt: &mut Runtime, path: &[u8]) -> Value {
    utf8_value(rt, path)
}

/// Decodes UTF-8, with U+FFFD for what is none.
pub fn utf8_value(rt: &mut Runtime, bytes: &[u8]) -> Value {
    if bytes.is_ascii() {
        return rt.new_latin1(bytes).into();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => rt.new_string(text).into(),
        Err(_) => rt.new_string(&String::from_utf8_lossy(bytes)).into(),
    }
}

// ---------------------------------------------------------------------------
// Arguments

pub fn object_arg(rt: &mut Runtime, args: &Args, i: usize) -> Result<Object> {
    match args.get(i).as_object() {
        Some(o) => Ok(o),
        None => rt.throw_type(&format!("argument {} must be an object", i + 1)),
    }
}
/// An integer argument; anything else counts as 0.
pub fn int_arg(args: &Args, i: usize) -> i32 {
    let value = args.get(i);
    if value.is_int() {
        value.as_int()
    } else if value.is_number() {
        opon_vm::convert::double_to_int32(value.as_number())
    } else {
        value.is_bool() as i32 & value.as_bool() as i32
    }
}
pub fn number_arg(args: &Args, i: usize) -> f64 {
    let value = args.get(i);
    if value.is_number() {
        value.as_number()
    } else {
        0.0
    }
}
pub fn bool_arg(args: &Args, i: usize) -> bool {
    opon_vm::convert::to_boolean(args.get(i))
}
pub fn string_arg(rt: &mut Runtime, args: &Args, i: usize) -> Result<String> {
    Ok(rt.to_string(args.get(i))?.to_rust_string())
}

/// A string as UTF-8, with U+FFFD for lone surrogates.
pub fn to_utf8(s: JsString) -> Vec<u8> {
    match s.text() {
        Text::Latin1(t) if t.is_ascii() => t.to_vec(),
        _ => s.to_rust_string().into_bytes(),
    }
}
/// The bytes of a string, buffer or view: how paths are passed.
pub fn bytes_arg(rt: &mut Runtime, value: Value) -> Result<Vec<u8>> {
    if let Some(s) = value.as_string() {
        return Ok(to_utf8(s));
    }
    match value.as_object().and_then(bytes_of) {
        // SAFETY: the bytes are copied at once.
        Some((ptr, len)) => Ok(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec()),
        None => rt.throw_type("argument must be a string or a buffer"),
    }
}

/// Where the bytes of a typed array, `DataView` or buffer are. The address is
/// good until user code runs.
pub fn bytes_of(o: Object) -> Option<(*mut u8, usize)> {
    let (ptr, len) = if let Some(view) = typed_array::view(o) {
        (
            view.ptr,
            view.current_length().unwrap_or(0) * view.element.size(),
        )
    } else if let Some(view) = typed_array::data_view(o) {
        (view.ptr, view.current_length().unwrap_or(0))
    } else if typed_array::is_buffer(o) {
        let (ptr, len, _) = typed_array::buffer_bytes(o);
        (ptr, len)
    } else {
        return None;
    };
    // An empty slice needs an address all the same.
    Some(if len == 0 {
        (std::ptr::NonNull::dangling().as_ptr(), 0)
    } else {
        (ptr, len)
    })
}
/// The bytes behind a value, to read or write before any other code runs.
pub fn slice_of<'a>(value: Value) -> Option<&'a mut [u8]> {
    let (ptr, len) = value.as_object().and_then(bytes_of)?;
    // SAFETY: the memory lives as long as the object, which the caller has.
    Some(unsafe { std::slice::from_raw_parts_mut(ptr, len) })
}

// ---------------------------------------------------------------------------
// Memory shared with JavaScript

/// A typed array that the native side reads and writes through a pointer. The
/// array must be kept alive by whoever keeps this; its buffer never moves.
pub struct Shared<T> {
    pub array: Value,
    ptr: *mut T,
    len: usize,
}
impl<T: Copy> Shared<T> {
    fn new(rt: &mut Runtime, element: Element, len: usize) -> Shared<T> {
        assert_eq!(element.size(), size_of::<T>());
        let array = match rt.new_zeroed_array(element, len) {
            Ok(array) => array,
            Err(_) => panic!("out of memory while starting"),
        };
        let ptr = typed_array::view(array).expect("just made").ptr as *mut T;
        Shared {
            array: array.into(),
            ptr,
            len,
        }
    }
    #[inline(always)]
    pub fn get(&self, i: usize) -> T {
        debug_assert!(i < self.len);
        // SAFETY: inside the array, whose memory stays where it is.
        unsafe { *self.ptr.add(i) }
    }
    #[inline(always)]
    pub fn set(&self, i: usize, value: T) {
        debug_assert!(i < self.len);
        // SAFETY: as above.
        unsafe { *self.ptr.add(i) = value };
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}
impl Shared<f64> {
    pub fn float64(rt: &mut Runtime, len: usize) -> Shared<f64> {
        Shared::new(rt, Element::Float64, len)
    }
}
impl Shared<u32> {
    pub fn uint32(rt: &mut Runtime, len: usize) -> Shared<u32> {
        Shared::new(rt, Element::Uint32, len)
    }
}
impl Shared<i32> {
    pub fn int32(rt: &mut Runtime, len: usize) -> Shared<i32> {
        Shared::new(rt, Element::Int32, len)
    }
}
impl Shared<u8> {
    pub fn uint8(rt: &mut Runtime, len: usize) -> Shared<u8> {
        Shared::new(rt, Element::Uint8, len)
    }
}
impl Shared<i64> {
    pub fn bigint64(rt: &mut Runtime, len: usize) -> Shared<i64> {
        Shared::new(rt, Element::BigInt64, len)
    }
}

// ---------------------------------------------------------------------------
// Buffers

/// A `Buffer` that owns a copy of `bytes`.
pub fn new_buffer(rt: &mut Runtime, bytes: &[u8]) -> Result<Object> {
    let array = rt.new_uint8_array(bytes)?;
    if let Some(proto) = env(rt).buffer_prototype.as_object() {
        rt.set_proto_unchecked(array, Some(proto));
    }
    Ok(array)
}

/// A symbol as a property key.
pub fn symbol_key(symbol: Symbol) -> PropertyKey {
    PropertyKey::symbol(symbol)
}

/// Calls `object[name](...args)`.
pub fn call_method(rt: &mut Runtime, object: Object, name: &str, args: &[Value]) -> Result {
    let key = rt.key(name);
    rt.invoke(object.into(), key, args)
}
/// `new globalThis[name](...args)`, with the constructor the realm began with.
pub fn construct_global(rt: &mut Runtime, name: &str, args: &[Value]) -> Result<Object> {
    let ctor = match env(rt).primordials.as_object() {
        Some(primordials) => rt.get_str(primordials, name)?,
        None => rt.get_str(rt.realm.global, name)?,
    };
    let object = rt.construct(ctor, args, ctor)?;
    Ok(object.as_object().expect("constructors return objects"))
}

/// The name of the class of an object, as V8 knows it, without running code of
/// the program.
pub fn constructor_name(rt: &mut Runtime, o: Object) -> String {
    let (constructor, tag) = (rt.names.constructor, symbol_key(rt.symbols.to_string_tag));
    let mut next = Some(o);
    let mut steps = 0;
    while let Some(o) = next.filter(|_| steps < 1000) {
        steps += 1;
        if let Some(property) = rt.ordinary_property(o, constructor)
            && property.accessor().is_none()
            && let Some(f) = property.value.as_object().filter(|f| f.is_callable())
        {
            rt.materialize_function(f);
            let name = rt.names.name;
            if let Some(name) = rt.ordinary_property(f, name)
                && let Some(name) = name.value.as_string().filter(|n| !n.is_empty())
            {
                return name.to_rust_string();
            }
        }
        if let Some(property) = rt.ordinary_property(o, tag)
            && let Some(tag) = property.value.as_string().filter(|t| !t.is_empty())
        {
            return tag.to_rust_string();
        }
        next = o.shape(rt).proto();
    }
    "Object".into()
}

/// Adds an element to the end of an array.
pub fn push(rt: &mut Runtime, array: Object, value: Value) {
    let length = array.array_length();
    debug_assert_eq!(length as usize, array.elements().len());
    rt.push_element(array, value);
    array.set_array_length(length + 1);
}
