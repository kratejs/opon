//! NaN-boxed JavaScript values.
//!
//! Cell pointers are stored as they are, so a value that holds a pointer can
//! be dereferenced without unmasking and is found as is by the conservative
//! stack scan. Doubles are offset by 2^49 to leave the pointer range free.

use crate::cell::{Cell, Kind};
use crate::object::Object;
use crate::string::JsString;
use crate::symbol::Symbol;
use std::ptr::NonNull;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Value(pub u64);

/// All of these bits set: an int32. Any of them set: a number.
pub const NUMBER_TAG: u64 = 0xFFFE_0000_0000_0000;
pub const DOUBLE_OFFSET: u64 = 1 << 49;
/// Clear in every cell pointer. `null`, `undefined` and booleans have bit 1 set.
pub const NOT_CELL_MASK: u64 = NUMBER_TAG | 2;

impl Value {
    /// An array hole or an uninitialised binding. Never visible to user code.
    pub const EMPTY: Value = Value(0);
    pub const NULL: Value = Value(0x02);
    pub const UNDEFINED: Value = Value(0x0A);
    pub const FALSE: Value = Value(0x06);
    pub const TRUE: Value = Value(0x07);
    pub const NAN: Value = Value(0x7FF8_0000_0000_0000 + DOUBLE_OFFSET);
    pub const ZERO: Value = Value(NUMBER_TAG);

    #[inline(always)]
    pub const fn int(n: i32) -> Value {
        Value(NUMBER_TAG | n as u32 as u64)
    }

    /// Encodes a double as a double, whatever its value.
    #[inline(always)]
    pub fn double(n: f64) -> Value {
        // Only the canonical NaN fits the encoding.
        let bits = if n.is_nan() {
            0x7FF8_0000_0000_0000
        } else {
            n.to_bits()
        };
        Value(bits + DOUBLE_OFFSET)
    }

    /// Encodes a number, as an int32 when it is one (and is not -0).
    #[inline(always)]
    pub fn number(n: f64) -> Value {
        let i = n as i32;
        if i as f64 == n && (i != 0 || n.to_bits() == 0) {
            Value::int(i)
        } else {
            Value::double(n)
        }
    }

    #[inline(always)]
    pub const fn bool(b: bool) -> Value {
        Value(0x06 | b as u64)
    }

    #[inline(always)]
    pub fn cell<T>(ptr: NonNull<T>) -> Value {
        Value(ptr.as_ptr() as u64)
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    #[inline(always)]
    pub const fn is_undefined(self) -> bool {
        self.0 == Value::UNDEFINED.0
    }
    #[inline(always)]
    pub const fn is_null(self) -> bool {
        self.0 == Value::NULL.0
    }
    #[inline(always)]
    pub const fn is_nullish(self) -> bool {
        self.0 & !0x08 == Value::NULL.0
    }
    #[inline(always)]
    pub const fn is_bool(self) -> bool {
        self.0 & !1 == Value::FALSE.0
    }
    #[inline(always)]
    pub const fn is_int(self) -> bool {
        self.0 >= NUMBER_TAG
    }
    #[inline(always)]
    pub const fn is_number(self) -> bool {
        self.0 & NUMBER_TAG != 0
    }
    #[inline(always)]
    pub const fn is_double(self) -> bool {
        self.is_number() && !self.is_int()
    }
    #[inline(always)]
    pub const fn is_cell(self) -> bool {
        self.0 & NOT_CELL_MASK == 0 && self.0 != 0
    }

    #[inline(always)]
    pub const fn as_int(self) -> i32 {
        debug_assert!(self.is_int());
        self.0 as i32
    }
    #[inline(always)]
    pub fn as_double(self) -> f64 {
        debug_assert!(self.is_double());
        f64::from_bits(self.0 - DOUBLE_OFFSET)
    }
    /// The value of a number in either encoding.
    #[inline(always)]
    pub fn as_number(self) -> f64 {
        if self.is_int() {
            self.as_int() as f64
        } else {
            self.as_double()
        }
    }
    #[inline(always)]
    pub const fn as_bool(self) -> bool {
        self.0 == Value::TRUE.0
    }

    #[inline(always)]
    pub fn as_cell(self) -> Option<NonNull<Cell>> {
        if self.is_cell() {
            // SAFETY: `is_cell` excludes zero.
            Some(unsafe { NonNull::new_unchecked(self.0 as *mut Cell) })
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn kind(self) -> Option<Kind> {
        // SAFETY: a cell value always points at a live cell.
        self.as_cell().map(|c| unsafe { c.as_ref().kind })
    }

    #[inline(always)]
    pub fn is_object(self) -> bool {
        matches!(self.kind(), Some(k) if k.is_object())
    }
    #[inline(always)]
    pub fn is_string(self) -> bool {
        self.kind() == Some(Kind::String)
    }
    #[inline(always)]
    pub fn is_symbol(self) -> bool {
        self.kind() == Some(Kind::Symbol)
    }
    #[inline(always)]
    pub fn is_bigint(self) -> bool {
        self.kind() == Some(Kind::BigInt)
    }

    #[inline(always)]
    pub fn as_object(self) -> Option<Object> {
        // SAFETY: the kind check proves the layout.
        self.is_object()
            .then(|| unsafe { Object::from_cell(self.0) })
    }
    #[inline(always)]
    pub fn as_string(self) -> Option<JsString> {
        // SAFETY: the kind check proves the layout.
        self.is_string()
            .then(|| unsafe { JsString::from_cell(self.0) })
    }
    #[inline(always)]
    pub fn as_symbol(self) -> Option<Symbol> {
        // SAFETY: the kind check proves the layout.
        self.is_symbol()
            .then(|| unsafe { Symbol::from_cell(self.0) })
    }

    /// `x` when it is an array index held as an int32.
    #[inline(always)]
    pub const fn as_index(self) -> Option<u32> {
        if self.is_int() && self.as_int() >= 0 {
            Some(self.as_int() as u32)
        } else {
            None
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Value::EMPTY => f.write_str("<empty>"),
            Value::NULL => f.write_str("null"),
            Value::UNDEFINED => f.write_str("undefined"),
            Value::TRUE => f.write_str("true"),
            Value::FALSE => f.write_str("false"),
            v if v.is_int() => write!(f, "{}", v.as_int()),
            v if v.is_number() => write!(f, "{:?}", v.as_double()),
            v => match v.as_string() {
                Some(s) => write!(f, "{:?}", s.to_rust_string()),
                None => write!(f, "<{:?} {:#x}>", v.kind(), v.0),
            },
        }
    }
}

impl From<i32> for Value {
    #[inline]
    fn from(n: i32) -> Value {
        Value::int(n)
    }
}
impl From<u32> for Value {
    #[inline]
    fn from(n: u32) -> Value {
        if n <= i32::MAX as u32 {
            Value::int(n as i32)
        } else {
            Value::double(n as f64)
        }
    }
}
impl From<usize> for Value {
    #[inline]
    fn from(n: usize) -> Value {
        if n <= i32::MAX as usize {
            Value::int(n as i32)
        } else {
            Value::double(n as f64)
        }
    }
}
impl From<f64> for Value {
    #[inline]
    fn from(n: f64) -> Value {
        Value::number(n)
    }
}
impl From<bool> for Value {
    #[inline]
    fn from(b: bool) -> Value {
        Value::bool(b)
    }
}
impl From<Object> for Value {
    #[inline(always)]
    fn from(o: Object) -> Value {
        Value(o.addr())
    }
}
impl From<JsString> for Value {
    #[inline(always)]
    fn from(s: JsString) -> Value {
        Value(s.addr())
    }
}
impl From<Symbol> for Value {
    #[inline(always)]
    fn from(s: Symbol) -> Value {
        Value(s.addr())
    }
}
impl From<Option<Object>> for Value {
    /// `None` is `null`, as in a prototype slot.
    fn from(o: Option<Object>) -> Value {
        o.map_or(Value::NULL, Value::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_encode_canonically() {
        assert!(Value::number(1.0).is_int());
        assert!(Value::number(-0.0).is_double());
        assert!(Value::number(0.0).is_int());
        assert!(Value::number(2147483648.0).is_double());
        assert_eq!(Value::number(-2147483648.0).as_int(), i32::MIN);
        for n in [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MIN,
            f64::MAX,
            5e-324,
            -0.0,
            0.5,
        ] {
            let v = Value::double(n);
            assert!(v.is_double() && !v.is_cell() && !v.is_int());
            assert_eq!(v.as_double().to_bits(), n.to_bits());
        }
        assert!(Value::double(f64::from_bits(u64::MAX)).as_double().is_nan());
        assert_eq!(Value::double(f64::NAN), Value::NAN);
    }

    #[test]
    fn specials_are_distinct() {
        let all = [
            Value::EMPTY,
            Value::NULL,
            Value::UNDEFINED,
            Value::TRUE,
            Value::FALSE,
        ];
        for v in all {
            assert!(!v.is_cell() && !v.is_number(), "{v:?}");
        }
        assert!(Value::NULL.is_nullish() && Value::UNDEFINED.is_nullish());
        assert!(!Value::FALSE.is_nullish() && !Value::EMPTY.is_nullish());
        assert!(Value::TRUE.is_bool() && Value::FALSE.is_bool() && !Value::NULL.is_bool());
    }
}
