//! Differential fuzzing against `node`, which must be on `PATH`.
//!
//!     cargo run --release -p opon-num --example fuzz -- <suite> [cases] [seed]
//!
//! Each suite streams inputs and this crate's results to `check.js`, which
//! computes the results itself and reports what differs.

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};
use std::io::{BufWriter, Write};
use std::process::{Command, Stdio};

mod bigint;
mod date;
mod math;
mod text;

/// xorshift64*: deterministic, so a failure can be replayed from its seed.
pub struct Rng(u64);

impl Rng {
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        ((self.next() as u128 * n as u128) >> 64) as u64
    }

    /// Uniform in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A double from a mix of distributions that reach the hard cases.
    pub fn double(&mut self) -> f64 {
        const EDGES: [f64; 24] = [
            0.0,
            1.0,
            0.5,
            2.0,
            1.5,
            10.0,
            5e-324,
            2.2250738585072014e-308,
            2.225073858507201e-308,
            f64::MAX,
            f64::INFINITY,
            f64::NAN,
            9007199254740992.0,
            4503599627370496.0,
            1e21,
            1e-6,
            1e-7,
            709.782712893384,
            745.1332191019411,
            4294967296.0,
            2147483648.0,
            65520.0,
            FRAC_PI_4,
            FRAC_PI_2,
        ];
        let v = match self.below(12) {
            0..=2 => f64::from_bits(self.next()),
            3 => EDGES[self.below(24) as usize],
            4 => {
                let v = EDGES[self.below(24) as usize];
                f64::from_bits(v.to_bits().wrapping_add(self.below(9)).wrapping_sub(4))
            }
            5 => self.below(1 << 20) as f64 / 8.0,
            6 => (self.next() >> self.below(64)) as f64,
            7 => self.below(1_000_000_000) as f64 / 10f64.powi(self.below(12) as i32),
            8 => f64::from_bits(self.next() >> (12 + self.below(52))),
            9 => self.unit(),
            10 => self.unit() * 100.0,
            _ => self.unit() * 1500.0 - 750.0,
        };
        if self.below(3) == 0 { -v } else { v }
    }
}

pub type Out = BufWriter<Box<dyn Write>>;

fn main() {
    let mut args = std::env::args().skip(1);
    let suite = args.next().expect("usage: fuzz <suite> [cases] [seed]");
    let cases: u64 = args.next().map_or(100_000, |s| s.parse().unwrap());
    let seed: u64 = args.next().map_or(1, |s| s.parse().unwrap());
    // With FUZZ_RAW set, print the stream for another checker.
    let mut child = std::env::var_os("FUZZ_RAW").is_none().then(|| {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fuzz/check.js");
        Command::new("node")
            .args([script, &suite])
            .stdin(Stdio::piped())
            .spawn()
            .expect("node must be on PATH")
    });
    let sink: Box<dyn Write> = match &mut child {
        Some(child) => Box::new(child.stdin.take().unwrap()),
        None => Box::new(std::io::stdout()),
    };
    let mut out = BufWriter::with_capacity(1 << 20, sink);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    match suite.as_str() {
        "math" => math::run(&mut out, &mut rng, cases),
        "sum" => math::sums(&mut out, &mut rng, cases),
        "format" => text::format(&mut out, &mut rng, cases),
        "parse" => text::parse(&mut out, &mut rng, cases),
        "bigint" => bigint::run(&mut out, &mut rng, cases, 60),
        "bigint-large" => bigint::run(&mut out, &mut rng, cases, 6000),
        "date" => date::utc(&mut out, &mut rng, cases),
        "date-parse" => date::parsing(&mut out, &mut rng, cases),
        "date-local" => date::local(&mut out, &mut rng, cases),
        _ => panic!("unknown suite {suite}"),
    }
    out.flush().unwrap();
    drop(out);
    let code = child.map_or(Some(0), |mut c| c.wait().unwrap().code());
    std::process::exit(code.unwrap_or(1));
}
