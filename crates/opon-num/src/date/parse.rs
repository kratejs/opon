//! `Date.parse`: the ISO format, falling back on the lenient format browsers
//! share. The fallback follows V8's `DateParser` token by token, since only
//! that defines which strings are accepted.

use super::{TimeZones, make_date, make_day, make_time, time_clip};
use crate::parse::{Unit, is_white_space};

/// What a date text says. Months count from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    /// The UTC offset in seconds; `None` means local time.
    pub offset: Option<i32>,
}

/// `Date.parse`: the time value, or NaN.
pub fn parse<U: Unit>(text: &[U], zones: &mut TimeZones) -> f64 {
    if let Some(time) = parse_utc_iso(text) {
        return time;
    }
    parse_any(text, zones)
}

fn parse_any<U: Unit>(text: &[U], zones: &mut TimeZones) -> f64 {
    let Some(p) = parse_fields(text) else {
        return f64::NAN;
    };
    let day = make_day(p.year as f64, p.month as f64, p.day as f64);
    let time = make_time(
        p.hour as f64,
        p.minute as f64,
        p.second as f64,
        p.millisecond as f64,
    );
    let date = make_date(day, time);
    time_clip(match p.offset {
        Some(offset) => date - offset as f64 * 1000.0,
        // Local times a little outside the range may be valid in UTC.
        None if date.abs() <= super::MAX_TIME + 86_400_000.0 * 30.0 => {
            zones.utc_from_local(date as i64) as f64
        }
        None => f64::NAN,
    })
}

/// What `toISOString` writes for the years 0 to 9999, also without milliseconds
/// or without a time: by far the most common input. Anything unusual is left to the general parser.
#[inline]
fn parse_utc_iso<U: Unit>(text: &[U]) -> Option<f64> {
    let len = text.len();
    if !matches!(len, 10 | 20 | 24) {
        return None;
    }
    let marks = [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, if len == 20 { b'Z' } else { b'.' }),
        (23, b'Z'),
    ];
    if !marks.iter().all(|&(i, c)| i >= len || text[i].is(c)) {
        return None;
    }
    let mut valid = true;
    let mut number = |from: usize, to: usize| {
        text[from..to].iter().fold(0, |n, c| {
            let digit = c.code().wrapping_sub(b'0' as u32);
            valid &= digit < 10;
            n * 10 + (digit & 15)
        })
    };
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let (mut hour, mut minute, mut second, mut ms) = (0, 0, 0, 0);
    if len > 10 {
        (hour, minute, second) = (number(11, 13), number(14, 16), number(17, 19));
    }
    if len > 20 {
        ms = number(20, 23);
    }
    valid &= (1..=12).contains(&month) && (1..=31).contains(&day);
    valid &= hour < 24 && minute < 60 && second < 60;
    if !valid {
        return None;
    }
    let days = super::days_from_civil(year as i32, month - 1, day as i32) as i64;
    let time = ((hour * 60 + minute) * 60 + second) * 1000 + ms;
    Some((days * super::MS_PER_DAY + time as i64) as f64)
}

#[derive(Clone, Copy, PartialEq)]
enum Token {
    Invalid,
    Unknown,
    WhiteSpace,
    /// Value and number of digits.
    Number(i32, usize),
    Symbol(u8),
    End,
    Word,
    Month(i32),
    AmPm(i32),
    /// Hours ahead of UTC, and whether it was written `Z`.
    Zone(i32, bool),
    TimeSeparator,
}

impl Token {
    fn is_fixed(self, length: usize) -> bool {
        matches!(self, Token::Number(_, n) if n == length)
    }

    fn number(self) -> Option<i32> {
        match self {
            Token::Number(n, _) => Some(n),
            _ => None,
        }
    }

    /// The number if it has exactly two digits and is in range.
    fn two_digits(self, low: i32, high: i32) -> Option<i32> {
        match self {
            Token::Number(n, 2) if (low..=high).contains(&n) => Some(n),
            _ => None,
        }
    }

    fn sign(self) -> Option<i32> {
        match self {
            Token::Symbol(b'+') => Some(1),
            Token::Symbol(b'-') => Some(-1),
            _ => None,
        }
    }
}

/// These two are letters to V8's date scanner, not space.
fn is_line_separator(c: u32) -> bool {
    matches!(c, 0x2028 | 0x2029)
}

struct Scanner<'a, U> {
    text: &'a [U],
    at: usize,
    next: Token,
}

impl<'a, U: Unit> Scanner<'a, U> {
    fn new(text: &'a [U]) -> Self {
        let mut s = Self {
            text,
            at: 0,
            next: Token::End,
        };
        s.next = s.scan();
        s
    }

    /// The current character; a NUL ends the text, as it does in V8.
    fn char(&self) -> u32 {
        self.text.get(self.at).map_or(0, |c| c.code())
    }

    fn advance(&mut self) -> Token {
        let token = self.next;
        self.next = self.scan();
        token
    }

    fn skip(&mut self, symbol: u8) -> bool {
        let found = self.next == Token::Symbol(symbol);
        if found {
            self.next = self.scan();
        }
        found
    }

    fn scan(&mut self) -> Token {
        let c = self.char();
        match c {
            0 => Token::End,
            0x30..=0x39 => self.scan_number(),
            0x3A | 0x2D | 0x2B | 0x2E | 0x29 => {
                self.at += 1;
                Token::Symbol(c as u8)
            }
            _ if is_white_space(c) && !is_line_separator(c) => {
                self.at += 1;
                Token::WhiteSpace
            }
            0x41.. => self.scan_word(),
            0x28 => {
                let mut depth = 0;
                loop {
                    match self.char() {
                        0x28 => depth += 1,
                        0x29 => depth -= 1,
                        _ => {}
                    }
                    self.at += 1;
                    if depth == 0 || self.char() == 0 {
                        return Token::Unknown;
                    }
                }
            }
            _ => {
                self.at += 1;
                Token::Unknown
            }
        }
    }

    fn scan_number(&mut self) -> Token {
        let start = self.at;
        while self.char() == 0x30 {
            self.at += 1;
        }
        // Digits after the ninth significant one are skipped.
        let (mut n, mut significant) = (0, 0);
        while let c @ 0x30..=0x39 = self.char() {
            if significant < 9 {
                n = n * 10 + (c - 0x30) as i32;
            }
            significant += 1;
            self.at += 1;
        }
        Token::Number(n, self.at - start)
    }

    fn scan_word(&mut self) -> Token {
        let mut prefix = [0u8; 3];
        let mut len = 0;
        loop {
            let c = self.char();
            if c < 0x41 || (is_white_space(c) && !is_line_separator(c)) {
                break;
            }
            if len < 3 {
                let ascii = u8::try_from(c).unwrap_or(0xFF);
                prefix[len] = ascii.to_ascii_lowercase();
            }
            len += 1;
            self.at += 1;
        }
        const MONTHS: &[u8; 36] = b"janfebmaraprmayjunjulaugsepoctnovdec";
        // Only month names may be longer than their prefix.
        if len >= 3
            && let Some(month) = MONTHS.as_chunks::<3>().0.iter().position(|m| *m == prefix)
        {
            return Token::Month(month as i32 + 1);
        }
        if len > 3 {
            return Token::Word;
        }
        match &prefix {
            b"am\0" => Token::AmPm(0),
            b"pm\0" => Token::AmPm(12),
            b"z\0\0" => Token::Zone(0, true),
            b"ut\0" | b"utc" | b"gmt" => Token::Zone(0, false),
            b"cdt" | b"est" => Token::Zone(-5, false),
            b"cst" | b"mdt" => Token::Zone(-6, false),
            b"edt" => Token::Zone(-4, false),
            b"mst" | b"pdt" => Token::Zone(-7, false),
            b"pst" => Token::Zone(-8, false),
            b"t\0\0" => Token::TimeSeparator,
            _ => Token::Word,
        }
    }
}

#[derive(Default)]
struct Day {
    parts: [i32; 3],
    len: usize,
    month: Option<i32>,
    iso: bool,
}

impl Day {
    fn add(&mut self, n: i32) -> bool {
        let room = self.len < 3;
        if room {
            self.parts[self.len] = n;
            self.len += 1;
        }
        room
    }

    /// Year, month and day in the order the parts suggest.
    fn finish(mut self) -> Option<(i32, i32, i32)> {
        if self.len < 1 {
            return None;
        }
        // Browsers agree on this oddity: a missing year is the number 1, which
        // then means 2001.
        self.parts[self.len..].fill(1);
        let is_day = |n: i32| (1..=31).contains(&n);
        let [a, b, c] = self.parts;
        let (mut year, month, day) = match self.month {
            None if self.iso || !is_day(a) => (a, b, c),
            None => (c, a, b),
            Some(month) if !is_day(a) => (a, month, b),
            Some(month) => (b, month, a),
        };
        if !self.iso {
            // Two-digit years are recent.
            match year {
                0..=49 => year += 2000,
                50..=99 => year += 1900,
                _ => {}
            }
        }
        ((1..=12).contains(&month) && is_day(day)).then_some((year, month, day))
    }
}

#[derive(Default)]
struct Time {
    parts: [i32; 4],
    len: usize,
    half_day: Option<i32>,
}

impl Time {
    fn add(&mut self, n: i32) -> bool {
        let room = self.len < 4;
        if room {
            self.parts[self.len] = n;
            self.len += 1;
        }
        room
    }

    fn add_final(&mut self, n: i32) {
        self.add(n);
        // The rest is zero already.
        self.len = 4;
    }

    fn is_expecting(&self, n: i32) -> bool {
        match self.len {
            1 | 2 => (0..60).contains(&n),
            3 => (0..1000).contains(&n),
            _ => false,
        }
    }

    fn finish(self) -> Option<[u32; 4]> {
        let [mut hour, minute, second, ms] = self.parts;
        if let Some(offset) = self.half_day {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        let valid = (0..24).contains(&hour)
            && (0..60).contains(&minute)
            && (0..60).contains(&second)
            && (0..1000).contains(&ms);
        let midnight = [hour, minute, second, ms] == [24, 0, 0, 0];
        (valid || midnight).then_some([hour, minute, second, ms].map(|v| v as u32))
    }
}

#[derive(Default)]
struct Offset {
    sign: Option<i32>,
    hour: Option<i32>,
    minute: Option<i32>,
}

impl Offset {
    fn set_hours(&mut self, hours: i32) {
        self.sign = Some(if hours < 0 { -1 } else { 1 });
        self.hour = Some(hours.abs());
        self.minute = Some(0);
    }

    fn finish(self) -> Result<Option<i32>, ()> {
        let Some(sign) = self.sign else {
            return Ok(None);
        };
        // V8 computes in wrapping 32-bit arithmetic with 31-bit limits.
        let total = (self.hour.unwrap_or(0) as u32)
            .wrapping_mul(3600)
            .wrapping_add((self.minute.unwrap_or(0) as u32).wrapping_mul(60));
        if total > 0x7FFF_FFFF {
            return Err(());
        }
        Ok(Some(sign * total as i32))
    }
}

/// The first three digits after a decimal point.
fn milliseconds(n: i32, digits: usize) -> i32 {
    match digits {
        1 => n * 100,
        2 => n * 10,
        // `n` holds nine significant digits at most.
        _ => n / 10i32.pow(digits.min(9) as u32 - 3),
    }
}

/// Everything `Date.parse` finds in `text`, or `None` for NaN.
pub fn parse_fields<U: Unit>(text: &[U]) -> Option<ParsedDate> {
    let mut s = Scanner::new(text);
    let (mut day, mut time, mut zone) = (Day::default(), Time::default(), Offset::default());
    let mut token = parse_iso(&mut s, &mut day, &mut time, &mut zone);
    let mut seen_number = day.len > 0;
    loop {
        match token {
            Token::End => break,
            Token::Invalid => return None,
            Token::Number(n, _) => {
                seen_number = true;
                if s.skip(b':') {
                    if s.skip(b':') {
                        // "n::" stands for "n:00:".
                        if time.len > 0 {
                            return None;
                        }
                        time.add(n);
                        time.add(0);
                    } else {
                        if !time.add(n) {
                            return None;
                        }
                        s.skip(b'.');
                    }
                } else if s.next == Token::Symbol(b'.') && {
                    // V8 consumes the point even if no time is expected.
                    s.advance();
                    time.is_expecting(n)
                } {
                    time.add(n);
                    let Token::Number(ms, digits) = s.advance() else {
                        return None;
                    };
                    time.add_final(milliseconds(ms, digits));
                } else if zone.hour.is_some() && zone.minute.is_none() && (0..60).contains(&n) {
                    zone.minute = Some(n);
                } else if time.is_expecting(n) {
                    time.add_final(n);
                    let fine = matches!(
                        s.next,
                        Token::End
                            | Token::WhiteSpace
                            | Token::Zone(0, true)
                            | Token::Symbol(b'+' | b'-')
                    );
                    if !fine {
                        return None;
                    }
                } else {
                    if !day.add(n) {
                        return None;
                    }
                    s.skip(b'-');
                }
            }
            Token::AmPm(offset) if time.len > 0 => time.half_day = Some(offset),
            Token::Month(month) => {
                day.month = Some(month);
                s.skip(b'-');
            }
            Token::Zone(hours, _) if seen_number => zone.set_hours(hours),
            Token::Word | Token::AmPm(_) | Token::Zone(..) | Token::TimeSeparator => {
                // Unknown words may only come before the first number, and
                // must be separated from it.
                if seen_number || s.next.number().is_some() {
                    return None;
                }
            }
            Token::Symbol(b'+' | b'-')
                if time.len > 0 || (zone.hour == Some(0) && zone.minute == Some(0)) =>
            {
                zone.sign = token.sign();
                let (n, digits) = match s.next {
                    Token::Number(n, digits) => {
                        s.advance();
                        (n, digits)
                    }
                    _ => (0, 0),
                };
                seen_number = true;
                if s.next == Token::Symbol(b':') {
                    zone.hour = Some(n);
                    zone.minute = None;
                } else {
                    (zone.hour, zone.minute) = match digits {
                        1 | 2 => (Some(n), Some(0)),
                        3 | 4 => (Some(n / 100), Some(n % 100)),
                        _ => return None,
                    };
                }
            }
            Token::Symbol(b'+' | b'-' | b')') if seen_number => return None,
            Token::Symbol(_) | Token::WhiteSpace | Token::Unknown => {}
        }
        token = s.advance();
    }
    let (year, month, day) = day.finish()?;
    let [hour, minute, second, millisecond] = time.finish()?;
    let offset = zone.finish().ok()?;
    Some(ParsedDate {
        year,
        month: month as u32 - 1,
        day: day as u32,
        hour,
        minute,
        second,
        millisecond,
        offset,
    })
}

/// Tries the ISO format. Returns `End` on success, `Invalid` if the text can
/// be no date at all, and otherwise the token to go on with leniently.
fn parse_iso<U: Unit>(
    s: &mut Scanner<U>,
    day: &mut Day,
    time: &mut Time,
    zone: &mut Offset,
) -> Token {
    if let Some(sign) = s.next.sign() {
        let token = s.advance();
        if !s.next.is_fixed(6) {
            return token;
        }
        let year = s.advance().number().unwrap_or(0);
        if sign < 0 && year == 0 {
            return token;
        }
        day.add(sign * year);
    } else if s.next.is_fixed(4) {
        day.add(s.advance().number().unwrap_or(0));
    } else {
        return s.advance();
    }
    if s.skip(b'-') {
        let Some(month) = s.next.two_digits(1, 12) else {
            return s.advance();
        };
        s.advance();
        day.add(month);
        if s.skip(b'-') {
            let Some(n) = s.next.two_digits(1, 31) else {
                return s.advance();
            };
            s.advance();
            day.add(n);
        }
    }
    if s.next == Token::TimeSeparator {
        s.advance();
        if parse_iso_time(s, time, zone).is_none() || s.next != Token::End {
            return Token::Invalid;
        }
    } else if s.next != Token::End {
        return s.advance();
    }
    // A date alone is in UTC, a date with a time is local.
    if zone.hour.is_none() && time.len == 0 {
        zone.set_hours(0);
    }
    day.iso = true;
    Token::End
}

fn parse_iso_time<U: Unit>(s: &mut Scanner<U>, time: &mut Time, zone: &mut Offset) -> Option<()> {
    let hour = s.next.two_digits(0, 24)?;
    // 24:00 is the only time that starts with 24.
    let largest = if hour == 24 { 0 } else { 59 };
    s.advance();
    time.add(hour);
    if !s.skip(b':') {
        return None;
    }
    time.add(s.next.two_digits(0, largest)?);
    s.advance();
    if s.skip(b':') {
        time.add(s.next.two_digits(0, largest)?);
        s.advance();
        if s.skip(b'.') {
            let Token::Number(n, digits) = s.next else {
                return None;
            };
            if hour == 24 && n > 0 {
                return None;
            }
            s.advance();
            time.add(milliseconds(n, digits));
        }
    }
    if s.next == Token::Zone(0, true) {
        s.advance();
        zone.set_hours(0);
    } else if let Some(sign) = s.next.sign() {
        s.advance();
        zone.sign = Some(sign);
        if s.next.is_fixed(4) {
            let n = s.advance().number()?;
            if n / 100 > 23 || n % 100 > 59 {
                return None;
            }
            (zone.hour, zone.minute) = (Some(n / 100), Some(n % 100));
        } else {
            zone.hour = Some(s.next.two_digits(0, 23)?);
            s.advance();
            if !s.skip(b':') {
                return None;
            }
            zone.minute = Some(s.next.two_digits(0, 59)?);
            s.advance();
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quick way must agree with the general one wherever it answers.
    #[test]
    fn iso_both_ways() {
        let mut zones = TimeZones::new();
        let mut answered = 0;
        for year in ["0000", "0099", "1970", "2020", "2023", "9999", "20 0"] {
            for month in 0..=13 {
                for day in [0, 1, 28, 29, 30, 31, 32] {
                    for time in [
                        "",
                        "T00:00:00Z",
                        "T23:59:59Z",
                        "T24:00:00Z",
                        "T12:60:00Z",
                        "T12:34:56.789Z",
                        "T24:00:00.000Z",
                        "T1a:00:00Z",
                        "x",
                    ] {
                        let text = format!("{year}-{month:02}-{day:02}{time}");
                        if let Some(quick) = parse_utc_iso(text.as_bytes()) {
                            answered += 1;
                            assert_eq!(quick, parse_any(text.as_bytes(), &mut zones), "{text}");
                        }
                    }
                }
            }
        }
        assert!(answered > 1000);
    }
}
