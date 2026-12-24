//! `Math.sumPrecise`: the correctly rounded sum of any number of doubles.

use super::scalbn;

const CHUNKS: usize = 67;
/// Additions before a chunk (which gains at most 2^53 each time) could leave
/// `i64`.
const ADDS_PER_CARRY: u32 = 512;

/// An exact accumulator: a fixed-point number wide enough for every double,
/// in 32-bit chunks that hold their pending carries (R. Neal's "small
/// superaccumulator").
#[derive(Clone)]
pub struct PreciseSum {
    /// `chunk[i]` weighs 2^(32 i - 1074).
    chunks: [i64; CHUNKS],
    until_carry: u32,
    /// The sum of the non-finite operands, or 0.
    special: f64,
    /// Whether every operand so far was -0; the empty sum is -0 too.
    minus_zero: bool,
}

impl Default for PreciseSum {
    fn default() -> Self {
        Self::new()
    }
}

impl PreciseSum {
    pub const fn new() -> Self {
        Self {
            chunks: [0; CHUNKS],
            until_carry: ADDS_PER_CARRY,
            special: 0.0,
            minus_zero: true,
        }
    }

    #[inline]
    pub fn add(&mut self, x: f64) {
        let bits = x.to_bits();
        let e = (bits >> 52 & 0x7FF) as u32;
        let fraction = bits & ((1 << 52) - 1);
        if e == 0x7FF {
            self.special += x;
            return;
        }
        let (m, position) = if e == 0 {
            if fraction == 0 {
                self.minus_zero &= bits != 0;
                return;
            }
            (fraction, 0)
        } else {
            (fraction | 1 << 52, e - 1)
        };
        self.minus_zero = false;
        let i = (position / 32) as usize;
        let wide = (m as u128) << (position % 32);
        let (lo, hi) = (wide as u32 as i64, (wide >> 32) as i64);
        if bits >> 63 == 0 {
            self.chunks[i] += lo;
            self.chunks[i + 1] += hi;
        } else {
            self.chunks[i] -= lo;
            self.chunks[i + 1] -= hi;
        }
        self.until_carry -= 1;
        if self.until_carry == 0 {
            self.carry();
        }
    }

    /// Brings every chunk but the last into `0..2^32`.
    fn carry(&mut self) {
        let mut carry = 0;
        for c in &mut self.chunks[..CHUNKS - 1] {
            let v = *c + carry;
            *c = v & 0xFFFF_FFFF;
            carry = v >> 32;
        }
        self.chunks[CHUNKS - 1] += carry;
        self.until_carry = ADDS_PER_CARRY;
    }

    pub fn finish(&self) -> f64 {
        if self.special != 0.0 {
            // Infinity, or NaN when both infinities or a NaN were seen.
            return self.special;
        }
        if self.minus_zero {
            return -0.0;
        }
        let mut s = self.clone();
        s.carry();
        let negative = s.chunks[CHUNKS - 1] < 0;
        if negative {
            for c in &mut s.chunks {
                *c = -*c;
            }
            s.carry();
        }
        let Some(top) = s.chunks.iter().rposition(|&c| c != 0) else {
            return 0.0;
        };
        // The top 64 bits, with everything below folded into a sticky bit.
        let chunk = |i: usize| if i < CHUNKS { s.chunks[i] as u64 } else { 0 };
        let (magnitude, exponent) = if top < 2 {
            (chunk(1) << 32 | chunk(0), 0)
        } else {
            let wide = (chunk(top) as u128) << 64
                | (chunk(top - 1) as u128) << 32
                | chunk(top - 2) as u128;
            let shift = 64 - (chunk(top).leading_zeros());
            let lost =
                wide & ((1 << shift) - 1) != 0 || s.chunks[..top - 2].iter().any(|&c| c != 0);
            (
                (wide >> shift) as u64 | lost as u64,
                32 * (top as i32 - 2) + shift as i32,
            )
        };
        // An exact subnormal keeps all bits; otherwise the conversion rounds,
        // and the result is normal, so scaling is exact or overflows.
        let v = scalbn(magnitude as f64, exponent - 1074);
        if negative { -v } else { v }
    }
}
