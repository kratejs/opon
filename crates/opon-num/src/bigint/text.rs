//! Radix conversion of naturals, by divide and conquer beyond small sizes.

use super::arith::*;
use super::div::{Limb, div_limb_assign, div_rem};
use crate::format::{DIGITS, TEN19, radix_before, write_19, write_padded, write_u64_before};

/// Sizes in limbs below which the quadratic methods win.
const TO_TEXT: usize = 24;
const FROM_TEXT: usize = 40;

/// The largest power of `radix` in a limb, and its exponent.
fn chunk(radix: u32) -> (u64, usize) {
    if radix == 10 {
        return (TEN19, 19);
    }
    let (mut power, mut digits) = (radix as u64, 1);
    while let Some(p) = power.checked_mul(radix as u64) {
        power = p;
        digits += 1;
    }
    (power, digits)
}

/// `floor(2^(64 (2 k + 1)) / 10^(19 k))` for `k` in `1..=LEAF_CHUNKS`, each in
/// `k + 2` limbs.
static RECIPROCALS: [[u64; LEAF_CHUNKS + 2]; LEAF_CHUNKS + 1] = reciprocals();
const LEAF_CHUNKS: usize = TO_TEXT + 1;

const fn reciprocals() -> [[u64; LEAF_CHUNKS + 2]; LEAF_CHUNKS + 1] {
    const M: usize = 2 * LEAF_CHUNKS + 1;
    let mut table = [[0; LEAF_CHUNKS + 2]; LEAF_CHUNKS + 1];
    // 2^(64 M), then divided by 10^19 again and again: nested floors equal
    // the floor of the whole quotient.
    let mut v = [0u64; M + 1];
    v[M] = 1;
    let mut k = 1;
    while k <= LEAF_CHUNKS {
        let mut rem = 0u64;
        let mut i = M + 1;
        while i > 0 {
            i -= 1;
            let t = (rem as u128) << 64 | v[i] as u128;
            v[i] = (t / TEN19 as u128) as u64;
            rem = (t % TEN19 as u128) as u64;
        }
        let drop = M - (2 * k + 1);
        let mut i = 0;
        while i < k + 2 {
            table[k][i] = v[drop + i];
            i += 1;
        }
        k += 1;
    }
    table
}

/// `radix^(digits * 2^i)` for successive `i`.
struct Powers {
    values: Vec<Vec<u64>>,
    digits: usize,
}

impl Powers {
    /// All levels whose value has at most `limbs` limbs.
    fn new(radix: u32, limbs: usize) -> Self {
        let (power, digits) = chunk(radix);
        let mut values = vec![vec![power]];
        while values[values.len() - 1].len() * 2 - 1 <= limbs {
            let last = &values[values.len() - 1];
            let mut next = vec![0; last.len() * 2];
            square(&mut next, last);
            next.truncate(trimmed_len(&next));
            values.push(next);
        }
        Self { values, digits }
    }
}

/// Numbers of up to this many limbs are divided again and again, on the stack.
pub const SHORT: usize = 8;

/// Writes up to `SHORT` limbs in decimal to the end of `out`, which has room for
/// the longest; returns the start.
pub fn write_short(a: &[u64], out: &mut [u8]) -> usize {
    const CHUNK: Limb = Limb::new(TEN19);
    let mut v = [0; SHORT];
    v[..a.len()].copy_from_slice(a);
    let (mut len, mut at) = (a.len(), out.len());
    while len > 1 {
        let mut rem = 0;
        for x in v[..len].iter_mut().rev() {
            (*x, rem) = CHUNK.div(rem, *x);
        }
        write_19(&mut out[at - 19..at], rem);
        at -= 19;
        // The divisor is less than a limb, so at most one goes.
        len -= (v[len - 1] == 0) as usize;
    }
    write_u64_before(out, at, v[0])
}

/// Appends the digits of `a` (no leading zeros) in `radix`; "0" for zero.
pub fn write(out: &mut Vec<u8>, a: &[u64], radix: u32) {
    if a.len() <= 1 {
        let mut buf = [0; 64];
        let at = radix_before(&mut buf, 64, a.first().copied().unwrap_or(0), radix);
        out.extend_from_slice(&buf[at..]);
        return;
    }
    if radix.is_power_of_two() {
        write_binary(out, a, radix.trailing_zeros());
        return;
    }
    if a.len() < TO_TEXT {
        write_small(out, a, radix, 0);
        return;
    }
    let powers = Powers::new(radix, a.len().div_ceil(2) + 1);
    write_split(out, a.to_vec(), &powers, powers.values.len(), radix, 0);
}

fn write_binary(out: &mut Vec<u8>, a: &[u64], shift: u32) {
    let bits = a.len() * 64 - a[a.len() - 1].leading_zeros() as usize;
    let digits = bits.div_ceil(shift as usize);
    let mask = (1u64 << shift) - 1;
    out.reserve(digits);
    for i in (0..digits).rev() {
        let bit = i * shift as usize;
        let (limb, offset) = (bit / 64, bit as u32 % 64);
        let mut v = a[limb] >> offset;
        if offset + shift > 64 && limb + 1 < a.len() {
            v |= a[limb + 1] << (64 - offset);
        }
        out.push(DIGITS[(v & mask) as usize]);
    }
}

/// The quadratic method; pads with zeros to `width` digits.
///
/// With `D = power^k > a`, the fraction `F = a / D` is computed once. Each
/// multiplication of `F` by `power` then moves one chunk of digits into the
/// integer part, first chunk first. Unlike repeated division, no step waits
/// for the previous limb's quotient.
fn write_small(out: &mut Vec<u8>, a: &[u64], radix: u32, width: usize) {
    const N: usize = 2 * TO_TEXT + 4;
    let (power, digits) = chunk(radix);
    let start = out.len();
    if a.len() <= 2 {
        // One or two divisions are cheaper.
        let mut buf = [0u8; 3 * 64];
        let mut at = buf.len();
        let mut v = [
            a.first().copied().unwrap_or(0),
            a.get(1).copied().unwrap_or(0),
        ];
        while v[1] != 0 {
            let rem = div_limb_assign(&mut v, power);
            write_chunk(&mut buf[at - digits..at], rem, radix);
            at -= digits;
        }
        at = radix_before(&mut buf, at, v[0], radix);
        out.resize(start + width.saturating_sub(buf.len() - at), b'0');
        out.extend_from_slice(&buf[at..]);
        return;
    }
    // F = floor(a 2^(64 m) / D) + 1 for m >= k + 1 exceeds the true value by
    // less than 2^-32 / D, so no chunk can come out too large.
    let mut f = [0u64; 2 * N + 2];
    let (k, m);
    if radix == 10 {
        // One more chunk than limbs always suffices, as 10^19 > 2^63 and the
        // leaves are short.
        k = a.len() + 1;
        // a * floor(2^(64 M) / D) with M = 2 k + 1; its top limbs are F.
        let mut product = [0u64; 2 * N];
        let product = &mut product[..a.len() + k + 2];
        mul(product, a, &RECIPROCALS[k][..k + 2]);
        m = k + 1;
        // M - m limbs of the fraction are dropped, and nothing is above it.
        f[..m].copy_from_slice(&product[k..2 * k + 1]);
    } else {
        // The smallest k with power^k > a.
        let mut d = [0u64; N];
        d[0] = power;
        let (mut len, mut count) = (1, 1);
        while cmp(&d[..len], a).is_le() {
            let high = mul_limb_assign(&mut d[..len], power, 0);
            if high != 0 {
                d[len] = high;
                len += 1;
            }
            count += 1;
        }
        k = count;
        m = k + 1;
        let mut shifted = [0u64; 2 * N + 1];
        shifted[m..m + a.len()].copy_from_slice(a);
        let mut rest = [0u64; N];
        let quotient = m + a.len() - len + 1;
        div_rem(
            &mut f[..quotient],
            &mut rest[..len],
            &shifted[..m + a.len()],
            &d[..len],
        );
    }
    add_one(&mut f[..m], true);
    out.resize(start + k * digits, b'0');
    let mut low = 0;
    for (i, chunk) in out[start..].chunks_exact_mut(digits).enumerate() {
        // The chunks still to come need one limb each and one to spare.
        // Dropping limbs rounds down, so raise the last one kept.
        let keep = (k - i + 1).min(m);
        if m - keep > low {
            low = m - keep;
            add_one(&mut f[low..m], true);
        }
        let digits = mul_limb_assign(&mut f[low..m], power, 0);
        write_chunk(chunk, digits, radix);
    }
    // Trim the first chunk, or pad to the width.
    let zeros = out[start..].iter().take_while(|&&c| c == b'0').count();
    let have = k * digits;
    if width > have {
        out.splice(start..start, std::iter::repeat_n(b'0', width - have));
    } else {
        let extra = if width == 0 { zeros } else { have - width };
        out.drain(start..start + extra);
    }
}

/// Fills `out` with the last digits of `v`.
#[inline(always)]
fn write_chunk(out: &mut [u8], v: u64, radix: u32) {
    if radix == 10 {
        write_padded(out, v);
    } else {
        let end = out.len();
        let mut buf = [b'0'; 64];
        radix_before(&mut buf, 64, v, radix);
        out.copy_from_slice(&buf[64 - end..]);
    }
}

fn write_split(
    out: &mut Vec<u8>,
    mut a: Vec<u64>,
    powers: &Powers,
    mut level: usize,
    radix: u32,
    width: usize,
) {
    a.truncate(trimmed_len(&a));
    if a.len() < TO_TEXT {
        write_small(out, &a, radix, width);
        return;
    }
    // The largest power not above a.
    let power = loop {
        level -= 1;
        let p = &powers.values[level];
        if cmp(p, &a).is_le() {
            break p;
        }
    };
    let mut q = vec![0; a.len() - power.len() + 1];
    let mut r = vec![0; power.len()];
    div_rem(&mut q, &mut r, &a, power);
    drop(a);
    let low = powers.digits << level;
    // The quotient can reach the same power again when `a` tops the table.
    write_split(
        out,
        q,
        powers,
        powers.values.len().min(level + 1),
        radix,
        width.saturating_sub(low),
    );
    write_split(out, r, powers, level, radix, low);
}

/// The value of ASCII `digits`, all valid in `radix` and without separators.
pub fn parse(digits: &[u8], radix: u32) -> Vec<u64> {
    let zeros = digits.iter().take_while(|&&c| c == b'0').count();
    let digits = &digits[zeros..];
    if radix.is_power_of_two() {
        return parse_binary(digits, radix.trailing_zeros());
    }
    let (_, per_limb) = chunk(radix);
    let limbs = digits.len().div_ceil(per_limb);
    if limbs <= FROM_TEXT {
        return parse_small(digits, radix);
    }
    let powers = Powers::new(radix, limbs.div_ceil(2) + 1);
    parse_split(digits, &powers, powers.values.len(), radix)
}

#[inline(always)]
pub fn digit_value(c: u8) -> u32 {
    match c {
        b'0'..=b'9' => (c - b'0') as u32,
        b'a'..=b'z' => (c - b'a') as u32 + 10,
        b'A'..=b'Z' => (c - b'A') as u32 + 10,
        _ => 36,
    }
}

fn parse_binary(digits: &[u8], shift: u32) -> Vec<u64> {
    let mut out = Vec::with_capacity((digits.len() * shift as usize).div_ceil(64));
    let (mut limb, mut bits) = (0u64, 0);
    for &c in digits.iter().rev() {
        let v = digit_value(c) as u64;
        limb |= v << bits;
        bits += shift;
        if bits >= 64 {
            out.push(limb);
            bits -= 64;
            limb = if bits > 0 { v >> (shift - bits) } else { 0 };
        }
    }
    if limb != 0 {
        out.push(limb);
    }
    out.truncate(trimmed_len(&out));
    out
}

/// The value of eight decimal digits, combined pairwise in one register.
#[inline(always)]
fn eight_digits(ascii: [u8; 8]) -> u64 {
    let v = u64::from_le_bytes(ascii) & 0x0F0F_0F0F_0F0F_0F0F;
    let v = v.wrapping_mul(10 << 8 | 1) >> 8 & 0x00FF_00FF_00FF_00FF;
    let v = v.wrapping_mul(100 << 16 | 1) >> 16 & 0x0000_FFFF_0000_FFFF;
    v.wrapping_mul(10_000 << 32 | 1) >> 32
}

fn parse_small(digits: &[u8], radix: u32) -> Vec<u64> {
    let (power, per_limb) = chunk(radix);
    let mut out = Vec::with_capacity(digits.len().div_ceil(per_limb));
    let value = |part: &[u8]| {
        let (words, part) = if radix == 10 {
            part.as_chunks::<8>()
        } else {
            (&[][..], part)
        };
        let words = words
            .iter()
            .fold(0u64, |v, w| v * 100_000_000 + eight_digits(*w));
        part.iter()
            .fold(words, |v, &c| v * radix as u64 + digit_value(c) as u64)
    };
    let (first, rest) = digits.split_at(digits.len() % per_limb);
    if !first.is_empty() {
        out.push(value(first));
    }
    for part in rest.chunks_exact(per_limb) {
        let high = mul_limb_assign(&mut out, power, value(part));
        if out.is_empty() {
            out.push(value(part));
        } else if high != 0 {
            out.push(high);
        }
    }
    out.truncate(trimmed_len(&out));
    out
}

fn parse_split(digits: &[u8], powers: &Powers, mut level: usize, radix: u32) -> Vec<u64> {
    if digits.len() <= FROM_TEXT * powers.digits {
        return parse_small(digits, radix);
    }
    let low = loop {
        level -= 1;
        let low = powers.digits << level;
        if low < digits.len() {
            break low;
        }
    };
    let (a, b) = digits.split_at(digits.len() - low);
    let high = parse_split(a, powers, powers.values.len().min(level + 1), radix);
    let rest = parse_split(b, powers, level, radix);
    let power = &powers.values[level];
    let mut out = vec![0; high.len() + power.len()];
    mul(&mut out, &high, power);
    add_assign(&mut out, &rest);
    out.truncate(trimmed_len(&out));
    out
}
