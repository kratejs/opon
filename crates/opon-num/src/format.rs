//! Numbers to text: `Number::toString`, `toFixed`, `toExponential`,
//! `toPrecision`. Results borrow a caller-owned buffer; nothing allocates.

use std::mem::MaybeUninit;

static DIGIT_PAIRS: [[u8; 2]; 100] = {
    let mut t = [[0; 2]; 100];
    let mut i = 0;
    while i < 100 {
        t[i] = [b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
        i += 1;
    }
    t
};

pub(crate) static DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

pub(crate) const TEN19: u64 = 10_000_000_000_000_000_000;

/// 10^0 to 10^22 fit `u128` together with a 53-bit factor.
static POW10: [u128; 23] = {
    let mut t = [1; 23];
    let mut i = 1;
    while i < 23 {
        t[i] = t[i - 1] * 10;
        i += 1;
    }
    t
};

/// Writes `v` in decimal so that it ends at `end`; returns where it starts.
#[inline(always)]
pub(crate) fn write_u64_before(buf: &mut [u8], mut end: usize, mut v: u64) -> usize {
    while v >= 100 {
        end -= 2;
        buf[end..end + 2].copy_from_slice(&DIGIT_PAIRS[(v % 100) as usize]);
        v /= 100;
    }
    if v >= 10 {
        end -= 2;
        buf[end..end + 2].copy_from_slice(&DIGIT_PAIRS[v as usize]);
    } else {
        end -= 1;
        buf[end] = b'0' + v as u8;
    }
    end
}

/// Fills `out` with the last `out.len()` decimal digits of `v`.
#[inline]
pub(crate) fn write_padded(out: &mut [u8], mut v: u64) {
    let mut pairs = out.rchunks_exact_mut(2);
    for pair in &mut pairs {
        pair.copy_from_slice(&DIGIT_PAIRS[(v % 100) as usize]);
        v /= 100;
    }
    if let [first] = pairs.into_remainder() {
        *first = b'0' + (v % 10) as u8;
    }
}

/// Fills `out`, 19 bytes long, with the digits of `v`, below 10^19. The parts
/// do not wait for each other, and short divisions are quicker.
#[inline]
pub(crate) fn write_19(out: &mut [u8], v: u64) {
    const TEN8: u64 = 100_000_000;
    let (high, low) = (v / TEN8, (v % TEN8) as u32);
    let (top, middle) = ((high / TEN8) as u32, (high % TEN8) as u32);
    out[0] = b'0' + (top / 100) as u8;
    out[1..3].copy_from_slice(&DIGIT_PAIRS[(top % 100) as usize]);
    write_8(&mut out[3..11], middle);
    write_8(&mut out[11..19], low);
}
#[inline]
fn write_8(out: &mut [u8], v: u32) {
    let (high, low) = (v / 10000, v % 10000);
    out[..2].copy_from_slice(&DIGIT_PAIRS[(high / 100) as usize]);
    out[2..4].copy_from_slice(&DIGIT_PAIRS[(high % 100) as usize]);
    out[4..6].copy_from_slice(&DIGIT_PAIRS[(low / 100) as usize]);
    out[6..8].copy_from_slice(&DIGIT_PAIRS[(low % 100) as usize]);
}

#[inline(always)]
fn ascii(bytes: &[u8]) -> &str {
    debug_assert!(bytes.is_ascii());
    // SAFETY: every writer in this module produces ASCII only.
    unsafe { std::str::from_utf8_unchecked(bytes) }
}

/// Room for any `Number::toString` result in base 10.
pub struct NumberBuffer {
    float: zmij_ecma::Buffer,
    integer: [u8; 24],
}

impl Default for NumberBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl NumberBuffer {
    #[inline(always)]
    pub fn new() -> Self {
        Self {
            float: zmij_ecma::Buffer::new(),
            integer: [0; 24],
        }
    }

    /// `Number::toString(x, 10)`.
    #[inline]
    pub fn format(&mut self, x: f64) -> &str {
        // SAFETY: only converted when in range.
        if x.abs() < 9007199254740992.0 {
            let i = unsafe { x.to_int_unchecked::<i64>() };
            if i as f64 == x {
                return self.format_i64(i);
            }
            return self.float.format_finite(x);
        }
        self.format_large(x)
    }

    #[cold]
    fn format_large(&mut self, x: f64) -> &str {
        if x.is_nan() {
            "NaN"
        } else if x.is_infinite() {
            if x > 0.0 { "Infinity" } else { "-Infinity" }
        } else {
            self.float.format_finite(x)
        }
    }

    #[inline(always)]
    pub fn format_i32(&mut self, i: i32) -> &str {
        self.format_i64(i as i64)
    }

    #[inline]
    pub fn format_i64(&mut self, i: i64) -> &str {
        let mut start = write_u64_before(&mut self.integer, 24, i.unsigned_abs());
        if i < 0 {
            start -= 1;
            self.integer[start] = b'-';
        }
        ascii(&self.integer[start..])
    }
}

/// Room for the results of `toString(radix)`, `toFixed`, `toExponential` and
/// `toPrecision`.
pub struct LongBuffer {
    bytes: [MaybeUninit<u8>; LongBuffer::SIZE],
}

impl Default for LongBuffer {
    fn default() -> Self {
        Self::new()
    }
}

/// `m * 2^e == |x|` for a finite `x`.
#[inline]
fn decompose(x: f64) -> (u64, i32) {
    let bits = x.to_bits();
    let e = (bits >> 52 & 0x7FF) as i32;
    let m = bits & ((1 << 52) - 1);
    if e == 0 {
        (m, -1074)
    } else {
        (m | 1 << 52, e - 1075)
    }
}

/// `v / 2^shift`, halves up.
#[inline(always)]
fn shift_round(v: u128, shift: u32) -> u128 {
    match shift {
        0 => v,
        1..=127 => (v >> shift) + (v >> (shift - 1) & 1),
        // Callers keep v below 2^127, so this is below one half.
        _ => 0,
    }
}

impl LongBuffer {
    /// Base 2 needs 1074 fraction or 1024 integer digits; the radix point
    /// sits in the middle.
    const SIZE: usize = 2200;

    #[inline(always)]
    pub fn new() -> Self {
        Self {
            bytes: [MaybeUninit::uninit(); Self::SIZE],
        }
    }

    /// The first `n` bytes, zeroed.
    #[inline(always)]
    fn take(&mut self, n: usize) -> &mut [u8] {
        let part = &mut self.bytes[..n];
        part.fill(MaybeUninit::new(0));
        // SAFETY: just initialised.
        unsafe { &mut *(part as *mut [MaybeUninit<u8>] as *mut [u8]) }
    }

    fn put(&mut self, s: &str) -> &str {
        let out = self.take(s.len());
        out.copy_from_slice(s.as_bytes());
        ascii(out)
    }

    /// `Number::toString(x, radix)` for `radix` in 2..=36.
    ///
    /// The specification leaves the digits of fractions open; this is V8's
    /// algorithm, which stops as soon as the digits identify the double.
    pub fn radix(&mut self, x: f64, radix: u32) -> &str {
        assert!((2..=36).contains(&radix));
        if radix == 10 || !x.is_finite() || x == 0.0 {
            return self.put(NumberBuffer::new().format(x));
        }
        let mut integer = crate::math::floor(x.abs());
        let fraction = x.abs() - integer;
        if fraction == 0.0 && integer < 9007199254740992.0 {
            let buf = self.take(64);
            let mut at = radix_before(buf, 64, integer as u64, radix);
            if x < 0.0 {
                at -= 1;
                buf[at] = b'-';
            }
            return ascii(&buf[at..]);
        }
        // With a power of two for the radix the digits are groups of bits: all of
        // them, since any that is set counts. From 2^-11 on, those after the
        // point fit in a word.
        if radix.is_power_of_two() && (1.0 / 2048.0..9007199254740992.0).contains(&x.abs()) {
            let (shift, mut bits) = (radix.trailing_zeros(), (fraction * 2f64.powi(64)) as u64);
            let buf = self.take(160);
            let mut end = 81;
            buf[80] = b'.';
            while bits != 0 {
                buf[end] = DIGITS[(bits >> (64 - shift)) as usize];
                bits <<= shift;
                end += 1;
            }
            let mut start = radix_before(buf, 80, integer as u64, radix);
            if x < 0.0 {
                start -= 1;
                buf[start] = b'-';
            }
            return ascii(&buf[start..end]);
        }
        // Numbers of ordinary size have at most 53 digits before the point, and
        // 53 that count after it and after at most 17 zeros.
        let usual = (1e-5..9007199254740992.0).contains(&x.abs());
        let size = if usual { 160 } else { Self::SIZE };
        let buf = self.take(size);
        let point = size / 2;
        let mut end = point;
        let base = radix as f64;
        let next = f64::from_bits(x.abs().to_bits() + 1);
        let mut delta = (0.5 * (next - x.abs())).max(5e-324);
        let mut fraction = fraction;
        if fraction >= delta {
            buf[end] = b'.';
            end += 1;
            loop {
                fraction *= base;
                delta *= base;
                let digit = fraction as u32;
                buf[end] = DIGITS[digit as usize];
                end += 1;
                fraction -= digit as f64;
                let up = fraction > 0.5 || (fraction == 0.5 && digit & 1 == 1);
                if up && fraction + delta > 1.0 {
                    // Round up, dropping digits that carry.
                    loop {
                        end -= 1;
                        if end == point {
                            integer += 1.0;
                            break;
                        }
                        let digit = (buf[end] as char).to_digit(36).unwrap_or(0) + 1;
                        if digit < radix {
                            buf[end] = DIGITS[digit as usize];
                            end += 1;
                            break;
                        }
                    }
                    break;
                }
                if fraction < delta {
                    break;
                }
            }
        }
        let mut start = point;
        // Digits beyond the precision of a double are zeros.
        while integer / base >= 9007199254740992.0 {
            integer /= base;
            start -= 1;
            buf[start] = b'0';
        }
        while integer >= 9007199254740992.0 {
            let digit = crate::math::fmod(integer, base);
            start -= 1;
            buf[start] = DIGITS[digit as usize];
            integer = (integer - digit) / base;
        }
        start = radix_before(buf, start, integer as u64, radix);
        if x < 0.0 {
            start -= 1;
            buf[start] = b'-';
        }
        ascii(&buf[start..end])
    }

    /// `Number.prototype.toFixed(digits)` for `digits` in 0..=100.
    pub fn fixed(&mut self, x: f64, digits: u32) -> &str {
        assert!(digits <= 100);
        if !(x.abs() < 1e21) {
            return self.put(NumberBuffer::new().format(x));
        }
        let digits = digits as usize;
        let mut raw = DigitBuffer::new();
        let (m, e) = decompose(x);
        raw.scaled(m, e, digits as i32);
        let all = raw.as_bytes();
        // At least one digit before the point.
        let zeros = (digits + 1).saturating_sub(all.len());
        let integer = all.len() + zeros - digits;
        let buf = self.take(1 + integer + 1 + digits);
        let mut w = Writer { buf, len: 0 };
        if x < 0.0 {
            w.push(b"-");
        }
        w.push_with_point(zeros, all, integer);
        w.finish()
    }

    /// `Number.prototype.toExponential`; `None` stands for `undefined` and
    /// gives as many digits as necessary, otherwise 0..=100.
    pub fn exponential(&mut self, x: f64, digits: Option<u32>) -> &str {
        if !x.is_finite() {
            return self.put(NumberBuffer::new().format(x));
        }
        let mut raw = DigitBuffer::new();
        let exponent = match digits {
            Some(d) => {
                assert!(d <= 100);
                raw.significant(x, d as usize + 1)
            }
            None => raw.shortest(x),
        };
        self.write_exponential(x < 0.0, raw.as_bytes(), exponent)
    }

    /// `Number.prototype.toPrecision(precision)` for 1..=100.
    pub fn precision(&mut self, x: f64, precision: u32) -> &str {
        assert!((1..=100).contains(&precision));
        if !x.is_finite() {
            return self.put(NumberBuffer::new().format(x));
        }
        let mut raw = DigitBuffer::new();
        let exponent = raw.significant(x, precision as usize);
        let digits = raw.as_bytes();
        if exponent < -6 || exponent >= precision as i32 {
            return self.write_exponential(x < 0.0, digits, exponent);
        }
        let zeros = (-exponent).max(0) as usize;
        let buf = self.take(digits.len() + zeros + 2);
        let mut w = Writer { buf, len: 0 };
        if x < 0.0 {
            w.push(b"-");
        }
        w.push_with_point(zeros, digits, exponent.max(0) as usize + 1);
        w.finish()
    }

    fn write_exponential(&mut self, negative: bool, digits: &[u8], exponent: i32) -> &str {
        let buf = self.take(digits.len() + 8);
        let mut w = Writer { buf, len: 0 };
        if negative {
            w.push(b"-");
        }
        w.push_with_point(0, digits, 1);
        w.push(if exponent < 0 { b"e-" } else { b"e+" });
        let mut e = [0; 4];
        let at = write_u64_before(&mut e, 4, exponent.unsigned_abs() as u64);
        w.push(&e[at..]);
        w.finish()
    }
}

/// Writes `v` in `radix` so that it ends at `end`; returns where it starts.
#[inline]
pub(crate) fn radix_before(buf: &mut [u8], mut end: usize, mut v: u64, radix: u32) -> usize {
    if radix.is_power_of_two() {
        let shift = radix.trailing_zeros();
        let mask = radix as u64 - 1;
        loop {
            end -= 1;
            buf[end] = DIGITS[(v & mask) as usize];
            v >>= shift;
            if v == 0 {
                return end;
            }
        }
    }
    let radix = radix as u64;
    loop {
        end -= 1;
        buf[end] = DIGITS[(v % radix) as usize];
        v /= radix;
        if v == 0 {
            return end;
        }
    }
}

struct Writer<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl<'a> Writer<'a> {
    #[inline]
    fn push(&mut self, s: &[u8]) {
        self.buf[self.len..self.len + s.len()].copy_from_slice(s);
        self.len += s.len();
    }

    /// `zeros` zeros and then `digits`, with a point after the first
    /// `integer` of them unless that is all.
    fn push_with_point(&mut self, zeros: usize, digits: &[u8], integer: usize) {
        let at = self.len;
        let total = zeros + digits.len();
        // Leave a gap for the point by placing the two halves separately.
        let place = |i: usize| at + i + (i >= integer) as usize;
        for i in 0..zeros {
            self.buf[place(i)] = b'0';
        }
        let split = integer.saturating_sub(zeros).min(digits.len());
        let (a, b) = digits.split_at(split);
        self.buf[at + zeros..at + zeros + a.len()].copy_from_slice(a);
        if !b.is_empty() {
            let from = place(zeros + split);
            self.buf[from..from + b.len()].copy_from_slice(b);
        }
        self.len = at + total;
        if total > integer {
            self.buf[at + integer] = b'.';
            self.len += 1;
        }
    }

    fn finish(self) -> &'a str {
        let Writer { buf, len } = self;
        ascii(&buf[..len])
    }
}

/// Decimal digits without a point. 10^21 * 10^100 is the longest result, but
/// rounding a huge integer passes through all of its 309 digits.
struct DigitBuffer {
    bytes: [MaybeUninit<u8>; 340],
    start: usize,
    end: usize,
}

impl DigitBuffer {
    #[inline(always)]
    fn new() -> Self {
        Self {
            bytes: [MaybeUninit::uninit(); 340],
            start: 0,
            end: 0,
        }
    }

    #[inline(always)]
    fn as_bytes(&self) -> &[u8] {
        let part = &self.bytes[self.start..self.end];
        // SAFETY: `start..end` only ever covers written bytes.
        unsafe { &*(part as *const [MaybeUninit<u8>] as *const [u8]) }
    }

    /// Zeroes the last `n` bytes and returns them.
    #[inline(always)]
    fn tail(&mut self, n: usize) -> &mut [u8] {
        self.end = self.bytes.len();
        self.start = self.end - n;
        let part = &mut self.bytes[self.start..];
        part.fill(MaybeUninit::new(0));
        // SAFETY: just initialised.
        unsafe { &mut *(part as *mut [MaybeUninit<u8>] as *mut [u8]) }
    }

    fn set_u128(&mut self, v: u128) {
        let buf = self.tail(40);
        let at = if let Ok(v) = u64::try_from(v) {
            write_u64_before(buf, 40, v)
        } else {
            let (high, low) = (v / TEN19 as u128, (v % TEN19 as u128) as u64);
            write_padded(&mut buf[21..], low);
            if let Ok(high) = u64::try_from(high) {
                write_u64_before(buf, 21, high)
            } else {
                write_padded(&mut buf[2..21], (high % TEN19 as u128) as u64);
                write_u64_before(buf, 2, (high / TEN19 as u128) as u64)
            }
        };
        self.start += at;
    }

    /// The integer nearest to `m * 2^e * 10^scale`, halves up.
    fn scaled(&mut self, m: u64, e: i32, scale: i32) {
        if (0..=22).contains(&scale) {
            let v = m as u128 * POW10[scale as usize];
            if e <= 0 {
                return self.set_u128(shift_round(v, -e as u32));
            }
            if v.leading_zeros() as i32 > e {
                return self.set_u128(v << e);
            }
        } else if (-22..0).contains(&scale) && e <= 11 {
            // Dropping the fraction first cannot change a half-up result.
            let integer = if e >= 0 {
                m << e
            } else {
                m.checked_shr(-e as u32).unwrap_or(0)
            } as u128;
            let unit = POW10[-scale as usize];
            return self.set_u128((integer + unit / 2) / unit);
        }
        self.scaled_wide(m, e, scale);
    }

    #[cold]
    fn scaled_wide(&mut self, m: u64, e: i32, scale: i32) {
        let mut w = Wide::new(m);
        if scale >= 0 {
            w.mul_pow10(scale as u32);
            if e >= 0 {
                w.shl(e as u32);
            } else {
                w.shr_round(-e as u32);
            }
            self.set_wide(w);
            return;
        }
        if e >= 0 {
            w.shl(e as u32);
        } else {
            w = Wide::new(m.checked_shr(-e as u32).unwrap_or(0));
        }
        self.set_wide(w);
        let drop = -scale as usize;
        let len = self.end - self.start;
        if drop > len {
            self.set_u128(0);
            return;
        }
        let up = self.as_bytes()[len - drop] >= b'5';
        self.end -= drop;
        if up {
            let mut at = self.end;
            loop {
                if at == self.start {
                    self.start -= 1;
                    self.bytes[self.start].write(b'1');
                    break;
                }
                at -= 1;
                // SAFETY: `at` is inside the written range.
                let digit = unsafe { self.bytes[at].assume_init() };
                if digit < b'9' {
                    self.bytes[at].write(digit + 1);
                    break;
                }
                self.bytes[at].write(b'0');
            }
        } else if self.start == self.end {
            self.set_u128(0);
        }
    }

    fn set_wide(&mut self, mut w: Wide) {
        let buf = self.tail(330);
        let mut at = buf.len();
        while w.len > 1 {
            let low = w.div_ten19();
            write_padded(&mut buf[at - 19..at], low);
            at -= 19;
        }
        // The last limb may still exceed 19 digits.
        at = if w.limbs[0] == 0 && at < buf.len() {
            at
        } else {
            write_u64_before(buf, at, w.limbs[0])
        };
        // A zero top limb leaves zeros in front.
        let zeros = buf[at..].iter().take_while(|&&d| d == b'0').count();
        let at = (at + zeros).min(buf.len() - 1);
        self.start += at;
    }

    /// Exactly `count` significant digits of `x`, halves up; returns the
    /// decimal exponent of the first.
    fn significant(&mut self, x: f64, count: usize) -> i32 {
        if x == 0.0 {
            self.tail(count).fill(b'0');
            return 0;
        }
        let (m, e) = decompose(x);
        // log2 of the significand is at least its linear interpolation, so
        // this is never too large and seldom too small.
        let top = 63 - m.leading_zeros() as i32;
        let log2 = (e + top - 1) as f64 + m as f64 / (1u64 << top) as f64;
        let mut exponent = crate::math::floor(log2 * std::f64::consts::LOG10_2) as i32;
        loop {
            self.scaled(m, e, count as i32 - 1 - exponent);
            let len = self.end - self.start;
            if len == count && self.as_bytes()[0] != b'0' {
                return exponent;
            }
            // Too long also when rounding carried into a new digit.
            exponent += if len > count { 1 } else { -1 };
        }
    }

    /// The digits of `Number::toString`; returns the exponent of the first.
    fn shortest(&mut self, x: f64) -> i32 {
        let mut number = NumberBuffer::new();
        let s = number.format(x.abs()).as_bytes();
        let (mantissa, exponent) = match s.iter().position(|&c| c == b'e') {
            Some(at) => {
                let digits = s[at + 2..]
                    .iter()
                    .fold(0, |v, d| v * 10 + (d - b'0') as i32);
                (&s[..at], if s[at + 1] == b'-' { -digits } else { digits })
            }
            None => (s, 0),
        };
        let point = mantissa
            .iter()
            .position(|&c| c == b'.')
            .unwrap_or(mantissa.len());
        let buf = self.tail(24);
        let mut n = 0;
        for &c in mantissa.iter().filter(|&&c| c != b'.') {
            buf[n] = c;
            n += 1;
        }
        let zeros = buf[..n - 1].iter().take_while(|&&c| c == b'0').count();
        while n > zeros + 1 && buf[n - 1] == b'0' {
            n -= 1;
        }
        self.end = self.start + n;
        self.start += zeros;
        exponent + point as i32 - 1 - zeros as i32
    }
}

/// A small fixed-capacity natural number. The largest needed is
/// 2^53 * 10^424 (100 digits of 5e-324), 1462 bits.
struct Wide {
    limbs: [u64; 24],
    len: usize,
}

impl Wide {
    fn new(v: u64) -> Self {
        let mut limbs = [0; 24];
        limbs[0] = v;
        Self { limbs, len: 1 }
    }

    fn mul(&mut self, by: u64) {
        let mut carry = 0;
        for limb in &mut self.limbs[..self.len] {
            let t = *limb as u128 * by as u128 + carry as u128;
            *limb = t as u64;
            carry = (t >> 64) as u64;
        }
        if carry != 0 {
            self.limbs[self.len] = carry;
            self.len += 1;
        }
    }

    fn mul_pow10(&mut self, mut n: u32) {
        while n >= 19 {
            self.mul(TEN19);
            n -= 19;
        }
        self.mul(10u64.pow(n));
    }

    fn shl(&mut self, n: u32) {
        let (limbs, bits) = ((n / 64) as usize, n % 64);
        if bits > 0 {
            self.mul(1 << bits);
        }
        self.limbs.copy_within(0..self.len, limbs);
        self.limbs[..limbs].fill(0);
        self.len += limbs;
    }

    /// Divides by 2^n, halves up.
    fn shr_round(&mut self, n: u32) {
        let half = n - 1;
        let bit = |i: u32| {
            let limb = (i / 64) as usize;
            limb < self.len && self.limbs[limb] >> (i % 64) & 1 == 1
        };
        let up = bit(half);
        let (skip, bits) = ((n / 64) as usize, n % 64);
        let limb = |i: usize| if i < self.len { self.limbs[i] } else { 0 };
        let mut out = [0; 24];
        for (i, out) in out.iter_mut().enumerate() {
            let low = limb(i + skip) >> bits;
            let high = if bits > 0 {
                limb(i + skip + 1) << (64 - bits)
            } else {
                0
            };
            *out = low | high;
        }
        self.limbs = out;
        self.len = self.len.saturating_sub(skip).max(1);
        if up {
            for (i, limb) in self.limbs.iter_mut().enumerate() {
                let (v, carry) = limb.overflowing_add(1);
                *limb = v;
                if !carry {
                    self.len = self.len.max(i + 1);
                    break;
                }
            }
        }
        while self.len > 1 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    /// Divides by 10^19 and returns the remainder.
    fn div_ten19(&mut self) -> u64 {
        let mut rem = 0u64;
        for limb in self.limbs[..self.len].iter_mut().rev() {
            let t = (rem as u128) << 64 | *limb as u128;
            *limb = (t / TEN19 as u128) as u64;
            rem = (t % TEN19 as u128) as u64;
        }
        while self.len > 1 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
        rem
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: f64) -> String {
        NumberBuffer::new().format(x).to_owned()
    }

    #[test]
    fn shortest() {
        for (x, e) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.5, "-1.5"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e21, "1e+21"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e-6, "0.000001"),
            (1e-7, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
            (9007199254740991.0, "9007199254740991"),
            (9007199254740993.0, "9007199254740992"),
            (-2147483648.0, "-2147483648"),
            (4294967295.0, "4294967295"),
            (1e23, "1e+23"),
            (2e-7, "2e-7"),
            (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(s(x), e);
        }
        assert_eq!(NumberBuffer::new().format_i32(i32::MIN), "-2147483648");
    }

    #[test]
    fn fixed() {
        for (x, d, e) in [
            (0.0, 0, "0"),
            (-0.0, 2, "0.00"),
            (0.5, 0, "1"),
            (1.5, 0, "2"),
            (2.5, 0, "3"),
            (-2.5, 0, "-3"),
            (-0.0000001, 2, "-0.00"),
            (1.005, 2, "1.00"),
            (1.45, 1, "1.4"),
            (1000000000000000128.0, 1, "1000000000000000128.0"),
            (1e21, 5, "1e+21"),
            (999999999999999868928.0, 2, "999999999999999868928.00"),
            (123.456, 10, "123.4560000000"),
            (0.000001, 7, "0.0000010"),
            (5e-324, 3, "0.000"),
            (0.1, 30, "0.100000000000000005551115123126"),
            (f64::NAN, 2, "NaN"),
        ] {
            assert_eq!(LongBuffer::new().fixed(x, d), e, "{x} {d}");
        }
        let long = LongBuffer::new().fixed(1e-10, 100).to_owned();
        assert_eq!(
            long,
            "0.0000000001000000000000000036432197315497741579165547065599639608990401029586791992187500000000000000"
        );
    }

    #[test]
    fn exponential_and_precision() {
        for (x, d, e) in [
            (0.0, Some(0), "0e+0"),
            (0.0, Some(2), "0.00e+0"),
            (0.0, None, "0e+0"),
            (123456.0, None, "1.23456e+5"),
            (123456.0, Some(2), "1.23e+5"),
            (0.00015, Some(0), "1e-4"),
            (25.0, Some(0), "3e+1"),
            (9.9996, Some(3), "1.000e+1"),
            (-1.5e-9, None, "-1.5e-9"),
            (100.0, None, "1e+2"),
            (5e-324, Some(3), "4.941e-324"),
            (f64::MAX, Some(0), "2e+308"),
        ] {
            assert_eq!(LongBuffer::new().exponential(x, d), e, "{x} {d:?}");
        }
        for (x, p, e) in [
            (0.0, 1, "0"),
            (0.0, 4, "0.000"),
            (123.456, 4, "123.5"),
            (123.456, 2, "1.2e+2"),
            (0.000001, 2, "0.0000010"),
            (0.0000001, 2, "1.0e-7"),
            (1e21, 22, "1000000000000000000000"),
            (99.99, 3, "100"),
            (-1.25, 2, "-1.3"),
            (35.0, 1, "4e+1"),
        ] {
            assert_eq!(LongBuffer::new().precision(x, p), e, "{x} {p}");
        }
    }

    #[test]
    fn radix() {
        for (x, r, e) in [
            (0.0, 2, "0"),
            (-0.0, 16, "0"),
            (255.0, 16, "ff"),
            (-255.0, 2, "-11111111"),
            (0.5, 2, "0.1"),
            (0.1, 3, "0.0022002200220022002200220022002201"),
            (1e21, 16, "3635c9adc5dea00000"),
            (35.0, 36, "z"),
            (f64::NAN, 2, "NaN"),
            (f64::INFINITY, 2, "Infinity"),
            (1.5, 10, "1.5"),
        ] {
            assert_eq!(LongBuffer::new().radix(x, r), e, "{x} {r}");
        }
        // Bits taken as digits are worth the number again.
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for i in 0..4000u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(i | 1);
            let exponent = 1023 - 14 + x % 68;
            let n = f64::from_bits(exponent << 52 | x >> 12 >> (i % 50) << (i % 50));
            for radix in [2, 4, 8, 16, 32] {
                let mut buffer = LongBuffer::new();
                let text = buffer.radix(n, radix);
                let (whole, rest) = text.split_once('.').unwrap_or((text, ""));
                let digits = |t: &str| {
                    t.chars()
                        .map(|c| c.to_digit(36).unwrap() as f64)
                        .collect::<Vec<_>>()
                };
                let mut value = digits(whole).iter().fold(0.0, |v, d| v * radix as f64 + d);
                let mut unit = 1.0;
                for d in digits(rest) {
                    unit /= radix as f64;
                    value += d * unit;
                }
                assert_eq!(value, n, "{text}");
                assert!(
                    !rest.ends_with('0') && (rest.is_empty() || rest.len() < 70),
                    "{text}"
                );
            }
        }
        assert_eq!(LongBuffer::new().radix(5e-324, 2).len(), 1076);
        assert_eq!(LongBuffer::new().radix(-f64::MAX, 2).len(), 1025);
    }
}
