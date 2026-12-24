//! `printf`: C's conversions, exactly.

use crate::host::{to_bytes, to_int64};
use opon_vm::{Result, Runtime, Value};

#[derive(Default)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    zero: bool,
    width: usize,
    precision: Option<usize>,
}

/// Widths beyond this are mistakes, which should not eat all memory.
const MAX_WIDTH: usize = 1 << 24;

/// The format text, or what is left of it, and the arguments.
struct Input<'a> {
    format: &'a [u8],
    args: std::slice::Iter<'a, Value>,
}

impl Input<'_> {
    /// 0 at the end.
    fn peek(&self) -> u8 {
        self.format.first().copied().unwrap_or(0)
    }
    fn take(&mut self) -> u8 {
        let c = self.peek();
        self.format = self.format.get(1..).unwrap_or_default();
        c
    }
    fn arg(&mut self, rt: &mut Runtime) -> Result {
        match self.args.next() {
            Some(&value) => Ok(value),
            None => rt.throw_reference("missing argument for conversion specifier"),
        }
    }
    /// Digits, or `*` for an argument.
    fn number(&mut self, rt: &mut Runtime) -> Result<i64> {
        if self.peek() == b'*' {
            self.take();
            let value = self.arg(rt)?;
            return Ok(rt.to_int32(value)? as i64);
        }
        let mut n = 0;
        while self.peek().is_ascii_digit() {
            n = (n * 10 + (self.take() - b'0') as i64).min(i32::MAX as i64);
        }
        Ok(n)
    }

    /// What stands between `%` and the conversion.
    fn spec(&mut self, rt: &mut Runtime) -> Result<Spec> {
        let mut spec = Spec::default();
        loop {
            match self.peek() {
                b'0' => spec.zero = true,
                b'#' => spec.alternate = true,
                b'+' => spec.plus = true,
                b'-' => spec.left = true,
                b' ' => spec.space = true,
                // Groups digits, which the C locale does not do.
                b'\'' => {}
                _ => break,
            }
            self.take();
        }
        let width = self.number(rt)?;
        spec.left |= width < 0;
        spec.width = width.unsigned_abs() as usize;
        if self.peek() == b'.' {
            self.take();
            // A negative one counts as none.
            spec.precision = usize::try_from(self.number(rt)?).ok();
        }
        if spec.width > MAX_WIDTH || spec.precision.is_some_and(|p| p > MAX_WIDTH) {
            return rt.throw_type("invalid conversion specifier in format string");
        }
        Ok(spec)
    }
}

/// Formats `args[1..]` as `args[0]` says.
pub fn format(rt: &mut Runtime, args: &[Value]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let Some((&format, args)) = args.split_first() else {
        return Ok(out);
    };
    let format = to_bytes(rt, format)?;
    let mut input = Input {
        format: &format,
        args: args.iter(),
    };
    loop {
        let plain = input.format.iter().position(|&b| b == b'%');
        out.extend_from_slice(&input.format[..plain.unwrap_or(input.format.len())]);
        let Some(plain) = plain else { return Ok(out) };
        input.format = &input.format[plain + 1..];
        let spec = input.spec(rt)?;
        let is_long = input.peek() == b'l';
        if is_long {
            input.take();
        }
        let c = input.take();
        match c {
            b'%' => out.push(b'%'),
            b'c' => {
                let value = input.arg(rt)?;
                let code = match value.as_string() {
                    Some(s) => s.text().code_points().next().unwrap_or(0),
                    None => rt.to_int32(value)? as u32,
                };
                let c = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            b's' => {
                let value = input.arg(rt)?;
                let mut text = to_bytes(rt, value)?;
                text.truncate(spec.precision.unwrap_or(usize::MAX));
                pad(&mut out, &spec, "", &text, false);
            }
            b'd' | b'i' => {
                let value = input.arg(rt)?;
                let n = to_int64(rt, value)?;
                let n = if is_long { n } else { n as i32 as i64 };
                let digits = n.unsigned_abs().to_string();
                integer(&mut out, &spec, sign(&spec, n < 0), digits, n == 0);
            }
            b'u' | b'o' | b'x' | b'X' => {
                let value = input.arg(rt)?;
                let n = to_int64(rt, value)?;
                let n = if is_long { n as u64 } else { n as u32 as u64 };
                let (prefix, mut digits) = match c {
                    b'u' => ("", n.to_string()),
                    b'o' => ("", format!("{n:o}")),
                    b'x' => ("0x", format!("{n:x}")),
                    _ => ("0X", format!("{n:X}")),
                };
                let prefix = if spec.alternate && n != 0 { prefix } else { "" };
                if c == b'o'
                    && spec.alternate
                    && n != 0
                    && spec.precision.unwrap_or(0) <= digits.len()
                {
                    digits.insert(0, '0');
                }
                integer(&mut out, &spec, prefix, digits, n == 0);
            }
            b'e' | b'f' | b'g' | b'a' | b'E' | b'F' | b'G' | b'A' => {
                let value = input.arg(rt)?;
                let n = rt.to_number(value)?;
                float(&mut out, &spec, n, c);
            }
            _ => return rt.throw_type("invalid conversion specifier in format string"),
        }
    }
}

fn sign(spec: &Spec, negative: bool) -> &'static str {
    match () {
        _ if negative => "-",
        _ if spec.plus => "+",
        _ if spec.space => " ",
        _ => "",
    }
}

/// Fills up to the width: with zeros behind the prefix, or with spaces.
fn pad(out: &mut Vec<u8>, spec: &Spec, prefix: &str, body: &[u8], with_zeros: bool) {
    let fill = spec.width.saturating_sub(prefix.len() + body.len());
    let with_zeros = with_zeros && !spec.left;
    if !spec.left && !with_zeros {
        out.resize(out.len() + fill, b' ');
    }
    out.extend_from_slice(prefix.as_bytes());
    if with_zeros {
        out.resize(out.len() + fill, b'0');
    }
    out.extend_from_slice(body);
    if spec.left {
        out.resize(out.len() + fill, b' ');
    }
}

fn integer(out: &mut Vec<u8>, spec: &Spec, prefix: &str, mut digits: String, is_zero: bool) {
    if let Some(precision) = spec.precision {
        if is_zero && precision == 0 {
            digits.clear();
        }
        if digits.len() < precision {
            digits.insert_str(0, &"0".repeat(precision - digits.len()));
        }
    }
    pad(
        out,
        spec,
        prefix,
        digits.as_bytes(),
        spec.zero && spec.precision.is_none(),
    );
}

fn float(out: &mut Vec<u8>, spec: &Spec, n: f64, conversion: u8) {
    let is_upper = conversion.is_ascii_uppercase();
    let mut prefix = sign(spec, n.is_sign_negative() && !n.is_nan()).to_string();
    let magnitude = n.abs();
    if !n.is_finite() {
        let mut text = if n.is_nan() { "nan" } else { "inf" }.to_string();
        if is_upper {
            text.make_ascii_uppercase();
        }
        return pad(out, spec, &prefix, text.as_bytes(), false);
    }
    let precision = spec.precision.unwrap_or(6);
    let mut text = match conversion.to_ascii_lowercase() {
        b'f' => fixed(magnitude, precision, spec.alternate),
        b'e' => scientific(magnitude, precision, spec.alternate),
        b'g' => general(magnitude, precision, spec.alternate),
        _ => {
            prefix.push_str(if is_upper { "0X" } else { "0x" });
            hexadecimal(magnitude, spec.precision, spec.alternate)
        }
    };
    if is_upper {
        text.make_ascii_uppercase();
    }
    pad(out, spec, &prefix, text.as_bytes(), spec.zero);
}

fn fixed(n: f64, precision: usize, keep_point: bool) -> String {
    let mut text = format!("{n:.precision$}");
    if precision == 0 && keep_point {
        text.push('.');
    }
    text
}

fn scientific(n: f64, precision: usize, keep_point: bool) -> String {
    let text = format!("{n:.precision$e}");
    let (digits, exponent) = text.split_once('e').expect("Rust writes one");
    let point = if precision == 0 && keep_point {
        "."
    } else {
        ""
    };
    let exponent: i32 = exponent.parse().expect("Rust writes a number");
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{digits}{point}e{sign}{:02}", exponent.abs())
}

fn general(n: f64, precision: usize, keep_zeros: bool) -> String {
    let precision = precision.max(1);
    let rounded = format!("{n:.*e}", precision - 1);
    let exponent: i32 = rounded
        .split_once('e')
        .and_then(|e| e.1.parse().ok())
        .unwrap_or(0);
    let is_fixed = exponent >= -4 && exponent < precision as i32;
    let text = if is_fixed {
        fixed(n, (precision as i32 - 1 - exponent) as usize, keep_zeros)
    } else {
        scientific(n, precision - 1, keep_zeros)
    };
    if keep_zeros {
        return text;
    }
    let (digits, exponent) = match text.find('e') {
        Some(at) => text.split_at(at),
        None => (&*text, ""),
    };
    let digits = match digits.contains('.') {
        true => digits.trim_end_matches('0').trim_end_matches('.'),
        false => digits,
    };
    format!("{digits}{exponent}")
}

/// The part after `0x`, as glibc writes it.
fn hexadecimal(n: f64, precision: Option<usize>, keep_point: bool) -> String {
    let bits = n.to_bits();
    let mut exponent = (bits >> 52 & 0x7FF) as i32;
    let mut fraction = bits & ((1 << 52) - 1);
    let mut lead = 1;
    if exponent == 0 {
        lead = 0;
        exponent = if fraction == 0 { 0 } else { -1022 };
    } else {
        exponent -= 1023;
    }
    let mut digits = 13;
    if let Some(precision) = precision
        && precision < 13
    {
        // To nearest, ties to even.
        let shift = 52 - precision as u32 * 4;
        let whole = (lead << 52) | fraction;
        let (kept, rest) = (whole >> shift, whole & ((1 << shift) - 1));
        let half = 1u64 << (shift - 1);
        let kept = kept + (rest > half || rest == half && kept & 1 == 1) as u64;
        lead = kept >> (52 - shift);
        fraction = kept & ((1u64 << (52 - shift)) - 1);
        digits = precision;
    }
    let mut text = if digits == 0 {
        String::new()
    } else {
        format!("{fraction:0digits$x}")
    };
    match precision {
        None => text.truncate(text.trim_end_matches('0').len()),
        Some(precision) => text.push_str(&"0".repeat(precision.saturating_sub(13))),
    }
    let point = if text.is_empty() && !keep_point {
        ""
    } else {
        "."
    };
    format!("{lead}{point}{text}p{exponent:+}")
}
