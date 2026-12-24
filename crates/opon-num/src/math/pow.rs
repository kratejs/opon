//! `Math.pow` and `**`.
//!
//! V8 calls the C library here, and glibc's `pow` is the algorithm of Arm
//! Optimized Routines (`math/pow.c`, Copyright (c) 2018-2023 Arm Limited, MIT
//! OR Apache-2.0 WITH LLVM-exception) with an error below 0.52 ULP. This is
//! that algorithm with its fused multiply-adds in the places where glibc's
//! x86-64 FMA build has them, so results are the same bits. Machines without
//! an FMA instruction compute the same fused results in software.

// Which of the two implementations of `Fma` is in use depends on the target.
#![allow(dead_code)]

use super::pow_tables::{EXP_TABLE, LOG_TABLE};

/// A correctly rounded `a * b + c`.
trait Fma: Copy {
    fn fma(self, a: f64, b: f64, c: f64) -> f64;
}

/// Only used where the instruction is known to exist; elsewhere `mul_add`
/// would call the C library.
#[derive(Clone, Copy)]
struct Hardware;

impl Fma for Hardware {
    #[inline(always)]
    fn fma(self, a: f64, b: f64, c: f64) -> f64 {
        a.mul_add(b, c)
    }
}

#[derive(Clone, Copy)]
struct Software;

impl Fma for Software {
    #[inline]
    fn fma(self, a: f64, b: f64, c: f64) -> f64 {
        soft_fma(a, b, c)
    }
}

const LN2_HI: f64 = f64::from_bits(0x3FE6_2E42_FEFA_3800);
const LN2_LO: f64 = f64::from_bits(0x3D2E_F357_93C7_6730);
const A0: f64 = -0.5;
const A1: f64 = f64::from_bits(0xBFE5_5555_5555_5560);
const A2: f64 = f64::from_bits(0x3FE0_0000_0000_0006);
const A3: f64 = f64::from_bits(0x3FE9_9999_9959_554E);
const A4: f64 = f64::from_bits(0xBFE5_5555_5529_A47A);
const A5: f64 = f64::from_bits(0xBFF2_495B_9B48_45E9);
const A6: f64 = f64::from_bits(0x3FF0_002B_8B26_3FC3);

const INV_LN2_N: f64 = f64::from_bits(0x3FF7_1547_652B_82FE) * 128.0;
const NEG_LN2_HI_N: f64 = f64::from_bits(0xBF76_2E42_FEFA_0000);
const NEG_LN2_LO_N: f64 = f64::from_bits(0xBD0C_F79A_BC9E_3B3A);
const SHIFT: f64 = 6755399441055744.0;
const C2: f64 = f64::from_bits(0x3FDF_FFFF_FFFF_FDBD);
const C3: f64 = f64::from_bits(0x3FC5_5555_5555_543C);
const C4: f64 = f64::from_bits(0x3FA5_5555_CF17_2B91);
const C5: f64 = f64::from_bits(0x3F81_1111_67A4_D017);

/// `x ** y` for JavaScript: like C's `pow`, but NaN for `1 ** NaN` and for
/// `(±1) ** ±Infinity`.
#[inline]
pub fn pow(x: f64, y: f64) -> f64 {
    // V8's compilers strength-reduce these two, so its builtin does too.
    if y == 2.0 {
        return x * x;
    }
    if y == 0.5 {
        // `+ 0.0` turns -0 into +0.
        return if x.is_infinite() {
            f64::INFINITY
        } else {
            (x + 0.0).sqrt()
        };
    }
    pow_general(x, y)
}

#[cfg(any(
    target_arch = "aarch64",
    all(target_arch = "x86_64", target_feature = "fma")
))]
fn pow_general(x: f64, y: f64) -> f64 {
    pow_with(Hardware, x, y)
}

#[cfg(all(target_arch = "x86_64", not(target_feature = "fma")))]
fn pow_general(x: f64, y: f64) -> f64 {
    #[target_feature(enable = "fma")]
    fn hardware(x: f64, y: f64) -> f64 {
        pow_with(Hardware, x, y)
    }
    if std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: the feature was just detected.
        unsafe { hardware(x, y) }
    } else {
        pow_with(Software, x, y)
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn pow_general(x: f64, y: f64) -> f64 {
    pow_with(Software, x, y)
}

#[inline(always)]
fn top12(x: f64) -> u32 {
    (x.to_bits() >> 52) as u32
}

#[derive(PartialEq)]
enum Integer {
    No,
    Odd,
    Even,
}

/// Whether the finite non-zero number with bits `iy` is an integer.
fn integer_kind(iy: u64) -> Integer {
    let e = (iy >> 52 & 0x7FF) as i32;
    if e < 0x3FF {
        return Integer::No;
    }
    if e > 0x3FF + 52 {
        return Integer::Even;
    }
    let unit = 1u64 << (0x3FF + 52 - e);
    if iy & (unit - 1) != 0 {
        Integer::No
    } else if iy & unit != 0 {
        Integer::Odd
    } else {
        Integer::Even
    }
}

/// Every case where an operand is zero, infinite, NaN, subnormal, negative or
/// `y` is extreme. `Err` means: continue with these bits of |x| and this sign.
#[cold]
fn special(x: f64, y: f64) -> Result<f64, (u64, bool)> {
    if y == 0.0 {
        return Ok(1.0);
    }
    if x.is_nan() || y.is_nan() {
        return Ok(f64::NAN);
    }
    if y.is_infinite() {
        let ax = x.abs();
        return Ok(if ax == 1.0 {
            f64::NAN
        } else if (ax > 1.0) == (y > 0.0) {
            f64::INFINITY
        } else {
            0.0
        });
    }
    let iy = y.to_bits();
    if x == 0.0 || x.is_infinite() {
        let magnitude = if (x == 0.0) == (y > 0.0) {
            0.0
        } else {
            f64::INFINITY
        };
        let negative = x.is_sign_negative() && integer_kind(iy) == Integer::Odd;
        return Ok(if negative { -magnitude } else { magnitude });
    }
    let mut negative = false;
    if x < 0.0 {
        match integer_kind(iy) {
            Integer::No => return Ok(f64::NAN),
            Integer::Odd => negative = true,
            Integer::Even => {}
        }
    }
    let ax = x.abs();
    let ey = top12(y) & 0x7FF;
    if !(0x3BE..0x43E).contains(&ey) {
        // `negative` is false here because y is not odd.
        if ax == 1.0 {
            return Ok(1.0);
        }
        if ey < 0x3BE {
            return Ok(if ax > 1.0 { 1.0 + y } else { 1.0 - y });
        }
        return Ok(if (ax > 1.0) == (y > 0.0) {
            f64::INFINITY
        } else {
            0.0
        });
    }
    let mut ix = ax.to_bits();
    if ix >> 52 == 0 {
        // Normalise a subnormal, letting the exponent go negative.
        ix = (ax * 4503599627370496.0).to_bits().wrapping_sub(52 << 52);
    }
    Err((ix, negative))
}

#[inline(always)]
fn pow_with<F: Fma>(m: F, x: f64, y: f64) -> f64 {
    let mut ix = x.to_bits();
    let mut negative = false;
    if top12(x).wrapping_sub(1) >= 0x7FE || (top12(y) & 0x7FF).wrapping_sub(0x3BE) >= 0x80 {
        match special(x, y) {
            Ok(result) => return result,
            Err((bits, sign)) => {
                ix = bits;
                negative = sign;
            }
        }
    }

    // log(x) as hi + lo.
    let tmp = ix.wrapping_sub(0x3FE6_9555_0000_0000);
    let [invc, logc, logctail] = LOG_TABLE[(tmp >> 45) as usize % 128].map(f64::from_bits);
    let k = (tmp as i64 >> 52) as i32 as f64;
    let z = f64::from_bits(ix.wrapping_sub(tmp & 0xFFF0_0000_0000_0000));
    let r = m.fma(z, invc, -1.0);
    let t1 = m.fma(k, LN2_HI, logc);
    let t2 = t1 + r;
    let lo1 = m.fma(k, LN2_LO, logctail);
    let lo2 = t1 - t2 + r;
    let ar = A0 * r;
    let ar2 = r * ar;
    let ar3 = r * ar2;
    let hi = t2 + ar2;
    let lo3 = m.fma(ar, r, -ar2);
    let lo4 = t2 - hi + ar2;
    let p = m.fma(r, A6, A5);
    let p = m.fma(p, ar2, m.fma(r, A4, A3));
    let p = m.fma(p, ar2, m.fma(r, A2, A1));
    let lo = m.fma(ar3, p, lo1 + lo2 + lo3 + lo4);
    let log = hi + lo;
    let tail = hi - log + lo;

    let ehi = y * log;
    let elo = m.fma(y, tail, m.fma(y, log, -ehi));

    // exp(ehi + elo).
    let mut top = top12(ehi) & 0x7FF;
    if top.wrapping_sub(0x3C9) >= 0x3F {
        if top < 0x3C9 {
            let one = 1.0 + ehi;
            return if negative { -one } else { one };
        }
        if top >= 0x409 {
            let v = if ehi < 0.0 { 0.0 } else { f64::INFINITY };
            return if negative { -v } else { v };
        }
        // Large: the scale factor below may leave the exponent range.
        top = 0;
    }
    let kd = m.fma(INV_LN2_N, ehi, SHIFT);
    let ki = kd.to_bits();
    let kd = kd - SHIFT;
    let r = m.fma(kd, NEG_LN2_HI_N, ehi);
    let r = m.fma(kd, NEG_LN2_LO_N, r);
    let r = r + elo;
    let [t, sbits] = EXP_TABLE[(ki % 128) as usize];
    let sign = if negative { 0x800 << 7 } else { 0 };
    let sbits = sbits.wrapping_add(ki.wrapping_add(sign) << 45);
    let r2 = r * r;
    let a = m.fma(m.fma(r, C3, C2), r2, f64::from_bits(t) + r);
    let tmp = m.fma(m.fma(r, C5, C4), r2 * r2, a);
    if top == 0 {
        return exp_extreme(m, tmp, sbits, ki);
    }
    let scale = f64::from_bits(sbits);
    m.fma(scale, tmp, scale)
}

/// `scale * (1 + tmp)` where the exponent of `scale` has wrapped around.
#[inline(always)]
fn exp_extreme<F: Fma>(m: F, tmp: f64, sbits: u64, ki: u64) -> f64 {
    if ki & 0x8000_0000 == 0 {
        let scale = f64::from_bits(sbits.wrapping_sub(1009 << 52));
        return m.fma(scale, tmp, scale) * f64::from_bits((1023 + 1009) << 52);
    }
    let sbits = sbits.wrapping_add(1022 << 52);
    let scale = f64::from_bits(sbits);
    let product = scale * tmp;
    let mut y = scale + product;
    if y.abs() < 1.0 {
        // Round once, at the precision the subnormal result will have.
        let one = if y < 0.0 { -1.0 } else { 1.0 };
        let lo = scale - y + product;
        let hi = one + y;
        let lo = one - hi + y + lo;
        y = (hi + lo) - one;
        if y == 0.0 {
            y = f64::from_bits(sbits & (1 << 63));
        }
    }
    y * f64::MIN_POSITIVE
}

/// Integer implementation of a fused multiply-add, correct for all inputs.
pub(crate) fn soft_fma(a: f64, b: f64, c: f64) -> f64 {
    const FRACTION: u64 = (1 << 52) - 1;
    if !a.is_finite() || !b.is_finite() || !c.is_finite() || a == 0.0 || b == 0.0 {
        return a * b + c;
    }
    if c == 0.0 && (a * b).abs() >= 1e-290 {
        return a * b;
    }
    // |x| = m * 2^e with an exact integer m.
    fn split(x: f64) -> (u64, i32) {
        let e = (x.to_bits() >> 52 & 0x7FF) as i32;
        let m = x.to_bits() & FRACTION;
        if e == 0 {
            (m, -1074)
        } else {
            (m | 1 << 52, e - 1075)
        }
    }
    let ((ma, ea), (mb, eb), (mc, ec)) = (split(a), split(b), split(c));
    let product_negative = a.is_sign_negative() != b.is_sign_negative();
    // Both terms get their top bit at 125, so that one alignment shift with a
    // sticky bit loses nothing that rounding could notice.
    let normalize = |m: u128, e: i32| {
        if m == 0 {
            return (0, i32::MIN / 2);
        }
        let shift = m.leading_zeros() as i32 - 2;
        (m << shift, e - shift)
    };
    let (mut p, mut ep) = normalize(ma as u128 * mb as u128, ea + eb);
    let (mut q, mut eq) = normalize(mc as u128, ec);
    let (mut np, mut nq) = (product_negative, c.is_sign_negative());
    if (eq, q) > (ep, p) {
        std::mem::swap(&mut p, &mut q);
        std::mem::swap(&mut ep, &mut eq);
        std::mem::swap(&mut np, &mut nq);
    }
    let distance = (ep as i64 - eq as i64).min(127) as u32;
    if distance > 0 {
        let lost = q & ((1u128 << distance) - 1) != 0;
        q = q >> distance | lost as u128;
    }
    let mut sum = if np == nq { p + q } else { p - q };
    if sum == 0 {
        return 0.0;
    }
    let shift = sum.leading_zeros() as i32;
    sum <<= shift;
    let e = ep - shift;
    // `sum` has 128 significant bits; the value is sum * 2^e.
    let exponent = e + 127;
    let drop = if exponent < -1022 {
        75 + (-1022 - exponent)
    } else {
        75
    };
    let magnitude = if drop > 128 {
        0
    } else {
        let (kept, rest, half) = if drop == 128 {
            (0, sum, 1u128 << 127)
        } else {
            (
                (sum >> drop) as u64,
                sum & ((1u128 << drop) - 1),
                1u128 << (drop - 1),
            )
        };
        let up = rest > half || (rest == half && kept & 1 == 1);
        // Adding the fraction lets a carry bump the exponent by itself.
        let biased = if exponent < -1022 {
            0
        } else {
            (exponent + 1022) as u64
        };
        if exponent > 1023 {
            return if np { f64::NEG_INFINITY } else { f64::INFINITY };
        }
        (biased << 52) + kept + up as u64
    };
    f64::from_bits(magnitude | (np as u64) << 63)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_fma_is_exact() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        #[cfg(target_arch = "x86_64")]
        if !std::arch::is_x86_feature_detected!("fma") {
            return;
        }
        #[cfg_attr(target_arch = "x86_64", target_feature(enable = "fma"))]
        fn hard(a: f64, b: f64, c: f64) -> f64 {
            a.mul_add(b, c)
        }
        for i in 0..2_000_000u32 {
            let (mut a, mut b, mut c) = (
                f64::from_bits(next()),
                f64::from_bits(next()),
                f64::from_bits(next()),
            );
            if i % 4 != 0 {
                // Exponents close enough for the terms to interact.
                let around = |x: f64, e: u64| {
                    f64::from_bits(x.to_bits() & !(0x7FF << 52) | (1023 - 20 + e % 40) << 52)
                };
                a = around(a, next());
                b = around(b, next());
                c = if i % 4 == 1 {
                    -(a * b)
                } else {
                    around(c, next())
                };
            }
            #[allow(unused_unsafe)]
            // SAFETY: the feature was checked above.
            let expected = unsafe { hard(a, b, c) };
            let got = soft_fma(a, b, c);
            assert!(
                expected.to_bits() == got.to_bits() || expected.is_nan() && got.is_nan(),
                "{a:e} {b:e} {c:e}: {expected:e} {got:e}"
            );
        }
    }

    #[test]
    fn software_path_matches_hardware_path() {
        for i in 1..200_000u32 {
            let x = i as f64 * 0.01731;
            let y = (i % 977) as f64 * 0.37 - 180.0;
            let (a, b) = (pow_general(x, y), pow_with(Software, x, y));
            assert_eq!(a.to_bits(), b.to_bits(), "{x} ** {y}");
        }
    }

    #[test]
    fn special_cases() {
        const INF: f64 = f64::INFINITY;
        assert!(pow(1.0, INF).is_nan() && pow(-1.0, -INF).is_nan() && pow(1.0, f64::NAN).is_nan());
        assert_eq!(pow(f64::NAN, 0.0), 1.0);
        assert_eq!(pow(-8.0, 3.0), -512.0);
        assert!(pow(-8.0, 1.0 / 3.0).is_nan());
        assert_eq!(pow(-0.0, 0.5).to_bits(), 0);
        assert_eq!(pow(-INF, 0.5), INF);
        assert_eq!(pow(-0.0, -3.0), -INF);
        assert_eq!(pow(-0.0, -2.5), INF);
        assert_eq!(pow(-INF, -3.0).to_bits(), (-0.0f64).to_bits());
        assert_eq!(pow(2.0, -1074.0), 5e-324);
        assert_eq!(pow(2.0, 1024.0), INF);
        assert_eq!(pow(10.0, 308.0), 1e308);
    }
}
