//! The `Math` functions and numeric conversions.
//!
//! Everything is computed here rather than by the system C library, so results
//! are the same on every platform. The transcendental functions give the bits
//! V8 gives.

mod convert;
mod fdlibm;
mod pow;
mod pow_tables;
mod sum;

pub use convert::*;
pub use fdlibm::{
    acos, acosh, asin, asinh, atan, atan2, atanh, cbrt, cos, cosh, exp, expm1, log, log1p, log2,
    log10, sin, sinh, tan, tanh,
};
pub use pow::pow;
pub use sum::PreciseSum;

/// Above this magnitude every `f64` is an integer.
const TWO52: f64 = 4503599627370496.0;

/// Rounds towards zero. `f64::trunc` is a C library call on baseline x86-64.
#[inline(always)]
pub fn trunc(x: f64) -> f64 {
    if x.abs() < TWO52 {
        // SAFETY: the value is in range for i64.
        let t = unsafe { x.to_int_unchecked::<i64>() } as f64;
        t.copysign(x)
    } else {
        x
    }
}

#[inline(always)]
pub fn floor(x: f64) -> f64 {
    let t = trunc(x);
    // `t - 1` cannot be zero here, so the sign of -0 is safe.
    if t > x { t - 1.0 } else { t }
}

#[inline(always)]
pub fn ceil(x: f64) -> f64 {
    let t = trunc(x);
    if t < x { (t + 1.0).copysign(x) } else { t }
}

/// `Math.round`: halves go up, and -0.5 rounds to -0.
#[inline(always)]
pub fn round(x: f64) -> f64 {
    let t = floor(x);
    if x - t >= 0.5 {
        (t + 1.0).copysign(x)
    } else {
        t.copysign(x)
    }
}

/// `Math.sign`.
#[inline(always)]
pub fn sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        x
    }
}

/// `x * 2^n`, rounded once.
pub fn scalbn(mut x: f64, mut n: i32) -> f64 {
    const UP: f64 = f64::from_bits(2046 << 52);
    // 2^-969: keeps 53 bits normal until the last step.
    const DOWN: f64 = f64::from_bits(54 << 52);
    if n > 1023 {
        x *= UP;
        n -= 1023;
        if n > 1023 {
            x *= UP;
            n = (n - 1023).min(1023);
        }
    } else if n < -1022 {
        x *= DOWN;
        n += 969;
        if n < -1022 {
            x *= DOWN;
            n = (n + 969).max(-1022);
        }
    }
    x * f64::from_bits(((1023 + n) as u64) << 52)
}

/// `%`: exact, with the sign of the dividend.
pub fn fmod(x: f64, y: f64) -> f64 {
    const LIMIT: f64 = 9007199254740992.0;
    let (ax, ay) = (x.abs(), y.abs());
    if ax < LIMIT && (1.0..LIMIT).contains(&ay) {
        let (ix, iy) = (ax as u64, ay as u64);
        if ix as f64 == ax && iy as f64 == ay {
            return ((ix % iy) as f64).copysign(x);
        }
    }
    if !(ax < f64::INFINITY) || !(ay > 0.0) {
        return f64::NAN;
    }
    if ax < ay {
        return x;
    }
    // Long division on the significands, 11 bits a step.
    let split = |v: f64| {
        let e = (v.to_bits() >> 52) as i32;
        let m = v.to_bits() & ((1 << 52) - 1);
        if e == 0 { (m, 1) } else { (m | 1 << 52, e) }
    };
    let ((mut m, ex), (d, ey)) = (split(ax), split(ay));
    let mut left = ex - ey;
    m %= d;
    while left > 0 && m != 0 {
        let step = left.min(11);
        m = (m << step) % d;
        left -= step;
    }
    if m == 0 {
        return 0f64.copysign(x);
    }
    let shift = (m.leading_zeros() as i32 - 11).min(ey - 1);
    m <<= shift;
    let e = ey - shift;
    let bits = if m >> 52 == 0 {
        m
    } else {
        (m & ((1 << 52) - 1)) | (e as u64) << 52
    };
    f64::from_bits(bits).copysign(x)
}

/// `Math.hypot`, scaled by the largest operand so that nothing overflows
/// early. Matches V8's summation order.
pub fn hypot(values: &[f64]) -> f64 {
    let mut max = 0.0;
    let mut nan = false;
    for v in values {
        let a = v.abs();
        nan |= a.is_nan();
        if a > max {
            max = a;
        }
    }
    if max == f64::INFINITY {
        return max;
    }
    if nan {
        return f64::NAN;
    }
    if max == 0.0 {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut compensation = 0.0;
    for v in values {
        let n = v.abs() / max;
        let summand = n * n - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    sum.sqrt() * max
}

/// `Math.max(a, b)`: NaN wins and `-0 < +0`.
#[inline(always)]
pub fn max(a: f64, b: f64) -> f64 {
    if a > b {
        a
    } else if b > a {
        b
    } else if a == b {
        f64::from_bits(a.to_bits() & b.to_bits())
    } else {
        f64::NAN
    }
}

/// `Math.min(a, b)`: NaN wins and `-0 < +0`.
#[inline(always)]
pub fn min(a: f64, b: f64) -> f64 {
    if a < b {
        a
    } else if b < a {
        b
    } else if a == b {
        f64::from_bits(a.to_bits() | b.to_bits())
    } else {
        f64::NAN
    }
}

#[cfg(test)]
mod tests;
