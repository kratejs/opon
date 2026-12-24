//! Operations on the infinite two's-complement representation, computed
//! from sign and magnitude in one pass.

use super::{Error, Int, MAX_BITS, MAX_LIMBS, Written, arith};

/// The number of zero bits below the lowest set bit, for a non-zero `a`.
pub fn trailing_zeros(a: &[u64]) -> usize {
    let limbs = a.iter().take_while(|&&l| l == 0).count();
    limbs * 64 + a.get(limbs).map_or(0, |l| l.trailing_zeros() as usize)
}

/// Yields the two's-complement limbs of a sign-magnitude number, and turns
/// them back: both ways are "invert and add one" when negative.
struct Complement {
    mask: u64,
    carry: bool,
}

impl Complement {
    #[inline(always)]
    fn new(negative: bool) -> Self {
        Self {
            mask: if negative { u64::MAX } else { 0 },
            carry: negative,
        }
    }

    #[inline(always)]
    fn next(&mut self, limb: u64) -> u64 {
        let (v, c) = (limb ^ self.mask).overflowing_add(self.carry as u64);
        self.carry = c;
        v
    }
}

/// Room for `and`, `or` and `xor`.
#[inline]
pub fn bitwise_len(a: Int, b: Int) -> usize {
    a.limbs.len().max(b.limbs.len()) + 1
}

#[inline(always)]
fn bitwise(
    a: Int,
    b: Int,
    out: &mut [u64],
    op: impl Fn(u64, u64) -> u64,
) -> Result<Written, Error> {
    let (x, y) = if a.limbs.len() >= b.limbs.len() {
        (a, b)
    } else {
        (b, a)
    };
    let (n, m) = (x.limbs.len(), y.limbs.len());
    let mut cx = Complement::new(x.negative);
    let mut cy = Complement::new(y.negative);
    let negative = op(cx.mask, cy.mask) != 0;
    let mut cz = Complement::new(negative);
    let (low, high) = out[..n + 1].split_at_mut(m);
    for ((z, &x), &y) in low.iter_mut().zip(x.limbs).zip(y.limbs) {
        *z = cz.next(op(cx.next(x), cy.next(y)));
    }
    for (z, &x) in high.iter_mut().zip(&x.limbs[m..]) {
        *z = cz.next(op(cx.next(x), cy.next(0)));
    }
    high[n - m] = cz.next(op(cx.next(0), cy.next(0)));
    let w = Written::new(negative, &out[..n + 1]);
    if w.len > MAX_LIMBS {
        return Err(Error::TooBig);
    }
    Ok(w)
}

#[inline]
pub fn and(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    bitwise(a, b, out, |x, y| x & y)
}

#[inline]
pub fn or(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    bitwise(a, b, out, |x, y| x | y)
}

#[inline]
pub fn xor(a: Int, b: Int, out: &mut [u64]) -> Result<Written, Error> {
    bitwise(a, b, out, |x, y| x ^ y)
}

#[inline]
pub fn not_len(a: Int) -> usize {
    a.limbs.len() + 1
}

/// `~a`, which is `-a - 1`.
pub fn not(a: Int, out: &mut [u64]) -> Result<Written, Error> {
    let one = Int {
        negative: true,
        limbs: &[1],
    };
    super::add(a.neg(), one, out)
}

/// Room for `a << n`, or an error if that is too big.
pub fn shl_len(a: Int, n: u64) -> Result<usize, Error> {
    if a.is_zero() {
        return Ok(0);
    }
    if n > MAX_BITS as u64 || a.bit_len() + n as usize > MAX_BITS {
        return Err(Error::TooBig);
    }
    Ok((a.bit_len() + n as usize).div_ceil(64))
}

pub fn shl(a: Int, n: u64, out: &mut [u64]) -> Result<Written, Error> {
    let len = shl_len(a, n)?;
    if len > 0 {
        let (skip, bits) = ((n / 64) as usize, n as u32 % 64);
        out[..skip].fill(0);
        let carry = arith::shl(&mut out[skip..], a.limbs, bits);
        if carry != 0 {
            out[len - 1] = carry;
        }
    }
    Ok(Written {
        negative: a.negative,
        len,
    })
}

/// Room for `a >> n`.
#[inline]
pub fn shr_len(a: Int, n: u64) -> usize {
    let skip = usize::try_from(n / 64).unwrap_or(usize::MAX);
    a.limbs.len().saturating_sub(skip) + 1
}

/// `a >> n`, rounding towards negative infinity.
pub fn shr(a: Int, n: u64, out: &mut [u64]) -> Written {
    let skip = usize::try_from(n / 64).unwrap_or(usize::MAX);
    if skip >= a.limbs.len() {
        out[0] = 1;
        return Written {
            negative: a.negative,
            len: a.negative as usize,
        };
    }
    let bits = n as u32 % 64;
    let kept = &a.limbs[skip..];
    let len = kept.len();
    arith::shr(out, kept, bits);
    if a.negative {
        let lost = a.limbs[..skip].iter().any(|&l| l != 0) || kept[0] & ((1 << bits) - 1) != 0;
        out[len] = 0;
        arith::add_one(&mut out[..=len], lost);
        return Written::new(true, &out[..=len]);
    }
    Written::new(false, &out[..len])
}

/// Room for `BigInt.asUintN(bits, a)`, or an error if that is too big.
pub fn as_uint_n_len(bits: u64, a: Int) -> Result<usize, Error> {
    let own = a.limbs.len();
    if !a.negative {
        return Ok(own);
    }
    if bits > MAX_BITS as u64 {
        return Err(Error::TooBig);
    }
    Ok((bits as usize).div_ceil(64).max(1))
}

/// Clears everything from bit `bits` on in the first `ceil(bits / 64)` limbs.
#[inline]
fn mask_top(out: &mut [u64], bits: usize) {
    if !bits.is_multiple_of(64) {
        out[bits / 64] &= (1 << (bits % 64)) - 1;
    }
}

pub fn as_uint_n(bits: u64, a: Int, out: &mut [u64]) -> Result<Written, Error> {
    as_uint_n_len(bits, a)?;
    let own = a.limbs.len();
    if !a.negative && bits >= own as u64 * 64 {
        out[..own].copy_from_slice(a.limbs);
        return Ok(Written {
            negative: false,
            len: own,
        });
    }
    let bits = bits as usize;
    let len = bits.div_ceil(64);
    let mut c = Complement::new(a.negative);
    for (i, o) in out[..len].iter_mut().enumerate() {
        *o = c.next(a.limbs.get(i).copied().unwrap_or(0));
    }
    mask_top(out, bits);
    Ok(Written::new(false, &out[..len]))
}

/// Room for `BigInt.asIntN(bits, a)`: never more than `a` has.
#[inline]
pub fn as_int_n_len(_bits: u64, a: Int) -> usize {
    a.limbs.len()
}

pub fn as_int_n(bits: u64, a: Int, out: &mut [u64]) -> Written {
    let own = a.limbs.len();
    if bits == 0 {
        return Written {
            negative: false,
            len: 0,
        };
    }
    if bits > own as u64 * 64 {
        out[..own].copy_from_slice(a.limbs);
        return Written {
            negative: a.negative,
            len: own,
        };
    }
    let bits = bits as usize;
    let len = bits.div_ceil(64);
    let out = &mut out[..len];
    out.copy_from_slice(&a.limbs[..len]);
    mask_top(out, bits);
    // The residue r of the magnitude stays unless it is past half of 2^bits;
    // exactly half is representable only as a negative number.
    let top = bits - 1;
    let has_top = out[top / 64] >> (top % 64) & 1 == 1;
    let only_top = has_top && trailing_zeros(out) == top;
    if !has_top || (a.negative && only_top) {
        return Written::new(a.negative, out);
    }
    // 2^bits - r, with the opposite sign.
    let mut c = Complement::new(true);
    for o in out.iter_mut() {
        *o = c.next(*o);
    }
    mask_top(out, bits);
    Written::new(!a.negative, out)
}
