use super::*;
use crate::format::TEN19;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Limbs with long runs of zeros and ones, which provoke carries.
    fn limbs(&mut self, n: usize) -> Vec<u64> {
        let style = self.next() % 3;
        let mut v: Vec<u64> = (0..n)
            .map(|_| match (style, self.next() % 4) {
                (0, _) | (1, 0) => self.next(),
                (1, 1) | (2, 0 | 1) => u64::MAX,
                (1, 2) => 1 << (self.next() % 64),
                _ => 0,
            })
            .collect();
        if let Some(top) = v.last_mut()
            && *top == 0
        {
            *top = 1;
        }
        v
    }

    fn int(&mut self, n: usize) -> BigInt {
        let negative = self.next() & 1 == 1;
        BigInt::from_parts(negative, self.limbs(n))
    }
}

/// The plain method, as a reference.
fn reference_mul(a: &[u64], b: &[u64]) -> Vec<u64> {
    let mut out = vec![0; a.len() + b.len()];
    for (i, &y) in b.iter().enumerate() {
        out[i + a.len()] = arith::add_mul_limb(&mut out[i..i + a.len()], a, y);
    }
    out
}

#[test]
fn multiplication_methods_agree() {
    let mut rng = Rng(7);
    let sizes = [
        1, 2, 3, 5, 27, 28, 29, 41, 57, 79, 81, 149, 150, 151, 152, 233, 460, 1099, 1700, 2299,
        2300, 2600, 3300,
    ];
    for &n in &sizes {
        for &m in &sizes {
            let (a, b) = (rng.limbs(n), rng.limbs(m));
            let mut out = vec![0; n + m];
            arith::mul(&mut out, &a, &b);
            assert!(out == reference_mul(&a, &b), "{n} x {m}");
        }
        for _ in 0..4 {
            let a = rng.limbs(n);
            let mut out = vec![0; 2 * n];
            arith::square(&mut out, &a);
            assert!(out == reference_mul(&a, &a), "{n} squared");
        }
    }
    // Every digit at its maximum, for the transform's carry chain.
    for n in [1200, 1920, 2457, 3000] {
        let a = vec![u64::MAX; n];
        let mut out = vec![0; 2 * n];
        ntt::mul(&mut out, &a, &a.clone());
        assert!(out == reference_mul(&a, &a), "{n} ones");
    }
}

#[test]
fn division_inverts_multiplication() {
    let mut rng = Rng(11);
    let sizes = [1, 2, 3, 4, 10, 59, 60, 61, 121, 200, 333, 1500];
    for &n in &sizes {
        for &m in &sizes {
            for _ in 0..if n * m < 5000 { 200 } else { 6 } {
                let (q, d) = (rng.int(m), rng.int(n));
                let size = 1 + rng.next() as usize % n;
                let mut r = rng.int(size);
                if arith::cmp(r.as_int().limbs, d.as_int().limbs).is_ge() {
                    r = BigInt::default();
                }
                let product = q.mul(&d).unwrap();
                // The remainder takes the sign of the dividend.
                let r = BigInt::from_parts(product.as_int().negative, r.into_parts().1);
                let a = product.add(&r).unwrap();
                assert!(a.div(&d).unwrap() == q, "{m} by {n}");
                assert!(a.rem(&d).unwrap() == r, "{m} by {n}");
            }
        }
    }
}

#[test]
fn text_round_trips() {
    let mut rng = Rng(13);
    for n in [0, 1, 2, 5, 23, 24, 25, 47, 48, 80, 200, 700] {
        for radix in [2, 3, 7, 8, 10, 16, 32, 36] {
            let a = rng.int(n);
            let s = a.to_text(radix);
            let digits = s.trim_start_matches('-').as_bytes();
            assert!(digits[0] != b'0' || n == 0);
            let back = from_digits(s.starts_with('-'), digits, radix).unwrap();
            assert!(back == a, "{n} limbs radix {radix}");
        }
    }
    // Powers of ten leave runs of zeros at every split.
    for e in [1u32, 18, 19, 20, 38, 455, 456, 1000, 5000, 12345] {
        let p = BigInt::from(10i64).pow(&BigInt::from(e as i64)).unwrap();
        assert_eq!(p.to_text(10), format!("1{}", "0".repeat(e as usize)));
        let below = p.sub(&BigInt::from(1i64)).unwrap();
        assert_eq!(below.to_text(10), "9".repeat(e as usize));
    }
}

#[test]
fn small_values_follow_i128() {
    let mut rng = Rng(17);
    let edges = [
        0i128,
        1,
        -1,
        2,
        -2,
        i64::MAX as i128,
        i64::MIN as i128,
        u64::MAX as i128,
        -(u64::MAX as i128),
        1 << 64,
        -(1 << 64),
        (1 << 64) + 1,
    ];
    for i in 0..60_000 {
        let mut pick = || {
            if rng.next().is_multiple_of(2) {
                edges[rng.next() as usize % edges.len()]
            } else {
                (rng.next() as i128 * rng.next() as i64 as i128) >> (1 + rng.next() % 126)
            }
        };
        let (x, y) = (pick(), pick());
        let (a, b) = (BigInt::from(x), BigInt::from(y));
        let is = |v: Result<BigInt, Error>, e: i128, op: &str| {
            assert_eq!(v.unwrap(), BigInt::from(e), "{x} {op} {y}");
        };
        assert_eq!(a.as_int().to_i128(), Some(x));
        is(a.add(&b), x + y, "+");
        is(a.sub(&b), x - y, "-");
        is(a.and(&b), x & y, "&");
        is(a.or(&b), x | y, "|");
        is(a.xor(&b), x ^ y, "^");
        is(a.not(), !x, "~");
        if let Some(p) = x.checked_mul(y) {
            is(a.mul(&b), p, "*");
        }
        if y != 0 {
            is(a.div(&b), x / y, "/");
            is(a.rem(&b), x % y, "%");
        }
        assert_eq!(a.cmp(&b), x.cmp(&y));
        let n = i % 127;
        is(a.shr(&BigInt::from(n as i64)), x >> n, ">>");
        let unsigned = if n == 0 { 0 } else { x & ((1 << n) - 1) };
        is(a.as_uint_n(n), unsigned, "asUintN");
        let signed = if n == 0 {
            0
        } else {
            x << (128 - n) >> (128 - n)
        };
        is(Ok(a.as_int_n(n)), signed, "asIntN");
        assert_eq!(a.to_f64(), x as f64);
        assert_eq!(a.to_text(10), x.to_string());
        assert_eq!(
            compare_f64(a.as_int(), y as f64),
            x.cmp(&(y as f64 as i128)).into()
        );
    }
}

#[test]
fn doubles() {
    assert_eq!(BigInt::from_f64(1.5), None);
    assert_eq!(BigInt::from_f64(f64::INFINITY), None);
    assert_eq!(BigInt::from_f64(-0.0), Some(BigInt::default()));
    for x in [
        1.0,
        -9007199254740993.0,
        1e300,
        f64::MAX,
        -1e22,
        18446744073709551616.0,
    ] {
        assert_eq!(BigInt::from_f64(x).unwrap().to_f64(), x);
    }
    let two = BigInt::from(2i64);
    let p = |e: i64| two.pow(&BigInt::from(e)).unwrap();
    // Halfway between the largest double and 2^1024.
    let half = p(1024).sub(&p(970)).unwrap();
    assert_eq!(half.to_f64(), f64::INFINITY);
    assert_eq!(half.sub(&BigInt::from(1i64)).unwrap().to_f64(), f64::MAX);
    // A tie, broken by the lowest bit of a long number.
    let tie = p(200).add(&p(147)).unwrap();
    assert_eq!(tie.to_f64(), p(200).to_f64());
    assert!(tie.add(&BigInt::from(1i64)).unwrap().to_f64() > p(200).to_f64());
    let one = BigInt::from(1i64);
    assert_eq!(compare_f64(one.as_int(), 1.5), Some(Ordering::Less));
    assert_eq!(
        compare_f64(one.neg().as_int(), -1.5),
        Some(Ordering::Greater)
    );
    assert_eq!(compare_f64(one.as_int(), f64::NAN), None);
    assert!(!equals_f64(
        p(53).add(&one).unwrap().as_int(),
        9007199254740992.0
    ));
}

#[test]
fn limits() {
    let one = BigInt::from(1i64);
    let max_shift = BigInt::from(MAX_BITS as i64 - 1);
    let top = one.shl(&max_shift).unwrap();
    assert_eq!(top.as_int().bit_len(), MAX_BITS);
    assert_eq!(top.shl(&one), Err(Error::TooBig));
    assert_eq!(top.add(&top), Err(Error::TooBig));
    assert_eq!(top.mul(&BigInt::from(2i64)), Err(Error::TooBig));
    assert_eq!(top.mul(&top), Err(Error::TooBig));
    let two = BigInt::from(2i64);
    assert_eq!(two.pow(&max_shift).as_ref(), Ok(&top));
    assert_eq!(two.pow(&BigInt::from(MAX_BITS as i64)), Err(Error::TooBig));
    assert_eq!(
        BigInt::from(3i64).pow(&BigInt::from(i64::MAX)),
        Err(Error::TooBig)
    );
    let huge = BigInt::from(1i128 << 100);
    assert_eq!(two.pow(&huge), Err(Error::TooBig));
    assert_eq!(one.neg().pow(&huge), Ok(one.clone()));
    assert_eq!(BigInt::default().pow(&huge), Ok(BigInt::default()));
    assert_eq!(two.pow(&one.neg()), Err(Error::NegativeExponent));
    assert_eq!(one.div(&BigInt::default()), Err(Error::DivisionByZero));
    assert_eq!(one.rem(&BigInt::default()), Err(Error::DivisionByZero));
    assert_eq!(one.shl(&huge), Err(Error::TooBig));
    assert_eq!(one.shr(&huge), Ok(BigInt::default()));
    assert_eq!(one.neg().shr(&huge), Ok(one.neg()));
    assert_eq!(BigInt::default().shl(&huge), Ok(BigInt::default()));
    assert_eq!(one.neg().as_uint_n(MAX_BITS as u64 + 1), Err(Error::TooBig));
    assert_eq!(one.as_uint_n(1 << 53), Ok(one.clone()));
    assert_eq!(one.neg().as_int_n(1 << 53), one.neg());
}

#[test]
fn grammar() {
    let p = |s: &str| parse(s.as_bytes()).unwrap().map(|v| v.to_text(10));
    for (s, v) in [
        ("", "0"),
        ("  ", "0"),
        (" 12 ", "12"),
        ("-0", "0"),
        ("+7", "7"),
        ("-7", "-7"),
        ("007", "7"),
        ("0xFf", "255"),
        ("0o17", "15"),
        ("0B11", "3"),
        (
            "123456789012345678901234567890",
            "123456789012345678901234567890",
        ),
    ] {
        assert_eq!(p(s).as_deref(), Some(v), "{s}");
    }
    for s in [
        "-0x1", "+0b1", "0x", "1n", "1.0", "1e3", "Infinity", "-", "+", "1 2", "0b2", "0z1",
    ] {
        assert_eq!(p(s), None, "{s}");
    }
    let wide: Vec<u16> = "\u{FEFF}42\u{2029}".encode_utf16().collect();
    assert_eq!(parse(&wide), Ok(Some(BigInt::from(42i64))));
}

/// Sizes no other method can check in reasonable time: compare residues.
#[test]
fn huge_products() {
    let mut rng = Rng(23);
    // Around the switch to split twiddle tables, and both transform shapes.
    for (n, m) in [
        (30_000, 30_000),
        (60_000, 41_000),
        (250_000, 200_000),
        (100_000, 2400),
    ] {
        let (a, b) = (rng.limbs(n), rng.limbs(m));
        let mut out = vec![0; n + m];
        arith::mul(&mut out, &a, &b);
        for p in [u64::MAX - 58, 1_000_000_007, 0xFFFF_FFFF_0000_0001] {
            let r = |v: &[u64]| div::rem_limb(v, p) as u128;
            assert_eq!(r(&out), r(&a) * r(&b) % p as u128, "{n} x {m} mod {p}");
        }
        let (q, d) = (BigInt::from_parts(false, a), BigInt::from_parts(false, b));
        let product = BigInt::from_parts(false, out);
        if n <= 60_000 {
            assert!(product.div(&d).unwrap() == q, "{n} / {m}");
        }
    }
}

#[test]
fn short_text() {
    let edge = [
        0,
        1,
        9,
        10,
        TEN19 - 1,
        TEN19,
        TEN19 + 1,
        u64::MAX - 1,
        u64::MAX,
        1 << 63,
    ];
    let mut limbs = edge.to_vec();
    let mut x = 88172645463325252u64;
    for i in 0..200 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        limbs.push(x >> (i % 64));
    }
    for &high in &limbs {
        for &low in &limbs {
            for negative in [false, true] {
                let limbs = [low, high];
                let a = Int::new(negative, &limbs);
                let mut out = [0; SHORT_TEXT];
                let at = write_short(a, &mut out);
                let n = (high as u128) << 64 | low as u128;
                let sign = if negative && n != 0 { "-" } else { "" };
                assert_eq!(
                    std::str::from_utf8(&out[at..]).unwrap(),
                    format!("{sign}{n}")
                );
            }
        }
    }
}

#[test]
fn short_text_like_long() {
    let mut rng = Rng(77);
    for n in 0..=SHORT {
        for round in 0..200 {
            let mut limbs: Vec<u64> = (0..n).map(|_| rng.next()).collect();
            match round {
                0 => limbs.fill(u64::MAX),
                1 => limbs.fill(0),
                2..40 => limbs.iter_mut().for_each(|l| *l >>= rng.next() % 64),
                _ => {}
            }
            let a = Int::new(round % 2 == 1, &limbs);
            let mut out = [0; SHORT_TEXT];
            let at = write_short(a, &mut out);
            // The same by the method for longer ones, digit by digit.
            let mut want = Vec::new();
            let mut rest = limbs.clone();
            loop {
                want.push(b'0' + super::div::div_limb_assign(&mut rest, 10) as u8);
                if rest.iter().all(|&l| l == 0) {
                    break;
                }
            }
            if a.negative {
                want.push(b'-');
            }
            want.reverse();
            assert_eq!(out[at..], want);
        }
    }
}
