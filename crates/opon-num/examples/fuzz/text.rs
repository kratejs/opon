//! Number formatting and parsing.

use crate::{Out, Rng};
use opon_num::format::{LongBuffer, NumberBuffer};
use opon_num::parse;
use std::io::Write;

pub fn format(out: &mut Out, rng: &mut Rng, cases: u64) {
    for i in 0..cases {
        // Halfway cases of toFixed and toPrecision are dyadic rationals.
        let x = match rng.below(4) {
            0 => (rng.below(1 << 24) as f64) / 2f64.powi(rng.below(24) as i32),
            1 => (rng.below(1_000_000) as f64 + 0.5) / 10f64.powi(rng.below(8) as i32),
            _ => rng.double(),
        };
        let bits = x.to_bits();
        let mut number = NumberBuffer::new();
        writeln!(out, "string\t{bits:x}\t{}", number.format(x)).unwrap();
        let mut long = LongBuffer::new();
        let digits = if rng.below(2) == 0 {
            rng.below(101)
        } else {
            rng.below(20)
        } as u32;
        match i % 5 {
            0 => writeln!(out, "fixed\t{bits:x}\t{digits}\t{}", long.fixed(x, digits)),
            1 => {
                let e = long.exponential(x, Some(digits));
                writeln!(out, "exponential\t{bits:x}\t{digits}\t{e}")
            }
            2 => {
                let p = digits.max(1);
                writeln!(out, "precision\t{bits:x}\t{p}\t{}", long.precision(x, p))
            }
            3 => {
                let r = 2 + rng.below(35) as u32;
                writeln!(out, "radix\t{bits:x}\t{r}\t{}", long.radix(x, r))
            }
            _ => writeln!(out, "shortest\t{bits:x}\t{}", long.exponential(x, None)),
        }
        .unwrap();
    }
}

fn digits(rng: &mut Rng, radix: u64, max: u64) -> String {
    let n = 1 + rng.below(max);
    (0..n)
        .map(|_| char::from_digit(rng.below(radix) as u32, 36).unwrap())
        .collect()
}

/// The exact decimal expansion of the midpoint above `x`, which only
/// round-half-even gets right, sometimes nudged by a far-away digit.
fn midpoint(rng: &mut Rng, x: f64) -> String {
    let next = f64::from_bits(x.to_bits() + 1);
    // Rust prints every digit when asked for enough of them.
    let (a, b) = (format!("{x:.1080}"), format!("{next:.1080}"));
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return format!("{x:e}");
    }
    // (a + b) / 2 on the digit strings, with one more place.
    let mut sum: Vec<u8> = Vec::new();
    let mut carry = 0;
    for (p, q) in a.iter().zip(b).rev() {
        if *p == b'.' {
            sum.push(b'.');
            continue;
        }
        let v = p - b'0' + q - b'0' + carry;
        sum.push(v % 10);
        carry = v / 10;
    }
    sum.push(carry);
    sum.reverse();
    let mut rest = 0;
    let mut s = String::new();
    for d in sum {
        if d == b'.' {
            s.push('.');
            continue;
        }
        let v = rest * 10 + d;
        s.push((b'0' + v / 2) as char);
        rest = v % 2;
    }
    if rest == 1 {
        s.push('5');
    }
    let s = s.trim_start_matches('0').trim_end_matches('0').to_owned();
    match rng.below(3) {
        0 => s,
        1 => s + "0000000001",
        // One unit in the last place less.
        _ => s
            .strip_suffix('5')
            .map_or(s.clone(), |s| format!("{s}4999")),
    }
}

pub fn parse(out: &mut Out, rng: &mut Rng, cases: u64) {
    const SPACES: [char; 12] = [
        ' ', '\t', '\n', '\u{A0}', '\u{FEFF}', '\u{2028}', '\u{3000}', '\u{2009}', '\u{180E}',
        '\u{200B}', '\u{85}', '\u{B}',
    ];
    const ALPHABET: &[u8] = b"0123456789..eE+-xXobInfity_n a";
    for _ in 0..cases {
        let mut s = match rng.below(9) {
            0 => format!("{:e}", rng.double()),
            1 => format!("{}", rng.double()),
            2 => format!(
                "{}.{}e{}",
                digits(rng, 10, 20),
                digits(rng, 10, 20),
                rng.below(660) as i64 - 340
            ),
            3 => format!(
                "{}{}",
                ["0x", "0b", "0o", "0X", "0B"][rng.below(5) as usize],
                digits(rng, 16, 40)
            ),
            4 => format!("0b1{}{}", digits(rng, 2, 60), digits(rng, 2, 80)),
            5 => {
                let n = 1 + rng.below(12);
                (0..n)
                    .map(|_| ALPHABET[rng.below(ALPHABET.len() as u64) as usize] as char)
                    .collect()
            }
            6 => {
                let x = match rng.below(3) {
                    0 => f64::from_bits(rng.next() & !(1 << 63)),
                    1 => f64::from_bits(rng.next() >> (12 + rng.below(50))),
                    _ => rng.unit() * 1e18,
                };
                if x < f64::MAX {
                    midpoint(rng, x)
                } else {
                    "1e400".into()
                }
            }
            7 => digits(rng, 10, 30),
            _ => format!("{}", rng.below(1 << 40) as f64 / 1000.0),
        };
        if rng.below(8) == 0 {
            s.insert(0, if rng.below(2) == 0 { '-' } else { '+' });
        }
        if rng.below(6) == 0 {
            s.insert(0, SPACES[rng.below(12) as usize]);
            s.push(SPACES[rng.below(12) as usize]);
        }
        let quoted = json(&s);
        let wide: Vec<u16> = s.encode_utf16().collect();
        let v = parse::string_to_number(&wide);
        let f = parse::parse_float(&wide);
        if s.is_ascii() {
            let narrow = s.as_bytes();
            assert_eq!(
                v.to_bits(),
                parse::string_to_number(narrow).to_bits(),
                "{s}"
            );
            assert_eq!(f.to_bits(), parse::parse_float(narrow).to_bits(), "{s}");
        }
        writeln!(out, "Number\t{quoted}\t{:x}", v.to_bits()).unwrap();
        writeln!(out, "parseFloat\t{quoted}\t{:x}", f.to_bits()).unwrap();
        let radix = if rng.below(3) == 0 { 0 } else { rng.below(38) };
        let i = parse::parse_int(&wide, radix as i32);
        writeln!(out, "parseInt\t{quoted}\t{radix}\t{:x}", i.to_bits()).unwrap();
        let c = parse::canonical_numeric(&wide);
        let c = c.map_or("none".into(), |c| format!("{:x}", c.to_bits()));
        writeln!(out, "canonical\t{quoted}\t{c}").unwrap();
        let a = parse::array_index(&wide).map_or("none".into(), |i| i.to_string());
        writeln!(out, "index\t{quoted}\t{a}").unwrap();
    }
}

pub fn json(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        if c.is_ascii_graphic() || c == ' ' {
            q.push(c);
        } else {
            q.push_str(&format!("\\u{:04x}", c as u32));
        }
    }
    q.push('"');
    q
}
