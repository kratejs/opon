//! `BigInt`.

use crate::bigint;
use crate::convert::Hint;
use crate::function::Args;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 5] = {
    use crate::simple::Simple;
    [
        (constructor, Simple::Primitives),
        (as_int_n, Simple::AsIntN),
        (as_uint_n, Simple::AsUintN),
        (to_string, Simple::Primitives),
        (value_of, Simple::Primitives),
    ]
};

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::BigIntPrototype, Intrinsic::ObjectPrototype, 5);
    let which = Intrinsic::BigIntConstructor;
    let ctor = rt.new_builtin_class(which, "BigInt", 1, constructor, proto, 2);
    rt.define_methods(ctor, &[("asIntN", 2, as_int_n), ("asUintN", 2, as_uint_n)]);
    rt.define_methods(
        proto,
        &[
            ("toLocaleString", 0, to_locale_string),
            ("toString", 0, to_string),
            ("valueOf", 0, value_of),
        ],
    );
    rt.define_tag(proto, "BigInt");
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    if args.is_construct() {
        return rt.throw_type("BigInt is not a constructor");
    }
    if args.get(0).is_int() {
        return Ok(bigint::from_i64(rt, args.get(0).as_int() as i64));
    }
    let value = rt.to_primitive(args.get(0), Hint::Number)?;
    if !value.is_number() {
        return rt.to_bigint(value);
    }
    match bigint::from_f64(rt, value.as_number()) {
        Some(result) => Ok(result),
        None => {
            let text = rt.number_to_string(value).to_rust_string();
            rt.throw_range(&format!(
                "The number {text} cannot be converted to a BigInt because it is not an integer"
            ))
        }
    }
}

/// `ThisBigIntValue`
fn this_bigint(rt: &mut Runtime, args: &Args, method: &str) -> Result {
    if args.this.is_bigint() {
        return Ok(args.this);
    }
    if let Some(o) = args.this.as_object() {
        let value = rt.primitive_value(o);
        if value.is_bigint() {
            return Ok(value);
        }
    }
    rt.throw_type(&format!(
        "BigInt.prototype.{method} requires that 'this' be a BigInt"
    ))
}

fn value_of(rt: &mut Runtime, args: &Args) -> Result {
    this_bigint(rt, args, "valueOf")
}

fn to_locale_string(rt: &mut Runtime, args: &Args) -> Result {
    let x = this_bigint(rt, args, "toLocaleString")?;
    #[cfg(feature = "intl")]
    return super::intl::number_to_locale_string(rt, x, args);
    #[cfg(not(feature = "intl"))]
    Ok(bigint::to_string(rt, x, 10)?.into())
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let x = this_bigint(rt, args, "toString")?;
    let radix = args.get(0);
    let radix = if radix.is_undefined() {
        10.0
    } else {
        rt.to_integer(radix)?
    };
    if !(2.0..=36.0).contains(&radix) {
        return rt.throw_range("toString() radix argument must be between 2 and 36");
    }
    Ok(bigint::to_string(rt, x, radix as u32)?.into())
}

fn as_int_n(rt: &mut Runtime, args: &Args) -> Result {
    let bits = rt.to_index(args.get(0))?;
    let value = rt.to_bigint(args.get(1))?;
    bigint::as_int_n(rt, bits, value)
}

fn as_uint_n(rt: &mut Runtime, args: &Args) -> Result {
    let bits = rt.to_index(args.get(0))?;
    let value = rt.to_bigint(args.get(1))?;
    bigint::as_uint_n(rt, bits, value)
}
