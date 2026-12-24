//! Type conversion and comparison.

use crate::bigint;
use crate::cell::{Kind, flag};
use crate::object::Object;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::string::{JsString, Text};
use crate::symbol::PropertyKey;
use crate::value::Value;
use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Default,
    Number,
    String,
}

/// Double to int32, modulo 2^32.
#[inline]
pub fn double_to_int32(n: f64) -> i32 {
    let i = n as i64;
    // The cast saturates, so any value it holds exactly enough is in range.
    if i != i64::MAX && i != i64::MIN {
        return i as i32;
    }
    if !n.is_finite() {
        return 0;
    }
    let bits = n.to_bits();
    let exponent = (bits >> 52 & 0x7FF) as i32 - 1075;
    if exponent >= 32 {
        return 0;
    }
    let mantissa = bits & ((1 << 52) - 1) | 1 << 52;
    let value = (mantissa << exponent) as i32;
    if n < 0.0 { value.wrapping_neg() } else { value }
}

#[inline]
pub fn to_boolean(value: Value) -> bool {
    if value.is_bool() {
        return value.as_bool();
    }
    if value.is_int() {
        return value.as_int() != 0;
    }
    if value.is_number() {
        let n = value.as_double();
        return n != 0.0 && !n.is_nan();
    }
    match value.kind() {
        None => false,
        Some(Kind::String) => value.as_string().is_some_and(|s| !s.is_empty()),
        Some(Kind::BigInt) => !bigint::is_zero(value),
        Some(_) => !value
            .as_object()
            .is_some_and(|o| o.has_flag(flag::IS_HTMLDDA)),
    }
}

/// `IsStrictlyEqual`
#[inline]
pub fn strict_equals(a: Value, b: Value) -> bool {
    if a == b {
        return a != Value::NAN;
    }
    if a.is_int() && b.is_int() {
        return false;
    }
    if a.is_cell() && b.is_cell() {
        return match (a.kind(), b.kind()) {
            (Some(Kind::String), Some(Kind::String)) => {
                a.as_string().unwrap().equals(b.as_string().unwrap())
            }
            (Some(Kind::BigInt), Some(Kind::BigInt)) => bigint::equals(a, b),
            _ => false,
        };
    }
    a.is_number() && b.is_number() && a.as_number() == b.as_number()
}

/// `SameValueZero`
#[inline]
pub fn same_value_zero(a: Value, b: Value) -> bool {
    a == b || strict_equals(a, b)
}

/// `SameValue`
pub fn same_value(a: Value, b: Value) -> bool {
    if a.is_number() && b.is_number() {
        let (x, y) = (a.as_number(), b.as_number());
        return x.to_bits() == y.to_bits() || x.is_nan() && y.is_nan();
    }
    same_value_zero(a, b)
}

pub fn string_to_number(s: JsString) -> f64 {
    match s.text() {
        Text::Latin1(t) => opon_num::parse::string_to_number(t),
        Text::Utf16(t) => opon_num::parse::string_to_number(t),
    }
}

// Conversions run user code, so they need the runtime mutably.
#[allow(clippy::wrong_self_convention)]
impl Runtime {
    // --- To primitives ------------------------------------------------------------

    /// `ToPrimitive`
    #[inline]
    pub fn to_primitive(&mut self, value: Value, hint: Hint) -> Result {
        match value.as_object() {
            Some(o) => self.object_to_primitive(o, hint),
            None => Ok(value),
        }
    }

    fn object_to_primitive(&mut self, o: Object, hint: Hint) -> Result {
        let key = PropertyKey::symbol(self.symbols.to_primitive);
        if let Some(method) = self.get_method(o.into(), key)? {
            let hint = match hint {
                Hint::Default => self.names.default,
                Hint::Number => self.names.number,
                Hint::String => self.names.string,
            };
            let hint = hint.to_value(self);
            let result = self.call(method, o.into(), &[hint])?;
            if result.is_object() {
                return self.throw_type("Cannot convert object to primitive value");
            }
            return Ok(result);
        }
        self.ordinary_to_primitive(o, hint)
    }

    /// `OrdinaryToPrimitive`
    pub fn ordinary_to_primitive(&mut self, o: Object, hint: Hint) -> Result {
        let mut order = [self.names.value_of, self.names.to_string];
        if hint == Hint::String {
            order.reverse();
        }
        for key in order {
            let method = self.get(o, key)?;
            if crate::function::is_callable(method) {
                let result = self.call(method, o.into(), &[])?;
                if !result.is_object() {
                    return Ok(result);
                }
            }
        }
        self.throw_type("Cannot convert object to primitive value")
    }

    #[inline]
    pub fn to_number(&mut self, value: Value) -> Result<f64> {
        if value.is_number() {
            Ok(value.as_number())
        } else {
            self.to_number_slow(value)
        }
    }

    fn to_number_slow(&mut self, value: Value) -> Result<f64> {
        match value {
            Value::UNDEFINED => return Ok(f64::NAN),
            Value::NULL | Value::FALSE => return Ok(0.0),
            Value::TRUE => return Ok(1.0),
            _ => {}
        }
        match value.kind() {
            Some(Kind::String) => Ok(string_to_number(value.as_string().unwrap())),
            Some(Kind::Symbol) => self.throw_type("Cannot convert a Symbol value to a number"),
            Some(Kind::BigInt) => self.throw_type("Cannot convert a BigInt value to a number"),
            _ => {
                let primitive = self.to_primitive(value, Hint::Number)?;
                self.to_number(primitive)
            }
        }
    }

    /// `ToNumeric`: a number or a BigInt.
    #[inline]
    pub fn to_numeric(&mut self, value: Value) -> Result {
        if value.is_number() {
            return Ok(value);
        }
        let primitive = self.to_primitive(value, Hint::Number)?;
        if primitive.is_bigint() {
            return Ok(primitive);
        }
        Ok(self.to_number(primitive)?.into())
    }

    /// `ToIntegerOrInfinity`
    pub fn to_integer(&mut self, value: Value) -> Result<f64> {
        if value.is_int() {
            return Ok(value.as_int() as f64);
        }
        let n = self.to_number(value)?;
        // Adding zero turns -0 into 0.
        Ok(if n.is_nan() { 0.0 } else { n.trunc() + 0.0 })
    }
    #[inline]
    pub fn to_int32(&mut self, value: Value) -> Result<i32> {
        if value.is_int() {
            return Ok(value.as_int());
        }
        Ok(double_to_int32(self.to_number(value)?))
    }
    pub fn to_uint32(&mut self, value: Value) -> Result<u32> {
        Ok(self.to_int32(value)? as u32)
    }
    /// `ToLength`
    #[inline]
    pub fn to_length(&mut self, value: Value) -> Result<u64> {
        if value.is_int() {
            return Ok(value.as_int().max(0) as u64);
        }
        Ok(self.to_integer(value)?.clamp(0.0, 9007199254740991.0) as u64)
    }
    /// `ToIndex`
    pub fn to_index(&mut self, value: Value) -> Result<u64> {
        let n = self.to_integer(value)?;
        if !(0.0..=9007199254740991.0).contains(&n) {
            return self.throw_range("Invalid index");
        }
        Ok(n as u64)
    }
    /// `LengthOfArrayLike`
    pub fn length_of(&mut self, o: Object) -> Result<u64> {
        if o.is_array_kind() {
            return Ok(o.array_length() as u64);
        }
        let length = self.get(o, self.names.length)?;
        self.to_length(length)
    }
    /// Resolves a relative position argument, as in `slice(-2)`. `default` is
    /// used when the argument is undefined.
    pub fn relative_index(&mut self, value: Value, length: u64, default: u64) -> Result<u64> {
        if value.is_undefined() {
            return Ok(default);
        }
        let n = self.to_integer(value)?;
        let n = if n < 0.0 {
            (length as f64 + n).max(0.0)
        } else {
            n.min(length as f64)
        };
        Ok(n as u64)
    }

    // --- Strings ------------------------------------------------------------------

    #[inline]
    pub fn to_string(&mut self, value: Value) -> Result<JsString> {
        match value.as_string() {
            Some(s) => Ok(s),
            None => self.to_string_slow(value),
        }
    }

    fn to_string_slow(&mut self, value: Value) -> Result<JsString> {
        if value.is_number() {
            return Ok(self.number_to_string(value));
        }
        let name = match value {
            Value::UNDEFINED => self.names.undefined,
            Value::NULL => self.names.null,
            Value::TRUE => self.names.true_,
            Value::FALSE => self.names.false_,
            _ => PropertyKey::NONE,
        };
        if name != PropertyKey::NONE {
            return Ok(name.to_value(self).as_string().expect("a name"));
        }
        match value.kind() {
            Some(Kind::Symbol) => self.throw_type("Cannot convert a Symbol value to a string"),
            Some(Kind::BigInt) => bigint::to_string(self, value, 10),
            _ => {
                let primitive = self.to_primitive(value, Hint::String)?;
                self.to_string(primitive)
            }
        }
    }

    pub fn number_to_string(&mut self, value: Value) -> JsString {
        if value.is_int() {
            return self.int_string(value.as_int());
        }
        let mut buffer = opon_num::format::NumberBuffer::new();
        let text = buffer.format(value.as_number());
        self.new_latin1(text.as_bytes())
    }

    /// `ToPropertyKey`
    #[inline]
    pub fn to_property_key(&mut self, value: Value) -> Result<PropertyKey> {
        if let Some(i) = value.as_index() {
            return Ok(PropertyKey::index(i));
        }
        match value.kind() {
            Some(Kind::String) => Ok(self.string_key(value.as_string().unwrap())),
            Some(Kind::Symbol) => Ok(PropertyKey::symbol(value.as_symbol().unwrap())),
            _ => {
                let primitive = self.to_primitive(value, Hint::String)?;
                if let Some(symbol) = primitive.as_symbol() {
                    return Ok(PropertyKey::symbol(symbol));
                }
                let s = self.to_string(primitive)?;
                Ok(self.string_key(s))
            }
        }
    }

    // --- Objects --------------------------------------------------------------------

    /// `ToObject`
    pub fn to_object(&mut self, value: Value) -> Result<Object> {
        if let Some(o) = value.as_object() {
            return Ok(o);
        }
        if value.is_nullish() {
            return self.throw_type("Cannot convert undefined or null to object");
        }
        Ok(self.wrap_primitive(value))
    }

    /// The prototype on which a primitive's properties are found.
    pub fn prototype_of_primitive(&mut self, value: Value) -> Object {
        let which = if value.is_number() {
            Intrinsic::NumberPrototype
        } else if value.is_bool() {
            Intrinsic::BooleanPrototype
        } else {
            match value.kind() {
                Some(Kind::String) => Intrinsic::StringPrototype,
                Some(Kind::Symbol) => Intrinsic::SymbolPrototype,
                Some(Kind::BigInt) => Intrinsic::BigIntPrototype,
                _ => unreachable!("not a primitive with properties"),
            }
        };
        self.intrinsic(which)
    }

    /// `RequireObjectCoercible`
    pub fn require_coercible(&mut self, value: Value, method: &str) -> Result<()> {
        if value.is_nullish() {
            let message = format!("{method} called on null or undefined");
            return self.throw_type(&message);
        }
        Ok(())
    }

    /// `typeof`
    pub fn type_of(&self, value: Value) -> JsString {
        let name = if value.is_number() {
            self.names.number
        } else if value.is_undefined() {
            self.names.undefined
        } else if value.is_bool() {
            self.names.boolean
        } else {
            match value.kind() {
                None => self.names.object,
                Some(Kind::String) => self.names.string,
                Some(Kind::Symbol) => self.names.symbol,
                Some(Kind::BigInt) => self.names.bigint,
                Some(kind) => {
                    if value
                        .as_object()
                        .is_some_and(|o| o.has_flag(flag::IS_HTMLDDA))
                    {
                        self.names.undefined
                    } else if kind.is_callable() {
                        self.names.function
                    } else {
                        self.names.object
                    }
                }
            }
        };
        match name.get() {
            crate::symbol::Key::String(s) => s,
            _ => unreachable!("type names are strings"),
        }
    }

    /// `IsArray`
    pub fn is_array(&mut self, value: Value) -> Result<bool> {
        let mut value = value;
        loop {
            match value.as_object() {
                Some(o) if o.kind() == Kind::Array => return Ok(true),
                Some(o) if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) => {
                    match crate::proxy::target(o) {
                        Some(target) => value = target.into(),
                        None => {
                            return self.throw_type(
                                "Cannot perform 'IsArray' on a proxy that has been revoked",
                            );
                        }
                    }
                }
                _ => return Ok(false),
            }
        }
    }

    // --- Comparison -------------------------------------------------------------------

    /// `IsLooselyEqual`
    pub fn loose_equals(&mut self, a: Value, b: Value) -> Result<bool> {
        let (mut a, mut b) = (a, b);
        loop {
            if a.is_number() && b.is_number() {
                return Ok(a.as_number() == b.as_number());
            }
            if a.is_nullish() || b.is_nullish() {
                let nothing = |v: Value| {
                    v.is_nullish() || v.as_object().is_some_and(|o| o.has_flag(flag::IS_HTMLDDA))
                };
                return Ok(nothing(a) && nothing(b));
            }
            let class = |v: Value| match v.kind() {
                _ if v.is_number() => 0,
                _ if v.is_bool() => 1,
                Some(Kind::String) => 2,
                Some(Kind::Symbol) => 3,
                Some(Kind::BigInt) => 4,
                _ => 5,
            };
            match (class(a), class(b)) {
                (x, y) if x == y => return Ok(strict_equals(a, b)),
                (5, _) => a = self.to_primitive(a, Hint::Default)?,
                (_, 5) => b = self.to_primitive(b, Hint::Default)?,
                (1, _) => a = Value::int(a.as_bool() as i32),
                (_, 1) => b = Value::int(b.as_bool() as i32),
                (3, _) | (_, 3) => return Ok(false),
                (4, 0) => {
                    return Ok(bigint::compare_number(a, b.as_number()) == Some(Ordering::Equal));
                }
                (0, 4) => {
                    return Ok(bigint::compare_number(b, a.as_number()) == Some(Ordering::Equal));
                }
                (4, 2) => {
                    return Ok(bigint::parse(self, b.as_string().unwrap())
                        .is_some_and(|b| bigint::equals(a, b)));
                }
                (2, 4) => std::mem::swap(&mut a, &mut b),
                (2, _) => a = string_to_number(a.as_string().unwrap()).into(),
                (_, 2) => b = string_to_number(b.as_string().unwrap()).into(),
                _ => unreachable!("every pair of classes is covered"),
            }
        }
    }

    /// Compares for `<` and the like, converting `a` first. `None` when either
    /// side is NaN.
    pub fn compare(&mut self, a: Value, b: Value) -> Result<Option<Ordering>> {
        if a.is_number() && b.is_number() {
            return Ok(a.as_number().partial_cmp(&b.as_number()));
        }
        if let (Some(a), Some(b)) = (a.as_string(), b.as_string()) {
            return Ok(Some(a.text().order(b.text())));
        }
        if a.is_bigint() && b.is_bigint() {
            return Ok(Some(bigint::compare(a, b)));
        }
        let a = self.to_primitive(a, Hint::Number)?;
        let b = self.to_primitive(b, Hint::Number)?;
        if let (Some(a), Some(b)) = (a.as_string(), b.as_string()) {
            return Ok(Some(a.text().cmp(&b.text())));
        }
        // A string beside a BigInt is parsed as one.
        if let (true, Some(s)) = (a.is_bigint(), b.as_string()) {
            return Ok(bigint::parse(self, s).map(|b| bigint::compare(a, b)));
        }
        if let (Some(s), true) = (a.as_string(), b.is_bigint()) {
            return Ok(bigint::parse(self, s).map(|a| bigint::compare(a, b)));
        }
        let a = self.to_numeric(a)?;
        let b = self.to_numeric(b)?;
        Ok(match (a.is_bigint(), b.is_bigint()) {
            (true, true) => Some(bigint::compare(a, b)),
            (true, false) => bigint::compare_number(a, b.as_number()),
            (false, true) => bigint::compare_number(b, a.as_number()).map(Ordering::reverse),
            (false, false) => a.as_number().partial_cmp(&b.as_number()),
        })
    }

    /// `InstanceofOperator`
    pub fn instance_of(&mut self, value: Value, target: Value) -> Result<bool> {
        if !target.is_object() {
            return self.throw_type("Right-hand side of 'instanceof' is not an object");
        }
        let key = PropertyKey::symbol(self.symbols.has_instance);
        if let Some(method) = self.get_method(target, key)? {
            if crate::builtins::function::is_default_has_instance(method) {
                return self.ordinary_has_instance(target, value);
            }
            return Ok(to_boolean(self.call(method, target, &[value])?));
        }
        if !crate::function::is_callable(target) {
            return self.throw_type("Right-hand side of 'instanceof' is not callable");
        }
        self.ordinary_has_instance(target, value)
    }

    /// `OrdinaryHasInstance`
    pub fn ordinary_has_instance(&mut self, constructor: Value, value: Value) -> Result<bool> {
        let Some(f) = constructor.as_object().filter(|o| o.is_callable()) else {
            return Ok(false);
        };
        if f.kind() == Kind::BoundFunction {
            return self.instance_of(value, crate::function::bound(f).target.into());
        }
        let Some(mut o) = value.as_object() else {
            return Ok(false);
        };
        let Some(proto) = self.get(f, self.names.prototype)?.as_object() else {
            return self.throw_type("Function has non-object prototype in instanceof check");
        };
        while let Some(next) = self.get_prototype_of(o)? {
            if next == proto {
                return Ok(true);
            }
            o = next;
        }
        Ok(false)
    }
}
