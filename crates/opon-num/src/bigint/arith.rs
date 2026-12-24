//! Natural-number primitives on little-endian limb slices: addition,
//! shifts and multiplication from schoolbook to Toom-3.

use super::ntt;
use std::cmp::Ordering;

/// Operand sizes in limbs from which each method wins, measured on x86-64.
const KARATSUBA: usize = 32;
const KARATSUBA_SQUARE: usize = 80;
const TOOM3: usize = 150;
const NTT: usize = 2300;

/// Lends `len` zeroed limbs, from the stack if they are few.
#[inline]
pub fn with_scratch<R>(len: usize, f: impl FnOnce(&mut [u64]) -> R) -> R {
    const FEW: usize = 32;
    if len <= FEW {
        f(&mut [0; FEW][..len])
    } else {
        f(&mut vec![0; len])
    }
}

#[inline(always)]
pub fn trim(a: &[u64]) -> &[u64] {
    &a[..trimmed_len(a)]
}

#[inline(always)]
pub fn trimmed_len(a: &[u64]) -> usize {
    let mut n = a.len();
    while n > 0 && a[n - 1] == 0 {
        n -= 1;
    }
    n
}

/// Compares two numbers without leading zero limbs.
#[inline]
pub fn cmp(a: &[u64], b: &[u64]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

#[inline(always)]
fn adc(a: u64, b: u64, carry: &mut bool) -> u64 {
    let (s, c1) = a.overflowing_add(b);
    let (s, c2) = s.overflowing_add(*carry as u64);
    *carry = c1 | c2;
    s
}

#[inline(always)]
fn sbb(a: u64, b: u64, borrow: &mut bool) -> u64 {
    let (d, b1) = a.overflowing_sub(b);
    let (d, b2) = d.overflowing_sub(*borrow as u64);
    *borrow = b1 | b2;
    d
}

/// Adds a single bit; returns the carry out.
#[inline]
pub fn add_one(a: &mut [u64], carry: bool) -> bool {
    if carry {
        for x in a {
            let c;
            (*x, c) = x.overflowing_add(1);
            if !c {
                return false;
            }
        }
    }
    carry
}

#[inline]
pub fn sub_one(a: &mut [u64], borrow: bool) -> bool {
    if borrow {
        for x in a {
            let b;
            (*x, b) = x.overflowing_sub(1);
            if !b {
                return false;
            }
        }
    }
    borrow
}

/// `a += b` for `a.len() >= b.len()`.
#[inline]
pub fn add_assign(a: &mut [u64], b: &[u64]) -> bool {
    let (low, high) = a.split_at_mut(b.len());
    let mut carry = false;
    for (x, &y) in low.iter_mut().zip(b) {
        *x = adc(*x, y, &mut carry);
    }
    add_one(high, carry)
}

/// `a -= b` for `a.len() >= b.len()`.
#[inline]
pub fn sub_assign(a: &mut [u64], b: &[u64]) -> bool {
    let (low, high) = a.split_at_mut(b.len());
    let mut borrow = false;
    for (x, &y) in low.iter_mut().zip(b) {
        *x = sbb(*x, y, &mut borrow);
    }
    sub_one(high, borrow)
}

/// `out = a + b` for `a.len() >= b.len()`, `out.len() == a.len()`.
#[inline]
pub fn add(out: &mut [u64], a: &[u64], b: &[u64]) -> bool {
    let (al, ah) = a.split_at(b.len());
    let (ol, oh) = out[..a.len()].split_at_mut(b.len());
    let mut carry = false;
    for ((o, &x), &y) in ol.iter_mut().zip(al).zip(b) {
        *o = adc(x, y, &mut carry);
    }
    oh.copy_from_slice(ah);
    add_one(oh, carry)
}

/// `out = a - b` for `a.len() >= b.len()`, `out.len() == a.len()`.
#[inline]
pub fn sub(out: &mut [u64], a: &[u64], b: &[u64]) -> bool {
    let (al, ah) = a.split_at(b.len());
    let (ol, oh) = out[..a.len()].split_at_mut(b.len());
    let mut borrow = false;
    for ((o, &x), &y) in ol.iter_mut().zip(al).zip(b) {
        *o = sbb(x, y, &mut borrow);
    }
    oh.copy_from_slice(ah);
    sub_one(oh, borrow)
}

/// `out = |a - b|` for operands of any length up to `out.len()`; returns
/// whether `a < b`.
fn sub_abs(out: &mut [u64], a: &[u64], b: &[u64]) -> bool {
    let (ta, tb) = (trim(a), trim(b));
    let less = cmp(ta, tb) == Ordering::Less;
    let (big, small) = if less { (tb, ta) } else { (ta, tb) };
    sub(&mut out[..big.len()], big, small);
    out[big.len()..].fill(0);
    less
}

/// `out = a << n` for `n < 64`; returns the bits shifted out.
#[inline]
pub fn shl(out: &mut [u64], a: &[u64], n: u32) -> u64 {
    if n == 0 {
        out[..a.len()].copy_from_slice(a);
        return 0;
    }
    let mut carry = 0;
    for (o, &x) in out.iter_mut().zip(a) {
        *o = x << n | carry;
        carry = x >> (64 - n);
    }
    carry
}

/// `out = a >> n` for `n < 64`.
#[inline]
pub fn shr(out: &mut [u64], a: &[u64], n: u32) {
    if n == 0 {
        out[..a.len()].copy_from_slice(a);
        return;
    }
    for i in 0..a.len() {
        let high = a.get(i + 1).map_or(0, |h| h << (64 - n));
        out[i] = a[i] >> n | high;
    }
}

pub fn shr_assign(a: &mut [u64], n: u32) {
    if n == 0 {
        return;
    }
    let mut high = 0;
    for x in a.iter_mut().rev() {
        let v = *x;
        *x = v >> n | high;
        high = v << (64 - n);
    }
}

/// `out = a * b + carry`; returns the high limb.
#[inline]
pub fn mul_limb(out: &mut [u64], a: &[u64], b: u64, mut carry: u64) -> u64 {
    for (o, &x) in out.iter_mut().zip(a) {
        let t = x as u128 * b as u128 + carry as u128;
        *o = t as u64;
        carry = (t >> 64) as u64;
    }
    carry
}

/// `a = a * b + carry`; returns the high limb.
#[inline]
pub fn mul_limb_assign(a: &mut [u64], b: u64, mut carry: u64) -> u64 {
    for x in a {
        let t = *x as u128 * b as u128 + carry as u128;
        *x = t as u64;
        carry = (t >> 64) as u64;
    }
    carry
}

/// `out += a * b`; returns the high limb.
#[inline]
pub fn add_mul_limb(out: &mut [u64], a: &[u64], b: u64) -> u64 {
    let mut carry = 0;
    #[cfg(target_arch = "x86_64")]
    let (out, a) = {
        // Four limbs at a time, the low and high halves in one carry chain
        // and the sum with `out` in another. The compiler does not find
        // these chains by itself.
        use std::arch::x86_64::_addcarry_u64 as adc;
        let (mut c1, mut c2) = (0, 0);
        let (blocks, rest) = out[..a.len()].as_chunks_mut::<4>();
        let (x, x_rest) = a.as_chunks::<4>();
        for (o, x) in blocks.iter_mut().zip(x) {
            let [p0, p1, p2, p3] = x.map(|x| x as u128 * b as u128);
            let mut t = [0; 4];
            c1 = adc(c1, p0 as u64, carry, &mut t[0]);
            c1 = adc(c1, p1 as u64, (p0 >> 64) as u64, &mut t[1]);
            c1 = adc(c1, p2 as u64, (p1 >> 64) as u64, &mut t[2]);
            c1 = adc(c1, p3 as u64, (p2 >> 64) as u64, &mut t[3]);
            c2 = adc(c2, t[0], o[0], &mut o[0]);
            c2 = adc(c2, t[1], o[1], &mut o[1]);
            c2 = adc(c2, t[2], o[2], &mut o[2]);
            c2 = adc(c2, t[3], o[3], &mut o[3]);
            carry = (p3 >> 64) as u64;
        }
        // The true high limb includes both carries, so this cannot wrap.
        carry += c1 as u64 + c2 as u64;
        (rest, x_rest)
    };
    for (o, &x) in out.iter_mut().zip(a) {
        let t = x as u128 * b as u128 + *o as u128 + carry as u128;
        *o = t as u64;
        carry = (t >> 64) as u64;
    }
    carry
}

/// `out += a * (b1:b0)` where `out.len() == a.len() + 2` and the top two
/// limbs of `out` are overwritten.
#[inline]
fn add_mul_two(out: &mut [u64], a: &[u64], b0: u64, b1: u64) {
    let n = a.len();
    let (mut c0, mut c1) = (0u64, 0u64);
    let mut previous = 0u64;
    let (low, top) = out.split_at_mut(n);
    for (o, &x) in low.iter_mut().zip(a) {
        // Two interleaved rows, the second one limb behind.
        let t0 = x as u128 * b0 as u128 + *o as u128 + c0 as u128;
        let t1 = previous as u128 * b1 as u128 + (t0 as u64) as u128 + c1 as u128;
        previous = x;
        *o = t1 as u64;
        c0 = (t0 >> 64) as u64;
        c1 = (t1 >> 64) as u64;
    }
    let t = previous as u128 * b1 as u128 + c0 as u128 + c1 as u128;
    top[0] = t as u64;
    top[1] = (t >> 64) as u64;
}

/// `out -= a * b`; returns the borrow limb.
#[inline]
pub fn sub_mul_limb(out: &mut [u64], a: &[u64], b: u64) -> u64 {
    let mut carry = 0u64;
    for (o, &x) in out.iter_mut().zip(a) {
        let t = x as u128 * b as u128 + carry as u128;
        let (d, borrow) = o.overflowing_sub(t as u64);
        *o = d;
        carry = (t >> 64) as u64 + borrow as u64;
    }
    carry
}

fn mul_schoolbook(out: &mut [u64], a: &[u64], b: &[u64]) {
    let n = a.len();
    let mut i = 0;
    if b.len() % 2 == 1 {
        out[n] = mul_limb(&mut out[..n], a, b[0], 0);
        i = 1;
    } else {
        out[..n].fill(0);
    }
    if cfg!(target_arch = "x86_64") && n >= 12 {
        // Longer rows favour the carry chains of the one-row loop.
        while i < b.len() {
            out[i + n] = add_mul_limb(&mut out[i..i + n], a, b[i]);
            i += 1;
        }
        return;
    }
    while i < b.len() {
        add_mul_two(&mut out[i..i + n + 2], a, b[i], b[i + 1]);
        i += 2;
    }
}

fn square_schoolbook(out: &mut [u64], a: &[u64]) {
    let n = a.len();
    // Each cross product once, then doubled, then the squares.
    out[0] = 0;
    out[n] = mul_limb(&mut out[1..n], &a[1..], a[0], 0);
    for i in 1..n {
        out[n + i] = add_mul_limb(&mut out[2 * i + 1..n + i], &a[i + 1..], a[i]);
    }
    let mut high = 0;
    let mut carry = false;
    for (pair, &x) in out.as_chunks_mut::<2>().0.iter_mut().zip(a) {
        let square = x as u128 * x as u128;
        let low = pair[0] << 1 | high;
        let next = pair[1] << 1 | pair[0] >> 63;
        high = pair[1] >> 63;
        pair[0] = adc(low, square as u64, &mut carry);
        pair[1] = adc(next, (square >> 64) as u64, &mut carry);
    }
}

/// `out = a * b` where `out.len() == a.len() + b.len()`.
pub fn mul(out: &mut [u64], a: &[u64], b: &[u64]) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    let (a, b) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let n = b.len();
    if n < KARATSUBA {
        if n == 0 {
            out.fill(0);
        } else {
            mul_schoolbook(out, a, b);
        }
        return;
    }
    let square = std::ptr::eq(a, b);
    if n >= NTT {
        // One operand much longer: transforms of the shorter length suffice.
        if a.len() < 4 * n {
            ntt::mul(out, a, b);
            return;
        }
    } else if a.len() == n {
        let mut scratch = vec![0; scratch_len(n)];
        if square {
            square_equal(out, a, &mut scratch);
        } else {
            mul_equal(out, a, b, &mut scratch);
        }
        return;
    }
    // Slice the long operand into pieces the short one's size.
    let size = if n >= NTT { 2 * n } else { n };
    let mut scratch = vec![0; if n < NTT { scratch_len(n) } else { 0 }];
    let mut piece = vec![0; size + n];
    out[..n].fill(0);
    for (i, chunk) in a.chunks(size).enumerate() {
        let product = &mut piece[..chunk.len() + n];
        if chunk.len() == n && n < NTT {
            mul_equal(product, chunk, b, &mut scratch);
        } else {
            mul(product, chunk, b);
        }
        let out = &mut out[i * size..i * size + chunk.len() + n];
        let (low, high) = product.split_at(n);
        let carry = add_assign(&mut out[..n], low);
        out[n..].copy_from_slice(high);
        add_one(&mut out[n..], carry);
    }
}

/// `out = a * a` where `out.len() == 2 * a.len()`.
pub fn square(out: &mut [u64], a: &[u64]) {
    if (1..KARATSUBA_SQUARE).contains(&a.len()) {
        square_schoolbook(out, a);
    } else {
        // Recognises identical slices.
        mul(out, a, a);
    }
}

fn scratch_len(n: usize) -> usize {
    // Karatsuba uses 4 ceil(n/2) + S(ceil(n/2)), Toom-3 less than 7 n / 3 + ...
    6 * n + 512
}

fn mul_equal(out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
    let n = a.len();
    if n < KARATSUBA {
        mul_schoolbook(out, a, b);
    } else if n < TOOM3 {
        karatsuba(out, a, b, scratch);
    } else {
        toom3(out, a, b, scratch);
    }
}

fn square_equal(out: &mut [u64], a: &[u64], scratch: &mut [u64]) {
    let n = a.len();
    if n < KARATSUBA_SQUARE {
        square_schoolbook(out, a);
    } else if n < TOOM3 {
        karatsuba_square(out, a, scratch);
    } else {
        toom3(out, a, a, scratch);
    }
}

/// Adds the middle product: `out[h..] += z0 + z2 ∓ mid`, where `z0` and `z2`
/// already sit in the two halves of `out`.
fn karatsuba_combine(out: &mut [u64], h: usize, mid: &[u64], sum: &mut [u64], subtract: bool) {
    let mut carry = 0i64;
    {
        let (z0, z2) = out.split_at(2 * h);
        carry += add(sum, z0, z2) as i64;
    }
    if subtract {
        carry -= sub_assign(sum, mid) as i64;
    } else {
        carry += add_assign(sum, mid) as i64;
    }
    let len = out.len();
    let end = (3 * h).min(len);
    // The true middle term fits below `end` when `end` is the top.
    let c = add_assign(&mut out[h..end], &sum[..end - h]);
    let c = carry + c as i64;
    if end < len {
        add_limb(&mut out[end..], c as u64);
    }
}

fn add_limb(a: &mut [u64], v: u64) {
    let c;
    (a[0], c) = a[0].overflowing_add(v);
    add_one(&mut a[1..], c);
}

fn karatsuba(out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
    let n = a.len();
    let h = n.div_ceil(2);
    let (a0, a1) = a.split_at(h);
    let (b0, b1) = b.split_at(h);
    let (mid, rest) = scratch.split_at_mut(2 * h);
    let (sum, rest) = rest.split_at_mut(2 * h);
    let negative = {
        let (da, db) = out[..2 * h].split_at_mut(h);
        let s = sub_abs(da, a0, a1) != sub_abs(db, b0, b1);
        mul_equal(mid, da, db, rest);
        s
    };
    mul_equal(&mut out[..2 * h], a0, b0, rest);
    mul_equal(&mut out[2 * h..], a1, b1, rest);
    karatsuba_combine(out, h, mid, sum, !negative);
}

fn karatsuba_square(out: &mut [u64], a: &[u64], scratch: &mut [u64]) {
    let n = a.len();
    let h = n.div_ceil(2);
    let (a0, a1) = a.split_at(h);
    let (mid, rest) = scratch.split_at_mut(2 * h);
    let (sum, rest) = rest.split_at_mut(2 * h);
    sub_abs(&mut out[..h], a0, a1);
    square_equal(mid, &out[..h], rest);
    square_equal(&mut out[..2 * h], a0, rest);
    square_equal(&mut out[2 * h..], a1, rest);
    karatsuba_combine(out, h, mid, sum, true);
}

/// Exact division by three.
fn div3(a: &mut [u64]) {
    const INVERSE: u64 = 0xAAAA_AAAA_AAAA_AAAB;
    let mut borrow = 0u64;
    for x in a {
        let (d, b) = x.overflowing_sub(borrow);
        let q = d.wrapping_mul(INVERSE);
        *x = q;
        // The part of 3 q above this limb.
        borrow = b as u64 + ((q as u128 * 3) >> 64) as u64;
    }
}

/// Toom-Cook with evaluation points 0, 1, -1, 2 and infinity.
fn toom3(out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
    let is_square = std::ptr::eq(a, b);
    let n = a.len();
    let k = n.div_ceil(3);
    let w = k + 1;
    /// `p1 = x0 + x1 + x2`, `m1 = |x0 - x1 + x2|`, `p2 = x0 + 2 x1 + 4 x2`;
    /// returns the sign of `m1`.
    fn evaluate(x: &[u64], k: usize, p1: &mut [u64], m1: &mut [u64], p2: &mut [u64]) -> bool {
        let (x0, x1, x2) = (&x[..k], &x[k..2 * k], &x[2 * k..]);
        // p2 = ((x2 * 2) + x1) * 2 + x0
        p2[..x2.len()].copy_from_slice(x2);
        p2[x2.len()..].fill(0);
        mul_limb_assign(p2, 2, 0);
        add_assign(p2, x1);
        mul_limb_assign(p2, 2, 0);
        add_assign(p2, x0);
        p1[k] = add(&mut p1[..k], x0, x2) as u64;
        let negative = sub_abs(m1, p1, x1);
        add_assign(p1, x1);
        negative
    }
    let (ea, rest) = scratch.split_at_mut(3 * w);
    let (eb, rest) = rest.split_at_mut(if is_square { 0 } else { 3 * w });
    let (a1, t) = ea.split_at_mut(w);
    let (am, a2) = t.split_at_mut(w);
    let mut negative = evaluate(a, k, a1, am, a2);
    let (r1, rest) = rest.split_at_mut(2 * w);
    let (rm, rest) = rest.split_at_mut(2 * w);
    let (r2, rest) = rest.split_at_mut(2 * w);
    if is_square {
        negative = false;
        square_equal(r1, a1, rest);
        square_equal(rm, am, rest);
        square_equal(r2, a2, rest);
        square_equal(&mut out[..2 * k], &a[..k], rest);
        square_equal(&mut out[4 * k..], &a[2 * k..], rest);
    } else {
        let (b1, t) = eb.split_at_mut(w);
        let (bm, b2) = t.split_at_mut(w);
        negative ^= evaluate(b, k, b1, bm, b2);
        mul_equal(r1, a1, b1, rest);
        mul_equal(rm, am, bm, rest);
        mul_equal(r2, a2, b2, rest);
        mul_equal(&mut out[..2 * k], &a[..k], &b[..k], rest);
        mul_equal(&mut out[4 * k..], &a[2 * k..], &b[2 * k..], rest);
    }
    // Interpolate c1, c2, c3 from
    //   r1 = c0 + c1 + c2 + c3 + c4,  rm = c0 - c1 + c2 - c3 + c4,
    //   r2 = c0 + 2 c1 + 4 c2 + 8 c3 + 16 c4.
    // Every intermediate value below is non-negative.
    // r2 = (r2 - rm) / 3 = c1 + c2 + 3 c3 + 5 c4
    if negative {
        add_assign(r2, rm);
    } else {
        sub_assign(r2, rm);
    }
    div3(r2);
    // rm = (r1 - rm) / 2 = c1 + c3
    if negative {
        add_assign(rm, r1);
    } else {
        let mut borrow = false;
        for (m, &p) in rm.iter_mut().zip(r1.iter()) {
            *m = sbb(p, *m, &mut borrow);
        }
    }
    shr_assign(rm, 1);
    // r1 = r1 - c0 = c1 + c2 + c3 + c4
    sub_assign(r1, &out[..2 * k]);
    // r2 = (r2 - r1) / 2 - 2 c4 = c3
    sub_assign(r2, r1);
    shr_assign(r2, 1);
    let c4 = &out[4 * k..];
    let borrow = sub_twice(r2, c4);
    debug_assert!(!borrow);
    // r1 = r1 - rm - c4 = c2
    sub_assign(r1, rm);
    sub_assign(r1, c4);
    // rm = rm - r2 = c1
    sub_assign(rm, r2);

    out[2 * k..4 * k].copy_from_slice(&r1[..2 * k]);
    add_limb(&mut out[4 * k..], r1[2 * k]);
    add_assign(&mut out[k..], trim(rm));
    add_assign(&mut out[3 * k..], trim(r2));
}

/// `a -= 2 b`.
fn sub_twice(a: &mut [u64], b: &[u64]) -> bool {
    let (low, high) = a.split_at_mut(b.len());
    let mut borrow = false;
    let mut top = 0;
    for (x, &y) in low.iter_mut().zip(b) {
        *x = sbb(*x, y << 1 | top, &mut borrow);
        top = y >> 63;
    }
    if let Some((first, rest)) = high.split_first_mut() {
        *first = sbb(*first, top, &mut borrow);
        return sub_one(rest, borrow);
    }
    borrow || top != 0
}

#[cfg(test)]
mod tuning {
    use super::*;
    use std::time::Instant;

    fn best(mut f: impl FnMut()) -> f64 {
        let mut best = f64::INFINITY;
        let start = Instant::now();
        while start.elapsed().as_millis() < 60 {
            let t = Instant::now();
            f();
            best = best.min(t.elapsed().as_nanos() as f64);
        }
        best / 1000.0
    }

    /// Prints microseconds per method; run it alone with `--ignored`.
    #[test]
    #[ignore = "for choosing thresholds"]
    fn multiplication() {
        let mut x = 1u64;
        let mut limbs = |n: usize| -> Vec<u64> {
            (0..n)
                .map(|_| {
                    x = x
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    x ^ x >> 31
                })
                .collect()
        };
        for n in [
            16, 20, 24, 28, 32, 40, 48, 64, 96, 128, 160, 200, 256, 384, 512, 768, 1000, 1250,
            1563, 1900, 2400, 3200, 4800, 9600, 19200,
        ] {
            let (a, b) = (limbs(n), limbs(n));
            let mut out = vec![0; 2 * n];
            let mut scratch = vec![0; scratch_len(n)];
            let mut line = format!("{n}:");
            if n <= 96 {
                line += &format!(
                    " school {:.3} sq {:.3}",
                    best(|| mul_schoolbook(&mut out, &a, &b)),
                    best(|| square_schoolbook(&mut out, &a))
                );
            }
            if (24..5000).contains(&n) {
                line += &format!(
                    " kara {:.3} sq {:.3}",
                    best(|| karatsuba(&mut out, &a, &b, &mut scratch)),
                    best(|| karatsuba_square(&mut out, &a, &mut scratch))
                );
            }
            if (64..5000).contains(&n) {
                line += &format!(
                    " toom {:.3}",
                    best(|| toom3(&mut out, &a, &b, &mut scratch))
                );
            }
            if n >= 500 {
                line += &format!(" ntt {:.3}", best(|| ntt::mul(&mut out, &a, &b)));
            }
            println!("{line}");
        }
    }
}
