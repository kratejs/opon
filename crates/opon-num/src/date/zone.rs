//! One time zone: its transitions from a TZif file (RFC 8536) and the POSIX
//! rule that continues them for ever.

use super::{civil_from_days, days_from_civil, weekday};

const DAY: i64 = 86_400;
const NS: i128 = 1_000_000_000;

/// A kind of local time.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Kind {
    offset: i32,
    dst: bool,
    abbreviation: Box<str>,
}

/// A stretch of time with one offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period {
    /// First second since the epoch; `i64::MIN` if it has always been so.
    pub start: i64,
    /// The first second after it; `i64::MAX` if it never ends.
    pub end: i64,
    /// Seconds ahead of UTC.
    pub offset: i32,
    pub dst: bool,
    kind: u16,
}

impl Period {
    #[inline(always)]
    pub fn contains(&self, seconds: i64) -> bool {
        self.start <= seconds && seconds < self.end
    }
}

/// The offsets a local time can have, in seconds ahead of UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalOffsets {
    One(i32),
    /// Clocks went back, so the time occurs twice; the earlier instant first.
    Two(i32, i32),
    /// Clocks went forward past it: the offsets before and after.
    None(i32, i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    name: Box<str>,
    times: Vec<i64>,
    /// The kind that starts at each of `times`.
    kinds: Vec<u16>,
    types: Vec<Kind>,
    rule: Option<Rule>,
    names: Names,
}

/// The English names of standard and daylight time, once somebody asked: the
/// table they are in takes long to search.
#[derive(Clone, Debug, Default)]
struct Names([std::sync::OnceLock<Option<&'static str>>; 2]);
impl PartialEq for Names {
    fn eq(&self, _: &Names) -> bool {
        true
    }
}
impl Eq for Names {}

/// When daylight saving time starts and ends each year.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rule {
    standard: u16,
    daylight: u16,
    start: Change,
    end: Change,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    day: DayRule,
    /// Local seconds after midnight, possibly negative or over a day.
    time: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DayRule {
    /// 1..=365, never counting February 29.
    Julian(i32),
    /// 0..=365.
    DayOfYear(i32),
    /// Month 1..=12, week 1..=5 (5 is the last), weekday from Sunday.
    Weekday(u32, i32, u32),
}

impl Change {
    /// Local seconds since the epoch in `year`.
    fn in_year(self, year: i32) -> i64 {
        let days = match self.day {
            DayRule::Julian(n) => {
                let leap = days_from_civil(year, 2, 1) - days_from_civil(year, 1, 1) == 29;
                days_from_civil(year, 0, 1) + n - 1 + (leap && n >= 60) as i32
            }
            DayRule::DayOfYear(n) => days_from_civil(year, 0, 1) + n,
            DayRule::Weekday(month, week, day) => {
                let first = days_from_civil(year, month - 1, 1);
                let ahead = (day + 7 - weekday(first)) % 7;
                let mut d = first + ahead as i32 + 7 * (week - 1);
                let next = if month == 12 {
                    days_from_civil(year + 1, 0, 1)
                } else {
                    days_from_civil(year, month, 1)
                };
                if d >= next {
                    d -= 7;
                }
                d
            }
        };
        days as i64 * DAY + self.time as i64
    }
}

/// A cursor over the text of a POSIX `TZ` value.
struct PosixText<'a>(&'a [u8]);

impl<'a> PosixText<'a> {
    fn skip(&mut self, c: u8) -> bool {
        let found = self.0.first() == Some(&c);
        if found {
            self.0 = &self.0[1..];
        }
        found
    }

    fn number(&mut self, max: i32) -> Option<i32> {
        let digits = self.0.iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || digits > 3 {
            return None;
        }
        let n = self.0[..digits]
            .iter()
            .fold(0, |n, d| n * 10 + (d - b'0') as i32);
        self.0 = &self.0[digits..];
        (n <= max).then_some(n)
    }

    /// `[+-]h[h][:mm[:ss]]` in seconds.
    fn time(&mut self, max_hours: i32) -> Option<i32> {
        let negative = self.skip(b'-');
        if !negative {
            self.skip(b'+');
        }
        let mut t = self.number(max_hours)? * 3600;
        if self.skip(b':') {
            t += self.number(59)? * 60;
            if self.skip(b':') {
                t += self.number(59)?;
            }
        }
        Some(if negative { -t } else { t })
    }

    fn abbreviation(&mut self) -> Option<&'a str> {
        let text = self.0;
        let (name, rest) = if self.skip(b'<') {
            let end = self.0.iter().position(|&c| c == b'>')?;
            (&self.0[..end], &self.0[end + 1..])
        } else {
            text.split_at(text.iter().take_while(|c| c.is_ascii_alphabetic()).count())
        };
        self.0 = rest;
        (name.len() >= 3).then(|| std::str::from_utf8(name).ok())?
    }

    fn change(&mut self) -> Option<Change> {
        let day = if self.skip(b'M') {
            let month = self.number(12)?;
            let week = (self.skip(b'.')).then(|| self.number(5))??;
            let day = (self.skip(b'.')).then(|| self.number(6))??;
            if month < 1 || week < 1 {
                return None;
            }
            DayRule::Weekday(month as u32, week, day as u32)
        } else if self.skip(b'J') {
            DayRule::Julian(self.number(365).filter(|&n| n >= 1)?)
        } else {
            DayRule::DayOfYear(self.number(365)?)
        };
        let time = if self.skip(b'/') {
            self.time(167)?
        } else {
            7200
        };
        Some(Change { day, time })
    }
}

/// Standard time, and daylight time with its start and end if there is any.
type PosixZone = (Kind, Option<(Kind, Change, Change)>);

/// The parts of a POSIX `TZ` value.
fn parse_posix(text: &[u8]) -> Option<PosixZone> {
    let mut p = PosixText(text);
    let kind = |abbreviation: &str, west: i32, dst| Kind {
        // POSIX counts westwards.
        offset: -west,
        dst,
        abbreviation: abbreviation.into(),
    };
    let name = p.abbreviation()?;
    let west = p.time(24)?;
    let standard = kind(name, west, false);
    if p.0.is_empty() {
        return Some((standard, None));
    }
    let name = p.abbreviation()?;
    let west = if p.0.is_empty() || p.0[0] == b',' {
        west - 3600
    } else {
        p.time(24)?
    };
    let daylight = kind(name, west, true);
    // Without dates, the rule of the United States applies.
    let mut p = if p.0.is_empty() {
        PosixText(b",M3.2.0,M11.1.0")
    } else {
        p
    };
    let start = p.skip(b',').then(|| p.change())??;
    let end = p.skip(b',').then(|| p.change())??;
    p.0.is_empty()
        .then_some((standard, Some((daylight, start, end))))
}

fn be32(b: &[u8]) -> i64 {
    b.iter().take(4).fold(0u32, |v, &x| v << 8 | x as u32) as i32 as i64
}

fn be64(b: &[u8]) -> i64 {
    b.iter().take(8).fold(0u64, |v, &x| v << 8 | x as u64) as i64
}

/// Reads what `tools/zones.py` wrote.
pub(super) struct Packed<'a>(pub &'a [u8]);

impl<'a> Packed<'a> {
    pub fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(bytes)
    }
    fn varint(&mut self) -> Option<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.bytes(1)?[0];
            n |= (byte as u64 & 127) << shift;
            if byte < 128 {
                return Some(n);
            }
        }
        None
    }
    fn signed(&mut self) -> Option<i64> {
        let n = self.varint()?;
        Some((n >> 1) as i64 ^ -((n & 1) as i64))
    }
    pub fn number(&mut self) -> Option<usize> {
        self.varint().map(|n| n as usize)
    }
    pub fn text(&mut self) -> Option<&'a str> {
        let len = self.number()?;
        std::str::from_utf8(self.bytes(len)?).ok()
    }
}

impl Zone {
    /// From the data in the program: see `builtin`.
    pub(super) fn from_packed(name: &str, data: &[u8]) -> Option<Self> {
        let mut p = Packed(data);
        let mut zone = Self::fixed(name, 0, "");
        zone.types.clear();
        for _ in 0..p.number()? {
            zone.types.push(Kind {
                offset: p.signed()? as i32,
                dst: p.bytes(1)?[0] != 0,
                abbreviation: p.text()?.into(),
            });
        }
        let rule = p.text()?;
        let count = p.number()?;
        let mut time = 0;
        for i in 0..count {
            time += match i {
                0 => p.signed()?,
                _ => {
                    let n = p.varint()? as i64;
                    if n % 2 == 0 { n / 2 * 60 } else { n / 2 }
                }
            };
            zone.times.push(time);
        }
        let kinds = p.0;
        let kind = |i: usize| match zone.types.len() {
            ..=16 => Some(kinds.get(i / 2)? >> (i % 2 * 4) & 15),
            _ => kinds.get(i).copied(),
        };
        let kinds = (0..count).map(|i| Some(kind(i)? as u16));
        zone.kinds = kinds.collect::<Option<_>>()?;
        zone.set_rule(rule.as_bytes())?;
        Some(zone)
    }

    /// The rule for the time after the table. `None` if it is malformed.
    fn set_rule(&mut self, text: &[u8]) -> Option<()> {
        if text.is_empty() {
            return Some(());
        }
        let (standard, rest) = parse_posix(text)?;
        let standard = self.intern(standard);
        if let Some((daylight, start, end)) = rest {
            let daylight = self.intern(daylight);
            self.rule = Some(Rule {
                standard,
                daylight,
                start,
                end,
            });
        }
        Some(())
    }

    /// Whether it changes its clocks each year.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn has_rule(&self) -> bool {
        self.rule.is_some()
    }

    /// A zone that is `offset` seconds ahead of UTC for ever.
    pub fn fixed(name: &str, offset: i32, abbreviation: &str) -> Self {
        Self {
            name: name.into(),
            times: Vec::new(),
            kinds: Vec::new(),
            types: vec![Kind {
                offset,
                dst: false,
                abbreviation: abbreviation.into(),
            }],
            rule: None,
            names: Names::default(),
        }
    }

    pub fn utc() -> Self {
        Self::fixed("UTC", 0, "UTC")
    }

    /// From a POSIX `TZ` value like `CET-1CEST,M3.5.0,M10.5.0/3`.
    pub fn from_posix(name: &str, text: &str) -> Option<Self> {
        let mut zone = Self::fixed(name, 0, "");
        let (standard, rest) = parse_posix(text.as_bytes())?;
        zone.types[0] = standard;
        zone.rule = rest.map(|(daylight, start, end)| {
            zone.types.push(daylight);
            Rule {
                standard: 0,
                daylight: 1,
                start,
                end,
            }
        });
        Some(zone)
    }

    /// Decodes a TZif file; `None` if it is malformed.
    pub fn from_tzif(name: &str, data: &[u8]) -> Option<Self> {
        let header = |at: usize| -> Option<([usize; 6], u8)> {
            let h = data.get(at..at + 44)?;
            if &h[..4] != b"TZif" {
                return None;
            }
            let mut counts = [0; 6];
            for (c, b) in counts.iter_mut().zip(h[20..].as_chunks::<4>().0) {
                *c = be32(b) as u32 as usize;
            }
            Some((counts, h[4]))
        };
        let block = |[utc, std, leaps, times, types, chars]: [usize; 6], width: usize| {
            // Bounded by the checked slicing below; saturate absurd counts.
            times
                .saturating_mul(width + 1)
                .saturating_add(types.saturating_mul(6))
                .saturating_add(chars)
                .saturating_add(leaps.saturating_mul(width + 4))
                .saturating_add(std)
                .saturating_add(utc)
        };
        let (mut counts, version) = header(0)?;
        let (mut at, mut width) = (44, 4);
        if version >= b'2' {
            at = block(counts, 4).saturating_add(44);
            if at > data.len() {
                return None;
            }
            counts = header(at)?.0;
            at += 44;
            width = 8;
        }
        let size = block(counts, width);
        let body = data.get(at..at.checked_add(size)?)?;
        let [_, _, _, count, types, chars] = counts;
        let (raw_times, rest) = body.split_at(count * width);
        let (raw_kinds, rest) = rest.split_at(count);
        let (raw_types, rest) = rest.split_at(types * 6);
        let strings = &rest[..chars];
        let mut zone = Self::fixed(name, 0, "");
        zone.types.clear();
        for t in raw_types.as_chunks::<6>().0 {
            let text = strings.get(t[5] as usize..)?;
            let end = text.iter().position(|&c| c == 0)?;
            zone.types.push(Kind {
                offset: be32(t) as i32,
                dst: t[4] != 0,
                abbreviation: std::str::from_utf8(&text[..end]).ok()?.into(),
            });
        }
        if zone.types.is_empty() || zone.types.iter().any(|t| t.offset.abs() > 26 * 3600) {
            return None;
        }
        zone.times = raw_times
            .chunks_exact(width)
            .map(|t| if width == 8 { be64(t) } else { be32(t) })
            .collect();
        zone.kinds = raw_kinds.iter().map(|&k| k as u16).collect();
        if zone.kinds.iter().any(|&k| k as usize >= types)
            || zone.times.windows(2).any(|w| w[0] >= w[1])
        {
            return None;
        }
        if width == 8 {
            let footer = data.get(at + size..)?.strip_prefix(b"\n")?;
            let end = footer.iter().position(|&c| c == b'\n')?;
            zone.set_rule(&footer[..end])?;
        }
        Some(zone)
    }

    fn intern(&mut self, kind: Kind) -> u16 {
        let at = self.types.iter().position(|k| *k == kind);
        at.unwrap_or_else(|| {
            self.types.push(kind);
            self.types.len() - 1
        }) as u16
    }

    /// The identifier this zone was loaded under.
    pub fn name(&self) -> &str {
        &self.name
    }

    fn make(&self, kind: u16, start: i64, end: i64) -> Period {
        let k = &self.types[kind as usize];
        Period {
            start,
            end,
            offset: k.offset,
            dst: k.dst,
            kind,
        }
    }

    /// The abbreviation in use, such as `CEST` or `+03`.
    pub fn abbreviation(&self, period: &Period) -> &str {
        &self.types[period.kind as usize].abbreviation
    }

    /// The English name `Date.prototype.toString` puts in parentheses, such
    /// as `Central European Summer Time`.
    pub fn display_name(&self, period: &Period) -> String {
        let known = &self.names.0[period.dst as usize];
        if let Some(name) = known.get_or_init(|| super::names::lookup(&self.name, period.dst)) {
            return (*name).to_owned();
        }
        let minutes = period.offset / 60;
        let sign = if minutes < 0 { '-' } else { '+' };
        let minutes = minutes.abs();
        format!("GMT{sign}{:02}:{:02}", minutes / 60, minutes % 60)
    }

    /// The period around an instant, in seconds since the epoch.
    pub fn period(&self, seconds: i64) -> Period {
        let i = self.times.partition_point(|&t| t <= seconds);
        let (mut start, mut kind) = match i {
            0 => (i64::MIN, 0),
            _ => (self.times[i - 1], self.kinds[i - 1]),
        };
        let Some(rule) = self.rule.filter(|_| i == self.times.len()) else {
            let end = self.times.get(i).copied().unwrap_or(i64::MAX);
            return self.make(kind, start, end);
        };
        // Past the table: the rule's changes in the years around decide.
        let seconds = seconds.clamp(-(1 << 44), 1 << 44);
        let days = seconds.div_euclid(DAY) as i32;
        let year = civil_from_days(days).0;
        let last = start;
        let mut end = i64::MAX;
        for year in year - 1..=year + 1 {
            let on = self.types[rule.standard as usize].offset as i64;
            let off = self.types[rule.daylight as usize].offset as i64;
            let mut changes = [
                (rule.start.in_year(year) - on, rule.daylight),
                (rule.end.in_year(year) - off, rule.standard),
            ];
            changes.sort_by_key(|c| c.0);
            for (t, k) in changes {
                if t <= last {
                    continue;
                }
                if t <= seconds {
                    (start, kind) = (t, k);
                } else {
                    end = end.min(t);
                }
            }
        }
        self.make(kind, start, end)
    }

    /// The period around an instant in nanoseconds since the epoch.
    pub fn period_at_ns(&self, ns: i128) -> Period {
        self.period(clamp_seconds(ns.div_euclid(NS)))
    }

    /// The UTC offsets of a local time, in local seconds since the epoch.
    pub fn local_offsets(&self, local: i64) -> LocalOffsets {
        // No offset reaches 26 hours, so the instant lies in this window.
        const WINDOW: i64 = 26 * 3600;
        let mut p = self.period(local.saturating_sub(WINDOW));
        let mut found = None;
        let mut before = p.offset;
        let mut gap = None;
        loop {
            let instant = local - p.offset as i64;
            if p.contains(instant) {
                match found {
                    None => found = Some(p.offset),
                    // The same offset cannot match twice.
                    Some(first) => return LocalOffsets::Two(first, p.offset),
                }
            } else if instant < p.start && gap.is_none() {
                gap = Some((before, p.offset));
            }
            if p.end > local.saturating_add(WINDOW) {
                break;
            }
            before = p.offset;
            p = self.period(p.end);
        }
        match (found, gap) {
            (Some(offset), _) => LocalOffsets::One(offset),
            (None, Some((before, after))) => LocalOffsets::None(before, after),
            (None, None) => LocalOffsets::One(p.offset),
        }
    }

    /// The first change of the UTC offset after an instant, in nanoseconds
    /// since the epoch. Changes of only name or daylight flag do not count.
    pub fn next_transition(&self, ns: i128) -> Option<i128> {
        let mut p = self.period(clamp_seconds(ns.div_euclid(NS)));
        let mut steps = 0;
        while p.end != i64::MAX {
            let next = self.period(p.end);
            if next.offset != p.offset {
                return Some(p.end as i128 * NS);
            }
            // Every year of the rule is alike: if a few change nothing, as
            // when it says "always daylight time", none will.
            if self.times.last().is_none_or(|&last| p.end > last) {
                steps += 1;
                if steps > RULE_STEPS {
                    return None;
                }
            }
            p = next;
        }
        None
    }

    /// The last change of the UTC offset before an instant.
    pub fn previous_transition(&self, ns: i128) -> Option<i128> {
        // Of a whole second itself, only what is strictly before counts.
        let mut p = self.period(clamp_seconds(-(-ns).div_euclid(NS) - 1));
        let mut steps = 0;
        while p.start != i64::MIN {
            let mut previous = self.period(p.start - 1);
            if previous.offset != p.offset {
                return Some(p.start as i128 * NS);
            }
            let last = self.times.last().copied();
            if last.is_none_or(|last| p.start > last) {
                steps += 1;
                if steps > RULE_STEPS {
                    // Skip the uneventful years since the table ended.
                    previous = self.period(last?);
                }
            }
            p = previous;
        }
        None
    }
}

/// More changes than a rule has in two years.
const RULE_STEPS: u32 = 5;

/// Far outside any date, so clamping changes no result that matters.
fn clamp_seconds(s: i128) -> i64 {
    s.clamp(-(1 << 44), 1 << 44) as i64
}
