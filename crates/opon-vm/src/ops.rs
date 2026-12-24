//! Operators on arbitrary values: what the interpreter and compiled code call
//! when their fast paths do not apply.

use crate::bigint;
use crate::convert::Hint;
use crate::runtime::{Result, Runtime};
use crate::string::{JsString, MAX_LENGTH};
use crate::value::Value;
use opon_bytecode::isa::{Op, seen};

/// `Number::remainder`
#[inline]
pub fn remainder(a: f64, b: f64) -> f64 {
    // Doubles that hold integers are by far the most common case.
    if a >= 0.0 && b > 0.0 && a <= 9007199254740992.0 && b <= 9007199254740992.0 {
        let (x, y) = (a as u64, b as u64);
        if x as f64 == a && y as f64 == b && !(x == 0 && a.is_sign_negative()) {
            return (x % y) as f64;
        }
    }
    a % b
}

/// `Number::exponentiate`
#[inline]
pub fn power(a: f64, b: f64) -> f64 {
    if b == 2.0 {
        a * a
    } else {
        opon_num::math::pow(a, b)
    }
}

/// The type feedback for an operand pair.
pub fn feedback(a: Value, b: Value) -> u8 {
    if a.is_int() && b.is_int() {
        seen::INT
    } else if a.is_number() && b.is_number() {
        seen::DOUBLE
    } else if a.is_string() && b.is_string() {
        seen::STRING
    } else {
        seen::OTHER
    }
}

impl Runtime {
    #[inline]
    pub fn concat(&mut self, a: JsString, b: JsString) -> Result {
        if a.len() + b.len() > MAX_LENGTH {
            return self.throw_range("Invalid string length");
        }
        Ok(self.concat_strings(a, b).into())
    }

    /// The `+` operator.
    pub fn add(&mut self, a: Value, b: Value) -> Result {
        if a.is_number() && b.is_number() {
            return Ok(Value::number(a.as_number() + b.as_number()));
        }
        if let (Some(a), Some(b)) = (a.as_string(), b.as_string()) {
            return self.concat(a, b);
        }
        if (a.is_string() && b.is_int() || a.is_int() && b.is_string())
            && let Some(s) = self.concat_short(&[a, b])
        {
            return Ok(s.into());
        }
        if a.is_bigint() && b.is_bigint() {
            return bigint::binary(self, Op::Add, a, b);
        }
        let a = self.to_primitive(a, Hint::Default)?;
        let b = self.to_primitive(b, Hint::Default)?;
        if a.is_string() || b.is_string() {
            let a = self.to_string(a)?;
            let b = self.to_string(b)?;
            return self.concat(a, b);
        }
        self.arithmetic(Op::Add, a, b)
    }

    /// Every binary operator that takes numbers or BigInts.
    pub fn arithmetic(&mut self, op: Op, a: Value, b: Value) -> Result {
        if a.is_bigint() && b.is_bigint() {
            return bigint::binary(self, op, a, b);
        }
        let a = self.to_numeric(a)?;
        let b = self.to_numeric(b)?;
        if a.is_bigint() && b.is_bigint() {
            return bigint::binary(self, op, a, b);
        }
        if a.is_bigint() || b.is_bigint() {
            return self.throw_type("Cannot mix BigInt and other types, use explicit conversions");
        }
        let (x, y) = (a.as_number(), b.as_number());
        let int = crate::convert::double_to_int32;
        Ok(match op {
            Op::Add => Value::number(x + y),
            Op::Sub => Value::number(x - y),
            Op::Mul => Value::number(x * y),
            Op::Div => Value::number(x / y),
            Op::Mod => Value::number(remainder(x, y)),
            Op::Exp => Value::number(power(x, y)),
            Op::BitAnd => Value::int(int(x) & int(y)),
            Op::BitOr => Value::int(int(x) | int(y)),
            Op::BitXor => Value::int(int(x) ^ int(y)),
            Op::Shl => Value::int(int(x).wrapping_shl(int(y) as u32)),
            Op::Shr => Value::int(int(x).wrapping_shr(int(y) as u32)),
            Op::UShr => Value::from((int(x) as u32).wrapping_shr(int(y) as u32)),
            _ => unreachable!("not an arithmetic operator"),
        })
    }

    /// `Neg`, `BitNot`, `Inc` and `Dec`.
    pub fn unary(&mut self, op: Op, a: Value) -> Result {
        let a = self.to_numeric(a)?;
        if a.is_bigint() {
            return bigint::unary(self, op, a);
        }
        let n = a.as_number();
        Ok(match op {
            Op::Neg => Value::number(-n),
            Op::BitNot => Value::int(!crate::convert::double_to_int32(n)),
            Op::Inc => Value::number(n + 1.0),
            Op::Dec => Value::number(n - 1.0),
            _ => unreachable!("not a unary operator"),
        })
    }

    /// `HasProperty(target, ToPropertyKey(key))` for the `in` operator.
    pub fn in_operator(&mut self, key: Value, target: Value) -> Result<bool> {
        let Some(o) = target.as_object() else {
            let key = self.describe(key);
            let what = self.describe(target);
            return self.throw_type(&format!(
                "Cannot use 'in' operator to search for {key} in {what}"
            ));
        };
        let key = self.to_property_key(key)?;
        self.has_property(o, key)
    }

    /// Joins values as a template literal does.
    pub fn concat_values(&mut self, values: &[Value]) -> Result {
        if let Some(s) = self.concat_short(values) {
            return Ok(s.into());
        }
        let mut result = self.empty_string();
        // Two or three pieces are the usual case; ropes make the rest cheap.
        for &value in values {
            let s = self.to_string(value)?;
            result = self.concat(result, s)?.as_string().expect("a string");
        }
        Ok(result.into())
    }
}
