//! The Eisel-Lemire algorithm: decimal to double with one or two
//! multiplications ("Number Parsing at a Gigabyte per Second", 2021).
//!
//! The standard library has it too, but behind a text interface that would
//! make us parse twice.

const SMALLEST: i32 = -342;
const LARGEST: i32 = 308;

/// The top 128 bits of `5^q`, rounded down for `q >= 0` and up below.
static POWERS: [(u64, u64); (LARGEST - SMALLEST + 1) as usize] = powers();

/// Exact arithmetic at compile time: 5^342 has 795 bits.
const fn powers() -> [(u64, u64); (LARGEST - SMALLEST + 1) as usize] {
    const N: usize = 13;
    let mut table = [(0, 0); (LARGEST - SMALLEST + 1) as usize];
    let mut five = [0u64; N];
    five[0] = 1;
    let mut len = 1;
    let mut q = 0;
    while q <= -SMALLEST {
        let shift = five[len - 1].leading_zeros();
        if q <= LARGEST {
            let top = five[len - 1];
            let next = if len > 1 { five[len - 2] } else { 0 };
            let last = if len > 2 { five[len - 3] } else { 0 };
            let (high, low) = if shift == 0 {
                (top, next)
            } else {
                (
                    top << shift | next >> (64 - shift),
                    next << shift | last >> (64 - shift),
                )
            };
            table[(q - SMALLEST) as usize] = (high, low);
        }
        if q > 0 {
            table[(-q - SMALLEST) as usize] = reciprocal(&five, len);
        }
        // five *= 5
        let mut carry = 0u64;
        let mut i = 0;
        while i < len {
            let t = five[i] as u128 * 5 + carry as u128;
            five[i] = t as u64;
            carry = (t >> 64) as u64;
            i += 1;
        }
        if carry != 0 {
            five[len] = carry;
            len += 1;
        }
        q += 1;
    }
    table
}

/// The top 128 bits of `1 / d`, rounded up, by bitwise long division.
const fn reciprocal(d: &[u64; 13], len: usize) -> (u64, u64) {
    // Remainder starts at the power of two just below d (never equal, as d
    // is odd and above one), so the first quotient bit is a one.
    let mut r = [0u64; 14];
    r[len - 1] = 1 << (63 - d[len - 1].leading_zeros());
    let mut q = 0u128;
    let mut bit = 0;
    while bit < 128 {
        // r = 2 r; if r >= d { r -= d; q |= 1 }
        let mut i = len;
        while i > 0 {
            r[i] = r[i] << 1 | r[i - 1] >> 63;
            i -= 1;
        }
        r[0] <<= 1;
        let mut less = false;
        if r[len] == 0 {
            let mut i = len;
            while i > 0 {
                i -= 1;
                if r[i] != d[i] {
                    less = r[i] < d[i];
                    break;
                }
            }
        }
        q <<= 1;
        if !less {
            let mut borrow = false;
            let mut i = 0;
            while i < len {
                let (a, b1) = r[i].overflowing_sub(d[i]);
                let (a, b2) = a.overflowing_sub(borrow as u64);
                r[i] = a;
                borrow = b1 | b2;
                i += 1;
            }
            r[len] = 0;
            q |= 1;
        }
        bit += 1;
    }
    q += 1;
    ((q >> 64) as u64, q as u64)
}

/// `w * 10^q` correctly rounded, or `None` in the rare cases this method
/// cannot decide.
#[inline]
pub fn convert(w: u64, q: i32) -> Option<f64> {
    if w == 0 || q < SMALLEST {
        return Some(0.0);
    }
    if q > LARGEST {
        return Some(f64::INFINITY);
    }
    let lz = w.leading_zeros();
    let w = w << lz;
    let (high, low) = POWERS[(q - SMALLEST) as usize];
    let first = w as u128 * high as u128;
    let (mut lo, mut hi) = (first as u64, (first >> 64) as u64);
    if hi & 0x1FF == 0x1FF {
        // The bits that decide rounding are all ones: refine.
        let second = ((w as u128 * low as u128) >> 64) as u64;
        let c;
        (lo, c) = lo.overflowing_add(second);
        hi += c as u64;
    }
    if lo == u64::MAX && !(-27..=55).contains(&q) {
        return None;
    }
    let upper = (hi >> 63) as i32;
    let mut m = hi >> (upper + 64 - 52 - 3);
    // floor(q log2(10)) + 63 + the bias.
    let mut e = ((q * (152_170 + 65_536)) >> 16) + 63 + upper - lz as i32 + 1023;
    if e <= 0 {
        // Subnormal.
        if 1 - e >= 64 {
            return Some(0.0);
        }
        m >>= 1 - e;
        m += m & 1;
        m >>= 1;
        // Rounding up into the normal range sets the exponent bit by itself.
        return Some(f64::from_bits(m));
    }
    // An exact tie needs round-to-even; only small powers can produce one.
    if lo <= 1 && (-4..=23).contains(&q) && m & 3 == 1 && m << (upper + 64 - 52 - 3) == hi {
        m &= !1;
    }
    m += m & 1;
    m >>= 1;
    if m >= 2 << 52 {
        m = 1 << 52;
        e += 1;
    }
    m &= !(1 << 52);
    if e >= 0x7FF {
        return Some(f64::INFINITY);
    }
    Some(f64::from_bits(m | (e as u64) << 52))
}
