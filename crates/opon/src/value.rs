use crate::{Ctx, Error, Result};
use core::{fmt, hash::Hash, ops::Deref, ptr::NonNull, result::Result as StdResult, str};
use opon_vm::{self as vm, cell::Kind, host::Slot};

pub mod array;
pub mod atom;
mod bigint;
pub mod convert;
pub(crate) mod exception;
pub mod function;
pub mod module;
pub mod object;
pub mod promise;
pub mod proxy;
mod string;
mod symbol;

pub use array::Array;
pub use atom::Atom;
pub use bigint::BigInt;
pub use convert::{Coerced, FromAtom, FromIteratorJs, FromJs, IntoAtom, IntoJs, IteratorJs};
pub use exception::Exception;
pub use function::{Constructor, Function};
pub use module::{Module, WriteOptions, WriteOptionsEndianness};
pub use object::{Filter, Object};
pub use promise::Promise;
pub use proxy::Proxy;
pub use string::{CString, CStringEncoding, String, Utf8, Wtf8};
pub use symbol::Symbol;

pub mod array_buffer;
pub mod iterable;
pub mod typed_array;

pub use array_buffer::{ArrayBuffer, ArrayBufferSource};
pub use iterable::{Iterable, IterableFn, JsIterator};
pub use typed_array::{TypedArray, U8Clamped};

/// Any JavaScript value
///
/// A value is a handle: it keeps what it refers to alive wherever it is
/// stored. Rust data that is part of the JavaScript heap (a class instance, a
/// function made with [`Function::new_traced`]) should report its values with
/// [`Trace`](crate::class::Trace), so that cycles can be collected.
pub struct Value<'js> {
    pub(crate) ctx: Ctx<'js>,
    /// The encoding of a primitive, or the address of the slot of anything
    /// that is on the heap. Both look alike to `vm::Value::is_cell`.
    word: u64,
}

impl<'js> PartialEq for Value<'js> {
    /// Are two `Value`s identical?
    ///
    /// This is a very strict notion of equality that requires the two `Value`s
    /// to refer to the same heap object or be bitwise equal (for values that
    /// aren't stored on the heap).
    ///
    /// This doesn't agree with other notions of equality like
    /// [`Value::strict_eq`]. For example, two strings may be strict-equal but
    /// not `.eq()` if they are separate allocations with the same contents.
    fn eq(&self, other: &Self) -> bool {
        self.as_js_value() == other.as_js_value()
    }
}

impl<'js> Eq for Value<'js> {}

impl<'js> Hash for Value<'js> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.as_js_value().0)
    }
}

impl<'js> Clone for Value<'js> {
    #[inline(always)]
    fn clone(&self) -> Self {
        if let Some(slot) = self.slot() {
            slot.retain();
        }
        Self {
            ctx: self.ctx.clone(),
            word: self.word,
        }
    }
}

impl<'js> Drop for Value<'js> {
    #[inline(always)]
    fn drop(&mut self) {
        if vm::Value(self.word).is_cell() && self.ctx.is_owner() {
            // SAFETY: this value owns a reference to its slot, which belongs
            // to the runtime of its context.
            unsafe {
                self.ctx
                    .handles()
                    .release(NonNull::new_unchecked(self.word as *mut Slot))
            };
        }
    }
}

impl<'js> fmt::Debug for Value<'js> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let type_ = self.type_of();
        type_.fmt(f)?;
        use Type::*;
        match type_ {
            Bool => write!(f, "({})", self.as_js_value().as_bool()),
            Int | Float => write!(f, "({})", self.as_js_value().as_number()),
            // SAFETY: the type was just checked.
            String => write!(f, "({:?})", unsafe { self.ref_string() }.to_string_lossy()),
            Symbol | Object | Array | Function | Constructor | Promise | Proxy => {
                write!(f, "({:#x})", self.as_js_value().0)
            }
            Exception => {
                writeln!(f, "(")?;
                self.as_exception().unwrap().fmt(f)?;
                writeln!(f, ")")
            }
            BigInt => write!(f, "({:?})", unsafe { self.ref_big_int() }.to_std_string()),
            Null | Undefined | Uninitialized | Module | Unknown => Ok(()),
        }
    }
}

impl<'js> Value<'js> {
    /// Makes a handle. The value must be of the runtime of `ctx`.
    #[inline(always)]
    pub(crate) fn from_js_value(ctx: Ctx<'js>, value: vm::Value) -> Self {
        let word = if value.is_cell() {
            ctx.handles().alloc(value).as_ptr() as u64
        } else {
            value.0
        };
        Self { ctx, word }
    }

    #[inline(always)]
    fn slot(&self) -> Option<&Slot> {
        self.ctx.check_thread();
        // SAFETY: slots do not move, and this value has a reference to it.
        vm::Value(self.word)
            .is_cell()
            .then(|| unsafe { &*(self.word as *const Slot) })
    }
    /// Whether the value is on the heap, and the slot that holds it.
    pub(crate) fn heap_slot(&self) -> Option<&Slot> {
        self.slot()
    }

    /// The value itself. It is not kept alive but by being on the stack.
    #[inline(always)]
    pub(crate) fn as_js_value(&self) -> vm::Value {
        match self.slot() {
            Some(slot) => slot.value(),
            None => vm::Value(self.word),
        }
    }

    #[inline(always)]
    pub(crate) fn into_js_value(self) -> vm::Value {
        self.as_js_value()
    }

    /// The object behind the value. Not for primitives.
    #[inline(always)]
    pub(crate) fn raw_object(&self) -> vm::Object {
        self.as_js_value().as_object().expect("an object")
    }

    #[inline]
    pub fn new_uninitialized(ctx: Ctx<'js>) -> Self {
        Self {
            ctx,
            word: vm::Value::EMPTY.0,
        }
    }

    #[inline]
    pub fn new_undefined(ctx: Ctx<'js>) -> Self {
        Self {
            ctx,
            word: vm::Value::UNDEFINED.0,
        }
    }

    #[inline]
    pub fn new_null(ctx: Ctx<'js>) -> Self {
        Self {
            ctx,
            word: vm::Value::NULL.0,
        }
    }

    /// Create new boolean value
    #[inline]
    pub fn new_bool(ctx: Ctx<'js>, value: bool) -> Self {
        Self {
            ctx,
            word: vm::Value::bool(value).0,
        }
    }

    /// Returns the Ctx object associated with this value.
    #[inline]
    pub fn ctx(&self) -> &Ctx<'js> {
        &self.ctx
    }

    /// Try get bool from value
    #[inline]
    pub fn as_bool(&self) -> Option<bool> {
        let value = vm::Value(self.word);
        value.is_bool().then(|| value.as_bool())
    }

    /// Create new int value
    #[inline]
    pub fn new_int(ctx: Ctx<'js>, value: i32) -> Self {
        Self {
            ctx,
            word: vm::Value::int(value).0,
        }
    }

    /// Try get int from value
    #[inline]
    pub fn as_int(&self) -> Option<i32> {
        let value = vm::Value(self.word);
        value.is_int().then(|| value.as_int())
    }

    /// Create new float value
    #[inline]
    pub fn new_float(ctx: Ctx<'js>, value: f64) -> Self {
        Self {
            ctx,
            word: vm::Value::double(value).0,
        }
    }

    /// Try get float from value
    #[inline]
    pub fn as_float(&self) -> Option<f64> {
        let value = vm::Value(self.word);
        value.is_double().then(|| value.as_double())
    }

    /// Create a new big int value.
    #[inline]
    pub fn new_big_int(ctx: Ctx<'js>, value: i64) -> Result<Self> {
        let value = ctx.make(|rt| vm::bigint::from_i64(rt, value))?;
        Ok(Self::from_js_value(ctx, value))
    }

    /// Create a new number value: an int if it is one.
    #[inline]
    pub fn new_number(ctx: Ctx<'js>, value: f64) -> Self {
        Self {
            ctx,
            word: vm::Value::number(value).0,
        }
    }

    /// Try get any number from value
    #[inline]
    pub fn as_number(&self) -> Option<f64> {
        let value = vm::Value(self.word);
        value.is_number().then(|| value.as_number())
    }

    /// Returns if the value is the JavaScript null value.
    #[inline]
    pub fn is_null(&self) -> bool {
        self.word == vm::Value::NULL.0
    }

    /// Returns if the value is the JavaScript undefined value.
    #[inline]
    pub fn is_undefined(&self) -> bool {
        self.word == vm::Value::UNDEFINED.0
    }

    /// Check if the value is a bool
    #[inline]
    pub fn is_bool(&self) -> bool {
        vm::Value(self.word).is_bool()
    }

    /// Check if the value is an int
    #[inline]
    pub fn is_int(&self) -> bool {
        vm::Value(self.word).is_int()
    }

    /// Check if the value is a float
    #[inline]
    pub fn is_float(&self) -> bool {
        vm::Value(self.word).is_double()
    }

    /// Check if the value is an any number
    #[inline]
    pub fn is_number(&self) -> bool {
        vm::Value(self.word).is_number()
    }

    /// Check if the value is a string
    #[inline]
    pub fn is_string(&self) -> bool {
        self.as_js_value().is_string()
    }

    /// Check if the value is a symbol
    #[inline]
    pub fn is_symbol(&self) -> bool {
        self.as_js_value().is_symbol()
    }

    /// Check if the value is an object
    #[inline]
    pub fn is_object(&self) -> bool {
        self.as_js_value().is_object()
    }

    fn is_kind(&self, kind: Kind) -> bool {
        self.as_js_value().kind() == Some(kind)
    }

    /// Check if the value is a module
    #[inline]
    pub fn is_module(&self) -> bool {
        vm::module::Module::from_value(self.as_js_value()).is_some()
    }

    /// Check if the value is an array
    #[inline]
    pub fn is_array(&self) -> bool {
        self.is_kind(Kind::Array)
    }

    /// Check if the value is a function
    #[inline]
    pub fn is_function(&self) -> bool {
        vm::function::is_callable(self.as_js_value())
    }

    /// Check if the value is a constructor function
    #[inline]
    pub fn is_constructor(&self) -> bool {
        vm::function::is_constructor(self.as_js_value())
    }

    /// Check if the value is a promise.
    #[inline]
    pub fn is_promise(&self) -> bool {
        self.is_kind(Kind::Promise)
    }

    /// Always false: a pending exception is an [`Error`], never a value.
    #[inline]
    pub fn is_exception(&self) -> bool {
        false
    }

    /// Check if the value is an error
    #[inline]
    pub fn is_error(&self) -> bool {
        self.is_kind(Kind::Error)
    }

    /// Check if the value is an uncatchable error (e.g. from an interrupt handler)
    #[inline]
    pub fn is_uncatchable_error(&self) -> bool {
        self.as_js_value()
            .as_object()
            .is_some_and(|o| o.has_flag(vm::cell::flag::UNCATCHABLE))
    }

    /// Check if the value is a BigInt
    #[inline]
    pub fn is_big_int(&self) -> bool {
        self.as_js_value().is_bigint()
    }

    /// Check if the value is a proxy
    #[inline]
    pub fn is_proxy(&self) -> bool {
        matches!(
            self.as_js_value().kind(),
            Some(Kind::Proxy | Kind::CallableProxy)
        )
    }

    /// Reference as value
    #[inline]
    pub fn as_value(&self) -> &Self {
        self
    }

    #[inline]
    pub(crate) fn into_value(self) -> Self {
        self
    }

    /// Convert from value to specified type
    pub fn get<T: FromJs<'js>>(&self) -> Result<T> {
        T::from_js(self.ctx(), self.clone())
    }

    /// Loose equality, like the `==` operator.
    ///
    /// Beware that this coerces its input and may therefore run arbitrary JS, and could throw exceptions.
    pub fn loose_eq(&self, other: &Value<'js>) -> Result<bool> {
        self.ctx
            .run(|rt| rt.loose_equals(self.as_js_value(), other.as_js_value()))
    }

    /// Strict equality, like the `===` operator
    pub fn strict_eq(&self, other: &Value<'js>) -> bool {
        vm::convert::strict_equals(self.as_js_value(), other.as_js_value())
    }

    /// Like [`Value::strict_eq`], but NaNs are equal while positive/negative zero are distinguished.
    ///
    /// - Two NaNs are considered `same_value`, but not `strict_eq`.
    /// - `+0` and `-0` are not considered `same_value`, but _are_ considered `strict_eq`.
    pub fn same_value(&self, other: &Value<'js>) -> bool {
        vm::convert::same_value(self.as_js_value(), other.as_js_value())
    }

    /// Like [`Value::strict_eq`], but NaNs are equal.
    ///
    /// - Two NaNs are considered `same_value_zero`, but not `strict_eq`.
    /// - `+0` and `-0` are considered both `same_value_zero` and `strict_eq`.
    pub fn same_value_zero(&self, other: &Value<'js>) -> bool {
        vm::convert::same_value_zero(self.as_js_value(), other.as_js_value())
    }

    /// The engine's own representation of the value, for use with
    /// [`Ctx::as_raw`].
    ///
    /// # Safety
    /// It keeps nothing alive, and the engine's functions trust that it is
    /// alive. Do not use it after `self` is gone.
    pub unsafe fn as_raw(&self) -> vm::Value {
        self.as_js_value()
    }

    /// Create a value from the engine's own representation.
    ///
    /// # Safety
    /// The value must be alive and belong to the runtime of `ctx`.
    pub unsafe fn from_raw(ctx: Ctx<'js>, value: vm::Value) -> Self {
        Self::from_js_value(ctx, value)
    }

    /// The value as a debugger shows it: strings quoted, objects with their
    /// properties down to `depth` levels. Runs no JavaScript code.
    pub fn dump(&self, depth: usize) -> alloc::string::String {
        crate::dump::dump(self.ctx.rt(), self.as_js_value(), depth)
    }
}

impl<'js> AsRef<Value<'js>> for Value<'js> {
    fn as_ref(&self) -> &Value<'js> {
        self
    }
}

macro_rules! type_impls {
    // type: name => tag
    ($($type:ident: $name:ident,)*) => {
        /// The type of JavaScript value
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(u8)]
        pub enum Type {
            $($type,)*
            Unknown
        }

        impl Type {
            /// Returns true if the type is one of `uninitialized`, `undefined` or `null`
            pub const fn is_void(self) -> bool {
                use Type::*;
                matches!(self, Uninitialized | Undefined | Null)
            }

            /// Check the type for similarity
            pub const fn interpretable_as(self, other: Self) -> bool {
                use Type::*;

                if (self as u8) == (other as u8){
                    return true
                }
                match other{
                    Float => matches!(self, Int),
                    Object => matches!(self, Array | Function | Constructor | Exception | Promise | Proxy),
                    Function => matches!(self, Constructor),
                    _ => false
                }
            }

            /// Returns string representation of type
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Type::$type => stringify!($name),)*
                    Type::Unknown => "Unknown type",
                }
            }
        }

        impl AsRef<str> for Type {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl fmt::Display for Type {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                self.as_str().fmt(f)
            }
        }

        impl str::FromStr for Type {
            type Err = ();

            fn from_str(s: &str) -> StdResult<Self, Self::Err> {
                Ok(match s {
                    $(stringify!($name) => Type::$type,)*
                    _ => return Err(()),
                })
            }
        }

        impl<'js> Value<'js> {
            /// Get the type of value
            pub fn type_of(&self) -> Type {
                let value = self.as_js_value();
                let Some(kind) = value.kind() else {
                    return match value {
                        vm::Value::EMPTY => Type::Uninitialized,
                        vm::Value::UNDEFINED => Type::Undefined,
                        vm::Value::NULL => Type::Null,
                        v if v.is_bool() => Type::Bool,
                        v if v.is_int() => Type::Int,
                        _ => Type::Float,
                    };
                };
                match kind {
                    Kind::String => Type::String,
                    Kind::Symbol => Type::Symbol,
                    Kind::BigInt => Type::BigInt,
                    Kind::Array => Type::Array,
                    Kind::Promise => Type::Promise,
                    Kind::Error => Type::Exception,
                    Kind::Proxy => Type::Proxy,
                    kind if kind.is_callable() => {
                        if self.is_constructor() { Type::Constructor } else { Type::Function }
                    }
                    kind if kind.is_object() => Type::Object,
                    _ if self.is_module() => Type::Module,
                    _ => Type::Unknown,
                }
            }

            /// Get the name of type
            pub fn type_name(&self) -> &'static str {
                self.type_of().as_str()
            }
        }
    };

}

type_impls! {
    Uninitialized: uninitialized,
    Undefined: undefined,
    Null: null,
    Bool: bool,
    Int: int,
    Float: float,
    String: string,
    Symbol: symbol,
    Array: array,
    Constructor: constructor,
    Function: function,
    Promise: promise,
    Exception: exception,
    Proxy: proxy,
    Object: object,
    Module: module,
    BigInt: big_int,
}

macro_rules! sub_types {
    ($( $head:ident$(->$sub_type:ident)* $as:ident $ref:ident $into:ident $try_into:ident $from:ident,)*) => {
        $(
            impl<'js> $head<'js> {
                /// Reference to value
                #[inline]
                pub fn as_value(&self) -> &Value<'js> {
                    &self.0.as_value()
                }

                /// Convert into value
                #[inline]
                pub fn into_value(self) -> Value<'js> {
                    self.0.into_value()
                }

                /// Returns the underlying super type.
                pub fn into_inner(self) -> sub_types!(@head_ty $($sub_type),*) {
                    self.0
                }
                /// Returns a reference to the underlying super type.
                pub fn as_inner(&self) -> & sub_types!(@head_ty $($sub_type),*) {
                    &self.0
                }

                /// Returns the [`Ctx`] object associated with this value
                pub fn ctx(&self) -> &Ctx<'js>{
                    self.0.ctx()
                }

                /// Convert from value
                pub fn from_value(value: Value<'js>) -> Result<Self> {
                    let type_ = value.type_of();
                    if type_.interpretable_as(Type::$head) {
                        Ok(sub_types!(@wrap $head$(->$sub_type)*  value))
                    } else {
                        Err(Error::new_from_js(type_.as_str(), Type::$head.as_str()))
                    }
                }

                /// Wraps a value known to be of this type.
                #[allow(unused)]
                #[inline(always)]
                pub(crate) fn from_js_value(ctx: Ctx<'js>, value: impl Into<vm::Value>) -> Self {
                    let v = Value::from_js_value(ctx, value.into());
                    debug_assert!(v.$as().is_some(), "{v:?} is no {}", stringify!($head));
                    sub_types!(@wrap $head$(->$sub_type)*  v)
                }

                #[allow(unused)]
                #[inline(always)]
                pub(crate) fn as_js_value(&self) -> vm::Value {
                    self.0.as_js_value()
                }
            }

            impl<'js> Deref for $head<'js> {
                type Target = sub_types!(@head_ty $($sub_type),*);

                fn deref(&self) -> &Self::Target {
                    &self.0
                }
            }

            sub_types!(@imp_as_ref $head$(,$sub_type)*);

            impl<'js> Value<'js> {
                #[doc = concat!("Interpret as [`",stringify!($head),"`]")]
                ///
                /// # Safety
                /// You should be sure that the value already is of required type before to do it.
                #[inline]
                pub unsafe fn $ref(&self) -> &$head<'js> {
                    // SAFETY: by the contract; the types are transparent.
                    unsafe { &*(self as *const _ as *const $head) }
                }

                #[doc = concat!("Try reinterpret as [`",stringify!($head),"`]")]
                pub fn $as(&self) -> Option<&$head<'js>> {
                    if self.type_of().interpretable_as(Type::$head) {
                        Some(unsafe { self.$ref() })
                    } else {
                        None
                    }
                }

                #[doc = concat!("Try convert into [`",stringify!($head),"`]")]
                pub fn $into(self) -> Option<$head<'js>> {
                    if self.type_of().interpretable_as(Type::$head) {
                        Some(sub_types!(@wrap $head$(->$sub_type)* self))
                    } else {
                        None
                    }
                }

                #[doc = concat!("Try convert into [`",stringify!($head),"`] returning self if the conversion fails.")]
                pub fn $try_into(self) -> core::result::Result<$head<'js>, Value<'js>> {
                    if self.type_of().interpretable_as(Type::$head) {
                        Ok(sub_types!(@wrap $head$(->$sub_type)* self))
                    } else {
                        Err(self)
                    }
                }

                #[doc = concat!("Convert from [`",stringify!($head),"`]")]
                pub fn $from(value: $head<'js>) -> Self {
                    value.into_value()
                }
            }

            impl<'js> From<$head<'js>> for Value<'js> {
                fn from(value: $head<'js>) -> Self {
                    value.into_value()
                }
            }

            impl<'js> FromJs<'js> for $head<'js> {
                fn from_js(_: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                    Self::from_value(value)
                }
            }

            impl<'js> IntoJs<'js> for $head<'js> {
                fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
                    Ok(self.into_value())
                }
            }

            impl<'js> IntoAtom<'js> for $head<'js>{
                fn into_atom(self, ctx: &Ctx<'js>) -> Result<Atom<'js>> {
                    Atom::from_value(ctx.clone(), &self.into_value())
                }
            }
        )*
    };

    (@type $type:ident) => { $type<'js> };

    (@head $head:ident $(rem:ident)*)  => { $head };
    (@head_ty $head:ident$(,$rem:ident)*)  => { $head<'js> };

    (@wrap $type:ident$(->$rem:ident)+ $val:expr) => { $type(sub_types!(@wrap $($rem)->* $val)) };
    (@wrap Value $val:expr) => { $val };

    /*
    (@into_inner $head:ident->$inner:ident$(->$rem:ident)*) => {
        impl<'js> $head<'js>{
            pub fn into_inner($
        }
    }*/

    (@imp_as_ref $type:ident,Value) => {
        impl<'js> AsRef<Value<'js>> for $type<'js> {
            fn as_ref(&self) -> &Value<'js> {
                &self.0
            }
        }
    };
    (@imp_as_ref $type:ident,$inner:ident$(,$rem:ident)*) => {
        impl<'js> AsRef<$inner<'js>> for $type<'js> {
            fn as_ref(&self) -> &$inner<'js> {
                &self.0
            }
        }

        impl<'js> AsRef<Value<'js>> for $type<'js> {
            fn as_ref(&self) -> &Value<'js> {
                self.0.as_ref()
            }
        }
    };
}

sub_types! {
    String->Value as_string ref_string into_string try_into_string from_string,
    Symbol->Value as_symbol ref_symbol into_symbol try_into_symbol from_symbol,
    Object->Value as_object ref_object into_object try_into_object from_object,
    Function->Object->Value as_function ref_function into_function try_into_function from_function,
    Constructor->Function->Object->Value as_constructor ref_constructor into_constructor try_into_constructor from_constructor,
    Promise->Object->Value as_promise ref_promise into_promise try_into_promise from_promise,
    Array->Object->Value as_array ref_array into_array try_into_array from_array,
    Exception->Object->Value as_exception ref_exception into_exception try_into_exception from_exception,
    BigInt->Value as_big_int ref_big_int into_big_int try_into_big_int from_big_int,
    Proxy->Object->Value as_proxy ref_proxy into_proxy try_into_proxy from_proxy,
}

macro_rules! void_types {
    ($($(#[$meta:meta])* $type:ident $new:ident;)*) => {
        $(
            $(#[$meta])*
            #[derive(Debug, Copy, Clone, PartialEq, Eq)]
            #[allow(dead_code)]
            pub struct $type;

            #[allow(dead_code)]
            impl $type {
                /// Convert into value
                pub fn into_value<'js>(self, ctx: Ctx<'js>) -> Value<'js> {
                    Value::$new(ctx)
                }

                /// Convert from value
                pub fn from_value<'js>(value: Value<'js>) -> Result<Self> {
                    if value.type_of() == Type::$type {
                        Ok(Self)
                    } else {
                        Err(Error::new_from_js("value", Type::$type.as_str()))
                    }
                }
            }

            impl<'js> FromJs<'js> for $type {
                fn from_js(_: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                    Self::from_value(value)
                }
            }

            impl<'js> IntoJs<'js> for $type {
                fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
                    Ok(self.into_value(ctx.clone()))
                }
            }
        )*
    };
}

void_types! {
    /// The placeholder which treated as uninitialized JS value
    Uninitialized new_uninitialized;

    /// The placeholder which treated as `undefined` value
    Undefined new_undefined;

    /// The placeholder which treated as `null` value
    Null new_null;
}

#[cfg(test)]
mod test {
    use crate::*;

    #[test]
    fn equality() {
        test_with(|ctx| {
            // Expected results: loose, strict, SameValue, SameValueZero.
            for (source, expected) in [
                ("[1, '1']", [true, false, false, false]),
                ("[1, 2]", [false; 4]),
                ("[null, undefined]", [true, false, false, false]),
                ("[NaN, NaN]", [false, false, true, true]),
                ("[0, -0]", [true, true, false, true]),
                ("['abc', ['a', 'b', 'c'].join('')]", [true; 4]),
                ("['abc', 'def']", [false; 4]),
                ("[1n, 1]", [true, false, false, false]),
                ("[12345678901234567890n, 12345678901234567890n]", [true; 4]),
                ("[{}, {}]", [false; 4]),
                ("(() => { const x = {}; return [x, x]; })()", [true; 4]),
                ("[Symbol('x'), Symbol('x')]", [false; 4]),
                ("[Symbol.for('x'), Symbol.for('x')]", [true; 4]),
                (
                    "[{ valueOf() { return 1; } }, 1]",
                    [true, false, false, false],
                ),
            ] {
                let pair: Array = ctx.eval(source).unwrap();
                let a: Value = pair.get(0).unwrap();
                let b: Value = pair.get(1).unwrap();
                for (a, b) in [(&a, &b), (&b, &a)] {
                    assert_eq!(
                        [
                            a.loose_eq(b).unwrap(),
                            a.strict_eq(b),
                            a.same_value(b),
                            a.same_value_zero(b),
                        ],
                        expected,
                        "{source}",
                    );
                }
            }
        });
    }

    #[test]
    fn equality_errors() {
        test_with(|ctx| {
            for (source, thrown) in [
                ("({ valueOf() { throw 42; } })", Some(42)),
                ("({ [Symbol.toPrimitive]() { throw 42; } })", Some(42)),
                ("({ [Symbol.toPrimitive]() { return {}; } })", None),
            ] {
                let object: Value = ctx.eval(source).unwrap();
                let number = Value::new_int(ctx.clone(), 1);
                for (a, b) in [(&object, &number), (&number, &object)] {
                    // These comparisons don't coerce and are infallible.
                    assert!(!a.strict_eq(b));
                    assert!(!a.same_value(b));
                    assert!(!a.same_value_zero(b));
                    assert!(matches!(a.loose_eq(b), Err(Error::Exception)));
                    let exception = ctx.catch();
                    if let Some(thrown) = thrown {
                        assert_eq!(exception.as_int(), Some(thrown));
                    } else {
                        let name: StdString = exception.as_object().unwrap().get("name").unwrap();
                        assert_eq!(name, "TypeError");
                    }
                }
            }
        });
    }

    #[test]
    fn new_number_keeps_negative_zero() {
        test_with(|ctx| {
            let neg_zero: Value = ctx.eval("-0").unwrap();
            assert!(Value::new_number(ctx, -0.0).same_value(&neg_zero));
        });
    }

    #[test]
    fn type_matches() {
        assert!(Type::Bool.interpretable_as(Type::Bool));

        assert!(Type::Object.interpretable_as(Type::Object));
        assert!(Type::Array.interpretable_as(Type::Object));
        assert!(Type::Function.interpretable_as(Type::Object));

        assert!(!Type::Object.interpretable_as(Type::Array));
        assert!(!Type::Object.interpretable_as(Type::Function));

        assert!(!Type::Bool.interpretable_as(Type::Int));
    }

    #[test]
    fn big_int() {
        test_with(|ctx| {
            let val: Value = ctx.eval(r#"1n"#).unwrap();
            assert_eq!(val.type_of(), Type::BigInt);
            let val: Value = ctx.eval(r#"999999999999999999999n"#).unwrap();
            assert_eq!(val.type_of(), Type::BigInt);
            let val = Value::new_big_int(ctx.clone(), 1245).unwrap();
            assert_eq!(val.type_of(), Type::BigInt);
            let val = Value::new_big_int(ctx, 9999999999999999).unwrap();
            assert_eq!(val.type_of(), Type::BigInt);
        });
    }

    #[test]
    fn big_int_oom_is_reported() {
        let rt = crate::Runtime::new().unwrap();
        let ctx = crate::Context::full(&rt).unwrap();
        // Shrink the memory allowance *after* the context has been built so
        // that the context itself can allocate, but new heap allocations
        // will fail.
        rt.set_memory_limit(0x1000);
        ctx.with(|ctx| {
            let err = Value::new_big_int(ctx.clone(), i64::MAX)
                .expect_err("expected allocation failure to be reported");
            assert!(matches!(err, Error::Exception));
        });
    }
}
