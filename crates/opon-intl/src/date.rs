//! Date formatting: what `Intl.DateTimeFormat` does once its options are
//! resolved.

use crate::data::{LocaleTable, SEPARATOR, Section, Store};
use crate::number::{DigitSet, split_range};
use crate::parts::{Formatted, Kind, Source};
use crate::pattern::{self, Generator, Pattern, Skeleton, Token, combine};
use crate::zone_names::{self, TimeZone, ZoneNames};
use opon_temporal::calendar::{Calendar, Date};
use opon_temporal::iso::IsoDateTime;
use std::sync::Arc;

/// How a field is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Form {
    Numeric,
    TwoDigit,
    Long,
    Short,
    Narrow,
}

/// The fields to show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Components {
    pub weekday: Option<Form>,
    pub era: Option<Form>,
    pub year: Option<Form>,
    pub month: Option<Form>,
    pub day: Option<Form>,
    pub day_period: Option<Form>,
    pub hour: Option<Form>,
    pub minute: Option<Form>,
    pub second: Option<Form>,
    /// The number of digits.
    pub fraction: u8,
    pub zone: Option<zone_names::Style>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Components(Components),
    /// `dateStyle` and `timeStyle`, from 0 for full to 3 for short.
    Styles(Option<u8>, Option<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HourCycle {
    H11,
    H12,
    H23,
    H24,
}
impl HourCycle {
    pub fn name(self) -> &'static str {
        match self {
            HourCycle::H11 => "h11",
            HourCycle::H12 => "h12",
            HourCycle::H23 => "h23",
            HourCycle::H24 => "h24",
        }
    }
    pub fn from_name(name: &str) -> Option<HourCycle> {
        let all = [
            HourCycle::H11,
            HourCycle::H12,
            HourCycle::H23,
            HourCycle::H24,
        ];
        all.into_iter().find(|h| h.name() == name)
    }
    fn letter(self) -> char {
        match self {
            HourCycle::H11 => 'K',
            HourCycle::H12 => 'h',
            HourCycle::H23 => 'H',
            HourCycle::H24 => 'k',
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub calendar: Calendar,
    /// The numbering system.
    pub system: String,
    pub hours: HourCycle,
    pub request: Request,
    pub zone: TimeZone,
}

/// An instant, and what clocks and calendars showed then.
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    pub local: IsoDateTime,
    /// Seconds since the epoch.
    pub seconds: i64,
}

// --- Data --------------------------------------------------------------------------------

/// The names and patterns of a calendar in a locale.
struct CalendarData {
    gregorian: LocaleTable,
    others: LocaleTable,
    calendar: Calendar,
}

impl CalendarData {
    fn new(store: &mut Store, locale: &str, calendar: Calendar) -> CalendarData {
        CalendarData {
            gregorian: store.table(locale, Section::Gregorian),
            others: store.table(locale, Section::Calendars),
            calendar,
        }
    }

    fn is_gregorian(&self) -> bool {
        matches!(self.calendar, Calendar::Gregory | Calendar::Iso)
    }

    /// The prefixes to look under for what the calendar has of its own.
    fn prefixes(&self) -> &'static [&'static str] {
        match self.calendar {
            Calendar::Gregory | Calendar::Iso => &[],
            Calendar::IslamicCivil => &["islamic-civil", "islamic"],
            Calendar::IslamicTabular => &["islamic-tbla", "islamic"],
            Calendar::IslamicUmmAlQura => &["islamic-umalqura", "islamic"],
            Calendar::Buddhist => &["buddhist"],
            Calendar::Chinese => &["chinese"],
            Calendar::Coptic => &["coptic"],
            Calendar::Dangi => &["dangi"],
            Calendar::EthiopicAmeteAlem => &["ethioaa"],
            Calendar::Ethiopic => &["ethiopic"],
            Calendar::Hebrew => &["hebrew"],
            Calendar::Indian => &["indian"],
            Calendar::Japanese => &["japanese"],
            Calendar::Persian => &["persian"],
            Calendar::Roc => &["roc"],
        }
    }

    /// Something that belongs to a pattern.
    fn pattern(&self, key: &str) -> Option<&str> {
        for prefix in self.prefixes() {
            if let Some(found) = self.others.get_or_absent(&format!("{prefix}.{key}")) {
                return found;
            }
        }
        if self.is_gregorian() {
            return self.gregorian.get(key);
        }
        self.others.get(&format!("generic.{key}"))
    }

    /// All patterns whose key starts with `prefix`, by the rest of the key.
    fn patterns(&self, prefix: &str) -> Vec<(String, String)> {
        let table = if self.is_gregorian() {
            &self.gregorian
        } else {
            &self.others
        };
        let mut keys: Vec<String> = Vec::new();
        let mut add = |start: &str| {
            for (key, _) in table.with_prefix(&format!("{start}{prefix}")) {
                if !keys.iter().any(|k| k == key) {
                    keys.push(key.to_owned());
                }
            }
        };
        if self.is_gregorian() {
            add("");
        } else {
            self.prefixes().iter().for_each(|p| add(&format!("{p}.")));
            add("generic.");
        }
        keys.sort();
        let with_value = |key: String| {
            let value = self.pattern(&format!("{prefix}{key}"))?.to_owned();
            Some((key, value))
        };
        keys.into_iter().filter_map(with_value).collect()
    }

    fn name_list(&self, key: &str) -> Option<Vec<String>> {
        let own = self
            .prefixes()
            .iter()
            .find_map(|p| self.others.get(&format!("{p}.{key}")));
        let text = own.or_else(|| self.gregorian.get(key))?;
        Some(text.split(SEPARATOR).map(str::to_owned).collect())
    }

    /// Names of a kind (`M`, `E`, `a`, `G`, `Q`) for a letter of a pattern.
    fn names(&self, kind: char, standalone: bool, len: usize) -> Vec<String> {
        let width = match len {
            4 => 'w',
            5 => 'n',
            6 => 's',
            _ => 'a',
        };
        if kind == 'G' {
            return self.name_list(&format!("G.{width}")).unwrap_or_default();
        }
        let context = if standalone { ['s', 'f'] } else { ['f', 's'] };
        for width in [width, 'a', 'w'] {
            for context in context {
                if let Some(names) = self.name_list(&format!("{kind}.{context}{width}")) {
                    return names;
                }
            }
        }
        Vec::new()
    }

    /// The pattern for leap months, such as "{0}bis".
    fn leap_pattern(&self, standalone: bool, len: usize) -> Option<String> {
        let width = match len {
            1 | 2 => return self.name_list("Mp.n").map(|l| l.concat()),
            4 => 'w',
            5 => 'n',
            _ => 'a',
        };
        let context = if standalone { 's' } else { 'f' };
        self.name_list(&format!("Mp.{context}{width}"))
            .map(|l| l.concat())
    }

    /// How a date and the time on it are joined: "{1} 'at' {0}". All calendars
    /// do it like the Gregorian one.
    fn at_time(&self, style: u8) -> &str {
        let own = self.gregorian.part("at", style as usize);
        own.unwrap_or_else(|| self.style("dt", style))
    }

    fn style(&self, key: &str, style: u8) -> &str {
        let all = self
            .pattern(key)
            .or_else(|| self.gregorian.get(key))
            .unwrap_or("");
        all.split(SEPARATOR).nth(style as usize).unwrap_or("")
    }
}

/// What of ISO 8601 differs from the Gregorian calendar.
const ISO_PATTERNS: [(&str, &str); 12] = [
    ("yMd", "y-MM-dd"),
    ("yM", "y-MM"),
    ("Md", "MM-dd"),
    ("MEd", "MM-dd, EEE"),
    ("yMEd", "y-MM-dd, EEE"),
    ("yMMM", "y MMM"),
    ("yMMMd", "y MMM d"),
    ("yMMMEd", "y MMM d, EEE"),
    ("yMMMM", "y MMMM"),
    ("MMMd", "MMM d"),
    ("MMMEd", "MMM d, EEE"),
    ("MMMMd", "MMMM d"),
];
const ISO_STYLES: [&str; 4] = ["y MMMM d, EEEE", "y MMMM d", "y MMM d", "y-MM-dd"];

fn generator(store: &mut Store, locale: &str, data: &CalendarData, decimal: &str) -> Generator {
    let mut all = Generator::default();
    all.decimal = decimal.to_owned();
    for letter in "GyQMwWEdDFaBHmsSv".chars() {
        all.add(None, vec![Token::Field(letter, 1)]);
    }
    let is_iso = data.calendar == Calendar::Iso;
    for style in 0..4 {
        let date = if is_iso {
            ISO_STYLES[style as usize]
        } else {
            data.style("df", style)
        };
        all.add(None, pattern::parse(numbering(date).0));
        all.add(None, pattern::parse(numbering(data.style("tf", style)).0));
        all.date_time[style as usize] = data.at_time(style).to_owned();
    }
    if is_iso {
        for (skeleton, text) in ISO_PATTERNS {
            all.add(Some(skeleton), pattern::parse(text));
        }
    }
    for (skeleton, text) in data.patterns("s.") {
        let has_iso = is_iso && ISO_PATTERNS.iter().any(|p| p.0 == skeleton);
        // There are no fields for weeks. `Y` elsewhere stands for `y`.
        if !has_iso && !skeleton.contains('w') {
            all.add(Some(&skeleton), pattern::parse(&text.replace('Y', "y")));
        }
    }
    let fields = store.table(locale, Section::Relative);
    for (letter, name) in [
        ('G', "era"),
        ('y', "year"),
        ('Q', "quarter"),
        ('M', "month"),
        ('E', "weekday"),
        ('d', "day"),
        ('h', "hour"),
        ('m', "minute"),
        ('s', "second"),
        ('v', "timeZoneName"),
    ] {
        if let Some(text) = data.pattern(&format!("p.{letter}")) {
            all.add_append(
                letter,
                text,
                fields.get(&format!("f.l.{name}")).unwrap_or(""),
            );
        }
    }
    all
}

// --- Numbers that are not digits ------------------------------------------------------------

/// How numbers of a field are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Numbering {
    Digits,
    /// Days of the Chinese month.
    HanDays,
    HanDigits,
    Hebrew,
    Roman,
}

/// Splits what the data says about numbering from a pattern.
fn numbering(text: &str) -> (&str, Vec<(Option<char>, Numbering)>) {
    let (pattern, rest) = text.split_once('\x1e').unwrap_or((text, ""));
    let rules = rest.split(';').filter(|r| !r.is_empty()).map(|rule| {
        let (letter, name) = match rule.split_once('=') {
            Some((letter, name)) => (letter.chars().next(), name),
            None => (None, rule),
        };
        let numbering = match name {
            "hanidays" => Numbering::HanDays,
            "hanidec" => Numbering::HanDigits,
            "hebr" => Numbering::Hebrew,
            "romanlow" => Numbering::Roman,
            _ => Numbering::Digits,
        };
        (letter, numbering)
    });
    (pattern, rules.collect())
}

const HAN: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

fn push_hebrew(out: &mut String, n: u32) {
    const UNITS: [&str; 10] = ["", "א", "ב", "ג", "ד", "ה", "ו", "ז", "ח", "ט"];
    const TENS: [&str; 10] = ["", "י", "כ", "ל", "מ", "נ", "ס", "ע", "פ", "צ"];
    const HUNDREDS: [&str; 10] = ["", "ק", "ר", "ש", "ת", "תק", "תר", "תש", "תת", "תתק"];
    let mut text = HUNDREDS[(n / 100 % 10) as usize].to_owned();
    // These two would spell names of God.
    match n % 100 {
        15 => text.push_str("טו"),
        16 => text.push_str("טז"),
        rest => {
            text.push_str(TENS[(rest / 10) as usize]);
            text.push_str(UNITS[(rest % 10) as usize]);
        }
    }
    let count = text.chars().count();
    for (i, c) in text.chars().enumerate() {
        if count > 1 && i == count - 1 {
            out.push('״');
        }
        out.push(c);
    }
    if count == 1 {
        out.push('׳');
    }
}

fn push_roman(out: &mut String, mut n: u32) {
    const LETTERS: [(u32, &str); 5] = [(10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")];
    for (value, text) in LETTERS {
        while n >= value {
            out.push_str(text);
            n -= value;
        }
    }
}

// --- Compiled patterns ------------------------------------------------------------------------

#[derive(Clone)]
enum Item {
    Text(String),
    Field {
        letter: char,
        len: usize,
        names: Arc<[String]>,
        /// For leap months.
        leap: Option<String>,
        numbering: Numbering,
    },
    Zone(char, Arc<ZoneNames>),
}

type Compiled = Vec<Item>;

/// A resolved format.
pub struct DateFormat {
    pattern: Pattern,
    items: Compiled,
    digits: DigitSet,
    options: Options,
    /// Parts of the day: place among the names, first hour and last.
    periods: Vec<(usize, u8, u8)>,
    /// How the zone is asked for, which patterns do not always say.
    zone_style: Option<zone_names::Style>,
    locale: String,
}

/// The fields of a date in some calendar.
struct Fields {
    date: Date,
    /// The year in its era.
    era_year: i32,
    era: usize,
    /// Which list of names has the era: true for the Gregorian one.
    is_common_era: bool,
    leap_month: bool,
    /// The number of the month's name.
    month_name: usize,
    month_number: u8,
}

fn fields_of(calendar: Calendar, at: &IsoDateTime) -> Fields {
    let date = calendar.date(at.date);
    let code = calendar.month_code(date.year, date.month);
    let era = calendar.era(at.date, date.year);
    let (name, era_year) = era.unwrap_or(("", date.year));
    let index = match name {
        "ce" | "roc" | "taisho" | "bh" => 1,
        "am" if calendar != Calendar::Hebrew => 1,
        "showa" => 2,
        "heisei" => 3,
        "reiwa" => 4,
        _ => 0,
    };
    let mut fields = Fields {
        date,
        era_year,
        era: index,
        is_common_era: matches!(name, "ce" | "bce"),
        leap_month: code.leap,
        month_name: code.number as usize - 1,
        month_number: code.number,
    };
    if calendar == Calendar::Hebrew {
        // The names count Adar I, which only leap years have.
        if code.leap {
            fields.month_name = 5;
        } else if code.number >= 6 {
            fields.month_name += 1;
        }
        fields.month_number = date.month;
        fields.leap_month = code.number == 6 && calendar.is_leap_year(date.year);
    }
    fields
}

fn kind_of(letter: char) -> Kind {
    match letter {
        'G' => Kind::Era,
        'y' | 'Y' | 'u' => Kind::Year,
        'r' => Kind::RelatedYear,
        'U' => Kind::YearName,
        'M' | 'L' => Kind::Month,
        'E' | 'c' | 'e' => Kind::Weekday,
        'd' => Kind::Day,
        'a' | 'b' | 'B' => Kind::DayPeriod,
        'h' | 'H' | 'K' | 'k' => Kind::Hour,
        'm' => Kind::Minute,
        's' => Kind::Second,
        'S' => Kind::FractionalSecond,
        _ => Kind::Literal,
    }
}

fn hour_letter(pattern: &Pattern) -> Option<char> {
    pattern.iter().find_map(|token| match token {
        Token::Field(c @ ('h' | 'H' | 'K' | 'k'), _) => Some(*c),
        _ => None,
    })
}

fn set_hour_letter(pattern: &mut Pattern, letter: char) {
    for token in pattern {
        if let Token::Field(c @ ('h' | 'H' | 'K' | 'k'), _) = token {
            *c = letter;
        }
    }
}

/// The skeleton for some fields, as text.
fn skeleton_text(c: &Components, hours: HourCycle) -> String {
    let mut out = String::new();
    let mut add = |letter: char, form: Option<Form>, lengths: [usize; 5]| {
        if let Some(form) = form {
            out.extend(std::iter::repeat_n(letter, lengths[form as usize]));
        }
    };
    // Lengths for numeric, 2-digit, long, short and narrow.
    add('G', c.era, [0, 0, 4, 1, 5]);
    add('y', c.year, [1, 2, 0, 0, 0]);
    add('M', c.month, [1, 2, 4, 3, 5]);
    add('E', c.weekday, [0, 0, 4, 3, 5]);
    add('d', c.day, [1, 2, 0, 0, 0]);
    add('B', c.day_period, [0, 0, 4, 1, 5]);
    add(hours.letter(), c.hour, [1, 2, 0, 0, 0]);
    add('m', c.minute, [1, 2, 0, 0, 0]);
    add('s', c.second, [1, 2, 0, 0, 0]);
    out.extend(std::iter::repeat_n('S', c.fraction as usize));
    if let Some(style) = c.zone {
        use zone_names::Style::*;
        out.push_str(match style {
            Short => "z",
            Long => "zzzz",
            ShortOffset => "O",
            LongOffset => "OOOO",
            ShortGeneric => "v",
            LongGeneric => "vvvv",
        });
    }
    out
}

impl DateFormat {
    /// `locale` is one with data.
    pub fn new(store: &mut Store, locale: &str, options: Options) -> DateFormat {
        let data = CalendarData::new(store, locale, options.calendar);
        let symbols = store.table(locale, Section::Numbers);
        let decimal = symbols.part(&format!("{}.s", options.system), 0);
        let decimal = decimal
            .or_else(|| symbols.part("latn.s", 0))
            .unwrap_or(".")
            .to_owned();
        let letter = options.hours.letter();
        let mut rules = Vec::new();
        let mut zone_style = None;
        let pattern = match &options.request {
            Request::Components(c) => {
                zone_style = c.zone;
                let text = skeleton_text(c, options.hours);
                let mut pattern =
                    generator(store, locale, &data, &decimal).best(&Skeleton::parse(&text));
                set_hour_letter(&mut pattern, letter);
                pattern
            }
            Request::Styles(date, time) => {
                let time = time.map(|style| {
                    let mut pattern = pattern::parse(numbering(data.style("tf", style)).0);
                    if hour_letter(&pattern) != Some(letter) {
                        let mut wanted = pattern;
                        set_hour_letter(&mut wanted, letter);
                        wanted.retain(|t| !matches!(t, Token::Field('a' | 'b' | 'B', _)));
                        let all = generator(store, locale, &data, &decimal);
                        pattern = all.best(&Skeleton::of(&wanted));
                        set_hour_letter(&mut pattern, letter);
                    }
                    pattern
                });
                let date = date.map(|style| {
                    if options.calendar == Calendar::Iso {
                        return (style, pattern::parse(ISO_STYLES[style as usize]));
                    }
                    let (text, own) = numbering(data.style("df", style));
                    rules = own;
                    (style, pattern::parse(text))
                });
                match (date, time) {
                    (Some((style, date)), Some(time)) => {
                        let outer = data.at_time(style);
                        combine(outer, &[time, date])
                    }
                    (Some((_, date)), None) => date,
                    (None, time) => time.unwrap_or_default(),
                }
            }
        };
        let core = store.core();
        let mut name = locale;
        let periods = loop {
            if let Some(periods) = core.get(&format!("dp.{name}")) {
                break periods;
            }
            match name.rsplit_once('-') {
                Some((shorter, _)) => name = shorter,
                None => break "",
            }
        };
        let periods = periods.split(';').filter_map(|rule| {
            let mut numbers = rule.split(' ').filter_map(|n| n.parse().ok());
            let index: u8 = numbers.next()?;
            Some((index as usize, numbers.next()?, numbers.next()?))
        });
        let mut format = DateFormat {
            items: Vec::new(),
            digits: DigitSet::new(store, &options.system),
            periods: periods.collect(),
            zone_style,
            locale: locale.to_owned(),
            pattern,
            options,
        };
        format.items = format.compile(store, &data, &format.pattern, &rules);
        format
    }

    fn compile(
        &self,
        store: &mut Store,
        data: &CalendarData,
        pattern: &Pattern,
        rules: &[(Option<char>, Numbering)],
    ) -> Compiled {
        let mut items = Compiled::new();
        for token in pattern {
            let (letter, len) = match token {
                Token::Text(text) => {
                    // The narrow space CLDR has before AM and PM broke too many
                    // programs: other engines replace it as well.
                    items.push(Item::Text(text.replace('\u{202F}', " ")));
                    continue;
                }
                Token::Field(letter, len) => (*letter, *len),
            };
            if matches!(letter, 'z' | 'v' | 'O' | 'V' | 'Z') {
                use zone_names::Style::*;
                let style = self.zone_style.unwrap_or(match (letter, len) {
                    ('O', 0..=3) => ShortOffset,
                    ('O', _) => LongOffset,
                    ('z', 0..=3) => Short,
                    ('z', _) => Long,
                    (_, 0..=3) => ShortGeneric,
                    _ => LongGeneric,
                });
                let zone = self.options.zone.clone();
                let names = ZoneNames::new(store, &self.locale, self.digits.clone(), zone, style);
                items.push(Item::Zone(letter, Arc::new(names)));
                continue;
            }
            let is_lunar = matches!(data.calendar, Calendar::Chinese | Calendar::Dangi);
            // These have no years of their own, only cycles of 60.
            // Some data has `Y`, the year of the week, by mistake.
            let letter = if letter == 'Y' { 'y' } else { letter };
            let letter = if is_lunar && letter == 'y' {
                'r'
            } else {
                letter
            };
            let standalone = matches!(letter, 'L' | 'c');
            let names = match letter {
                'M' | 'L' if len >= 3 => {
                    let mut names = data.names('M', standalone, len);
                    if data.calendar == Calendar::Hebrew {
                        // Adar II, at the end.
                        names.resize(13, String::new());
                        let width = ["a", "w", "n"][len.clamp(3, 5) - 3];
                        let context = if standalone { 's' } else { 'f' };
                        let leap = data.name_list(&format!("M.{context}{width}.leap"));
                        names.push(leap.map_or_else(|| names[6].clone(), |l| l.concat()));
                    }
                    names
                }
                'E' | 'c' | 'e' => data.names('E', standalone, len),
                'a' | 'b' | 'B' => data.names('a', false, len),
                'U' => data.name_list("cyclic").unwrap_or_default(),
                'G' => {
                    let mut names = data.names('G', false, len);
                    if data.calendar == Calendar::Japanese {
                        // Before Meiji, those of the Gregorian calendar.
                        names.resize(5, String::new());
                        let width = ["a", "w", "n"][len.clamp(3, 5) - 3];
                        let common = data.gregorian.parts(&format!("G.{width}"));
                        names.extend(common.into_iter().flatten().map(str::to_owned));
                    }
                    names
                }
                _ => Vec::new(),
            };
            let leap = match letter {
                'M' | 'L' if is_lunar => data.leap_pattern(standalone, len),
                _ => None,
            };
            let rule = rules.iter().find(|(l, _)| l.is_none_or(|l| l == letter));
            items.push(Item::Field {
                letter,
                len,
                names: names.into(),
                leap,
                numbering: rule.map_or(Numbering::Digits, |r| r.1),
            });
        }
        items
    }

    fn push_number(&self, out: &mut String, n: u32, width: usize, numbering: Numbering) {
        match numbering {
            Numbering::Digits => self.digits.push_number(out, n as u64, width),
            Numbering::HanDigits => {
                n.to_string()
                    .bytes()
                    .for_each(|b| out.push(HAN[(b - b'0') as usize]));
            }
            Numbering::HanDays => match n {
                1..=10 => out.extend(['初', if n == 10 { '十' } else { HAN[n as usize] }]),
                11..=19 => out.extend(['十', HAN[n as usize - 10]]),
                20 => out.push_str("二十"),
                21..=29 => out.extend(['廿', HAN[n as usize - 20]]),
                _ => out.push_str("三十"),
            },
            Numbering::Hebrew => push_hebrew(out, n),
            Numbering::Roman => push_roman(out, n),
        }
    }

    /// The part of the day, as a place among the names.
    fn day_period(&self, at: &IsoDateTime, names: &[String]) -> usize {
        let time = at.time;
        let has = |i: usize| names.get(i).is_some_and(|n| !n.is_empty());
        let shows = |c| {
            self.pattern
                .iter()
                .any(|t| matches!(t, Token::Field(l, _) if *l == c))
        };
        let is_exact = (time.minute == 0 || !shows('m')) && (time.second == 0 || !shows('s'));
        // Noon is a moment. Midnight, which the data also has, is not used:
        // it could be the start or the end of a day.
        const NOON: usize = 3;
        if time.hour == 12 && is_exact && has(NOON) && self.periods.iter().any(|p| p.0 == NOON) {
            return NOON;
        }
        for &(i, start, end) in &self.periods {
            let is_in = match start < end {
                true => (start..end).contains(&time.hour),
                false => start != end && (time.hour >= start || time.hour < end),
            };
            if is_in && has(i) {
                return i;
            }
        }
        (time.hour >= 12) as usize
    }

    fn push_item(&self, out: &mut Formatted, item: &Item, at: &Moment, fields: &Fields) {
        let (letter, len, names, leap, numbering) = match item {
            Item::Text(text) => return out.push(Kind::Literal, text),
            Item::Zone(_, names) => return out.push(Kind::TimeZoneName, &names.format(at.seconds)),
            Item::Field {
                letter,
                len,
                names,
                leap,
                numbering,
            } => (*letter, *len, names, leap, *numbering),
        };
        let time = at.local.time;
        let name = |i: usize| names.get(i).map_or("", String::as_str);
        let text = &mut out.text;
        let mut number = |n: u32| self.push_number(text, n, len, numbering);
        match letter {
            'G' => {
                let i = if names.len() == 1 { 0 } else { fields.era };
                let is_japanese = self.options.calendar == Calendar::Japanese;
                let i = if is_japanese && fields.is_common_era {
                    5 + i
                } else {
                    i
                };
                text.push_str(name(i));
            }
            'y' if len == 2 => number(fields.era_year.unsigned_abs() % 100),
            'y' if numbering == Numbering::Hebrew => number(fields.era_year.unsigned_abs() % 1000),
            'y' | 'u' | 'r' => {
                let year = if letter == 'y' {
                    fields.era_year
                } else {
                    fields.date.year
                };
                if year < 0 {
                    text.push('-');
                }
                self.push_number(text, year.unsigned_abs(), len, numbering);
            }
            'U' => match name((fields.date.year - 4).rem_euclid(60) as usize) {
                "" => number((fields.date.year - 4).rem_euclid(60) as u32 + 1),
                name => text.push_str(name),
            },
            'M' | 'L' => {
                let mut month = String::new();
                if names.is_empty() {
                    self.push_number(&mut month, fields.month_number as u32, len, numbering);
                } else {
                    let is_adar_2 = self.options.calendar == Calendar::Hebrew && fields.leap_month;
                    month.push_str(name(if is_adar_2 { 13 } else { fields.month_name }));
                }
                match leap {
                    Some(leap) if fields.leap_month => text.push_str(&leap.replace("{0}", &month)),
                    _ => text.push_str(&month),
                }
            }
            'E' | 'c' | 'e' => text.push_str(name(at.local.date.day_of_week() as usize % 7)),
            'd' => number(fields.date.day as u32),
            'a' => text.push_str(name((time.hour >= 12) as usize)),
            'b' | 'B' => text.push_str(name(self.day_period(&at.local, names))),
            'h' => number((time.hour as u32 + 11) % 12 + 1),
            'K' => number(time.hour as u32 % 12),
            'H' => number(time.hour as u32),
            'k' => number(if time.hour == 0 { 24 } else { time.hour as u32 }),
            'm' => number(time.minute as u32),
            's' => number(time.second as u32),
            'S' => number(time.subsecond() / 10u32.pow(9 - len.min(9) as u32)),
            _ => {}
        }
        out.close(kind_of(letter));
    }

    fn push_items(&self, out: &mut Formatted, items: &Compiled, at: &Moment) {
        let fields = fields_of(self.options.calendar, &at.local);
        items
            .iter()
            .for_each(|item| self.push_item(out, item, at, &fields));
    }

    pub fn format(&self, at: &Moment) -> Formatted {
        let mut out = Formatted::new();
        self.push_items(&mut out, &self.items, at);
        out
    }

    /// The fields the pattern shows, for `resolvedOptions`.
    pub fn components(&self) -> Components {
        let mut c = Components::default();
        for token in &self.pattern {
            let Token::Field(letter, len) = *token else {
                continue;
            };
            let number = Some(if len == 2 {
                Form::TwoDigit
            } else {
                Form::Numeric
            });
            let text = Some(match len {
                4 => Form::Long,
                5 => Form::Narrow,
                _ => Form::Short,
            });
            match letter {
                'G' => c.era = text,
                'y' | 'r' | 'U' => {
                    c.year = if letter == 'U' {
                        Some(Form::Numeric)
                    } else {
                        number
                    }
                }
                'M' | 'L' => c.month = if len < 3 { number } else { text },
                'E' | 'c' | 'e' => c.weekday = text,
                'd' => c.day = number,
                'b' | 'B' => c.day_period = text,
                'h' | 'H' | 'K' | 'k' => c.hour = number,
                'm' => c.minute = number,
                's' => c.second = number,
                'S' => c.fraction = len as u8,
                'z' if len < 4 => c.zone = Some(zone_names::Style::Short),
                'z' => c.zone = Some(zone_names::Style::Long),
                _ => {}
            }
        }
        c.zone = self.zone_style.or(c.zone);
        c
    }

    pub fn has_hour(&self) -> bool {
        hour_letter(&self.pattern).is_some()
    }
}

// --- Ranges -----------------------------------------------------------------------------------------

/// The largest field in which two times differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Difference {
    Era,
    Year,
    Month,
    Day,
    HalfDay,
    Hour,
    Minute,
    Second,
    Fraction,
    Nothing,
}

/// The patterns for ranges of a format.
pub struct Ranges {
    /// By difference: what comes from the start and what from the end.
    by_difference: Vec<(Difference, Compiled, Compiled)>,
    /// How two whole texts are joined.
    fallback: [String; 3],
    /// For times on one day without a pattern: the date and the time, and how
    /// they are combined. True if the time comes first.
    parts: Option<(Compiled, Compiled, [String; 3], bool)>,
    /// The smallest difference that shows.
    finest: Difference,
    /// What is shown of each end if there are times and they are on several
    /// days.
    with_date: Option<Compiled>,
}

/// The difference that changes a field.
fn difference_of(letter: char) -> Option<Difference> {
    Some(match letter {
        'G' => Difference::Era,
        'y' | 'r' | 'U' => Difference::Year,
        'M' | 'L' => Difference::Month,
        'd' | 'E' | 'c' | 'e' => Difference::Day,
        'a' | 'B' | 'b' => Difference::HalfDay,
        'h' | 'H' | 'K' | 'k' => Difference::Hour,
        'm' => Difference::Minute,
        's' => Difference::Second,
        'S' => Difference::Fraction,
        _ => return None,
    })
}

/// How often each letter occurs in a skeleton.
fn letter_counts(skeleton: &str) -> [i32; 128] {
    let mut counts = [0; 128];
    skeleton
        .bytes()
        .filter(u8::is_ascii)
        .for_each(|b| counts[b as usize] += 1);
    counts
}

/// The skeleton among `all` with the same fields as `wanted` that is nearest.
fn nearest_interval<'a>(all: &'a [String], wanted: &str) -> Option<&'a str> {
    let wanted = letter_counts(wanted);
    let rate = |skeleton: &&String| -> Option<i32> {
        let own = letter_counts(skeleton);
        let mut distance = 0;
        for (i, (&a, &b)) in wanted.iter().zip(&own).enumerate() {
            if (a == 0) != (b == 0) {
                return None;
            }
            // Numbers and names of months are not alike.
            let differs = i == b'M' as usize && (a <= 2) != (b <= 2);
            distance += if differs { 0x100 } else { (a - b).abs() };
        }
        Some(distance)
    };
    let rated = all.iter().filter_map(|s| Some((rate(&s)?, s)));
    rated
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, s)| s.as_str())
}

/// Where a pattern for ranges starts to repeat itself.
fn split_interval(pattern: Pattern) -> (Pattern, Pattern) {
    let mut seen = Vec::new();
    let place = pattern.iter().position(|token| match token {
        Token::Field(c, _) => {
            let repeats = seen.contains(c);
            seen.push(*c);
            repeats
        }
        Token::Text(_) => false,
    });
    let mut first = pattern;
    let second = first.split_off(place.unwrap_or(first.len()));
    (first, second)
}

impl Ranges {
    pub fn new(store: &mut Store, format: &DateFormat) -> Ranges {
        let data = CalendarData::new(store, &format.locale, format.options.calendar);
        let (date, time) = Skeleton::of(&format.pattern).split();
        // The lengths of numbers do not matter. With `exact`, letters that no
        // pattern for ranges has are left as they are, so that there is none:
        // months and weekdays that stand alone, and cyclic years.
        let normalize = |skeleton: &Skeleton, exact: bool| -> String {
            let mut out = String::new();
            for token in pattern::parse(&skeleton.text()) {
                let Token::Field(c, len) = token else {
                    continue;
                };
                let (c, len) = match c {
                    'L' | 'c' | 'U' if exact => (c, len),
                    'M' | 'L' => ('M', if len < 3 { 1 } else { len }),
                    'E' | 'c' | 'e' => ('E', if len <= 3 { 1 } else { len }),
                    'd' | 'm' => (c, 1),
                    'h' | 'K' => ('h', 1),
                    'H' | 'k' => ('H', 1),
                    'z' | 'O' if exact => ('v', 1),
                    'r' | 'U' => ('y', 1),
                    _ => (c, len),
                };
                out.extend(std::iter::repeat_n(c, len));
            }
            out
        };
        let (date_text, time_text) = (normalize(&date, true), normalize(&time, true));
        let plain_date = normalize(&date, false);
        let all: Vec<(String, String)> = data.patterns("i.");
        let mut skeletons: Vec<String> = all
            .iter()
            .filter_map(|(k, _)| Some(k.split_once('.')?.0.to_owned()))
            .collect();
        skeletons.dedup();
        let find = |skeleton: &str, letter: char| {
            let key = format!("{skeleton}.{letter}");
            all.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str())
        };
        // The generator is the expensive part, so only make it if needed.
        let mut made: Option<Generator> = None;
        let letter = format.options.hours.letter();
        let mut best = |store: &mut Store, skeleton: &Skeleton| {
            let all = made.get_or_insert_with(|| {
                let mut all = generator(store, &format.locale, &data, ".");
                all.keep_hours = true;
                all
            });
            let mut pattern = all.best(skeleton);
            set_hour_letter(&mut pattern, letter);
            pattern
        };

        let zone_token = format
            .pattern
            .iter()
            .find(|t| matches!(t, Token::Field('z' | 'O' | 'v', _)));
        // Gives the fields the lengths that were asked for.
        let adapt = |text: &str, wanted: &str, own: &str| {
            let (wanted, own) = (letter_counts(wanted), letter_counts(own));
            let mut pattern = pattern::parse(text);
            for token in &mut pattern {
                if matches!(token, Token::Field('v' | 'z', _)) {
                    if let Some(zone) = zone_token {
                        *token = zone.clone();
                    }
                    continue;
                }
                if let Token::Field(c, len) = token {
                    let i = if *c == 'L' {
                        b'M' as usize
                    } else {
                        *c as usize
                    };
                    if own[i] as usize == *len && wanted[i] > own[i] {
                        *len = wanted[i] as usize;
                    }
                }
            }
            set_hour_letter(&mut pattern, letter);
            pattern
        };

        let mut by_difference = Vec::new();
        let is_time = !time_text.is_empty();
        let wanted = if is_time { &time_text } else { &date_text };
        // Fractions and seconds have no patterns for ranges.
        if let Some(own) = nearest_interval(&skeletons, wanted) {
            let fields: &[(Difference, &str)] = if is_time {
                &[
                    (Difference::HalfDay, "aBhH"),
                    (Difference::Hour, "hH"),
                    (Difference::Minute, "m"),
                ]
            } else {
                &[
                    (Difference::Era, "G"),
                    (Difference::Year, "y"),
                    (Difference::Month, "M"),
                    (Difference::Day, "d"),
                ]
            };
            for &(difference, letters) in fields {
                let mut found = None;
                for letter in letters.chars() {
                    if letter == 'h' && difference == Difference::HalfDay && time_text.contains('h')
                    {
                        break;
                    }
                    found = find(own, letter).map(|text| adapt(text, wanted, own));
                    if found.is_none() && matches!(letter, 'M' | 'y' | 'G') && !own.contains(letter)
                    {
                        // `MMMd` in two years: use `yMMMd`.
                        let longer = |s: &str| match letter {
                            'M' if s.starts_with('y') => format!("yM{}", &s[1..]),
                            'M' => format!("M{s}"),
                            _ => format!("{letter}{s}"),
                        };
                        let (wanted, own) = (longer(wanted), longer(own));
                        if let Some(own) = nearest_interval(&skeletons, &own) {
                            found = find(own, letter).map(|text| adapt(text, &wanted, own));
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                if let Some(pattern) = found {
                    let (mut first, mut second) = split_interval(pattern);
                    if is_time && !date_text.is_empty() {
                        let date = best(store, &Skeleton::parse(&plain_date));
                        let outer = data.style("dt", 2);
                        match outer.find("{1}") < outer.find("{0}") {
                            true => first = combine(outer, &[first, date]),
                            false => second = combine(outer, &[second, date]),
                        }
                    }
                    let first = format.compile(store, &data, &first, &[]);
                    let second = format.compile(store, &data, &second, &[]);
                    by_difference.push((difference, first, second));
                }
            }
        }
        let parts = (is_time && !date_text.is_empty()).then(|| {
            let date = Skeleton::parse(&plain_date);
            let (date, time) = (best(store, &date), best(store, &time));
            let outer = data.style("dt", 2);
            let time_first = outer.find("{0}") < outer.find("{1}");
            let outer = match time_first {
                true => split_range(outer),
                false => split_range(
                    &outer
                        .replace("{1}", "\0")
                        .replace("{0}", "{1}")
                        .replace('\0', "{0}"),
                ),
            };
            let date = format.compile(store, &data, &date, &[]);
            let time = format.compile(store, &data, &time, &[]);
            (date, time, outer, time_first)
        });
        let with_date = is_time.then(|| {
            let date = if plain_date.is_empty() {
                "yMd".to_owned()
            } else {
                date.text()
            };
            let pattern = best(store, &Skeleton::parse(&format!("{date}{}", time.text())));
            format.compile(store, &data, &pattern, &[])
        });
        let finest = format.pattern.iter().filter_map(|token| match token {
            Token::Field(c, _) => difference_of(*c),
            Token::Text(_) => None,
        });
        Ranges {
            by_difference,
            fallback: split_range(data.pattern("i").unwrap_or("{0} – {1}")),
            parts,
            finest: finest.max().unwrap_or(Difference::Nothing),
            with_date,
        }
    }
}

/// A part of a range before it is known to whom it belongs.
struct RangePart {
    /// What decides whether two parts show the same field; 0 for literals.
    letter: char,
    kind: Kind,
    text: String,
}

impl DateFormat {
    fn difference(&self, a: &Moment, b: &Moment) -> Difference {
        let calendar = self.options.calendar;
        let (x, y) = (fields_of(calendar, &a.local), fields_of(calendar, &b.local));
        let (s, t) = (a.local.time, b.local.time);
        if (x.era, x.is_common_era) != (y.era, y.is_common_era) {
            Difference::Era
        } else if x.date.year != y.date.year {
            Difference::Year
        } else if x.date.month != y.date.month {
            Difference::Month
        } else if x.date.day != y.date.day {
            Difference::Day
        } else if (s.hour >= 12) != (t.hour >= 12) {
            Difference::HalfDay
        } else if s.hour != t.hour {
            Difference::Hour
        } else if s.minute != t.minute {
            Difference::Minute
        } else if s.second != t.second {
            Difference::Second
        } else if s.subsecond() != t.subsecond() {
            Difference::Fraction
        } else {
            Difference::Nothing
        }
    }

    /// `ranges` was made from this format.
    pub fn format_range(&self, ranges: &Ranges, a: &Moment, b: &Moment) -> Formatted {
        let difference = self.difference(a, b);
        let mut parts: Vec<RangePart> = Vec::new();
        let add = |parts: &mut Vec<RangePart>, items: &Compiled, at: &Moment| {
            let fields = fields_of(self.options.calendar, &at.local);
            for item in items {
                let mut out = Formatted::new();
                self.push_item(&mut out, item, at, &fields);
                let letter = match item {
                    Item::Text(_) => '\0',
                    Item::Field { letter, .. } | Item::Zone(letter, _) => *letter,
                };
                let kind = out.parts().next().map(|part| part.0);
                if let Some(kind) = kind {
                    parts.push(RangePart {
                        letter,
                        kind,
                        text: out.text,
                    });
                }
            }
        };
        let literal = |parts: &mut Vec<RangePart>, text: &str| {
            parts.push(RangePart {
                letter: '\0',
                kind: Kind::Literal,
                text: text.to_owned(),
            });
        };
        let same_day = difference > Difference::Day;
        let found = ranges.by_difference.iter().find(|(d, ..)| *d == difference);
        // Differences in what is not shown do not matter.
        let is_hidden = difference > ranges.finest;
        if is_hidden || difference == Difference::Nothing {
            return self.format(a);
        }
        if let Some((_, first, second)) = found {
            add(&mut parts, first, a);
            add(&mut parts, second, b);
        } else {
            let full = match &ranges.with_date {
                Some(with_date) if !same_day => with_date,
                _ => &self.items,
            };
            let join = |parts: &mut Vec<RangePart>, items: &Compiled| {
                literal(parts, &ranges.fallback[0]);
                add(parts, items, a);
                literal(parts, &ranges.fallback[1]);
                add(parts, items, b);
                literal(parts, &ranges.fallback[2]);
            };
            match &ranges.parts {
                Some((date, time, outer, time_first)) if same_day => {
                    let mut dates = Vec::new();
                    let mut times = Vec::new();
                    add(&mut dates, date, a);
                    join(&mut times, time);
                    let (one, two) = if *time_first {
                        (times, dates)
                    } else {
                        (dates, times)
                    };
                    literal(&mut parts, &outer[0]);
                    parts.extend(one);
                    literal(&mut parts, &outer[1]);
                    parts.extend(two);
                    literal(&mut parts, &outer[2]);
                }
                _ => join(&mut parts, full),
            }
        }
        parts.retain(|p| !p.text.is_empty());
        // The start and the end are from the first to the last field that
        // occurs twice; the rest belongs to both.
        let mut spans = [(usize::MAX, 0), (usize::MAX, 0)];
        for i in 0..parts.len() {
            let twin = (i + 1..parts.len())
                .find(|&j| parts[i].letter != '\0' && parts[j].letter == parts[i].letter);
            if let Some(j) = twin {
                for (span, at) in spans.iter_mut().zip([i, j]) {
                    *span = (span.0.min(at), span.1.max(at));
                }
            }
        }
        let mut out = Formatted::new();
        for (i, part) in parts.iter().enumerate() {
            let is_in = |span: (usize, usize)| (span.0..=span.1).contains(&i);
            out.source = match (is_in(spans[0]), is_in(spans[1])) {
                (true, _) => Source::Start,
                (_, true) => Source::End,
                _ => Source::Shared,
            };
            out.push(part.kind, &part.text);
        }
        if out.text == self.format(a).text && out.text == self.format(b).text {
            return self.format(a);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opon_temporal::iso::{IsoDate, Time};

    fn at(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> Moment {
        let time = Time {
            hour,
            minute,
            ..Time::MIDNIGHT
        };
        let local = IsoDate::new(year, month, day).at(time);
        Moment {
            local,
            seconds: local.epoch_ns().div_euclid(1_000_000_000) as i64,
        }
    }
    fn format(
        locale: &str,
        calendar: Calendar,
        hours: HourCycle,
        request: Request,
    ) -> (DateFormat, Ranges) {
        let mut store = Store::new();
        let options = Options {
            calendar,
            system: "latn".into(),
            hours,
            request,
            zone: TimeZone::Offset(0),
        };
        let format = DateFormat::new(&mut store, locale, options);
        let ranges = Ranges::new(&mut store, &format);
        (format, ranges)
    }

    #[test]
    fn styles_and_ranges() {
        let now = at(2024, 1, 10, 9, 5);
        let full = Request::Styles(Some(0), Some(3));
        let (f, ranges) = format("en", Calendar::Gregory, HourCycle::H12, full.clone());
        assert_eq!(
            f.format(&now).text,
            "Wednesday, January 10, 2024 at 9:05 AM"
        );
        assert_eq!(
            f.format_range(&ranges, &now, &at(2024, 1, 10, 11, 7)).text,
            "Wednesday, January 10, 2024, 9:05\u{2009}–\u{2009}11:07 AM"
        );
        let (f, _) = format("de", Calendar::Gregory, HourCycle::H23, full);
        assert_eq!(f.format(&now).text, "Mittwoch, 10. Januar 2024 um 09:05");
        let c = Components {
            year: Some(Form::Numeric),
            month: Some(Form::Short),
            day: Some(Form::Numeric),
            ..Components::default()
        };
        let (f, ranges) = format(
            "en",
            Calendar::Gregory,
            HourCycle::H12,
            Request::Components(c),
        );
        assert_eq!(
            f.format_range(&ranges, &now, &at(2024, 3, 5, 0, 0)).text,
            "Jan 10\u{2009}–\u{2009}Mar 5, 2024"
        );
    }
}
