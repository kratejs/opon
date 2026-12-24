//! Reading ISO 8601 and RFC 9557 text.

use crate::duration::Duration;
use crate::iso::{IsoDate, Time, days_in_month};
use crate::{Result, range};

/// What a string is to be read as. Each names a goal of the grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    /// `TemporalDateTimeString[~Zoned]`
    DateTime,
    /// `TemporalDateTimeString[+Zoned]`: with a time zone annotation.
    Zoned,
    /// `TemporalInstantString`
    Instant,
    /// `TemporalTimeString`
    Time,
    /// `TemporalMonthDayString`
    MonthDay,
    /// `TemporalYearMonthString`
    YearMonth,
}

/// An offset from UTC as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    pub ns: i64,
    pub has_seconds: bool,
}

/// An ISO Date-Time Parse Record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed<'a> {
    /// The year is 1972 if there is none. Parts that are missing are 1.
    pub date: IsoDate,
    pub has_year: bool,
    /// `None` is the start of the day.
    pub time: Option<Time>,
    /// There is a `Z`.
    pub utc: bool,
    pub offset: Option<Offset>,
    /// What the time zone annotation names.
    pub time_zone: Option<&'a [u8]>,
    pub calendar: Option<&'a [u8]>,
}

#[derive(Clone, Copy)]
struct Reader<'a> {
    text: &'a [u8],
    at: usize,
}

/// Which parts of a date there are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DateForm {
    Full,
    YearMonth,
    MonthDay,
}

impl<'a> Reader<'a> {
    fn new(text: &'a [u8]) -> Reader<'a> {
        Reader { text, at: 0 }
    }
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }
    #[inline]
    fn eat(&mut self, c: u8) -> bool {
        let found = self.peek() == Some(c);
        self.at += found as usize;
        found
    }
    /// Eats a letter in either case.
    fn eat_letter(&mut self, upper: u8) -> bool {
        let found = self.peek().is_some_and(|c| c.to_ascii_uppercase() == upper);
        self.at += found as usize;
        found
    }
    fn is_done(&self) -> bool {
        self.at == self.text.len()
    }

    /// Exactly `count` digits.
    #[inline]
    fn digits(&mut self, count: usize) -> Option<u32> {
        let digits = self.text.get(self.at..self.at + count)?;
        let mut n = 0;
        for c in digits {
            if !c.is_ascii_digit() {
                return None;
            }
            n = n * 10 + (c - b'0') as u32;
        }
        self.at += count;
        Some(n)
    }
    /// Two digits up to a maximum. Eats nothing if they are not there.
    #[inline]
    fn pair(&mut self, min: u32, max: u32) -> Option<u8> {
        let start = self.at;
        match self.digits(2) {
            Some(n) if (min..=max).contains(&n) => Some(n as u8),
            _ => {
                self.at = start;
                None
            }
        }
    }
    fn sign(&mut self) -> Option<bool> {
        let negative = self.eat(b'-');
        (negative || self.eat(b'+')).then_some(negative)
    }

    /// `TemporalDecimalFraction`, in billionths.
    fn fraction(&mut self) -> Option<u32> {
        if !matches!(self.peek(), Some(b'.' | b',')) {
            return None;
        }
        let digits = &self.text[self.at + 1..];
        let count = digits
            .iter()
            .take(10)
            .take_while(|c| c.is_ascii_digit())
            .count();
        if count == 0 || count > 9 {
            // Left in place, where nothing else will accept it.
            return None;
        }
        self.at += 1;
        Some(self.digits(count)? * 10u32.pow(9 - count as u32))
    }

    fn year(&mut self) -> Option<i32> {
        match self.sign() {
            None => self.digits(4).map(|y| y as i32),
            Some(negative) => {
                let year = self.digits(6)? as i32;
                match (negative, year) {
                    (true, 0) => None,
                    (true, _) => Some(-year),
                    (false, _) => Some(year),
                }
            }
        }
    }

    fn date(&mut self, form: DateForm) -> Option<IsoDate> {
        let mut date = IsoDate::new(1972, 1, 1);
        let mut extended = None;
        if form == DateForm::MonthDay {
            if self.text[self.at..].starts_with(b"--") {
                self.at += 2;
            }
        } else {
            date.year = self.year()?;
            extended = Some(self.eat(b'-'));
        }
        date.month = self.pair(1, 12)?;
        if form != DateForm::YearMonth {
            // Both separators or neither.
            let dash = self.eat(b'-');
            if extended.is_some_and(|e| e != dash) {
                return None;
            }
            date.day = self.pair(1, 31)?;
            if date.day > days_in_month(date.year, date.month) {
                return None;
            }
        }
        Some(date)
    }

    fn time(&mut self) -> Option<Time> {
        let mut time = Time {
            hour: self.pair(0, 23)?,
            ..Time::MIDNIGHT
        };
        let start = self.at;
        let extended = self.eat(b':');
        let Some(minute) = self.pair(0, 59) else {
            // Without minutes there is no separator either.
            self.at = start;
            return Some(time);
        };
        time.minute = minute;
        let start = self.at;
        if self.eat(b':') != extended {
            self.at = start;
            return Some(time);
        }
        let Some(second) = self.pair(0, 60) else {
            self.at = start;
            return Some(time);
        };
        // Leap seconds are not counted.
        time.second = second.min(59);
        if let Some(fraction) = self.fraction() {
            time.millisecond = (fraction / 1_000_000) as u16;
            time.microsecond = (fraction / 1000 % 1000) as u16;
            time.nanosecond = (fraction % 1000) as u16;
        }
        Some(time)
    }

    /// `UTCOffset[+SubMinutePrecision]`
    fn offset(&mut self) -> Option<Offset> {
        let start = self.at;
        let negative = self.sign()?;
        let Some(hour) = self.pair(0, 23) else {
            self.at = start;
            return None;
        };
        let mut ns = hour as i64 * 3_600_000_000_000;
        let mut has_seconds = false;
        let start = self.at;
        let extended = self.eat(b':');
        if let Some(minute) = self.pair(0, 59) {
            ns += minute as i64 * 60_000_000_000;
            let start = self.at;
            if self.eat(b':') == extended
                && let Some(second) = self.pair(0, 59)
            {
                has_seconds = true;
                ns += second as i64 * 1_000_000_000 + self.fraction().unwrap_or(0) as i64;
            } else {
                self.at = start;
            }
        } else {
            self.at = start;
        }
        Some(Offset {
            ns: if negative { -ns } else { ns },
            has_seconds,
        })
    }

    /// The annotations up to the end of the text.
    fn annotations(&mut self, parsed: &mut Parsed<'a>) -> Option<()> {
        let mut is_first = true;
        let mut calendar_is_critical = false;
        while self.eat(b'[') {
            let critical = self.eat(b'!');
            let rest = &self.text[self.at..];
            let content = &rest[..rest.iter().position(|&c| c == b']')?];
            self.at += content.len() + 1;
            if let Some(equals) = content.iter().position(|&c| c == b'=') {
                let (key, value) = (&content[..equals], &content[equals + 1..]);
                if !is_annotation_key(key) || !is_annotation_value(value) {
                    return None;
                }
                if key != b"u-ca" {
                    if critical {
                        return None;
                    }
                } else if parsed.calendar.is_none() {
                    parsed.calendar = Some(value);
                    calendar_is_critical = critical;
                } else if critical || calendar_is_critical {
                    return None;
                }
            } else {
                // Only before all others.
                if !is_first || parse_zone_id(content).is_none() {
                    return None;
                }
                parsed.time_zone = Some(content);
            }
            is_first = false;
        }
        self.is_done().then_some(())
    }
}

fn is_annotation_key(key: &[u8]) -> bool {
    let leading = |c: u8| c.is_ascii_lowercase() || c == b'_';
    key.first().is_some_and(|&c| leading(c))
        && key
            .iter()
            .all(|&c| leading(c) || c.is_ascii_digit() || c == b'-')
}

/// `AnnotationValue`
pub fn is_annotation_value(value: &[u8]) -> bool {
    value
        .split(|&c| c == b'-')
        .all(|part| !part.is_empty() && part.iter().all(u8::is_ascii_alphanumeric))
}

/// What a `TimeZoneIdentifier` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneId<'a> {
    Offset(i16),
    /// Well formed, but perhaps no zone there is.
    Name(&'a str),
}

pub fn parse_zone_id(text: &[u8]) -> Option<ZoneId<'_>> {
    if matches!(text.first(), Some(b'+' | b'-')) {
        let mut r = Reader::new(text);
        let offset = r.offset().filter(|o| !o.has_seconds && r.is_done())?;
        return Some(ZoneId::Offset((offset.ns / 60_000_000_000) as i16));
    }
    let leading = |c: u8| c.is_ascii_alphabetic() || c == b'.' || c == b'_';
    let is_name = text.split(|&c| c == b'/').all(|part| {
        part.first().is_some_and(|&c| leading(c))
            && part
                .iter()
                .all(|&c| leading(c) || c.is_ascii_digit() || c == b'-' || c == b'+')
    });
    if is_name {
        std::str::from_utf8(text).ok().map(ZoneId::Name)
    } else {
        None
    }
}

/// `ParseDateTimeUTCOffset`
pub fn parse_offset(text: &[u8]) -> Result<i64> {
    let mut r = Reader::new(text);
    match r.offset() {
        Some(offset) if r.is_done() => Ok(offset.ns),
        _ => range("Invalid UTC offset"),
    }
}

fn parsed<'a>(date: IsoDate) -> Parsed<'a> {
    Parsed {
        date,
        has_year: true,
        time: None,
        utc: false,
        offset: None,
        time_zone: None,
        calendar: None,
    }
}

/// `AnnotatedDateTime` and `TemporalInstantString`.
fn date_time(text: &[u8], goal: Goal) -> Option<Parsed<'_>> {
    let mut r = Reader::new(text);
    let mut out = parsed(r.date(DateForm::Full)?);
    if matches!(r.peek(), Some(b'T' | b't' | b' ')) {
        r.at += 1;
        out.time = Some(r.time()?);
        if matches!(goal, Goal::Zoned | Goal::Instant) && r.eat_letter(b'Z') {
            out.utc = true;
        } else {
            out.offset = r.offset();
        }
    }
    r.annotations(&mut out)?;
    let complete = match goal {
        Goal::Zoned => out.time_zone.is_some(),
        Goal::Instant => out.utc || out.offset.is_some(),
        Goal::Time => out.time.is_some(),
        _ => true,
    };
    complete.then_some(out)
}

/// `AnnotatedTime`
fn time(text: &[u8]) -> Option<Parsed<'_>> {
    let mut r = Reader::new(text);
    let designated = r.eat_letter(b'T');
    let mut out = parsed(IsoDate::new(1972, 1, 1));
    out.time = Some(r.time()?);
    out.offset = r.offset();
    let read = &text[..r.at];
    r.annotations(&mut out)?;
    let is_date = |form| {
        let mut r = Reader::new(read);
        r.date(form).is_some() && r.is_done()
    };
    if !designated && (is_date(DateForm::MonthDay) || is_date(DateForm::YearMonth)) {
        return None;
    }
    Some(out)
}

/// `AnnotatedYearMonth` and `AnnotatedMonthDay`.
fn partial_date(text: &[u8], form: DateForm) -> Option<Parsed<'_>> {
    let mut r = Reader::new(text);
    let mut out = parsed(r.date(form)?);
    out.has_year = form != DateForm::MonthDay;
    r.annotations(&mut out)?;
    // Without all of the date, another calendar could not tell which it is.
    let is_iso = out
        .calendar
        .is_none_or(|c| c.eq_ignore_ascii_case(b"iso8601"));
    is_iso.then_some(out)
}

/// `ParseISODateTime` with one goal.
pub fn parse(text: &[u8], goal: Goal) -> Option<Parsed<'_>> {
    match goal {
        Goal::DateTime | Goal::Zoned | Goal::Instant => date_time(text, goal),
        Goal::Time => time(text).or_else(|| date_time(text, goal)),
        Goal::MonthDay => partial_date(text, DateForm::MonthDay).or_else(|| date_time(text, goal)),
        Goal::YearMonth => {
            partial_date(text, DateForm::YearMonth).or_else(|| date_time(text, goal))
        }
    }
}

/// `ParseISODateTime` with every goal, for the strings that calendars and time
/// zones may be taken from.
fn parse_any(text: &[u8]) -> Option<Parsed<'_>> {
    const GOALS: [Goal; 6] = [
        Goal::Zoned,
        Goal::DateTime,
        Goal::Instant,
        Goal::Time,
        Goal::MonthDay,
        Goal::YearMonth,
    ];
    GOALS.into_iter().find_map(|goal| parse(text, goal))
}

/// `ParseTemporalCalendarString`
pub fn parse_calendar(text: &[u8]) -> Option<&[u8]> {
    match parse_any(text) {
        Some(parsed) => Some(parsed.calendar.unwrap_or(b"iso8601")),
        None => is_annotation_value(text).then_some(text),
    }
}

/// `ParseTemporalTimeZoneString`
pub fn parse_time_zone(text: &[u8]) -> Option<ZoneId<'_>> {
    if let Some(id) = parse_zone_id(text) {
        return Some(id);
    }
    let parsed = parse_any(text)?;
    if let Some(id) = parsed.time_zone {
        return parse_zone_id(id);
    }
    if parsed.utc {
        return Some(ZoneId::Name("UTC"));
    }
    let offset = parsed.offset.filter(|o| !o.has_seconds)?;
    Some(ZoneId::Offset((offset.ns / 60_000_000_000) as i16))
}

/// `ParseTemporalDurationString`
pub fn parse_duration(text: &[u8]) -> Result<Duration> {
    match duration_fields(text) {
        Some(fields) => Duration::new(fields),
        None => range("Invalid duration string"),
    }
}

fn duration_fields(text: &[u8]) -> Option<[f64; 10]> {
    let mut r = Reader::new(text);
    let negative = r.sign().unwrap_or(false);
    if !r.eat_letter(b'P') {
        return None;
    }
    let mut fields = [0.0; 10];
    let mut any = false;
    // Years to days, then hours to seconds: each at most once, in order.
    let mut next = 0;
    while !r.is_done() && !matches!(r.peek(), Some(b'T' | b't')) {
        let (value, None) = number(&mut r)? else {
            return None;
        };
        next += b"YMWD"[next..].iter().position(|&d| r.eat_letter(d))? + 1;
        fields[next - 1] = value;
        any = true;
    }
    if r.eat_letter(b'T') {
        let mut next = 0;
        while !r.is_done() {
            let (value, fraction) = number(&mut r)?;
            next += b"HMS"[next..].iter().position(|&d| r.eat_letter(d))? + 1;
            fields[next + 3] = value;
            if let Some(billionths) = fraction {
                // Only the last part may have one. It fills the units below.
                if !r.is_done() {
                    return None;
                }
                let mut ns = billionths as u64 * [3600, 60, 1][next - 1];
                for (unit, field) in [
                    (60_000_000_000, 5),
                    (1_000_000_000, 6),
                    (1_000_000, 7),
                    (1000, 8),
                    (1, 9),
                ] {
                    if field > next + 3 {
                        fields[field] = (ns / unit) as f64;
                        ns %= unit;
                    }
                }
            }
        }
        any = next > 0;
    }
    if negative {
        fields.iter_mut().for_each(|f| *f = -*f);
    }
    any.then_some(fields)
}

/// Digits, as the nearest double, and a fraction in billionths.
fn number(r: &mut Reader) -> Option<(f64, Option<u32>)> {
    let digits = &r.text[r.at..];
    let count = digits.iter().take_while(|c| c.is_ascii_digit()).count();
    if count == 0 {
        return None;
    }
    r.at += count;
    // Digits are always text, and always a number. A long run of them could
    // be infinite, which no duration is.
    let value: f64 = std::str::from_utf8(&digits[..count]).ok()?.parse().ok()?;
    Some((value, r.fraction()))
}
