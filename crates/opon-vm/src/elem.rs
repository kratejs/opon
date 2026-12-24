//! The element types of typed arrays as Rust types, for loops that work on
//! raw memory.

use crate::convert::double_to_int32;
use crate::runtime::Runtime;
use crate::value::Value;
use std::cmp::Ordering;
use std::sync::atomic::*;

/// An element as it lies in memory.
///
/// Loads and stores are relaxed atomics: buffers may be shared with other
/// threads, and on every target these are the plain instructions anyway.
pub trait Elem: Copy + PartialEq + Send + Sync + 'static {
    const IS_BIGINT: bool = false;
    const IS_FLOAT: bool = false;

    /// # Safety
    /// `ptr` is readable and aligned for the type.
    unsafe fn load(ptr: *const u8) -> Self;
    /// # Safety
    /// `ptr` is writable and aligned for the type.
    unsafe fn store(self, ptr: *mut u8);

    /// Converts what `Runtime::to_element` returned.
    fn from_value(value: Value) -> Self;
    fn to_value(self, rt: &mut Runtime) -> Value;

    /// Integers, modulo 2^64. Not for floats.
    fn to_int(self) -> i64;
    fn from_int(n: i64) -> Self;
    /// Numbers. Not for BigInts.
    fn to_f64(self) -> f64;
    fn from_f64(n: f64) -> Self;

    /// The order `sort` uses without a comparator.
    fn order(self, other: Self) -> Ordering;
}

macro_rules! int_elem {
    ($type:ty, $atomic:ty) => {
        impl Elem for $type {
            #[inline(always)]
            unsafe fn load(ptr: *const u8) -> $type {
                // SAFETY: by the contract.
                unsafe { (*(ptr as *const $atomic)).load(std::sync::atomic::Ordering::Relaxed) }
            }
            #[inline(always)]
            unsafe fn store(self, ptr: *mut u8) {
                // SAFETY: by the contract.
                unsafe {
                    (*(ptr as *const $atomic)).store(self, std::sync::atomic::Ordering::Relaxed)
                }
            }
            #[inline(always)]
            fn from_value(value: Value) -> $type {
                if value.is_int() {
                    value.as_int() as $type
                } else {
                    double_to_int32(value.as_double()) as $type
                }
            }
            #[inline(always)]
            fn to_value(self, _: &mut Runtime) -> Value {
                match i32::try_from(self) {
                    Ok(n) => Value::int(n),
                    Err(_) => Value::double(self as f64),
                }
            }
            #[inline(always)]
            fn to_int(self) -> i64 {
                self as i64
            }
            #[inline(always)]
            fn from_int(n: i64) -> $type {
                n as $type
            }
            #[inline(always)]
            fn to_f64(self) -> f64 {
                self as f64
            }
            #[inline(always)]
            fn from_f64(n: f64) -> $type {
                double_to_int32(n) as $type
            }
            #[inline(always)]
            fn order(self, other: $type) -> Ordering {
                self.cmp(&other)
            }
        }
    };
}
int_elem!(i8, AtomicI8);
int_elem!(u8, AtomicU8);
int_elem!(i16, AtomicI16);
int_elem!(u16, AtomicU16);
int_elem!(i32, AtomicI32);
int_elem!(u32, AtomicU32);

macro_rules! bigint_elem {
    ($type:ty, $atomic:ty, $make:path) => {
        impl Elem for $type {
            const IS_BIGINT: bool = true;
            #[inline(always)]
            unsafe fn load(ptr: *const u8) -> $type {
                // SAFETY: by the contract.
                unsafe { (*(ptr as *const $atomic)).load(std::sync::atomic::Ordering::Relaxed) }
            }
            #[inline(always)]
            unsafe fn store(self, ptr: *mut u8) {
                // SAFETY: by the contract.
                unsafe {
                    (*(ptr as *const $atomic)).store(self, std::sync::atomic::Ordering::Relaxed)
                }
            }
            #[inline(always)]
            fn from_value(value: Value) -> $type {
                crate::bigint::int(value).to_u64_wrapping() as $type
            }
            #[inline(always)]
            fn to_value(self, rt: &mut Runtime) -> Value {
                $make(rt, self)
            }
            #[inline(always)]
            fn to_int(self) -> i64 {
                self as i64
            }
            #[inline(always)]
            fn from_int(n: i64) -> $type {
                n as $type
            }
            fn to_f64(self) -> f64 {
                unreachable!("a BigInt is no number")
            }
            fn from_f64(_: f64) -> $type {
                unreachable!("a BigInt is no number")
            }
            #[inline(always)]
            fn order(self, other: $type) -> Ordering {
                self.cmp(&other)
            }
        }
    };
}
bigint_elem!(i64, AtomicI64, crate::bigint::from_i64);
bigint_elem!(u64, AtomicU64, crate::bigint::from_u64);

/// `Uint8Clamped`
#[derive(Clone, Copy, PartialEq)]
#[repr(transparent)]
pub struct Clamped(pub u8);
impl Elem for Clamped {
    #[inline(always)]
    unsafe fn load(ptr: *const u8) -> Clamped {
        // SAFETY: by the contract.
        Clamped(unsafe { u8::load(ptr) })
    }
    #[inline(always)]
    unsafe fn store(self, ptr: *mut u8) {
        // SAFETY: by the contract.
        unsafe { self.0.store(ptr) }
    }
    #[inline(always)]
    fn from_value(value: Value) -> Clamped {
        if value.is_int() {
            Clamped(value.as_int().clamp(0, 255) as u8)
        } else {
            Clamped::from_f64(value.as_double())
        }
    }
    #[inline(always)]
    fn to_value(self, _: &mut Runtime) -> Value {
        Value::int(self.0 as i32)
    }
    #[inline(always)]
    fn to_int(self) -> i64 {
        self.0 as i64
    }
    #[inline(always)]
    fn from_int(n: i64) -> Clamped {
        Clamped(n.clamp(0, 255) as u8)
    }
    #[inline(always)]
    fn to_f64(self) -> f64 {
        self.0 as f64
    }
    #[inline(always)]
    fn from_f64(n: f64) -> Clamped {
        Clamped(opon_num::math::to_uint8_clamp(n))
    }
    #[inline(always)]
    fn order(self, other: Clamped) -> Ordering {
        self.0.cmp(&other.0)
    }
}

/// The bits of a half-precision float.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct F16(pub u16);
impl PartialEq for F16 {
    #[inline(always)]
    fn eq(&self, other: &F16) -> bool {
        let is_nan = self.0 & 0x7FFF > 0x7C00;
        self.0 == other.0 && !is_nan || (self.0 | other.0) & 0x7FFF == 0
    }
}

/// Orders the bits of a float as integers: -0 before 0, and NaN, whose sign
/// means nothing, last.
macro_rules! float_order {
    ($a:expr, $b:expr, $int:ty, $infinity:expr) => {{
        let key = |bits: $int| {
            let magnitude = bits & <$int>::MAX;
            if magnitude > $infinity {
                <$int>::MAX
            } else if bits < 0 {
                -1 - magnitude
            } else {
                magnitude
            }
        };
        key($a as $int).cmp(&key($b as $int))
    }};
}

macro_rules! float_elem {
    ($type:ty, $atomic:ty, $int:ty, $infinity:expr, $bits:expr, $from_bits:expr, $to:expr, $from:expr) => {
        impl Elem for $type {
            const IS_FLOAT: bool = true;
            #[inline(always)]
            unsafe fn load(ptr: *const u8) -> $type {
                // SAFETY: by the contract.
                $from_bits(unsafe {
                    (*(ptr as *const $atomic)).load(std::sync::atomic::Ordering::Relaxed)
                })
            }
            #[inline(always)]
            unsafe fn store(self, ptr: *mut u8) {
                // SAFETY: by the contract.
                unsafe {
                    (*(ptr as *const $atomic))
                        .store($bits(self), std::sync::atomic::Ordering::Relaxed)
                }
            }
            #[inline(always)]
            fn from_value(value: Value) -> $type {
                $from(value.as_number())
            }
            #[inline(always)]
            fn to_value(self, _: &mut Runtime) -> Value {
                Value::number($to(self))
            }
            fn to_int(self) -> i64 {
                unreachable!("a float is no integer")
            }
            fn from_int(n: i64) -> $type {
                $from(n as f64)
            }
            #[inline(always)]
            fn to_f64(self) -> f64 {
                $to(self)
            }
            #[inline(always)]
            fn from_f64(n: f64) -> $type {
                $from(n)
            }
            #[inline(always)]
            fn order(self, other: $type) -> Ordering {
                float_order!($bits(self), $bits(other), $int, $infinity)
            }
        }
    };
}
float_elem!(
    F16,
    AtomicU16,
    i16,
    0x7C00,
    |x: F16| x.0,
    F16,
    |x: F16| opon_num::math::f16_to_f64(x.0),
    |n| F16(opon_num::math::f64_to_f16(n))
);
float_elem!(
    f32,
    AtomicU32,
    i32,
    0x7F80_0000,
    f32::to_bits,
    f32::from_bits,
    |x: f32| x as f64,
    |n: f64| n as f32
);
float_elem!(
    f64,
    AtomicU64,
    i64,
    0x7FF0_0000_0000_0000,
    f64::to_bits,
    f64::from_bits,
    |x: f64| x,
    |n: f64| n
);

/// Converts between element types of the same content type as assigning one's
/// value to the other does.
#[inline(always)]
pub fn convert<S: Elem, D: Elem>(from: S) -> D {
    if S::IS_FLOAT {
        D::from_f64(from.to_f64())
    } else {
        D::from_int(from.to_int())
    }
}

/// Runs an expression with `$T` as the Rust type of an `Element`.
macro_rules! with_elem {
    ($element:expr, $T:ident => $body:expr) => {{
        use $crate::typed_array::Element;
        match $element {
            Element::Int8 => {
                type $T = i8;
                $body
            }
            Element::Uint8 => {
                type $T = u8;
                $body
            }
            Element::Uint8Clamped => {
                type $T = $crate::elem::Clamped;
                $body
            }
            Element::Int16 => {
                type $T = i16;
                $body
            }
            Element::Uint16 => {
                type $T = u16;
                $body
            }
            Element::Int32 => {
                type $T = i32;
                $body
            }
            Element::Uint32 => {
                type $T = u32;
                $body
            }
            Element::BigInt64 => {
                type $T = i64;
                $body
            }
            Element::BigUint64 => {
                type $T = u64;
                $body
            }
            Element::Float16 => {
                type $T = $crate::elem::F16;
                $body
            }
            Element::Float32 => {
                type $T = f32;
                $body
            }
            Element::Float64 => {
                type $T = f64;
                $body
            }
        }
    }};
}
pub(crate) use with_elem;

/// Copies between ranges that do not overlap and may be shared with other
/// threads: whole words where both sides allow it, all relaxed.
///
/// # Safety
/// Both ranges are valid.
pub unsafe fn copy_shared(from: *const u8, to: *mut u8, count: usize) {
    // SAFETY: by the contract; words are only used where they are aligned.
    unsafe {
        let mut i = 0;
        if (from as usize ^ to as usize).is_multiple_of(8) {
            while i < count && !(from as usize + i).is_multiple_of(8) {
                u8::load(from.add(i)).store(to.add(i));
                i += 1;
            }
            while i + 8 <= count {
                u64::load(from.add(i)).store(to.add(i));
                i += 8;
            }
        }
        while i < count {
            u8::load(from.add(i)).store(to.add(i));
            i += 1;
        }
    }
}
