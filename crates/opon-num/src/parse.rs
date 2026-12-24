//! Text to numbers: `StringToNumber`, `parseFloat`, `parseInt`, numeric
//! literals and property-key checks, on Latin-1 or UTF-16 code units.

use crate::bigint::digits_to_f64;
use crate::format::NumberBuffer;

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u16 {}
}

/// A code unit: `u8` for Latin-1 text, `u16` for UTF-16.
pub trait Unit: Copy + sealed::Sealed {
    fn code(self) -> u32;

    /// Runs `f` on text known to be ASCII, narrowed to bytes.
    fn with_ascii<R>(text: &[Self], f: impl FnOnce(&[u8]) -> R) -> R;

    /// The value as a digit in bases up to 36, or something larger.
    #[inline(always)]
    fn digit(self) -> u32 {
        let c = self.code();
        let d = c.wrapping_sub('0' as u32);
        if d < 10 {
            return d;
        }
        let letter = (c | 0x20).wrapping_sub('a' as u32);
        if letter < 26 { letter + 10 } else { 36 }
    }

    #[inline(always)]
    fn is_digit(self, radix: u32) -> bool {
        self.digit() < radix
    }

    #[inline(always)]
    fn is(self, c: u8) -> bool {
        self.code() == c as u32
    }
}

impl Unit for u8 {
    #[inline(always)]
    fn code(self) -> u32 {
        self as u32
    }

    #[inline(always)]
    fn with_ascii<R>(text: &[u8], f: impl FnOnce(&[u8]) -> R) -> R {
        f(text)
    }
}

impl Unit for u16 {
    #[inline(always)]
    fn code(self) -> u32 {
        self as u32
    }

    fn with_ascii<R>(text: &[u16], f: impl FnOnce(&[u8]) -> R) -> R {
        let mut short = [0; 128];
        if let Some(out) = short.get_mut(..text.len()) {
            for (o, &c) in out.iter_mut().zip(text) {
                *o = c as u8;
            }
            return f(out);
        }
        f(&text.iter().map(|&c| c as u8).collect::<Vec<_>>())
    }
}

/// WhiteSpace or LineTerminator: what `String.prototype.trim` removes.
#[inline(always)]
pub fn is_white_space(c: u32) -> bool {
    match c {
        0x20 | 0x09..=0x0D => true,
        0..=0x9F => false,
        _ => matches!(
            c,
            0xA0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
        ),
    }
}

#[inline]
pub fn trim_start<U: Unit>(mut text: &[U]) -> &[U] {
    while let [first, rest @ ..] = text
        && is_white_space(first.code())
    {
        text = rest;
    }
    text
}

#[inline]
pub fn trim<U: Unit>(text: &[U]) -> &[U] {
    let mut text = trim_start(text);
    while let [rest @ .., last] = text
        && is_white_space(last.code())
    {
        text = rest;
    }
    text
}

fn starts_with<U: Unit>(text: &[U], word: &[u8]) -> bool {
    text.len() >= word.len() && text.iter().zip(word).all(|(c, &w)| c.is(w))
}

static POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// Significant digits beyond this many can only break a tie, which one
/// non-zero digit does as well.
const MAX_DIGITS: usize = 780;

/// Parses the longest StrUnsignedDecimalLiteral prefix, without `Infinity`;
/// returns the value and its length, or `None` if there is no digit.
#[inline]
fn scan_decimal<U: Unit>(text: &[U]) -> Option<(f64, usize)> {
    let mut mantissa = 0u64;
    let mut i = 0;
    while i < text.len() && text[i].is_digit(10) {
        // Wrapping is noticed through the digit count below.
        mantissa = mantissa
            .wrapping_mul(10)
            .wrapping_add(text[i].digit() as u64);
        i += 1;
    }
    let mut digits = i;
    let mut exponent = 0i64;
    if i < text.len() && text[i].is(b'.') {
        let start = i + 1;
        let mut j = start;
        while j < text.len() && text[j].is_digit(10) {
            mantissa = mantissa
                .wrapping_mul(10)
                .wrapping_add(text[j].digit() as u64);
            j += 1;
        }
        exponent = start as i64 - j as i64;
        digits += j - start;
        // "5." is a number, "." is not.
        if digits > 0 {
            i = j;
        }
    }
    if digits == 0 {
        return None;
    }
    let digits_end = i;
    if i < text.len() && (text[i].is(b'e') || text[i].is(b'E')) {
        let mut j = i + 1;
        let negative = text.get(j).is_some_and(|c| c.is(b'-'));
        if negative || text.get(j).is_some_and(|c| c.is(b'+')) {
            j += 1;
        }
        let start = j;
        let mut e = 0i64;
        while j < text.len() && text[j].is_digit(10) {
            // Saturating far beyond any text length keeps the sum exact
            // enough and free of overflow.
            e = (e * 10 + text[j].digit() as i64).min(1 << 50);
            j += 1;
        }
        // An exponent without digits is not part of the number.
        if j > start {
            i = j;
            exponent += if negative { -e } else { e };
        }
    }
    if digits <= 19 {
        // The mantissa is exact.
        if mantissa <= 1 << 53 && (-22..=22).contains(&exponent) {
            // Both operands are exact, so the result is correctly rounded.
            let m = mantissa as f64;
            let v = if exponent < 0 {
                m / POW10[-exponent as usize]
            } else {
                m * POW10[exponent as usize]
            };
            return Some((v, i));
        }
        return Some((decimal_to_f64(mantissa, exponent), i));
    }
    Some((long_decimal(&text[..digits_end], exponent), i))
}

/// `mantissa * 10^exponent`, correctly rounded.
#[inline]
pub(crate) fn decimal_to_f64(mantissa: u64, exponent: i64) -> f64 {
    if mantissa == 0 || exponent < -400 {
        return 0.0;
    }
    if exponent > 400 {
        return f64::INFINITY;
    }
    eisel_lemire::convert(mantissa, exponent as i32).unwrap_or_else(|| {
        let mut buf = [0; 40];
        let at = crate::format::write_u64_before(&mut buf, 20, mantissa);
        buf[20] = b'e';
        let negative = exponent < 0;
        buf[21] = if negative { b'-' } else { b'+' };
        crate::format::write_padded(&mut buf[22..25], exponent.unsigned_abs());
        std_parse(&buf[at..25])
    })
}

/// The standard library's correctly rounded conversion.
#[cold]
fn std_parse(ascii: &[u8]) -> f64 {
    std::str::from_utf8(ascii)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(f64::NAN)
}

/// More than 19 digits: `text` holds digits and at most one point, and the
/// value is all of its digits times `10^exponent`.
#[cold]
fn long_decimal<U: Unit>(text: &[U], exponent: i64) -> f64 {
    let mut buf = [0u8; MAX_DIGITS + 32];
    let mut len = 0;
    let mut dropped = 0i64;
    let mut sticky = false;
    let mut mantissa = 0u64;
    for c in text.iter().filter(|c| !c.is(b'.')) {
        let d = c.digit() as u8;
        if len == 0 && d == 0 {
            continue;
        }
        if len < MAX_DIGITS {
            buf[len] = b'0' + d;
            len += 1;
            if len <= 19 {
                mantissa = mantissa * 10 + d as u64;
            }
        } else {
            dropped += 1;
            sticky |= d != 0;
        }
    }
    if len <= 19 {
        return decimal_to_f64(mantissa, exponent);
    }
    // If the first 19 digits and their successor round the same way, so does
    // everything between them.
    let e = exponent + dropped + len as i64;
    if e < -400 {
        return 0.0;
    }
    if e > 400 {
        return f64::INFINITY;
    }
    let short = (e - 19) as i32;
    if let (Some(a), Some(b)) = (
        eisel_lemire::convert(mantissa, short),
        eisel_lemire::convert(mantissa + 1, short),
    ) && a == b
    {
        return a;
    }
    let mut exponent = exponent + dropped;
    if sticky {
        buf[len] = b'1';
        len += 1;
        exponent -= 1;
    }
    buf[len] = b'e';
    buf[len + 1] = if exponent < 0 { b'-' } else { b'+' };
    crate::format::write_padded(&mut buf[len + 2..len + 7], exponent.unsigned_abs());
    std_parse(&buf[..len + 7])
}

/// `StringToNumber`: NaN when the text is not a StringNumericLiteral.
pub fn string_to_number<U: Unit>(text: &[U]) -> f64 {
    let text = trim(text);
    let [first, rest @ ..] = text else {
        return 0.0;
    };
    if first.is(b'0')
        && let [second, digits @ ..] = rest
        && !second.is_digit(10)
        && !second.is(b'.')
    {
        let radix = match second.code() | 0x20 {
            0x78 => 16,
            0x6F => 8,
            0x62 => 2,
            // Only an exponent can follow.
            _ => 10,
        };
        if radix != 10 {
            return if digits.is_empty() || !digits.iter().all(|c| c.is_digit(radix)) {
                f64::NAN
            } else {
                radix_digits(digits, radix)
            };
        }
    }
    let (negative, unsigned) = match first.code() {
        0x2D => (true, rest),
        0x2B => (false, rest),
        _ => (false, text),
    };
    let v = match scan_decimal(unsigned) {
        Some((v, len)) if len == unsigned.len() => v,
        None if unsigned.len() == 8 && starts_with(unsigned, b"Infinity") => f64::INFINITY,
        _ => return f64::NAN,
    };
    if negative { -v } else { v }
}

/// `parseFloat`: the longest prefix that is a StrDecimalLiteral.
pub fn parse_float<U: Unit>(text: &[U]) -> f64 {
    let text = trim_start(text);
    let (negative, unsigned) = match text {
        [c, rest @ ..] if c.is(b'-') => (true, rest),
        [c, rest @ ..] if c.is(b'+') => (false, rest),
        _ => (false, text),
    };
    let v = match scan_decimal(unsigned) {
        Some((v, _)) => v,
        None if starts_with(unsigned, b"Infinity") => f64::INFINITY,
        None => return f64::NAN,
    };
    if negative { -v } else { v }
}

/// `parseInt`; `radix` is the second argument after `ToInt32`.
///
/// The result is the double nearest to the exact value in every radix. (The
/// specification asks for that in radix 2, 4, 8, 10, 16 and 32 only, and V8's
/// result can be off in the last place in the others.)
pub fn parse_int<U: Unit>(text: &[U], radix: i32) -> f64 {
    let mut text = trim_start(text);
    let mut negative = false;
    if let [c, rest @ ..] = text
        && (c.is(b'-') || c.is(b'+'))
    {
        negative = c.is(b'-');
        text = rest;
    }
    let mut radix = radix;
    if (radix == 0 || radix == 16)
        && let [zero, x, rest @ ..] = text
        && zero.is(b'0')
        && x.code() | 0x20 == 0x78
    {
        text = rest;
        radix = 16;
    }
    if radix == 0 {
        radix = 10;
    }
    if !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let radix = radix as u32;
    let len = text.iter().take_while(|c| c.is_digit(radix)).count();
    if len == 0 {
        return f64::NAN;
    }
    let v = radix_digits(&text[..len], radix);
    if negative { -v } else { v }
}

/// The value of a NumericLiteral's digits: a decimal literal for radix 10
/// (point and exponent allowed), otherwise digits only. The lexer has removed
/// separators and any `0x` prefix, and guarantees validity.
pub fn literal_to_number<U: Unit>(digits: &[U], radix: u32) -> f64 {
    if radix == 10 {
        scan_decimal(digits).map_or(f64::NAN, |(v, _)| v)
    } else {
        radix_digits(digits, radix)
    }
}

/// The double nearest to a run of valid digits, halves to even.
fn radix_digits<U: Unit>(digits: &[U], radix: u32) -> f64 {
    if radix == 10 {
        return scan_decimal(digits).map_or(f64::NAN, |(v, _)| v);
    }
    let zeros = digits.iter().take_while(|c| c.is(b'0')).count();
    let digits = &digits[zeros..];
    let shift = 64 - (radix as u64 - 1).leading_zeros();
    if digits.len() as u32 * shift <= 64 && digits.len() <= 64 {
        // Converting a 64-bit integer rounds once, half to even.
        return digits
            .iter()
            .fold(0u64, |v, c| v * radix as u64 + c.digit() as u64) as f64;
    }
    if !radix.is_power_of_two() {
        return U::with_ascii(digits, |d| digits_to_f64(d, radix));
    }
    // Keep 60 to 64 bits and fold the rest into a sticky bit.
    let take = (64 / shift) as usize;
    let v = digits[..take]
        .iter()
        .fold(0u64, |v, c| v << shift | c.digit() as u64);
    let lost = digits[take..].iter().any(|c| !c.is(b'0'));
    let scale = (digits.len() - take).saturating_mul(shift as usize);
    crate::math::scalbn((v | lost as u64) as f64, scale.min(5000) as i32)
}

/// `CanonicalNumericIndexString`: the number whose `ToString` is `text`, or
/// -0 for "-0".
pub fn canonical_numeric<U: Unit>(text: &[U]) -> Option<f64> {
    let [first, rest @ ..] = text else {
        return None;
    };
    // Almost every property name fails here.
    if !(first.is_digit(10) || first.is(b'-') || first.is(b'I') || first.is(b'N')) {
        return None;
    }
    if text.len() > 25 {
        return None;
    }
    if first.is(b'-') && rest.len() == 1 && rest[0].is(b'0') {
        return Some(-0.0);
    }
    let v = string_to_number(text);
    let mut buf = NumberBuffer::new();
    let s = buf.format(v).as_bytes();
    (s.len() == text.len() && starts_with(text, s)).then_some(v)
}

/// The value of a canonical integer (no sign, no leading zero) up to `max`.
#[inline(always)]
fn canonical_integer<U: Unit>(text: &[U], longest: usize, max: u64) -> Option<u64> {
    if text.is_empty() || text.len() > longest || (text[0].is(b'0') && text.len() > 1) {
        return None;
    }
    let mut v = 0u64;
    for c in text {
        let d = c.code().wrapping_sub('0' as u32);
        if d > 9 {
            return None;
        }
        v = v * 10 + d as u64;
    }
    (v <= max).then_some(v)
}

/// An array index: a canonical integer in `0..=2^32 - 2`.
#[inline]
pub fn array_index<U: Unit>(text: &[U]) -> Option<u32> {
    canonical_integer(text, 10, u32::MAX as u64 - 1).map(|v| v as u32)
}

/// An integer index: a canonical integer in `0..=2^53 - 1`.
#[inline]
pub fn integer_index<U: Unit>(text: &[U]) -> Option<u64> {
    canonical_integer(text, 16, (1 << 53) - 1)
}

mod eisel_lemire;

#[cfg(test)]
mod tests;
