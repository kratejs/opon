//! `Math`.
//!
//! These functions sit in hot loops, so each is its own small native function
//! that looks at int32 operands first.

use crate::function::{Args, NativeFn};
use crate::machine::Address;
use crate::native::Builtin;
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_num::math;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 5] = {
    use crate::simple::Simple;
    [
        (max, Simple::PrimitiveArguments),
        (min, Simple::PrimitiveArguments),
        (hypot, Simple::PrimitiveArguments),
        (sign, Simple::PrimitiveArguments),
        (clz32, Simple::PrimitiveArguments),
    ]
};

/// Which function of these compiled code knows.
pub(crate) fn identify(f: NativeFn) -> Option<Builtin> {
    let known: [(NativeFn, Builtin); 12] = [
        (abs, Builtin::Abs),
        (floor, Builtin::Floor),
        (ceil, Builtin::Ceil),
        (trunc, Builtin::Trunc),
        (sqrt, Builtin::Sqrt),
        (
            round,
            Builtin::Unary(Address::of1(crate::native::round), "round"),
        ),
        (max, Builtin::Max),
        (min, Builtin::Min),
        (imul, Builtin::Imul),
        (
            pow,
            Builtin::Binary(Address::of2(crate::native::power), "pow"),
        ),
        (
            atan2,
            Builtin::Binary(Address::of2(crate::native::atan2), "atan2"),
        ),
        (random, Builtin::Random),
    ];
    let found = known
        .into_iter()
        .find(|k| std::ptr::fn_addr_eq(f, k.0))
        .map(|k| k.1);
    found.or_else(|| identify_unary(f))
}

pub(crate) fn init(rt: &mut Runtime) {
    let o = rt.new_object();
    rt.expect_properties(o, 50);
    use std::f64::consts as c;
    for (name, value) in [
        ("E", c::E),
        ("LN10", c::LN_10),
        ("LN2", c::LN_2),
        ("LOG10E", c::LOG10_E),
        ("LOG2E", c::LOG2_E),
        ("PI", c::PI),
        ("SQRT1_2", c::FRAC_1_SQRT_2),
        ("SQRT2", c::SQRT_2),
    ] {
        rt.define_constant(o, name, Value::double(value));
    }
    rt.define_methods(
        o,
        &[
            ("abs", 1, abs),
            ("acos", 1, acos),
            ("acosh", 1, acosh),
            ("asin", 1, asin),
            ("asinh", 1, asinh),
            ("atan", 1, atan),
            ("atanh", 1, atanh),
            ("atan2", 2, atan2),
            ("cbrt", 1, cbrt),
            ("ceil", 1, ceil),
            ("clz32", 1, clz32),
            ("cos", 1, cos),
            ("cosh", 1, cosh),
            ("exp", 1, exp),
            ("expm1", 1, expm1),
            ("floor", 1, floor),
            ("fround", 1, fround),
            ("f16round", 1, f16round),
            ("hypot", 2, hypot),
            ("imul", 2, imul),
            ("log", 1, log),
            ("log1p", 1, log1p),
            ("log10", 1, log10),
            ("log2", 1, log2),
            ("max", 2, max),
            ("min", 2, min),
            ("pow", 2, pow),
            ("random", 0, random),
            ("round", 1, round),
            ("sign", 1, sign),
            ("sin", 1, sin),
            ("sinh", 1, sinh),
            ("sqrt", 1, sqrt),
            ("sumPrecise", 1, sum_precise),
            ("tan", 1, tan),
            ("tanh", 1, tanh),
            ("trunc", 1, trunc),
        ],
    );
    rt.define_tag(o, "Math");
    rt.realm.set(crate::realm::Intrinsic::Math, o);
}

/// Functions of one number with nothing to gain from an int32 operand.
macro_rules! unary {
    ($($name:ident = $f:expr;)*) => {
        $(fn $name(rt: &mut Runtime, args: &Args) -> Result {
            let x = rt.to_number(args.get(0))?;
            Ok(Value::number($f(x)))
        })*
        /// The same as functions that compiled code can call.
        mod direct {
            use super::math;
            use crate::machine::machine;
            $(#[machine]
            pub fn $name(x: f64) -> f64 {
                $f(x)
            })*
        }
        fn identify_unary(f: NativeFn) -> Option<Builtin> {
            $(if std::ptr::fn_addr_eq(f, $name as NativeFn) {
                return Some(Builtin::Unary(Address::of1(direct::$name), stringify!($name)));
            })*
            None
        }
    };
}
unary! {
    acos = math::acos; acosh = math::acosh; asin = math::asin; asinh = math::asinh;
    atan = math::atan; atanh = math::atanh; cbrt = math::cbrt; cos = math::cos;
    cosh = math::cosh; exp = math::exp; expm1 = math::expm1; fround = math::fround;
    f16round = math::f16round; log = math::log; log1p = math::log1p; log10 = math::log10;
    log2 = math::log2; sin = math::sin; sinh = math::sinh; sqrt = f64::sqrt;
    tan = math::tan; tanh = math::tanh;
}

/// Functions that leave integers alone.
macro_rules! rounding {
    ($($name:ident = $f:expr;)*) => {
        $(fn $name(rt: &mut Runtime, args: &Args) -> Result {
            let x = args.get(0);
            if x.is_int() {
                return Ok(x);
            }
            let x = rt.to_number(x)?;
            Ok(Value::number($f(x)))
        })*
    };
}
rounding! {
    ceil = math::ceil; floor = math::floor; round = math::round; trunc = math::trunc;
}

fn abs(rt: &mut Runtime, args: &Args) -> Result {
    let x = args.get(0);
    if x.is_int()
        && let Some(n) = x.as_int().checked_abs()
    {
        return Ok(Value::int(n));
    }
    let x = rt.to_number(x)?;
    Ok(Value::number(x.abs()))
}

fn sign(rt: &mut Runtime, args: &Args) -> Result {
    let x = args.get(0);
    if x.is_int() {
        return Ok(Value::int(x.as_int().signum()));
    }
    let x = rt.to_number(x)?;
    Ok(Value::number(math::sign(x)))
}

fn atan2(rt: &mut Runtime, args: &Args) -> Result {
    let y = rt.to_number(args.get(0))?;
    let x = rt.to_number(args.get(1))?;
    Ok(Value::number(math::atan2(y, x)))
}

fn pow(rt: &mut Runtime, args: &Args) -> Result {
    let base = rt.to_number(args.get(0))?;
    let exponent = rt.to_number(args.get(1))?;
    Ok(Value::number(crate::ops::power(base, exponent)))
}

fn imul(rt: &mut Runtime, args: &Args) -> Result {
    let a = rt.to_int32(args.get(0))?;
    let b = rt.to_int32(args.get(1))?;
    Ok(Value::int(a.wrapping_mul(b)))
}

fn clz32(rt: &mut Runtime, args: &Args) -> Result {
    let x = rt.to_uint32(args.get(0))?;
    Ok(Value::int(x.leading_zeros() as i32))
}

fn max(rt: &mut Runtime, args: &Args) -> Result {
    if let [a, b] = args.list
        && a.is_int()
        && b.is_int()
    {
        return Ok(Value::int(a.as_int().max(b.as_int())));
    }
    let mut result = f64::NEG_INFINITY;
    for &value in args.list {
        // Every operand is converted, even after a NaN.
        result = math::max(result, rt.to_number(value)?);
    }
    Ok(Value::number(result))
}

fn min(rt: &mut Runtime, args: &Args) -> Result {
    if let [a, b] = args.list
        && a.is_int()
        && b.is_int()
    {
        return Ok(Value::int(a.as_int().min(b.as_int())));
    }
    let mut result = f64::INFINITY;
    for &value in args.list {
        result = math::min(result, rt.to_number(value)?);
    }
    Ok(Value::number(result))
}

fn hypot(rt: &mut Runtime, args: &Args) -> Result {
    let mut small = [0.0; 4];
    if let Some(out) = small.get_mut(..args.len()) {
        for (slot, &value) in out.iter_mut().zip(args.list) {
            *slot = rt.to_number(value)?;
        }
        return Ok(Value::number(math::hypot(out)));
    }
    let mut numbers = Vec::with_capacity(args.len());
    for &value in args.list {
        numbers.push(rt.to_number(value)?);
    }
    Ok(Value::number(math::hypot(&numbers)))
}

fn sum_precise(rt: &mut Runtime, args: &Args) -> Result {
    let items = args.get(0);
    if items.is_nullish() {
        let what = rt.describe(items);
        return rt.throw_type(&format!("{what} is not iterable"));
    }
    let mut sum = math::PreciseSum::new();
    rt.iterate(items, |rt, value| {
        if !value.is_number() {
            let what = rt.describe(value);
            return rt.throw_type(&format!("{what} is not a number"));
        }
        sum.add(value.as_number());
        Ok(())
    })?;
    Ok(Value::number(sum.finish()))
}

/// xorshift128+, the generator every engine uses.
pub struct Random([u64; 2]);

impl Random {
    pub fn new() -> Random {
        use std::hash::{BuildHasher, Hasher};
        // The standard library's hash keys are the randomness at hand.
        let keys = std::collections::hash_map::RandomState::new();
        let word = |n: u64| {
            let mut hasher = keys.build_hasher();
            hasher.write_u64(n);
            hasher.finish()
        };
        // All zeros is the one state to avoid.
        Random([word(0) | 1, word(1)])
    }

    /// Uniform in `0.0..1.0`, with 53 random bits.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        let [mut a, b] = self.0;
        a ^= a << 23;
        a ^= a >> 17 ^ b ^ b >> 26;
        self.0 = [b, a];
        (a.wrapping_add(b) >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

impl Default for Random {
    fn default() -> Self {
        Random::new()
    }
}

fn random(rt: &mut Runtime, _: &Args) -> Result {
    Ok(Value::double(rt.realm.random.next_f64()))
}
