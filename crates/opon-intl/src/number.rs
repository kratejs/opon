//! Number formatting: what `Intl.NumberFormat` does once its options are
//! resolved. The structure follows ICU: a number has an inner modifier (the
//! exponent), a middle one (sign, currency symbol, percent sign, compact
//! notation) and an outer one (unit or currency name).

use crate::data::{LocaleTable, Section, Store};
use crate::decimal::{self, Decimal, Digits, Rounded};
use crate::parts::{Formatted, Kind, Source};
use crate::plural::{Category, Operands, Rules};
use std::borrow::Cow;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notation {
    Standard,
    Scientific,
    Engineering,
    CompactShort,
    CompactLong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignDisplay {
    Auto,
    Always,
    Never,
    ExceptZero,
    Negative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grouping {
    Never,
    Auto,
    Always,
    Min2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurrencyDisplay {
    Code,
    Symbol,
    NarrowSymbol,
    Name,
}

/// How long the names of units are, and texts of other formatters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Long,
    Short,
    Narrow,
}
impl Width {
    pub fn letter(self) -> char {
        match self {
            Width::Long => 'l',
            Width::Short => 's',
            Width::Narrow => 'n',
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Style {
    Decimal,
    Percent,
    Currency {
        code: String,
        display: CurrencyDisplay,
        accounting: bool,
    },
    Unit {
        unit: String,
        display: Width,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub style: Style,
    pub notation: Notation,
    pub sign: SignDisplay,
    pub grouping: Grouping,
    pub digits: Digits,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            style: Style::Decimal,
            notation: Notation::Standard,
            sign: SignDisplay::Auto,
            grouping: Grouping::Auto,
            digits: Digits::default(),
        }
    }
}

/// The ten digits of a numbering system.
#[derive(Clone, Debug)]
pub struct DigitSet {
    digits: [char; 10],
    is_latin: bool,
}
impl DigitSet {
    pub fn new(store: &mut Store, system: &str) -> DigitSet {
        let mut digits = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];
        if let Some(text) = store.core().get(&format!("nu.{system}")) {
            digits
                .iter_mut()
                .zip(text.chars())
                .for_each(|(d, c)| *d = c);
        }
        DigitSet {
            digits,
            is_latin: digits[0] == '0',
        }
    }
    #[inline]
    pub fn push(&self, out: &mut String, digit: u8) {
        out.push(if self.is_latin {
            (b'0' + digit) as char
        } else {
            self.digits[digit as usize]
        });
    }
    /// A whole number, padded with zeros.
    pub fn push_number(&self, out: &mut String, n: u64, width: usize) {
        let mut digits = [0; 20];
        let (mut n, mut at) = (n, 20);
        while n > 0 || 20 - at < width.max(1) {
            at -= 1;
            digits[at] = (n % 10) as u8;
            n /= 10;
        }
        digits[at..].iter().for_each(|&d| self.push(out, d));
    }
}

/// Whether there is data for a numbering system: those with ten digits.
pub fn is_numbering_system(store: &mut Store, name: &str) -> bool {
    store.core().get(&format!("nu.{name}")).is_some()
}

/// The number of fraction digits of a currency.
pub fn currency_digits(store: &mut Store, code: &str) -> usize {
    let digits = store
        .core()
        .get(&format!("cd.{code}"))
        .and_then(|d| d.parse().ok());
    digits.unwrap_or(2)
}

// --- Symbols and patterns --------------------------------------------------------------

/// The symbols of a numbering system in a locale.
#[derive(Clone, Debug)]
struct Symbols {
    decimal: String,
    group: String,
    percent: String,
    plus: String,
    minus: String,
    approximately: String,
    exponential: String,
    infinity: String,
    nan: String,
}

/// A value of a numbering system, else of the Latin digits.
fn of_system<'a>(table: &'a LocaleTable, system: &str, key: &str) -> Option<&'a str> {
    let own = table.get(&format!("{system}.{key}"));
    own.or_else(|| table.get(&format!("latn.{key}")))
}

impl Symbols {
    fn new(table: &LocaleTable, system: &str, is_currency: bool) -> Symbols {
        let text = of_system(table, system, "s").unwrap_or("");
        let all: Vec<&str> = text.split(crate::data::SEPARATOR).collect();
        let get = |i: usize| all.get(i).copied().unwrap_or("").to_owned();
        let special = |i: usize, or: usize| {
            let own = if is_currency { get(i) } else { String::new() };
            if own.is_empty() { get(or) } else { own }
        };
        Symbols {
            decimal: special(10, 0),
            group: special(11, 1),
            percent: get(2),
            plus: get(3),
            minus: get(4),
            approximately: get(5),
            exponential: get(6),
            infinity: get(7),
            nan: get(8),
        }
    }
}

/// The time separator of a numbering system.
pub fn time_separator(table: &LocaleTable, system: &str) -> String {
    let text = of_system(table, system, "s").unwrap_or("");
    let separator = text.split(crate::data::SEPARATOR).nth(9);
    separator
        .filter(|s| !s.is_empty())
        .unwrap_or(":")
        .to_owned()
}

/// Text before and after a number, split into parts.
type Pieces = Vec<(Kind, String)>;
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Modifier {
    prefix: Pieces,
    suffix: Pieces,
    /// Between a currency and digits.
    spaces: (String, String),
    /// The text says how many there are, as Arabic does for one and two: the
    /// number is not shown.
    alone: bool,
}
impl Modifier {
    fn chars(&self) -> usize {
        let pieces = self.prefix.iter().chain(&self.suffix);
        pieces.map(|(_, text)| text.chars().count()).sum()
    }
    /// From a pattern like "{0} meters".
    fn around(pattern: &str, kind: Kind) -> Modifier {
        let (prefix, suffix) = pattern.split_once("{0}").unwrap_or(("", pattern));
        let piece = |text: &str| match text {
            "" => Vec::new(),
            _ => vec![(kind, text.to_owned())],
        };
        Modifier {
            prefix: piece(prefix),
            suffix: piece(suffix),
            spaces: Default::default(),
            alone: !pattern.contains("{0}"),
        }
    }
}

fn push_pieces(out: &mut Formatted, pieces: &Pieces) {
    for (kind, text) in pieces {
        out.push_trimmed(*kind, text);
    }
}

/// A number pattern such as `¤#,##0.00;(¤#,##0.00)`.
#[derive(Clone, Debug, Default)]
struct Pattern {
    positive: (String, String),
    negative: Option<(String, String)>,
    /// Digits in the first group from the right, and in the others.
    groups: (usize, usize),
    /// Digits before the decimal point.
    integers: usize,
}

fn split_affixes(text: &str) -> (&str, &str, &str) {
    let mut quoted = false;
    let is_body = |c: char| matches!(c, '#' | '0'..='9' | ',' | '.' | '@' | 'E');
    let (mut start, mut end) = (None, text.len());
    for (i, c) in text.char_indices() {
        if c == '\'' {
            quoted = !quoted;
        }
        match start {
            None if !quoted && is_body(c) => start = Some(i),
            Some(_) if !is_body(c) => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let start = start.unwrap_or(end);
    (&text[..start], &text[start..end], &text[end..])
}

impl Pattern {
    fn parse(text: &str) -> Pattern {
        let mut quoted = false;
        let semicolon = text.char_indices().find(|&(_, c)| {
            quoted ^= c == '\'';
            c == ';' && !quoted
        });
        let (first, second) = match semicolon {
            Some((i, _)) => (&text[..i], Some(&text[i + 1..])),
            None => (text, None),
        };
        let (prefix, body, suffix) = split_affixes(first);
        let integers = body.split(['.', 'E']).next().unwrap_or("");
        let mut groups = integers.rsplit(',').map(str::len);
        let primary = groups.next().unwrap_or(0);
        let secondary = groups.next();
        let has_more = groups.next().is_some();
        let own = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        Pattern {
            positive: own(prefix, suffix),
            negative: second.map(|text| {
                let (prefix, _, suffix) = split_affixes(text);
                own(prefix, suffix)
            }),
            groups: match secondary {
                None => (0, 0),
                Some(n) if has_more => (primary, n),
                Some(_) => (primary, primary),
            },
            integers: integers.bytes().filter(|&b| b == b'0').count(),
        }
    }
}

/// The sign to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sign {
    None,
    Plus,
    Minus,
}

// --- The formatter ------------------------------------------------------------------------

/// The patterns of compact notation for one power of ten.
#[derive(Clone, Debug)]
struct Compact {
    /// By plural category; `None` stands for `Other`, and is last.
    patterns: Vec<(Option<Category>, Pattern)>,
    /// By what power of ten numbers are divided.
    shift: i32,
}

/// Texts by plural category. That for `Other` is last.
#[derive(Clone, Debug)]
struct Plurals(Vec<(Category, Modifier)>);
impl Plurals {
    fn get(&self, category: Category) -> &Modifier {
        let found = self.0.iter().find(|(c, _)| *c == category);
        &found.or(self.0.last()).expect("never empty").1
    }
}

#[derive(Clone, Debug)]
pub struct NumberFormat {
    options: Options,
    symbols: Symbols,
    digits: DigitSet,
    pattern: Pattern,
    min_grouping: usize,
    /// What `¤` stands for.
    currency: String,
    /// Between a currency that ends with a letter and digits.
    spacing: (String, String),
    /// Middle modifiers without a sign, with plus and with minus.
    middle: [Modifier; 3],
    compact: Vec<Compact>,
    outer: Option<Plurals>,
    plurals: Arc<Rules>,
    /// The pattern of ranges: before, between and after the numbers.
    range: [String; 3],
}

/// A number taken apart, before it becomes text.
struct Pending<'a> {
    /// Digits, or a special value.
    body: Result<Rounded, &'static str>,
    /// The exponent of scientific notation.
    exponent: Option<i32>,
    middle: Cow<'a, Modifier>,
    category: Category,
}

/// Whether text next to a currency needs no space.
fn is_symbol_or_space(c: char) -> bool {
    !(c.is_alphanumeric() || c == '.' || c == '\u{200F}' || c == '\u{200E}')
}

impl NumberFormat {
    /// `locale` is one with data.
    pub fn new(store: &mut Store, locale: &str, system: &str, options: Options) -> NumberFormat {
        let table = store.table(locale, Section::Numbers);
        let plurals = store.plural_rules(locale, false);
        let get = |key: &str| of_system(&table, system, key);
        let is_currency = matches!(options.style, Style::Currency { .. });
        let mut symbols = Symbols::new(&table, system, is_currency);

        let mut currency = String::new();
        let mut key = "d".to_owned();
        let mut names_currency = false;
        match &options.style {
            Style::Decimal | Style::Unit { .. } => {}
            Style::Percent => key = "p".to_owned(),
            Style::Currency {
                code,
                display,
                accounting,
            } => {
                let names = store.table(locale, Section::Currencies);
                let symbol = names.part(code, 1);
                let found = match display {
                    CurrencyDisplay::Code | CurrencyDisplay::Name => None,
                    CurrencyDisplay::Symbol => symbol,
                    CurrencyDisplay::NarrowSymbol => names.part(code, 2).or(symbol),
                };
                currency = found.unwrap_or(code).to_owned();
                // Some currencies have separators of their own.
                if let Some(decimal) = names.part(code, 3) {
                    symbols.decimal = decimal.to_owned();
                }
                if let Some(group) = names.part(code, 4) {
                    symbols.group = group.to_owned();
                }
                names_currency = *display == CurrencyDisplay::Name;
                if !names_currency {
                    key = if *accounting { "a" } else { "c" }.to_owned();
                }
            }
        }
        let pattern = get(&key).unwrap_or("#,##0.###");
        let pattern = Pattern::parse(pattern);

        let mut compact = Vec::new();
        if let Notation::CompactShort | Notation::CompactLong = options.notation {
            let is_long = options.notation == Notation::CompactLong;
            let bases: &[&str] = match (is_currency && !names_currency, is_long) {
                (true, _) => &["cs"],
                (false, true) => &["dl", "ds"],
                (false, false) => &["ds"],
            };
            let has = |base: &&&str| get(&format!("{base}.3")).is_some();
            let base = bases.iter().find(has).unwrap_or(&bases[0]);
            for n in 3..15 {
                let find = |suffix: &str| get(&format!("{base}.{n}{suffix}")).map(Pattern::parse);
                let Some(other) = find("") else { continue };
                let shift = if other.positive.0.is_empty() && other.positive.1.is_empty()
                    || other
                        .positive
                        .0
                        .trim_matches(|c: char| c == '¤' || is_symbol_or_space(c))
                        .is_empty()
                        && other
                            .positive
                            .1
                            .trim_matches(|c: char| c == '¤' || is_symbol_or_space(c))
                            .is_empty()
                {
                    // Just "0": such numbers are not abbreviated.
                    0
                } else {
                    n + 1 - other.integers as i32
                };
                let mut patterns = Vec::new();
                for category in plurals.categories().filter(|&c| c != Category::Other) {
                    if let Some(p) = find(&format!(".{}", category.name())) {
                        patterns.push((Some(category), p));
                    }
                }
                patterns.push((None, other));
                compact.push(Compact { patterns, shift });
            }
        }

        let outer = match &options.style {
            Style::Unit { unit, display } => {
                Some(unit_patterns(store, locale, unit, *display, &plurals))
            }
            Style::Currency { code, .. } if names_currency => {
                let names = store.table(locale, Section::Currencies);
                let plain = names.part(code, 0).unwrap_or(code);
                let of = |category: Category| {
                    let suffix = format!(".{}", category.name());
                    let name = names.get(&format!("{code}{suffix}"));
                    let name = name
                        .or_else(|| names.get(&format!("{code}.other")))
                        .unwrap_or(plain);
                    let pattern = get(&format!("cu{suffix}")).or_else(|| get("cu"));
                    let pattern = pattern.unwrap_or("{0} {1}").replace("{1}", name);
                    (category, Modifier::around(&pattern, Kind::Currency))
                };
                Some(Plurals(plurals.categories().map(of).collect()))
            }
            // Compact patterns have no place for it.
            Style::Percent if !compact.is_empty() => {
                let around = |affix: &str| match affix {
                    "" => Pieces::new(),
                    _ => vec![(Kind::PercentSign, affix.replace('%', &symbols.percent))],
                };
                let modifier = Modifier {
                    prefix: around(&pattern.positive.0),
                    suffix: around(&pattern.positive.1),
                    ..Modifier::default()
                };
                Some(Plurals(vec![(Category::Other, modifier)]))
            }
            _ => None,
        };
        let pattern = match (&options.style, compact.is_empty()) {
            (Style::Percent, false) => Pattern::parse(get("d").unwrap_or("#,##0.###")),
            _ => pattern,
        };
        let spacing = get("sp").and_then(|s| s.split_once(crate::data::SEPARATOR));
        let spacing = spacing.unwrap_or(("\u{A0}", "\u{A0}"));
        let range = get("m").and_then(|m| m.split(crate::data::SEPARATOR).nth(1));
        let range = split_range(range.unwrap_or("{0}–{1}"));
        let min_grouping = table.get("min").and_then(|m| m.parse().ok()).unwrap_or(1);
        let mut format = NumberFormat {
            symbols,
            digits: DigitSet::new(store, system),
            pattern,
            min_grouping,
            currency,
            spacing: (spacing.0.to_owned(), spacing.1.to_owned()),
            middle: Default::default(),
            compact,
            outer,
            plurals,
            range,
            options,
        };
        format.middle = [Sign::None, Sign::Plus, Sign::Minus]
            .map(|sign| format.modifier(&format.pattern, sign, false, false));
        format
    }

    /// Fills in the signs and symbols of a pattern's affixes.
    fn modifier(
        &self,
        pattern: &Pattern,
        sign: Sign,
        approximately: bool,
        compact: bool,
    ) -> Modifier {
        let has =
            |affixes: &(String, String), c: char| affixes.0.contains(c) || affixes.1.contains(c);
        let plus = sign == Sign::Plus && !has(&pattern.positive, '+');
        let negative = pattern
            .negative
            .as_ref()
            .filter(|n| sign == Sign::Minus || has(n, '-') && (plus || approximately));
        let affixes = negative.unwrap_or(&pattern.positive);
        let prepend = negative.is_none() && (sign == Sign::Minus || plus || approximately);
        let text_kind = if compact {
            Kind::Compact
        } else {
            Kind::Literal
        };
        let expand = |affix: &str, prepend: bool| {
            let mut pieces = Pieces::new();
            let mut add = |kind, text: &str| match pieces.last_mut() {
                Some((last, all)) if *last == kind => all.push_str(text),
                _ => pieces.push((kind, text.to_owned())),
            };
            let mut buffer = [0; 4];
            let mut quoted = false;
            for c in prepend.then_some('-').into_iter().chain(affix.chars()) {
                match c {
                    '\'' => quoted = !quoted,
                    '-' if !quoted => {
                        if approximately {
                            add(Kind::ApproximatelySign, &self.symbols.approximately);
                        }
                        if plus {
                            add(Kind::PlusSign, &self.symbols.plus);
                        } else if sign == Sign::Minus {
                            add(Kind::MinusSign, &self.symbols.minus);
                        }
                    }
                    '+' if !quoted => add(Kind::PlusSign, &self.symbols.plus),
                    '%' if !quoted => add(Kind::PercentSign, &self.symbols.percent),
                    '¤' if !quoted => add(Kind::Currency, &self.currency),
                    _ => add(text_kind, c.encode_utf8(&mut buffer)),
                }
            }
            pieces
        };
        let prefix = expand(&affixes.0, prepend);
        let suffix = expand(&affixes.1, false);
        // A currency right beside the number.
        let mut spaces = (String::new(), String::new());
        if let Some((Kind::Currency, text)) = prefix.last()
            && !text.ends_with(is_symbol_or_space)
        {
            spaces.0 = self.spacing.0.clone();
        }
        if let Some((Kind::Currency, text)) = suffix.first()
            && !text.starts_with(is_symbol_or_space)
        {
            spaces.1 = self.spacing.1.clone();
        }
        Modifier {
            prefix,
            suffix,
            spaces,
            alone: false,
        }
    }

    /// The patterns for a power of ten.
    fn compact_for(&self, magnitude: i32) -> Option<&Compact> {
        let i = usize::try_from(magnitude - 3).ok()?;
        self.compact
            .get(i.min(self.compact.len().saturating_sub(1)))
    }

    /// Rounds a number and decides on everything around it.
    fn prepare(&self, n: &Decimal, approximately: bool) -> Pending<'_> {
        let mut n = n.clone();
        let options = &self.options;
        if options.style == Style::Percent {
            n.scale(2);
        }
        let mut exponent = None;
        let mut shift = 0;
        let mut min_fraction = 0;
        if n.kind == decimal::Kind::Finite {
            match options.notation {
                Notation::Standard => min_fraction = n.apply(&options.digits),
                Notation::Scientific | Notation::Engineering => {
                    let step = if options.notation == Notation::Engineering {
                        3
                    } else {
                        1
                    };
                    let mut e = n.magnitude().div_euclid(step) * step;
                    let unrounded = n.clone();
                    n.scale(-e);
                    min_fraction = n.apply(&options.digits);
                    if n.magnitude() >= step {
                        // 9.99 became 10.
                        e += step;
                        n = unrounded;
                        n.scale(-e);
                        min_fraction = n.apply(&options.digits);
                    }
                    exponent = Some(e);
                }
                Notation::CompactShort | Notation::CompactLong => {
                    let magnitude = n.magnitude();
                    let shift_of = |m| self.compact_for(m).map_or(0, |c| c.shift);
                    shift = shift_of(magnitude);
                    let unrounded = n.clone();
                    n.scale(-shift);
                    min_fraction = n.apply(&options.digits);
                    let after = n.magnitude() + shift;
                    if !n.is_zero() && after != magnitude && shift_of(after) != shift {
                        shift = shift_of(after);
                        n = unrounded;
                        n.scale(-shift);
                        min_fraction = n.apply(&options.digits);
                    }
                }
            }
        }
        let is_nan = n.kind == decimal::Kind::Nan;
        let is_zero = n.is_zero() || is_nan;
        let sign = match (options.sign, n.negative && !is_nan) {
            (SignDisplay::Never, _) => Sign::None,
            (SignDisplay::Auto | SignDisplay::Always, true) => Sign::Minus,
            (SignDisplay::Always, false) => Sign::Plus,
            (SignDisplay::ExceptZero | SignDisplay::Negative, true) if !is_zero => Sign::Minus,
            (SignDisplay::ExceptZero, false) if !is_zero => Sign::Plus,
            _ => Sign::None,
        };
        let body = match n.kind {
            decimal::Kind::Nan => Err("nan"),
            decimal::Kind::Infinity => Err("infinity"),
            decimal::Kind::Finite => {
                let o = &options.digits;
                Ok(n.digits(o.min_integer, min_fraction, o.strip_if_integer))
            }
        };
        let select = |shift: i32| match &body {
            Ok(digits) => self.plurals.select(&Operands::new(digits, shift as u32)),
            Err(_) => Category::Other,
        };
        let compact = match shift {
            0 => None,
            _ => self.compact_for(n.magnitude() + shift),
        };
        let middle = match compact {
            Some(compact) => {
                let category = select(0);
                let matching =
                    |(c, _): &&(Option<Category>, Pattern)| c.is_none_or(|c| c == category);
                let (_, pattern) = compact
                    .patterns
                    .iter()
                    .find(matching)
                    .expect("the last matches");
                Cow::Owned(self.modifier(pattern, sign, approximately, true))
            }
            None if approximately => Cow::Owned(self.modifier(&self.pattern, sign, true, false)),
            None => Cow::Borrowed(&self.middle[sign as usize]),
        };
        let category = if self.outer.is_some() {
            select(shift)
        } else {
            Category::Other
        };
        Pending {
            body,
            exponent,
            middle,
            category,
        }
    }

    /// The digits with separators, and the exponent.
    fn push_number(&self, out: &mut Formatted, n: &Pending) {
        let digits = match &n.body {
            Ok(digits) => digits,
            Err("nan") => return out.push(Kind::Nan, &self.symbols.nan),
            Err(_) => return out.push(Kind::Infinity, &self.symbols.infinity),
        };
        let len = digits.integer.len();
        let (primary, secondary) = self.pattern.groups;
        let min = match self.options.grouping {
            Grouping::Never => usize::MAX,
            Grouping::Auto => self.min_grouping,
            Grouping::Always => 1,
            Grouping::Min2 => self.min_grouping.max(2),
        };
        let grouped = primary > 0 && min != usize::MAX && len >= primary + min;
        for (i, &digit) in digits.integer.iter().enumerate() {
            let left = len - i;
            if grouped && i > 0 && left >= primary && (left - primary).is_multiple_of(secondary) {
                out.close(Kind::Integer);
                out.push(Kind::Group, &self.symbols.group);
            }
            self.digits.push(&mut out.text, digit);
        }
        out.close(Kind::Integer);
        if !digits.fraction.is_empty() {
            out.push(Kind::Decimal, &self.symbols.decimal);
            digits
                .fraction
                .iter()
                .for_each(|&d| self.digits.push(&mut out.text, d));
            out.close(Kind::Fraction);
        }
        if let Some(e) = n.exponent {
            out.push(Kind::ExponentSeparator, &self.symbols.exponential);
            if e < 0 {
                out.push_trimmed(Kind::ExponentMinusSign, &self.symbols.minus);
            }
            self.digits
                .push_number(&mut out.text, e.unsigned_abs() as u64, 1);
            out.close(Kind::ExponentInteger);
        }
    }

    fn outer(&self, category: Category) -> Option<&Modifier> {
        self.outer.as_ref().map(|outer| outer.get(category))
    }

    fn push_pending(&self, out: &mut Formatted, n: &Pending) {
        let outer = self.outer(n.category);
        if let Some(outer) = outer {
            push_pieces(out, &outer.prefix);
            if outer.alone {
                return push_pieces(out, &outer.suffix);
            }
        }
        n.middle.push_prefix(out, n.body.is_ok());
        self.push_number(out, n);
        n.middle.push_suffix(out, n.body.is_ok());
        if let Some(outer) = outer {
            push_pieces(out, &outer.suffix);
        }
    }

    pub fn format(&self, n: &Decimal) -> Formatted {
        let mut out = Formatted::new();
        self.push_pending(&mut out, &self.prepare(n, false));
        out
    }

    /// The plural category of a number as this format shows it.
    pub fn select(&self, rules: &Rules, n: &Decimal) -> Category {
        let mut n = n.clone();
        n.negative = false;
        if n.kind != decimal::Kind::Finite {
            return Category::Other;
        }
        let mut shift = 0;
        match self.options.notation {
            Notation::Standard => {}
            Notation::Scientific | Notation::Engineering => {
                let step = if self.options.notation == Notation::Engineering {
                    3
                } else {
                    1
                };
                shift = (n.magnitude().div_euclid(step) * step).max(0);
            }
            _ => shift = self.compact_for(n.magnitude()).map_or(0, |c| c.shift),
        }
        n.scale(-shift);
        rules.select(&Operands::new(
            &n.format(&self.options.digits),
            shift as u32,
        ))
    }

    pub fn format_range(&self, start: &Decimal, end: &Decimal) -> Formatted {
        let mut out = Formatted::new();
        let (a, b) = (self.prepare(start, false), self.prepare(end, false));
        if a.body == b.body && a.exponent == b.exponent && a.middle == b.middle {
            self.push_pending(&mut out, &self.prepare(start, true));
            return out;
        }
        // Outer modifiers are those of the same unit, so one is enough. A
        // middle one is shared if it is more than a single character.
        let share = a.middle == b.middle && a.middle.chars() > 1;
        let outer = self.outer(self.plurals.select_range(a.category, b.category));
        if let Some(outer) = outer {
            push_pieces(&mut out, &outer.prefix);
            if outer.alone {
                push_pieces(&mut out, &outer.suffix);
                return out;
            }
        }
        if share {
            a.middle.push_prefix(&mut out, a.body.is_ok());
        }
        let [before, between, after] = &self.range;
        let mut between = between.clone();
        // Something between the numbers needs room. Like in ICU, only the first
        // is looked at, and only these count as space.
        if a.exponent.is_some() || !share && a.middle.chars() > 0 {
            let is_space =
                |c: char| matches!(c, '\t'..='\r' | ' ' | '\u{85}' | '\u{200E}' | '\u{200F}');
            if !between.starts_with(is_space) {
                between.insert(0, ' ');
            }
            if !between.ends_with(is_space) {
                between.push(' ');
            }
        }
        out.push(Kind::Literal, before);
        for (n, source) in [(&a, Source::Start), (&b, Source::End)] {
            out.source = source;
            if !share {
                n.middle.push_prefix(&mut out, n.body.is_ok());
            }
            self.push_number(&mut out, n);
            if !share {
                n.middle.push_suffix(&mut out, n.body.is_ok());
            }
            out.source = Source::Shared;
            out.push(
                Kind::Literal,
                if source == Source::Start {
                    &between
                } else {
                    after
                },
            );
        }
        if share {
            a.middle.push_suffix(&mut out, b.body.is_ok());
        }
        if let Some(outer) = outer {
            push_pieces(&mut out, &outer.suffix);
        }
        out
    }

    pub fn minus_sign(&self) -> &str {
        &self.symbols.minus
    }
}

impl Modifier {
    fn push_prefix(&self, out: &mut Formatted, has_digits: bool) {
        push_pieces(out, &self.prefix);
        if has_digits {
            out.push(Kind::Literal, &self.spaces.0);
        }
    }
    fn push_suffix(&self, out: &mut Formatted, has_digits: bool) {
        if has_digits {
            out.push(Kind::Literal, &self.spaces.1);
        }
        push_pieces(out, &self.suffix);
    }
}

/// What is before, between and after the arguments of a pattern with two.
pub fn split_range(pattern: &str) -> [String; 3] {
    let (before, rest) = pattern.split_once("{0}").unwrap_or(("", pattern));
    let (between, after) = rest.split_once("{1}").unwrap_or((rest, ""));
    [before, between, after].map(str::to_owned)
}

fn unit_patterns(
    store: &mut Store,
    locale: &str,
    unit: &str,
    display: Width,
    plurals: &Rules,
) -> Plurals {
    let table = store.table(locale, Section::Units);
    let letter = display.letter();
    let find = |unit: &str, suffix: &str| -> Option<String> {
        let short = || table.get(&format!("s.{unit}{suffix}"));
        let found = table.get(&format!("{letter}.{unit}{suffix}"));
        found
            .or_else(|| if letter == 'n' { short() } else { None })
            .map(str::to_owned)
    };
    let of = |unit: &str, category: Category| -> Option<String> {
        // Narrow patterns that equal the short ones are not there at all.
        let own = table.get(&format!("{letter}.{unit}")).is_some();
        let suffix = format!(".{}", category.name());
        let special = match own {
            true => table
                .get(&format!("{letter}.{unit}{suffix}"))
                .map(str::to_owned),
            false => find(unit, &suffix),
        };
        special.or_else(|| find(unit, ""))
    };
    Plurals(
        plurals
            .categories()
            .map(|category| {
                let pattern = of(unit, category).or_else(|| {
                    let (top, bottom) = unit.split_once("-per-")?;
                    let top = of(top, category)?;
                    if let Some(per) = find(bottom, ".per") {
                        return Some(per.replace("{0}", &top));
                    }
                    let bottom = of(bottom, Category::One)?;
                    let bottom = bottom.replace("{0}", "");
                    let per = table.get(&format!("{letter}.per")).unwrap_or("{0}/{1}");
                    Some(per.replace("{1}", bottom.trim()).replace("{0}", &top))
                });
                let pattern = pattern.unwrap_or_else(|| format!("{{0}} {unit}"));
                (category, Modifier::around(&pattern, Kind::Unit))
            })
            .collect(),
    )
}
