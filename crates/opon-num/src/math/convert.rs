//! Conversions between number types: `ToInt32` and friends, `f32`, `f16`.

/// `ToInt32`: the integer part modulo 2^32.
#[inline(always)]
pub fn to_int32(x: f64) -> i32 {
    // The float-to-int instruction answers for almost every input.
    if x.abs() < 9.2e18 {
        // SAFETY: the value is in range for i64.
        (unsafe { x.to_int_unchecked::<i64>() }) as i32
    } else {
        to_int64_wide(x) as i32
    }
}

/// `ToUint32`.
#[inline(always)]
pub fn to_uint32(x: f64) -> u32 {
    to_int32(x) as u32
}

/// `ToInt16`.
#[inline(always)]
pub fn to_int16(x: f64) -> i16 {
    to_int32(x) as i16
}

/// `ToUint16`.
#[inline(always)]
pub fn to_uint16(x: f64) -> u16 {
    to_int32(x) as u16
}

/// `ToInt8`.
#[inline(always)]
pub fn to_int8(x: f64) -> i8 {
    to_int32(x) as i8
}

/// `ToUint8`.
#[inline(always)]
pub fn to_uint8(x: f64) -> u8 {
    to_int32(x) as u8
}

/// The integer part modulo 2^64, for any double.
#[inline]
pub fn to_int64(x: f64) -> i64 {
    if x.abs() < 9.2e18 {
        // SAFETY: the value is in range for i64.
        unsafe { x.to_int_unchecked::<i64>() }
    } else {
        to_int64_wide(x)
    }
}

/// The case |x| >= 2^62, where the significand only needs shifting left.
#[cold]
fn to_int64_wide(x: f64) -> i64 {
    let shift = (x.to_bits() >> 52 & 0x7FF) as i32 - 1075;
    // NaN and infinity have the largest shift.
    if shift >= 64 {
        return 0;
    }
    let m = (x.to_bits() & ((1 << 52) - 1) | 1 << 52) << shift;
    if x < 0.0 {
        m.wrapping_neg() as i64
    } else {
        m as i64
    }
}

/// `ToUint8Clamp`: saturates, and rounds halves to even.
#[inline(always)]
pub fn to_uint8_clamp(x: f64) -> u8 {
    if !(x > 0.0) {
        return 0;
    }
    if x >= 255.0 {
        return 255;
    }
    // Adding 2^52 rounds in the default mode, half to even.
    (x + 4503599627370496.0).to_bits() as u8
}

/// `Math.clz32` of an already converted operand.
#[inline(always)]
pub fn clz32(x: u32) -> u32 {
    x.leading_zeros()
}

/// `Math.imul` of already converted operands.
#[inline(always)]
pub fn imul(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b)
}

/// `Math.fround`.
#[inline(always)]
pub fn fround(x: f64) -> f64 {
    x as f32 as f64
}

/// `Math.f16round`.
#[inline]
pub fn f16round(x: f64) -> f64 {
    f16_to_f64(f64_to_f16(x))
}

/// Rounds to IEEE binary16 in one step, half to even. NaN becomes 0x7E00.
#[inline]
pub fn f64_to_f16(x: f64) -> u16 {
    let bits = x.to_bits();
    let sign = (bits >> 48) as u16 & 0x8000;
    let a = x.abs();
    if a.is_nan() {
        return 0x7E00;
    }
    // Halfway between the largest finite value and 2^16.
    if a >= 65520.0 {
        return sign | 0x7C00;
    }
    if a < f64::from_bits(1009 << 52) {
        // Subnormal: 2^28 has an ULP of 2^-24, so adding it rounds there.
        return sign | (a + 268435456.0).to_bits() as u16 & 0x7FF;
    }
    let m = bits & 0x7FFF_FFFF_FFFF_FFFF;
    // Round half to even at bit 42: ties stay when the kept bit is even.
    let rounded = m + (1u64 << 41) - 1 + (m >> 42 & 1);
    sign | ((rounded >> 42) - (1008 << 10)) as u16
}

/// Exact.
#[inline]
pub fn f16_to_f64(h: u16) -> f64 {
    let sign = ((h & 0x8000) as u64) << 48;
    let magnitude = (h & 0x7FFF) as u64;
    let bits = if magnitude >= 0x7C00 {
        if magnitude > 0x7C00 {
            return f64::NAN;
        }
        0x7FF << 52
    } else if magnitude < 0x400 {
        (magnitude as f64 * f64::from_bits((1023 - 24) << 52)).to_bits()
    } else {
        (magnitude << 42) + (1008 << 52)
    };
    f64::from_bits(sign | bits)
}

/// The value as an `i32` when it is exactly one and not -0.
#[inline(always)]
pub fn as_int32(x: f64) -> Option<i32> {
    // SAFETY: range checked by the comparison.
    if !(x.abs() <= 2147483648.0) {
        return None;
    }
    let i = unsafe { x.to_int_unchecked::<i64>() } as i32;
    // Comparing bits also rejects -0.
    ((i as f64).to_bits() == x.to_bits()).then_some(i)
}

/// `ToIntegerOrInfinity`: NaN and -0 become +0.
#[inline(always)]
pub fn to_integer_or_infinity(x: f64) -> f64 {
    if x.is_nan() {
        0.0
    } else {
        super::trunc(x) + 0.0
    }
}
