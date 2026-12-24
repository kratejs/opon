use crate::{Out, Rng};
use opon_num::math::*;
use std::io::Write;

type Function = (&'static str, fn(f64, f64) -> f64);

const FUNCTIONS: &[Function] = &[
    ("sin(a)", |a, _| sin(a)),
    ("cos(a)", |a, _| cos(a)),
    ("tan(a)", |a, _| tan(a)),
    ("asin(a)", |a, _| asin(a)),
    ("acos(a)", |a, _| acos(a)),
    ("atan(a)", |a, _| atan(a)),
    ("sinh(a)", |a, _| sinh(a)),
    ("cosh(a)", |a, _| cosh(a)),
    ("tanh(a)", |a, _| tanh(a)),
    ("asinh(a)", |a, _| asinh(a)),
    ("acosh(a)", |a, _| acosh(a)),
    ("atanh(a)", |a, _| atanh(a)),
    ("exp(a)", |a, _| exp(a)),
    ("expm1(a)", |a, _| expm1(a)),
    ("log(a)", |a, _| log(a)),
    ("log1p(a)", |a, _| log1p(a)),
    ("log2(a)", |a, _| log2(a)),
    ("log10(a)", |a, _| log10(a)),
    ("cbrt(a)", |a, _| cbrt(a)),
    ("trunc(a)", |a, _| trunc(a)),
    ("floor(a)", |a, _| floor(a)),
    ("ceil(a)", |a, _| ceil(a)),
    ("round(a)", |a, _| round(a)),
    ("sign(a)", |a, _| sign(a)),
    ("fround(a)", |a, _| fround(a)),
    ("f16round(a)", |a, _| f16round(a)),
    ("clz32(a)", |a, _| clz32(to_uint32(a)) as f64),
    ("atan2(a,b)", atan2),
    ("pow(a,b)", pow),
    ("hypot(a,b)", |a, b| hypot(&[a, b])),
    ("hypot(a,b,a/3)", |a, b| hypot(&[a, b, a / 3.0])),
    ("hypot(a,b,a/3,b/7)", |a, b| {
        hypot(&[a, b, a / 3.0, b / 7.0])
    }),
    ("max(a,b)", max),
    ("min(a,b)", min),
    ("imul(a,b)", |a, b| imul(to_int32(a), to_int32(b)) as f64),
    ("%a%b", fmod),
    ("%a|0", |a, _| to_int32(a) as f64),
    ("%a>>>0", |a, _| to_uint32(a) as f64),
    ("%(u8c[0]=a,u8c[0])", |a, _| to_uint8_clamp(a) as f64),
    ("%(i8[0]=a,i8[0])", |a, _| to_int8(a) as f64),
    ("%(u16[0]=a,u16[0])", |a, _| to_uint16(a) as f64),
];

/// Blocks of `name length, count, name, a[], b[], results[]`.
pub fn run(out: &mut Out, rng: &mut Rng, cases: u64) {
    const BLOCK: u64 = 1 << 16;
    for start in (0..cases).step_by(BLOCK as usize) {
        let n = BLOCK.min(cases - start) as usize;
        let mut a: Vec<f64> = (0..n).map(|_| rng.double()).collect();
        let mut b: Vec<f64> = (0..n).map(|_| rng.double()).collect();
        // Most random pairs overflow `pow`: aim some at the finite range, and
        // keep others in the domain of asin, acosh and friends.
        for i in (0..n).step_by(2) {
            a[i] = match rng.below(4) {
                0 => rng.unit() * 2.0 - 1.0,
                1 => rng.unit() * 20.0,
                2 => 1.0 + (rng.unit() - 0.5) * 2f64.powi(-(rng.below(50) as i32)),
                _ => 2f64.powf(rng.unit() * 2000.0 - 1000.0),
            };
            let limit = 1100.0 / a[i].abs().log2().abs().max(1e-300);
            b[i] = match rng.below(3) {
                0 => (rng.below(200) as f64) - 100.0,
                _ => (rng.unit() * 2.0 - 1.0) * limit,
            };
        }
        let bytes = |out: &mut Out, v: &[f64]| {
            for x in v {
                out.write_all(&x.to_le_bytes()).unwrap();
            }
        };
        for (name, f) in FUNCTIONS {
            let mut header = [b' '; 40];
            header[..name.len()].copy_from_slice(name.as_bytes());
            out.write_all(&header).unwrap();
            out.write_all(&(n as u64).to_le_bytes()).unwrap();
            bytes(out, &a);
            bytes(out, &b);
            let r: Vec<f64> = a.iter().zip(&b).map(|(&a, &b)| f(a, b)).collect();
            bytes(out, &r);
        }
    }
}

/// Sums with heavy cancellation, for the exact accumulator.
pub fn sums(out: &mut Out, rng: &mut Rng, cases: u64) {
    for _ in 0..cases {
        let n = 1 + rng.below(12) as usize;
        let mut v: Vec<f64> = (0..n)
            .map(|_| {
                let x = rng.double();
                if x.is_finite() { x } else { 1.0 }
            })
            .collect();
        for i in 0..n {
            match rng.below(6) {
                0 => v.push(-v[i]),
                1 => v.push(-f64::from_bits(v[i].to_bits() ^ 1)),
                // Half an ULP, to land on ties.
                2 if v[i].abs() < 1e300 => {
                    let ulp = f64::from_bits(v[i].abs().to_bits() + 1) - v[i].abs();
                    v.push(ulp / 2.0);
                }
                _ => {}
            }
        }
        let mut sum = PreciseSum::new();
        v.iter().for_each(|&x| sum.add(x));
        let list: Vec<_> = v.iter().map(|x| format!("{:x}", x.to_bits())).collect();
        writeln!(out, "sum\t{}\t{:x}", list.join(" "), sum.finish().to_bits()).unwrap();
    }
}
