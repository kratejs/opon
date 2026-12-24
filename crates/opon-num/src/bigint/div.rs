//! Truncated division of naturals: Knuth's algorithm D with a precomputed
//! reciprocal, and Burnikel-Ziegler recursion on top of fast multiplication.

use super::arith::*;
use std::cmp::Ordering;

/// Divisor size in limbs from which recursion pays.
const RECURSIVE: usize = 60;

/// A divisor of one normalised limb (top bit set) with its reciprocal
/// `(2^128 - 1) / d - 2^64` (Möller and Granlund, "Improved division by
/// invariant integers").
#[derive(Clone, Copy)]
pub struct Limb {
    d: u64,
    v: u64,
}

impl Limb {
    #[inline]
    pub const fn new(d: u64) -> Self {
        debug_assert!(d >> 63 == 1);
        Self {
            d,
            v: (u128::MAX / d as u128) as u64,
        }
    }

    /// `(high:low) / d` for `high < d`.
    #[inline(always)]
    pub fn div(self, high: u64, low: u64) -> (u64, u64) {
        let q = self.v as u128 * high as u128 + ((high as u128) << 64 | low as u128);
        let q1 = ((q >> 64) as u64).wrapping_add(1);
        let r = low.wrapping_sub(q1.wrapping_mul(self.d));
        let (q1, r) = if r > q as u64 {
            (q1.wrapping_sub(1), r.wrapping_add(self.d))
        } else {
            (q1, r)
        };
        if r >= self.d {
            (q1 + 1, r - self.d)
        } else {
            (q1, r)
        }
    }
}

/// Divides `a` by a single limb in place; returns the remainder.
pub fn div_limb_assign(a: &mut [u64], d: u64) -> u64 {
    if a.len() <= 2 {
        let mut rem = 0u64;
        for x in a.iter_mut().rev() {
            if rem == 0 {
                (rem, *x) = (*x % d, *x / d);
            } else {
                let t = (rem as u128) << 64 | *x as u128;
                (rem, *x) = ((t % d as u128) as u64, (t / d as u128) as u64);
            }
        }
        return rem;
    }
    let shift = d.leading_zeros();
    let limb = Limb::new(d << shift);
    let mut rem = 0;
    let mut upper = 0;
    // Shift on the fly: each step needs bits of the limb below.
    for x in a.iter_mut().rev() {
        let v = *x;
        let (high, next) = if shift == 0 {
            (upper, 0)
        } else {
            (upper | v >> (64 - shift), v << shift)
        };
        if shift == 0 {
            let (q, r) = limb.div(rem, v);
            *x = q;
            rem = r;
        } else {
            // `high` holds the shifted limb above; it divides first, and its
            // quotient belongs one position up.
            let (q, r) = limb.div(rem, high);
            *x = q;
            rem = r;
            upper = next;
        }
    }
    if shift == 0 {
        return rem;
    }
    // The quotients sit one limb too high.
    let (last, r) = limb.div(rem, upper);
    let n = a.len();
    debug_assert_eq!(a[n - 1], 0);
    a.copy_within(0..n - 1, 1);
    a[0] = last;
    r >> shift
}

/// `a % d` for a single limb.
pub fn rem_limb(a: &[u64], d: u64) -> u64 {
    let shift = d.leading_zeros();
    let limb = Limb::new(d << shift);
    let mut rem = 0u64;
    for &x in a.iter().rev() {
        // `rem < d`, so shifting it left loses nothing.
        let (high, low) = if shift == 0 {
            (rem, x)
        } else {
            (rem << shift | x >> (64 - shift), x << shift)
        };
        rem = limb.div(high, low).1 >> shift;
    }
    rem
}

/// The top two limbs of a normalised divisor, with a reciprocal that gives
/// quotient limbs from three limbs of the dividend.
#[derive(Clone, Copy)]
struct Pair {
    d1: u64,
    d0: u64,
    v: u64,
}

impl Pair {
    fn new(d1: u64, d0: u64) -> Self {
        let mut v = Limb::new(d1).v;
        let mut p = d1.wrapping_mul(v).wrapping_add(d0);
        if p < d0 {
            v -= 1;
            if p >= d1 {
                v -= 1;
                p = p.wrapping_sub(d1);
            }
            p = p.wrapping_sub(d1);
        }
        let t = v as u128 * d0 as u128;
        let (t1, t0) = ((t >> 64) as u64, t as u64);
        let c;
        (p, c) = p.overflowing_add(t1);
        if c {
            v -= 1;
            if (p, t0) >= (d1, d0) {
                v -= 1;
            }
        }
        Self { d1, d0, v }
    }

    /// `(u2:u1:u0) / (d1:d0)` for `(u2:u1) < (d1:d0)`: quotient, remainder.
    #[inline(always)]
    fn div(self, u2: u64, u1: u64, u0: u64) -> (u64, u128) {
        let d = (self.d1 as u128) << 64 | self.d0 as u128;
        let q = self.v as u128 * u2 as u128 + ((u2 as u128) << 64 | u1 as u128);
        let (q1, q0) = ((q >> 64) as u64, q as u64);
        let r1 = u1.wrapping_sub(q1.wrapping_mul(self.d1));
        let mut r = ((r1 as u128) << 64 | u0 as u128)
            .wrapping_sub(self.d0 as u128 * q1 as u128)
            .wrapping_sub(d);
        let mut q1 = q1.wrapping_add(1);
        if (r >> 64) as u64 >= q0 {
            q1 = q1.wrapping_sub(1);
            r = r.wrapping_add(d);
        }
        if r >= d {
            q1 = q1.wrapping_add(1);
            r -= d;
        }
        (q1, r)
    }
}

/// Knuth's algorithm D. Divides `a` by the normalised `d` (at least two
/// limbs), leaving the remainder in `a` and the low quotient limbs in `q`,
/// `q.len() == a.len() - d.len()`. Returns the top quotient bit.
fn schoolbook(q: &mut [u64], a: &mut [u64], d: &[u64], pair: Pair) -> bool {
    let n = d.len();
    let mut top = false;
    let m = a.len() - n;
    if cmp(&a[m..], d) != Ordering::Less {
        sub_assign(&mut a[m..], d);
        top = true;
    }
    let (low, _) = d.split_at(n - 2);
    for i in (0..m).rev() {
        let window = &mut a[i..=i + n];
        let (u2, u1, u0) = (window[n], window[n - 1], window[n - 2]);
        if u2 == pair.d1 && u1 == pair.d0 {
            // The quotient limb is the maximum; the estimate would overflow.
            let borrow = sub_mul_limb(&mut window[..n], d, u64::MAX);
            let (v, under) = window[n].overflowing_sub(borrow);
            window[n] = v;
            q[i] = u64::MAX;
            if under {
                q[i] -= 1;
                let carry = add_assign(&mut window[..n], d);
                window[n] = window[n].wrapping_add(carry as u64);
            }
            continue;
        }
        let (mut quotient, r) = pair.div(u2, u1, u0);
        let borrow = sub_mul_limb(&mut window[..n - 2], low, quotient);
        let (r, under) = r.overflowing_sub(borrow as u128);
        window[n - 2] = r as u64;
        window[n - 1] = (r >> 64) as u64;
        window[n] = 0;
        if under {
            quotient -= 1;
            add_assign(&mut window[..n], d);
        }
        q[i] = quotient;
    }
    top
}

/// Divides `2 n` limbs by `n`; interface as for [`schoolbook`].
fn recursive(q: &mut [u64], a: &mut [u64], d: &[u64], pair: Pair, scratch: &mut [u64]) -> bool {
    let n = d.len();
    if n < RECURSIVE {
        return schoolbook(q, a, d, pair);
    }
    let low = n / 2;
    let high = n - low;
    let mut top = recursive(&mut q[low..], &mut a[2 * low..], &d[low..], pair, scratch);
    correct(
        &mut q[low..],
        &mut a[low..low + n],
        &d[..low],
        d,
        &mut top,
        scratch,
    );
    let mut middle = recursive(
        &mut q[..low],
        &mut a[high..n + low],
        &d[high..],
        pair,
        scratch,
    );
    correct(
        &mut q[..low],
        &mut a[..n],
        &d[..high],
        d,
        &mut middle,
        scratch,
    );
    // The upper half left a remainder below d, so this quotient has no
    // extra bit once corrected.
    debug_assert!(!middle);
    top
}

/// `q` was computed from the top limbs of `d` only: subtracts its product
/// with the ignored limbs `low` and repairs the estimate.
fn correct(
    q: &mut [u64],
    a: &mut [u64],
    low: &[u64],
    d: &[u64],
    top: &mut bool,
    scratch: &mut [u64],
) {
    let product = &mut scratch[..q.len() + low.len()];
    mul(product, q, low);
    let mut borrow = sub_assign(a, product) as i32;
    if *top {
        borrow += sub_assign(&mut a[q.len()..], low) as i32;
    }
    while borrow > 0 {
        if sub_one(q, true) {
            *top = false;
        }
        borrow -= add_assign(a, d) as i32;
    }
}

/// Divides `a` by the normalised `d` of at least two limbs, for a dividend
/// whose top `d.len()` limbs are below `d`. The remainder replaces `a`.
fn div_normalized(q: &mut [u64], a: &mut [u64], d: &[u64]) {
    let n = d.len();
    let pair = Pair::new(d[n - 1], d[n - 2]);
    let mut m = a.len() - n;
    debug_assert_eq!(q.len(), m);
    if n < RECURSIVE || m < RECURSIVE / 2 {
        schoolbook(q, a, d, pair);
        return;
    }
    let mut scratch = vec![0; n];
    // The top block first takes what does not divide evenly.
    while m > 0 {
        let block = if m.is_multiple_of(n) { n } else { m % n };
        m -= block;
        let a = &mut a[m..m + n + block];
        let q = &mut q[m..m + block];
        if block == n {
            recursive(q, a, d, pair, &mut scratch);
        } else {
            // Divide by the top `block` limbs of d, then correct.
            let rest = n - block;
            let mut top = if block >= 2 {
                recursive(q, &mut a[rest..], &d[rest..], pair, &mut scratch)
            } else {
                let limb = Limb::new(d[n - 1]);
                let mut u1 = a[n];
                let top = u1 >= d[n - 1];
                if top {
                    u1 -= d[n - 1];
                }
                let (quotient, r) = limb.div(u1, a[n - 1]);
                q[0] = quotient;
                a[n] = 0;
                a[n - 1] = r;
                top
            };
            correct(q, &mut a[..n], &d[..rest], d, &mut top, &mut scratch);
            debug_assert!(!top);
        }
    }
}

/// `a = q d + r` for `a.len() >= d.len() > 0`, both without leading zeros.
/// `q` has `a.len() - d.len() + 1` limbs; `r` has `d.len()`.
pub fn div_rem(q: &mut [u64], r: &mut [u64], a: &[u64], d: &[u64]) {
    let n = d.len();
    let shift = d[n - 1].leading_zeros();
    if n == 1 {
        q.copy_from_slice(a);
        r[0] = div_limb_assign(q, d[0]);
        return;
    }
    with_scratch(a.len() + 1 + n, |work| {
        let (work, divisor) = work.split_at_mut(a.len() + 1);
        shl(divisor, d, shift);
        work[a.len()] = shl(work, a, shift);
        div_normalized(q, work, divisor);
        shr(r, &work[..n], shift);
    });
}
