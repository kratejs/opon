//! Arbitrary-precision signed integers with the semantics of ECMAScript
//! BigInt.
//!
//! The operations work on borrowed [`Int`]s, a sign and a little-endian
//! magnitude, and write to slices the caller provides, so an engine can keep
//! the limbs in its own cells: `x_len` gives the room operation `x` needs, and
//! the returned [`Written`] says how much of it was used. [`BigInt`] wraps this
//! with owned storage.
//!
//! No result may exceed [`MAX_BITS`]; operations that could produce one return
//! [`Error::TooBig`].

mod arith;
mod bits;
mod div;
mod ntt;
mod owned;
mod text;

pub use owned::BigInt;

use crate::parse::{Unit, trim};
use std::cmp::Ordering;

/// The largest magnitude is `2^MAX_BITS - 1`, the limit V8 has.
pub const MAX_BITS: usize = 1 << 30;
pub const MAX_LIMBS: usize = MAX_BITS / 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The result would exceed [`MAX_BITS`]: a `RangeError`.
    TooBig,
    /// A `RangeError`.
    DivisionByZero,
    /// A `RangeError`.
    NegativeExponent,
}

/// A borrowed integer. `limbs` has no leading (highest) zero limb, and zero is
/// the empty magnitude with `negative` false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Int<'a> {
    pub negative: bool,
    pub limbs: &'a [u64],
}

/// What an operation left in its output slice: the limbs from `len` on are
/// unspecified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Written {
    pub negative: bool,
    pub len: usize,
}

impl Written {
    #[inline(always)]
    fn new(negative: bool, out: &[u64]) -> Self {
        let len = arith::trimmed_len(out);
        Self {
            negative: negative && len > 0,
            len,
        }
    }
}

impl<'a> Int<'a> {
    pub const ZERO: Int<'static> = Int {
        negative: false,
        limbs: &[],
    };

    /// Drops leading zero limbs, and the sign of zero.
    #[inline]
    pub fn new(negative: bool, limbs: &'a [u64]) -> Self {
        let limbs = arith::trim(limbs);
        Self {
            negative: negative && !limbs.is_empty(),
            limbs,
        }
    }

    #[inline(always)]
    pub fn is_zero(self) -> bool {
        self.limbs.is_empty()
    }

    #[inline(always)]
    #[allow(clippy::should_implement_trait)]
    pub fn neg(self) -> Self {
        Self {
            negative: !self.negative && !self.is_zero(),
            limbs: self.limbs,
        }
    }

    /// The length of the magnitude in bits.
    #[inline]
    pub fn bit_len(self) -> usize {
        match self.limbs {
            [] => 0,
            [.., top] => self.limbs.len() * 64 - top.leading_zeros() as usize,
        }
    }

    /// The value modulo 2^64, as `BigInt.asUintN(64, x)`.
    #[inline]
    pub fn to_u64_wrapping(self) -> u64 {
        let low = self.limbs.first().copied().unwrap_or(0);
        if self.negative {
            low.wrapping_neg()
        } else {
            low
        }
    }

    #[inline]
    pub fn to_i64_wrapping(self) -> i64 {
        self.to_u64_wrapping() as i64
    }

    pub fn to_i64(self) -> Option<i64> {
        let v = self.to_i64_wrapping();
        (self.limbs.len() <= 1 && (v < 0) == self.negative).then_some(v)
    }

    pub fn to_i128(self) -> Option<i128> {
        let low = self.limbs.first().copied().unwrap_or(0);
        let high = self.limbs.get(1).copied().unwrap_or(0);
        let m = (high as u128) << 64 | low as u128;
        let v = if self.negative { m.wrapping_neg() } else { m } as i128;
        (self.limbs.len() <= 2 && (v < 0) == self.negative).then_some(v)
    }

    /// The nearest double, halves to even; infinite when too large.
    pub fn to_f64(self) -> f64 {
        let magnitude = match self.limbs {
            [] => return 0.0,
            [one] => *one as f64,
            _ => {
                let bits = self.bit_len();
                if bits > 1024 {
                    f64::INFINITY
                } else {
                    let n = self.limbs.len();
                    let shift = self.limbs[n - 1].leading_zeros();
                    let wide = (self.limbs[n - 1] as u128) << 64 | self.limbs[n - 2] as u128;
                    let wide = wide << shift;
                    // Bits below the top 64 can only break a tie.
                    let sticky = wide as u64 != 0 || self.limbs[..n - 2].iter().any(|&l| l != 0);
                    let top = (wide >> 64) as u64 | sticky as u64;
                    crate::math::scalbn(top as f64, bits as i32 - 64)
                }
            }
        };
        if self.negative { -magnitude } else { magnitude }
    }
}

/// Room for the magnitude of a value from `write_i64` and friends.
#[inline]
pub fn write_u64(v: u64, out: &mut [u64; 1]) -> Written {
    out[0] = v;
    Written {
        negative: false,
        len: (v != 0) as usize,
    }
}

#[inline]
pub fn write_i64(v: i64, out: &mut [u64; 1]) -> Written {
    out[0] = v.unsigned_abs();
    Written {
        negative: v < 0,
        len: (v != 0) as usize,
    }
}

#[inline]
fn write_i128(v: i128, out: &mut [u64]) -> Written {
    let m = v.unsigned_abs();
    out[0] = m as u64;
    let high = (m >> 64) as u64;
    if high != 0 {
        out[1] = high;
    }
    Written {
        negative: v < 0,
        len: if high != 0 { 2 } else { (m != 0) as usize },
    }
}

/// The limbs [`from_f64`] may write.
pub const F64_LIMBS: usize = 16;

/// The exact value of an integral double; `None` for others.
pub fn from_f64(x: f64, out: &mut [u64; F64_LIMBS]) -> Option<Written> {
    if !x.is_finite() || crate::math::trunc(x) != x {
        return None;
    }
    let bits = x.to_bits();
    let e = (bits >> 52 & 0x7FF) as i32 - 1075;
    if x == 0.0 {
        return Some(Written {
            negative: false,
            len: 0,
        });
    }
    let m = bits & ((1 << 52) - 1) | 1 << 52;
    let len = if e <= 0 {
        out[0] = m >> -e;
        1
    } else {
        let (limb, shift) = (e as usize / 64, e as u32 % 64);
        out[..limb].fill(0);
        let wide = (m as u128) << shift;
        out[limb] = wide as u64;
        let high = (wide >> 64) as u64;
        if high != 0 {
            out[limb + 1] = high;
        }
        limb + 1 + (high != 0) as usize
    };
    Some(Written {
        negative: x < 0.0,
        len,
    })
}

#[inline]
pub fn add_len(a: Int, b: Int) -> usize {
    a.limbs.len().max(b.limbs.len()) + 1
}

/// The value of a number of at most one limb.
#[inline(always)]
fn small(a: Int) -> Option<i128> {
    let m = match a.limbs {
        [] => 0,
        [one] => *one as i128,
        _ => return None,
    };
    Some(if a.negative { -m } else { m })
}

#[inline]
pub fn add(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    if let (Some(x), Some(y)) = (small(a), small(b)) {
        return Ok(write_i128(x + y, out));
    }
    add_large(a, b, out)
}

#[inline]
pub fn sub(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    if let (Some(x), Some(y)) = (small(a), small(b)) {
        return Ok(write_i128(x - y, out));
    }
    add_large(a, b.neg(), out)
}

fn add_large(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    let less = arith::cmp(a.limbs, b.limbs) == Ordering::Less;
    let (x, y) = if less { (b, a) } else { (a, b) };
    let n = x.limbs.len();
    if a.negative == b.negative {
        let carry = arith::add(out, x.limbs, y.limbs);
        if carry {
            if n >= MAX_LIMBS {
                return Err(Error::TooBig);
            }
            out[n] = 1;
        }
        Ok(Written {
            negative: a.negative,
            len: n + carry as usize,
        })
    } else {
        arith::sub(out, x.limbs, y.limbs);
        Ok(Written::new(x.negative, &out[..n]))
    }
}

#[inline]
pub fn mul_len(a: Int, b: Int) -> usize {
    a.limbs.len() + b.limbs.len()
}

/// Whether a product must fail, to be asked before allocating
/// [`mul_len`] limbs.
#[inline]
pub fn mul_too_big(a: Int, b: Int) -> bool {
    // The product has at least one bit less than the sum of the lengths.
    !a.is_zero() && !b.is_zero() && a.bit_len() + b.bit_len() > MAX_BITS + 1
}

#[inline]
pub fn mul(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    let negative = a.negative != b.negative;
    if let ([x], [y]) = (a.limbs, b.limbs) {
        let p = *x as u128 * *y as u128;
        out[0] = p as u64;
        out[1] = (p >> 64) as u64;
        return Ok(Written {
            negative,
            len: 1 + (out[1] != 0) as usize,
        });
    }
    if let (long, [one]) | ([one], long) = (a.limbs, b.limbs)
        && long.len() < MAX_LIMBS / 2
    {
        let n = long.len();
        out[n] = arith::mul_limb(&mut out[..n], long, *one, 0);
        return Ok(Written::new(negative, &out[..=n]));
    }
    if mul_too_big(a, b) {
        return Err(Error::TooBig);
    }
    let out = &mut out[..a.limbs.len() + b.limbs.len()];
    if a.limbs == b.limbs {
        arith::square(out, a.limbs);
    } else {
        arith::mul(out, a.limbs, b.limbs);
    }
    let w = Written::new(negative, out);
    if w.len > MAX_LIMBS {
        return Err(Error::TooBig);
    }
    Ok(w)
}

#[inline]
pub fn div_len(a: Int, b: Int) -> usize {
    (a.limbs.len() + 1).saturating_sub(b.limbs.len()).max(1)
}

/// `a / b`, truncated towards zero.
#[inline]
pub fn div(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    let negative = a.negative != b.negative;
    match (a.limbs, b.limbs) {
        (_, []) => return Err(Error::DivisionByZero),
        ([x], [y]) => {
            out[0] = x / y;
            return Ok(Written::new(negative, &out[..1]));
        }
        (x, [y]) => {
            let out = &mut out[..x.len()];
            out.copy_from_slice(x);
            div::div_limb_assign(out, *y);
            return Ok(Written::new(negative, out));
        }
        _ => {}
    }
    if arith::cmp(a.limbs, b.limbs) == Ordering::Less {
        return Ok(Written {
            negative: false,
            len: 0,
        });
    }
    let out = &mut out[..div_len(a, b)];
    arith::with_scratch(b.limbs.len(), |r| div::div_rem(out, r, a.limbs, b.limbs));
    Ok(Written::new(negative, out))
}

#[inline]
pub fn rem_len(a: Int, b: Int) -> usize {
    a.limbs.len().min(b.limbs.len())
}

/// `a % b`, with the sign of `a`.
#[inline]
pub fn rem(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    match (a.limbs, b.limbs) {
        (_, []) => return Err(Error::DivisionByZero),
        ([], _) => {
            return Ok(Written {
                negative: false,
                len: 0,
            });
        }
        (x, [y]) => {
            out[0] = match x {
                [x] => x % y,
                _ => div::rem_limb(x, *y),
            };
            return Ok(Written::new(a.negative, &out[..1]));
        }
        _ => {}
    }
    if arith::cmp(a.limbs, b.limbs) == Ordering::Less {
        out[..a.limbs.len()].copy_from_slice(a.limbs);
        return Ok(Written {
            negative: a.negative,
            len: a.limbs.len(),
        });
    }
    let out = &mut out[..b.limbs.len()];
    arith::with_scratch(div_len(a, b), |q| div::div_rem(q, out, a.limbs, b.limbs));
    Ok(Written::new(a.negative, out))
}

/// `base ** exponent`.
pub fn pow(base: Int, exponent: Int) -> Result<BigInt, Error> {
    if exponent.negative {
        return Err(Error::NegativeExponent);
    }
    let odd = exponent.limbs.first().is_some_and(|l| l & 1 == 1);
    let negative = base.negative && odd;
    match (base.limbs, exponent.limbs) {
        (_, []) => return Ok(BigInt::from(1i64)),
        ([], _) => return Ok(BigInt::default()),
        ([1], _) => return Ok(BigInt::from_parts(negative, vec![1])),
        _ => {}
    }
    let &[e] = exponent.limbs else {
        return Err(Error::TooBig);
    };
    // The result has more than `(bits - 1) * e` bits.
    let bits = base.bit_len();
    if (bits as u128 - 1) * e as u128 >= MAX_BITS as u128 {
        return Err(Error::TooBig);
    }
    // Powers of two in the base become one shift.
    let zeros = bits::trailing_zeros(base.limbs);
    let mut odd_part = vec![0; base.limbs.len() - zeros / 64];
    arith::shr(&mut odd_part, &base.limbs[zeros / 64..], zeros as u32 % 64);
    odd_part.truncate(arith::trimmed_len(&odd_part));

    // Tight enough to never regrow: one bit per factor at most is lost.
    let odd_bits = Int::new(false, &odd_part).bit_len();
    let room = (odd_bits as u128 * e as u128 / 64 + 2) as usize;
    let mut value = Vec::with_capacity(room.min(MAX_LIMBS + 2));
    value.push(1u64);
    if odd_part[..] != [1] {
        let mut next: Vec<u64> = Vec::with_capacity(value.capacity());
        for i in (0..64 - e.leading_zeros()).rev() {
            if value[..] != [1] {
                next.clear();
                next.resize(2 * value.len(), 0);
                arith::square(&mut next, &value);
                next.truncate(arith::trimmed_len(&next));
                std::mem::swap(&mut value, &mut next);
            }
            if e >> i & 1 == 1 {
                if let [limb] = odd_part[..] {
                    let high = arith::mul_limb_assign(&mut value, limb, 0);
                    if high != 0 {
                        value.push(high);
                    }
                } else {
                    next.clear();
                    next.resize(value.len() + odd_part.len(), 0);
                    arith::mul(&mut next, &value, &odd_part);
                    next.truncate(arith::trimmed_len(&next));
                    std::mem::swap(&mut value, &mut next);
                }
            }
            if value.len() > MAX_LIMBS {
                return Err(Error::TooBig);
            }
        }
    }
    let result = BigInt::from_parts(negative, value);
    if zeros == 0 {
        return Ok(result);
    }
    let shift = zeros as u64 * e;
    let mut out = vec![0; shl_len(result.as_int(), shift)?];
    let w = shl(result.as_int(), shift, &mut out)?;
    out.truncate(w.len);
    Ok(BigInt::from_parts(w.negative, out))
}

pub use bits::{
    and, as_int_n, as_int_n_len, as_uint_n, as_uint_n_len, bitwise_len, not, not_len, or, shl,
    shl_len, shr, shr_len, xor,
};

/// The operand of a shift: `Left(n)` or `Right(n)` for `a << count`, with
/// amounts beyond any possible size saturated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Left(u64),
    Right(u64),
}

/// Decodes the right operand of `a << count`. For `a >> count` pass
/// `count.neg()`.
pub fn shift_amount(count: Int) -> Shift {
    let n = match count.limbs {
        [] => 0,
        [n] => *n,
        _ => u64::MAX,
    };
    if count.negative {
        Shift::Right(n)
    } else {
        Shift::Left(n)
    }
}

#[inline]
pub fn compare(a: Int, b: Int) -> Ordering {
    match (a.negative, b.negative) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => arith::cmp(a.limbs, b.limbs),
        (true, true) => arith::cmp(b.limbs, a.limbs),
    }
}

/// Compares mathematical values; `None` when `b` is NaN.
pub fn compare_f64(a: Int, b: f64) -> Option<Ordering> {
    if b.is_nan() {
        return None;
    }
    if b.is_infinite() {
        return Some(if b > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let whole = crate::math::trunc(b);
    let mut limbs = [0; F64_LIMBS];
    let w = from_f64(whole, &mut limbs)?;
    let order = compare(
        a,
        Int {
            negative: w.negative,
            limbs: &limbs[..w.len],
        },
    );
    // Equal integer parts: a fraction moves `b` away from zero.
    Some(order.then_with(|| whole.partial_cmp(&b).unwrap_or(Ordering::Equal)))
}

/// Whether both are the same mathematical value, as `a == b`.
#[inline]
pub fn equals_f64(a: Int, b: f64) -> bool {
    compare_f64(a, b) == Some(Ordering::Equal)
}

/// Appends the digits of `a` in `radix`, 2..=36.
pub fn write_text(a: Int, radix: u32, out: &mut Vec<u8>) {
    assert!((2..=36).contains(&radix));
    if a.negative {
        out.push(b'-');
    }
    text::write(out, a.limbs, radix);
}

/// Room for the decimal text of [`SHORT`] limbs with a sign.
pub const SHORT_TEXT: usize = 160;
pub use text::SHORT;

/// Writes `a`, of at most [`SHORT`] limbs, in decimal to the end of `out`; returns
/// where the text starts.
pub fn write_short(a: Int, out: &mut [u8; SHORT_TEXT]) -> usize {
    let mut at = text::write_short(a.limbs, out);
    if a.negative {
        at -= 1;
        out[at] = b'-';
    }
    at
}

/// The value of `digits`, which must all be valid ASCII digits of `radix`.
pub fn from_digits(negative: bool, digits: &[u8], radix: u32) -> Result<BigInt, Error> {
    assert!((2..=36).contains(&radix));
    let zeros = digits.iter().take_while(|&&c| c == b'0').count();
    let digits = &digits[zeros..];
    // A lower bound on the size, to fail before doing the work.
    if (digits.len() as f64 - 1.0) * crate::math::log2(radix as f64) * 0.999999 > MAX_BITS as f64 {
        return Err(Error::TooBig);
    }
    let limbs = text::parse(digits, radix);
    if limbs.len() > MAX_LIMBS {
        return Err(Error::TooBig);
    }
    Ok(BigInt::from_parts(negative, limbs))
}

/// `StringToBigInt`: `Ok(None)` when the text is not a StringIntegerLiteral.
pub fn parse<U: Unit>(text: &[U]) -> Result<Option<BigInt>, Error> {
    let mut text = trim(text);
    let mut radix = 10;
    let mut negative = false;
    match text {
        [] => return Ok(Some(BigInt::default())),
        [zero, x, rest @ ..] if zero.code() == '0' as u32 && !x.is_digit(10) => {
            radix = match char::from_u32(x.code()) {
                Some('x' | 'X') => 16,
                Some('o' | 'O') => 8,
                Some('b' | 'B') => 2,
                _ => return Ok(None),
            };
            text = rest;
        }
        [sign, rest @ ..] if sign.code() == '-' as u32 || sign.code() == '+' as u32 => {
            negative = sign.code() == '-' as u32;
            text = rest;
        }
        _ => {}
    }
    let valid = if radix == 10 {
        // No early exit, which lets this run on whole vectors.
        text.iter()
            .fold(true, |ok, c| ok & (c.code().wrapping_sub('0' as u32) < 10))
    } else {
        text.iter().all(|c| c.is_digit(radix))
    };
    if text.is_empty() || !valid {
        return Ok(None);
    }
    U::with_ascii(text, |digits| from_digits(negative, digits, radix)).map(Some)
}

/// `Number.parseInt` and radix literals past 2^53 round the exact value.
pub(crate) fn digits_to_f64(digits: &[u8], radix: u32) -> f64 {
    // Beyond this every value overflows, whatever the radix.
    if digits.len() > 1100 {
        return f64::INFINITY;
    }
    Int::new(false, &text::parse(digits, radix)).to_f64()
}

#[cfg(test)]
mod tests;
