use crate::{Out, Rng};
use opon_num::bigint::{BigInt, compare_f64};
use std::io::Write;

/// A size in limbs: mostly small, sometimes across every algorithm's range.
fn size(rng: &mut Rng, largest: u64) -> usize {
    let limit = match rng.below(20) {
        0..=11 => 5,
        12..=16 => 40,
        17..=18 => 400,
        _ => largest,
    };
    rng.below(limit.min(largest) + 1) as usize
}

fn pick(rng: &mut Rng, largest: u64) -> BigInt {
    let n = size(rng, largest);
    let runs = rng.below(3) == 0;
    let limbs = (0..n)
        .map(|_| match rng.below(4) {
            0 if runs => 0,
            1 if runs => u64::MAX,
            2 if runs => 1 << rng.below(64),
            _ => rng.next(),
        })
        .collect::<Vec<_>>();
    let v = BigInt::from_parts(rng.below(2) == 0, limbs);
    v.shr(&BigInt::from(rng.below(64) as i64)).unwrap()
}

fn hex(v: &BigInt) -> String {
    v.to_text(16)
}

/// Larger numbers are rarer by their cost: `largest` limbs at most.
pub fn run(out: &mut Out, rng: &mut Rng, cases: u64, largest: u64) {
    for _ in 0..cases {
        let (a, b) = (pick(rng, largest), pick(rng, largest));
        let (x, y) = (hex(&a), hex(&b));
        let mut line = |op: &str, r: Result<BigInt, _>| {
            let r = r.map_or_else(|e| format!("{e:?}"), |v| hex(&v));
            writeln!(out, "{op}\t{x}\t{y}\t{r}").unwrap();
        };
        line("+", a.add(&b));
        line("-", a.sub(&b));
        line("*", a.mul(&b));
        line("*self", a.mul(&a));
        line("/", a.div(&b));
        line("%", a.rem(&b));
        line("&", a.and(&b));
        line("|", a.or(&b));
        line("^", a.xor(&b));
        line("~", a.not());
        let bits = a.as_int().bit_len() as u64;
        let n = rng.below(bits + 130);
        let count = BigInt::from(n as i64);
        let mut with = |op: &str, r: Result<BigInt, _>| {
            let r = r.map_or_else(|e| format!("{e:?}"), |v| hex(&v));
            writeln!(out, "{op}\t{x}\t{n:x}\t{r}").unwrap();
        };
        with("<<", a.shl(&count));
        with(">>", a.shr(&count));
        with("asIntN", Ok(a.as_int_n(n)));
        with("asUintN", a.as_uint_n(n));
        if bits < 700 {
            let e = rng.below(40);
            let p = hex(&a.pow(&BigInt::from(e as i64)).unwrap());
            writeln!(out, "**\t{x}\t{e:x}\t{p}").unwrap();
        }
        writeln!(out, "toNumber\t{x}\t0\t{:x}", a.to_f64().to_bits()).unwrap();
        // A double near `a`, or an unrelated one.
        let f = if rng.below(2) == 0 {
            f64::from_bits(
                a.to_f64()
                    .to_bits()
                    .wrapping_add(rng.below(3))
                    .wrapping_sub(1),
            )
        } else {
            rng.double()
        };
        let c = compare_f64(a.as_int(), f).map_or(9, |o| o as i32);
        writeln!(out, "compare\t{x}\t{:x}\t{c}", f.to_bits()).unwrap();
        let from = BigInt::from_f64(f).map_or("none".into(), |v| hex(&v));
        writeln!(out, "fromNumber\t{x}\t{:x}\t{from}", f.to_bits()).unwrap();
        let radix = if rng.below(2) == 0 {
            10
        } else {
            2 + rng.below(35)
        } as u32;
        let text = a.to_text(radix);
        writeln!(out, "toString\t{x}\t{radix}\t{text}").unwrap();
        if radix == 10 {
            let back = opon_num::bigint::parse(text.as_bytes()).unwrap().unwrap();
            assert!(back == a);
        }
    }
}
