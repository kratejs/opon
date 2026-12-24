//! Multiplication of huge numbers by number-theoretic transforms.
//!
//! Operands are cut into 80-bit digits. Their cyclic convolution is computed
//! modulo three 62-bit primes and joined by the Chinese remainder theorem;
//! its terms stay below 2^160 times the digit count, well under the product
//! of the primes. Transforms have length 2^k or 3 * 2^k.

/// Bytes per digit.
const DIGIT: usize = 10;

/// Sub-transforms up to this length run level by level inside the L1 cache.
const LEAF: usize = 1 << 11;

/// Arithmetic modulo a prime below 2^62 in Montgomery form with R = 2^64.
/// "Lazy" values lie in `0..4p`.
#[derive(Clone, Copy)]
struct Field {
    p: u64,
    /// `p^-1 mod 2^64`.
    inverse: u64,
    r2: u64,
    /// A primitive root.
    generator: u64,
}

const P: [u64; 3] = [
    0x3FFF_FFFC_A800_0001,
    0x3FFF_FFFC_7800_0001,
    0x3FFF_FFFA_C800_0001,
];
const FIELDS: [Field; 3] = [
    Field::new(P[0], 13),
    Field::new(P[1], 11),
    Field::new(P[2], 7),
];

impl Field {
    const fn new(p: u64, generator: u64) -> Self {
        let mut inverse = p;
        let mut i = 0;
        while i < 5 {
            inverse = inverse.wrapping_mul(2u64.wrapping_sub(p.wrapping_mul(inverse)));
            i += 1;
        }
        let r = ((1u128 << 64) % p as u128) as u64;
        let r2 = (r as u128 * r as u128 % p as u128) as u64;
        Self {
            p,
            inverse,
            r2,
            generator,
        }
    }

    /// `a b / R` in `0..2p`, for `a b < p 2^64`.
    #[inline(always)]
    fn mul(self, a: u64, b: u64) -> u64 {
        let t = a as u128 * b as u128;
        let q = (t as u64).wrapping_mul(self.inverse);
        let h = ((q as u128 * self.p as u128) >> 64) as u64;
        (t >> 64) as u64 + self.p - h
    }

    /// Brings a value below `4p` under `2p`.
    #[inline(always)]
    fn half_reduce(self, a: u64) -> u64 {
        a.min(a.wrapping_sub(2 * self.p))
    }

    #[inline(always)]
    fn reduce(self, a: u64) -> u64 {
        let a = self.half_reduce(a);
        a.min(a.wrapping_sub(self.p))
    }

    fn to_montgomery(self, a: u64) -> u64 {
        self.reduce(self.mul(a, self.r2))
    }

    /// `a^e` for `a` and the result in Montgomery form.
    fn pow(self, mut a: u64, mut e: u64) -> u64 {
        let mut r = self.to_montgomery(1);
        while e > 0 {
            if e & 1 == 1 {
                r = self.reduce(self.mul(r, a));
            }
            a = self.reduce(self.mul(a, a));
            e >>= 1;
        }
        r
    }

    /// The inverse of `a mod p`, in Montgomery form.
    fn inverse_of(self, a: u64) -> u64 {
        self.pow(self.to_montgomery(a), self.p - 2)
    }
}

/// Twiddle factors in bit-reversed order, which makes block `s` of every
/// level use `w[s]`. Large indices are products of two smaller tables.
struct Roots {
    low: Vec<u64>,
    high: Vec<u64>,
    shift: u32,
}

impl Roots {
    /// For blocks `0..count` where `count` is a power of two.
    fn new(f: Field, count: usize, inverse: bool) -> Self {
        let bits = count.trailing_zeros();
        let shift = bits.min(11);
        let mut g = f.to_montgomery(f.generator);
        if inverse {
            g = f.pow(g, f.p - 2);
        }
        // Bit i of the index stands for a root of order 2^(i + 2).
        let table = |from: u32, bits: u32| {
            let mut t = vec![f.to_montgomery(1); 1 << bits];
            for i in 0..bits {
                let root = f.pow(g, (f.p - 1) >> (from + i + 2));
                for j in 0..1 << i {
                    t[(1 << i) + j] = f.reduce(f.mul(t[j], root));
                }
            }
            t
        };
        Self {
            low: table(0, shift),
            high: table(shift, bits - shift),
            shift,
        }
    }

    #[inline(always)]
    fn get(&self, f: Field, s: usize) -> u64 {
        if s < self.low.len() {
            self.low[s]
        } else {
            let high = self.high[s >> self.shift];
            f.reduce(f.mul(high, self.low[s & (self.low.len() - 1)]))
        }
    }

    /// The factors for two levels from block `s` on.
    #[inline(always)]
    fn triple(&self, f: Field, s: usize) -> [u64; 3] {
        [self.get(f, s), self.get(f, 2 * s), self.get(f, 2 * s + 1)]
    }
}

/// Two levels of [`forward`] at once, which halves the memory traffic.
#[inline(always)]
fn forward4(f: Field, a: &mut [u64], w: [u64; 3]) {
    let quarter = a.len() / 4;
    let (x0, rest) = a.split_at_mut(quarter);
    let (x1, rest) = rest.split_at_mut(quarter);
    let (x2, x3) = rest.split_at_mut(quarter);
    let p2 = 2 * f.p;
    for (((x0, x1), x2), x3) in x0.iter_mut().zip(x1).zip(x2).zip(x3) {
        let (a0, a1) = (f.half_reduce(*x0), f.half_reduce(*x1));
        let (a2, a3) = (f.mul(*x2, w[0]), f.mul(*x3, w[0]));
        let (b0, b2) = (f.half_reduce(a0 + a2), f.half_reduce(a0 + p2 - a2));
        let (b1, b3) = (f.mul(a1 + a3, w[1]), f.mul(a1 + p2 - a3, w[2]));
        *x0 = b0 + b1;
        *x1 = b0 + p2 - b1;
        *x2 = b2 + b3;
        *x3 = b2 + p2 - b3;
    }
}

/// Undoes [`forward4`], up to a factor of four.
#[inline(always)]
fn backward4(f: Field, a: &mut [u64], w: [u64; 3]) {
    let quarter = a.len() / 4;
    let (x0, rest) = a.split_at_mut(quarter);
    let (x1, rest) = rest.split_at_mut(quarter);
    let (x2, x3) = rest.split_at_mut(quarter);
    let p2 = 2 * f.p;
    for (((x0, x1), x2), x3) in x0.iter_mut().zip(x1).zip(x2).zip(x3) {
        let (a0, a1) = (f.half_reduce(*x0), f.half_reduce(*x1));
        let (a2, a3) = (f.half_reduce(*x2), f.half_reduce(*x3));
        let (b0, b1) = (f.half_reduce(a0 + a1), f.mul(a0 + p2 - a1, w[1]));
        let (b2, b3) = (f.half_reduce(a2 + a3), f.mul(a2 + p2 - a3, w[2]));
        *x0 = b0 + b2;
        *x1 = b1 + b3;
        *x2 = f.mul(b0 + p2 - b2, w[0]);
        *x3 = f.mul(b1 + p2 - b3, w[0]);
    }
}

/// Decimation in frequency of block `s`: lazy in, lazy out, bit-reversed.
fn forward(f: Field, a: &mut [u64], roots: &Roots, s: usize) {
    if a.len() > LEAF {
        forward4(f, a, roots.triple(f, s));
        let quarter = a.len() / 4;
        for (i, part) in a.chunks_exact_mut(quarter).enumerate() {
            forward(f, part, roots, 4 * s + i);
        }
        return;
    }
    let mut len = a.len();
    let mut s = s;
    if len.trailing_zeros() % 2 == 1 {
        let w = roots.get(f, s);
        let (x, y) = a.split_at_mut(len / 2);
        for (x, y) in x.iter_mut().zip(y) {
            let (u, v) = (f.half_reduce(*x), f.mul(*y, w));
            *x = u + v;
            *y = u + 2 * f.p - v;
        }
        len /= 2;
        s *= 2;
    }
    while len >= 4 {
        for (i, block) in a.chunks_exact_mut(len).enumerate() {
            forward4(f, block, roots.triple(f, s + i));
        }
        len /= 4;
        s *= 4;
    }
}

/// The inverse of [`forward`], up to a factor of the length.
fn backward(f: Field, a: &mut [u64], roots: &Roots, s: usize) {
    if a.len() > LEAF {
        let quarter = a.len() / 4;
        for (i, part) in a.chunks_exact_mut(quarter).enumerate() {
            backward(f, part, roots, 4 * s + i);
        }
        backward4(f, a, roots.triple(f, s));
        return;
    }
    let mut len = 4;
    while len <= a.len() {
        let s = s * (a.len() / len);
        for (i, block) in a.chunks_exact_mut(len).enumerate() {
            backward4(f, block, roots.triple(f, s + i));
        }
        len *= 4;
    }
    if a.len().trailing_zeros() % 2 == 1 {
        let w = roots.get(f, s);
        let (x, y) = a.split_at_mut(a.len() / 2);
        for (x, y) in x.iter_mut().zip(y) {
            let (u, v) = (f.half_reduce(*x), f.half_reduce(*y));
            *x = u + v;
            *y = f.mul(u + 2 * f.p - v, w);
        }
    }
}

/// The digits of `a` modulo `p`, as lazy values.
///
/// Data stays in ordinary form throughout: only constants are in Montgomery
/// form, and a product with one of those is an ordinary product.
fn load(f: Field, a: &[u64], out: &mut [u64]) {
    const LOW: u32 = 60;
    let digits = (a.len() * 8).div_ceil(DIGIT);
    let limb = |i: usize| a.get(i).copied().unwrap_or(0);
    let power = f.to_montgomery(1 << LOW);
    for (i, o) in out[..digits].iter_mut().enumerate() {
        let byte = i * DIGIT;
        let (at, shift) = (byte / 8, byte as u32 % 8 * 8);
        let wide = limb(at) as u128 | (limb(at + 1) as u128) << 64;
        let mut digit = wide >> shift;
        if shift > 48 {
            digit |= (limb(at + 2) as u128) << (128 - shift);
        }
        let low = digit as u64 & ((1 << LOW) - 1);
        let high = (digit >> LOW) as u64 & ((1 << (80 - LOW)) - 1);
        *o = low + f.mul(high, power);
    }
    out[digits..].fill(0);
}

/// The factors for transforms of length `3 m`: `w` of order 3, and the powers
/// of `t` and `t^2`, `t` of order `3 m`, that make the three parts cyclic.
struct Third {
    w: u64,
    powers: Vec<[u64; 2]>,
}

impl Third {
    fn new(f: Field, m: usize, inverse: bool) -> Self {
        let mut t = f.pow(f.to_montgomery(f.generator), (f.p - 1) / (3 * m as u64));
        if inverse {
            t = f.pow(t, f.p - 2);
        }
        let mut powers = Vec::with_capacity(m);
        // Eight independent chains, since one would wait for each product.
        let mut chains = [f.to_montgomery(1); 8];
        for i in 1..8 {
            chains[i] = f.reduce(f.mul(chains[i - 1], t));
        }
        let step = f.reduce(f.mul(chains[7], t));
        while powers.len() < m {
            for c in &mut chains {
                powers.push([*c, f.reduce(f.mul(*c, *c))]);
                *c = f.reduce(f.mul(*c, step));
            }
        }
        powers.truncate(m);
        Self {
            w: f.pow(t, m as u64),
            powers,
        }
    }

    /// `a + b + c`, `a + b w + c w^2` and `a + b w^2 + c w`, all below `4p`.
    #[inline(always)]
    fn butterfly(&self, f: Field, a: u64, b: u64, c: u64) -> [u64; 3] {
        let (a, b, c) = (f.reduce(a), f.reduce(b), f.reduce(c));
        // w^2 = -1 - w leaves a single product.
        let v = f.reduce(f.mul(b + f.p - c, self.w));
        [a + b + c, a + f.p - c + v, a + 2 * f.p - b - v]
    }

    /// Splits a transform of length `3 m` into three of length `m`: part `j`
    /// holds the residue modulo `x^m - w^j`.
    fn split(&self, f: Field, a: &mut [u64]) {
        let (x, rest) = a.split_at_mut(self.powers.len());
        let (y, z) = rest.split_at_mut(self.powers.len());
        for (((x, y), z), t) in x.iter_mut().zip(y).zip(z).zip(&self.powers) {
            let [u, v, w] = self.butterfly(f, *x, *y, *z);
            (*x, *y, *z) = (u, f.mul(v, t[0]), f.mul(w, t[1]));
        }
    }

    /// The inverse of [`Third::split`] when built from the inverse root, up
    /// to a factor of three.
    fn join(&self, f: Field, a: &mut [u64]) {
        let (x, rest) = a.split_at_mut(self.powers.len());
        let (y, z) = rest.split_at_mut(self.powers.len());
        for (((x, y), z), t) in x.iter_mut().zip(y).zip(z).zip(&self.powers) {
            [*x, *y, *z] = self.butterfly(f, *x, f.mul(*y, t[0]), f.mul(*z, t[1]));
        }
    }
}

/// The cyclic convolution of `a` and `b` modulo one prime.
fn convolve(f: Field, a: &[u64], b: &[u64], n: usize, scratch: &mut [u64]) -> Vec<u64> {
    let thirds = n.is_multiple_of(3);
    let part = if thirds { n / 3 } else { n };
    let roots = Roots::new(f, part / 2, false);
    let third = thirds.then(|| Third::new(f, part, false));
    let transform = |v: &[u64], out: &mut [u64]| {
        load(f, v, out);
        if let Some(third) = &third {
            third.split(f, out);
        }
        for block in out.chunks_exact_mut(part) {
            forward(f, block, &roots, 0);
        }
    };
    let mut x = vec![0; n];
    transform(a, &mut x);
    // Undoes the factor n, and the R a product of two ordinary values loses.
    let scale = f.to_montgomery(f.inverse_of(n as u64));
    if std::ptr::eq(a, b) {
        for x in &mut x {
            let v = f.half_reduce(*x);
            *x = f.mul(f.mul(v, f.reduce(v)), scale);
        }
    } else {
        transform(b, scratch);
        for (x, y) in x.iter_mut().zip(scratch) {
            *x = f.mul(f.mul(*x, f.reduce(*y)), scale);
        }
    }
    drop((roots, third));
    let roots = Roots::new(f, part / 2, true);
    for block in x.chunks_exact_mut(part) {
        backward(f, block, &roots, 0);
    }
    if thirds {
        Third::new(f, part, true).join(f, &mut x);
    }
    for x in &mut x {
        *x = f.reduce(*x);
    }
    x
}

/// `out = a * b` where `out.len() == a.len() + b.len()`.
pub fn mul(out: &mut [u64], a: &[u64], b: &[u64]) {
    let count = |v: &[u64]| (v.len() * 8).div_ceil(DIGIT);
    let terms = count(a) + count(b);
    let mut n = terms.next_power_of_two();
    if n / 4 * 3 >= terms {
        n = n / 4 * 3;
    }
    let mut scratch = vec![0; if std::ptr::eq(a, b) { 0 } else { n }];
    let [r0, r1, r2] = FIELDS.map(|f| convolve(f, a, b, n, &mut scratch));
    drop(scratch);

    // Garner: v = x0 + p0 x1 + p0 p1 x2.
    let [_, f1, f2] = FIELDS;
    let p0_inverse_1 = f1.inverse_of(P[0] % P[1]);
    let p0_inverse_2 = f2.inverse_of(P[0] % P[2]);
    let p1_inverse_2 = f2.inverse_of(P[1] % P[2]);
    let p01 = P[0] as u128 * P[1] as u128;
    // The carry between digits, below 2^192.
    let (mut acc_low, mut acc_high) = (0u128, 0u64);
    // Output bits not yet stored.
    let (mut pending, mut pending_bits) = (0u128, 0u32);
    let mut at = 0;
    for i in 0..terms {
        let x0 = r0[i];
        let x1 = f1.reduce(f1.mul(r1[i] + 2 * P[1] - x0, p0_inverse_1));
        let t = f2.reduce(f2.mul(r2[i] + 2 * P[2] - x0, p0_inverse_2));
        let x2 = f2.reduce(f2.mul(t + 2 * P[2] - x1, p1_inverse_2));

        let low = x0 as u128 + P[0] as u128 * x1 as u128;
        let a = (p01 as u64) as u128 * x2 as u128;
        let b = (p01 >> 64) * x2 as u128 + (a >> 64);
        let (v, c1) = low.overflowing_add(a as u64 as u128 | b << 64);
        let high = (b >> 64) as u64 + c1 as u64;
        let c2;
        (acc_low, c2) = acc_low.overflowing_add(v);
        acc_high += high + c2 as u64;

        let digit = acc_low & ((1 << 80) - 1);
        acc_low = acc_low >> 80 | (acc_high as u128) << 48;
        acc_high = 0;

        // `pending_bits` is below 64 here, so up to 143 bits are at hand.
        pending |= digit << pending_bits;
        let mut over = if pending_bits > 48 {
            digit >> (128 - pending_bits)
        } else {
            0
        };
        pending_bits += 80;
        while pending_bits >= 64 {
            if let Some(o) = out.get_mut(at) {
                *o = pending as u64;
            }
            at += 1;
            pending = pending >> 64 | over << 64;
            over = 0;
            pending_bits -= 64;
        }
    }
    while at < out.len() {
        out[at] = pending as u64;
        pending >>= 64;
        at += 1;
    }
}
