//! Timings of the operations that matter most, in nanoseconds each.
//!
//!     cargo run --release -p opon-num --example bench -- [filter]
//!
//! `bench.js` measures the same through JavaScript.

use opon_num::bigint::{self, BigInt};
use opon_num::date::TimeZones;
use opon_num::format::{LongBuffer, NumberBuffer};
use opon_num::{math, parse};
use std::hint::black_box;
use std::time::Instant;

type Unary<'a> = (&'a str, fn(f64) -> f64, &'a [f64]);

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let mut state = 123_456_789u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let bench = |name: &str, n: usize, f: &mut dyn FnMut(usize)| {
        if !name.contains(&filter) {
            return;
        }
        let mut best = f64::INFINITY;
        for _ in 0..9 {
            let start = Instant::now();
            for i in 0..n {
                f(i);
            }
            best = best.min(start.elapsed().as_nanos() as f64 / n as f64);
        }
        println!("{name}\t{best:.1}");
    };
    const N: usize = 1 << 16;
    let random: Vec<f64> = std::iter::repeat_with(|| f64::from_bits(next()))
        .filter(|x| x.is_finite())
        .take(N)
        .collect();
    let mut scaled = |range: u64, unit: f64, shift: f64| -> Vec<f64> {
        (0..N)
            .map(|_| (next() % range) as f64 / unit + shift)
            .collect()
    };
    let short = scaled(100_000_000, 1000.0, 0.0);
    let ints = scaled(1 << 31, 1.0, 0.0);
    let mid = scaled(1_000_000, 1e4, -50.0);
    let bases = scaled(1_000_000, 1e4, 0.01);
    let exponents = scaled(200_000, 1e4, -10.0);
    let text = |v: &[f64]| -> Vec<Vec<u8>> {
        v.iter()
            .map(|&x| NumberBuffer::new().format(x).as_bytes().to_vec())
            .collect()
    };

    for (name, v) in [("random", &random), ("short", &short), ("int", &ints)] {
        bench(&format!("tostr_{name}"), N, &mut |i| {
            black_box(NumberBuffer::new().format(black_box(v[i])).len());
        });
    }
    bench("tofixed2", N, &mut |i| {
        black_box(LongBuffer::new().fixed(black_box(short[i]), 2).len());
    });
    bench("toprec10", N, &mut |i| {
        black_box(LongBuffer::new().precision(black_box(short[i]), 10).len());
    });
    bench("radix16", N, &mut |i| {
        black_box(LongBuffer::new().radix(black_box(ints[i]), 16).len());
    });
    for (name, v) in [("random", &random), ("short", &short), ("int", &ints)] {
        let strings = text(v);
        bench(&format!("parse_{name}"), N, &mut |i| {
            black_box(parse::string_to_number(black_box(&strings[i][..])));
        });
    }
    let unary: [Unary; 8] = [
        ("sin", math::sin, &mid),
        ("cos", math::cos, &mid),
        ("tan", math::tan, &mid),
        ("exp", math::exp, &mid),
        ("log", math::log, &bases),
        ("atan", math::atan, &mid),
        ("tanh", math::tanh, &mid),
        ("cbrt", math::cbrt, &mid),
    ];
    for (name, f, v) in unary {
        bench(name, N, &mut |i| {
            black_box(f(black_box(v[i])));
        });
    }
    bench("pow", N, &mut |i| {
        black_box(math::pow(black_box(bases[i]), black_box(exponents[i])));
    });

    for (bits, n) in [(64, 100_000), (1024, 20_000), (100_000, 60), (3_000_000, 1)] {
        let mut big = || {
            let mut v: Vec<u64> = (0..(bits as usize).div_ceil(64)).map(|_| next()).collect();
            if let Some(top) = v.last_mut() {
                *top |= 1 << 63;
            }
            BigInt::from_parts(false, v)
        };
        let (a, b) = (big(), big());
        let d = a.mul(&b).unwrap().add(&b).unwrap();
        let s = a.to_text(10);
        let mut text = Vec::new();
        bench(&format!("mul_{bits}"), n, &mut |_| {
            black_box(black_box(&a).mul(black_box(&b)).unwrap());
        });
        // Into the caller's memory, as an engine would.
        let (x, y) = (a.as_int(), b.as_int());
        let mut limbs = vec![0; bigint::mul_len(x, y)];
        bench(&format!("mul_{bits}_slice"), n, &mut |_| {
            let r = bigint::mul(black_box(x), black_box(y), &mut limbs);
            black_box(r.unwrap().len);
        });
        bench(&format!("sqr_{bits}"), n, &mut |_| {
            black_box(black_box(&a).mul(black_box(&a)).unwrap());
        });
        bench(&format!("div_{bits}"), n, &mut |_| {
            black_box(black_box(&d).div(black_box(&b)).unwrap());
        });
        bench(&format!("bigstr_{bits}"), n, &mut |_| {
            text.clear();
            bigint::write_text(black_box(&a).as_int(), 10, &mut text);
        });
        bench(&format!("bigparse_{bits}"), n, &mut |_| {
            black_box(bigint::parse(black_box(s.as_bytes())).unwrap());
        });
    }

    let mut zones = TimeZones::new();
    bench("dateparse_iso", N, &mut |_| {
        let s = black_box(&b"2020-01-01T10:20:30.000Z"[..]);
        black_box(opon_num::date::parse(s, &mut zones));
    });
    bench("local_offset", N, &mut |i| {
        black_box(zones.local_offset(black_box(1_600_000_000_000 + i as i64)));
    });
}
