//! `Number`.

use crate::bigint;
use crate::function::Args;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::value::Value;
use opon_num::format::LongBuffer;

const MAX_SAFE: f64 = 9007199254740991.0;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 10] = {
    use crate::simple::Simple;
    [
        (constructor, Simple::Primitives),
        (to_exponential, Simple::Primitives),
        (to_fixed, Simple::Primitives),
        (to_precision, Simple::Primitives),
        (to_string, Simple::Primitives),
        (value_of, Simple::Primitives),
        (is_finite, Simple::Any),
        (is_integer, Simple::Any),
        (is_nan, Simple::Any),
        (is_safe_integer, Simple::Any),
    ]
};

pub(crate) fn init(rt: &mut Runtime) {
    // The prototype is itself a Number object.
    let object_proto = rt.intrinsic(Intrinsic::ObjectPrototype);
    let proto = rt.new_wrapper(Value::ZERO, object_proto);
    rt.set_prototype_intrinsic(Intrinsic::NumberPrototype, proto, 7);
    let which = Intrinsic::NumberConstructor;
    let ctor = rt.new_builtin_class(which, "Number", 1, constructor, proto, 14);
    for (name, value) in [
        ("EPSILON", f64::EPSILON),
        ("MAX_SAFE_INTEGER", MAX_SAFE),
        ("MAX_VALUE", f64::MAX),
        ("MIN_SAFE_INTEGER", -MAX_SAFE),
        ("MIN_VALUE", 5e-324),
        ("NaN", f64::NAN),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("POSITIVE_INFINITY", f64::INFINITY),
    ] {
        rt.define_constant(ctor, name, Value::number(value));
    }
    rt.define_methods(
        ctor,
        &[
            ("isFinite", 1, is_finite),
            ("isInteger", 1, is_integer),
            ("isNaN", 1, is_nan),
            ("isSafeInteger", 1, is_safe_integer),
        ],
    );
    // These are the global functions themselves.
    for (name, which) in [
        ("parseFloat", Intrinsic::ParseFloat),
        ("parseInt", Intrinsic::ParseInt),
    ] {
        let f = rt.intrinsic(which);
        rt.define_builtin(ctor, name, f.into(), attr::HIDDEN);
    }
    rt.define_methods(
        proto,
        &[
            ("toExponential", 1, to_exponential),
            ("toFixed", 1, to_fixed),
            ("toLocaleString", 0, to_locale_string),
            ("toPrecision", 1, to_precision),
            ("toString", 1, to_string),
            ("valueOf", 0, value_of),
        ],
    );
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    let value = if args.is_empty() {
        Value::ZERO
    } else {
        let value = rt.to_numeric(args.get(0))?;
        if value.is_bigint() {
            Value::number(bigint::int(value).to_f64())
        } else {
            value
        }
    };
    if !args.is_construct() {
        return Ok(value);
    }
    let proto = rt.prototype_for(args.new_target, Intrinsic::NumberPrototype)?;
    Ok(rt.new_wrapper(value, proto).into())
}

/// `ThisNumberValue`
#[inline]
fn this_number(rt: &mut Runtime, args: &Args, method: &str) -> Result {
    if args.this.is_number() {
        return Ok(args.this);
    }
    if let Some(o) = args.this.as_object() {
        let value = rt.primitive_value(o);
        if value.is_number() {
            return Ok(value);
        }
    }
    rt.throw_type(&format!(
        "Number.prototype.{method} requires that 'this' be a Number"
    ))
}

fn value_of(rt: &mut Runtime, args: &Args) -> Result {
    this_number(rt, args, "valueOf")
}

fn to_locale_string(rt: &mut Runtime, args: &Args) -> Result {
    let x = this_number(rt, args, "toLocaleString")?;
    #[cfg(feature = "intl")]
    return super::intl::number_to_locale_string(rt, x, args);
    #[cfg(not(feature = "intl"))]
    Ok(rt.number_to_string(x).into())
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let x = this_number(rt, args, "toString")?;
    let radix = args.get(0);
    let radix = if radix.is_undefined() {
        10.0
    } else {
        rt.to_integer(radix)?
    };
    if !(2.0..=36.0).contains(&radix) {
        return rt.throw_range("toString() radix argument must be between 2 and 36");
    }
    let radix = radix as u32;
    if radix == 10 {
        return Ok(rt.number_to_string(x).into());
    }
    if let Some(n) = x.as_index() {
        return Ok(small_radix(rt, n, radix));
    }
    let mut buffer = LongBuffer::new();
    let text = buffer.radix(x.as_number(), radix);
    Ok(rt.new_latin1(text.as_bytes()).into())
}

fn small_radix(rt: &mut Runtime, mut n: u32, radix: u32) -> Value {
    let mut digits = [0u8; 32];
    let mut at = digits.len();
    let shift = radix.trailing_zeros();
    loop {
        at -= 1;
        // Shifting is several times as quick as dividing.
        let (rest, digit) = if radix.is_power_of_two() {
            (n >> shift, n & (radix - 1))
        } else {
            (n / radix, n % radix)
        };
        digits[at] = b"0123456789abcdefghijklmnopqrstuvwxyz"[digit as usize];
        n = rest;
        if n == 0 {
            return rt.new_latin1(&digits[at..]).into();
        }
    }
}

fn to_fixed(rt: &mut Runtime, args: &Args) -> Result {
    let x = this_number(rt, args, "toFixed")?;
    let digits = rt.to_integer(args.get(0))?;
    if !(0.0..=100.0).contains(&digits) {
        return rt.throw_range("toFixed() digits argument must be between 0 and 100");
    }
    let n = x.as_number();
    if n.is_nan() || n.abs() >= 1e21 {
        return Ok(rt.number_to_string(x).into());
    }
    let mut buffer = LongBuffer::new();
    let text = buffer.fixed(n, digits as u32);
    Ok(rt.new_latin1(text.as_bytes()).into())
}

fn to_exponential(rt: &mut Runtime, args: &Args) -> Result {
    let x = this_number(rt, args, "toExponential")?;
    let digits = rt.to_integer(args.get(0))?;
    let n = x.as_number();
    if !n.is_finite() {
        return Ok(rt.number_to_string(x).into());
    }
    if !(0.0..=100.0).contains(&digits) {
        return rt.throw_range("toExponential() argument must be between 0 and 100");
    }
    let digits = (!args.get(0).is_undefined()).then_some(digits as u32);
    let mut buffer = LongBuffer::new();
    let text = buffer.exponential(n, digits);
    Ok(rt.new_latin1(text.as_bytes()).into())
}

fn to_precision(rt: &mut Runtime, args: &Args) -> Result {
    let x = this_number(rt, args, "toPrecision")?;
    if args.get(0).is_undefined() {
        return Ok(rt.number_to_string(x).into());
    }
    let precision = rt.to_integer(args.get(0))?;
    let n = x.as_number();
    if !n.is_finite() {
        return Ok(rt.number_to_string(x).into());
    }
    if !(1.0..=100.0).contains(&precision) {
        return rt.throw_range("toPrecision() argument must be between 1 and 100");
    }
    let mut buffer = LongBuffer::new();
    let text = buffer.precision(n, precision as u32);
    Ok(rt.new_latin1(text.as_bytes()).into())
}

fn is_finite(_: &mut Runtime, args: &Args) -> Result {
    let x = args.get(0);
    Ok((x.is_number() && x.as_number().is_finite()).into())
}

fn is_nan(_: &mut Runtime, args: &Args) -> Result {
    let x = args.get(0);
    Ok((x.is_number() && x.as_number().is_nan()).into())
}

fn is_integer(_: &mut Runtime, args: &Args) -> Result {
    let x = args.get(0);
    Ok((x.is_int() || x.is_number() && is_integral(x.as_number())).into())
}

fn is_safe_integer(_: &mut Runtime, args: &Args) -> Result {
    let x = args.get(0);
    let safe = |n: f64| is_integral(n) && n.abs() <= MAX_SAFE;
    Ok((x.is_int() || x.is_number() && safe(x.as_number())).into())
}

fn is_integral(n: f64) -> bool {
    n.is_finite() && opon_num::math::trunc(n) == n
}
