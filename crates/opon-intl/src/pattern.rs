//! Date patterns such as `EEE, MMM d`, and finding the one for some fields.
//! This is ICU's `DateTimePatternGenerator`: locales have patterns for many
//! combinations of fields ("skeletons"), and the nearest one is adapted.

/// A piece of a pattern: text, or a letter and how often it is repeated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Text(String),
    Field(char, usize),
}
pub type Pattern = Vec<Token>;

pub fn parse(pattern: &str) -> Pattern {
    let mut tokens: Pattern = Vec::new();
    let mut quoted = false;
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.next_if_eq(&'\'').is_none() {
                quoted = !quoted;
                continue;
            }
        } else if !quoted && c.is_ascii_alphabetic() {
            let mut len = 1;
            while chars.next_if_eq(&c).is_some() {
                len += 1;
            }
            tokens.push(Token::Field(c, len));
            continue;
        }
        match tokens.last_mut() {
            Some(Token::Text(text)) => text.push(c),
            _ => tokens.push(Token::Text(c.to_string())),
        }
    }
    tokens
}

/// Puts patterns in the place of `{0}`, `{1}` and `{2}`. The rest of `outer`
/// may have quotes, as in `{1} 'at' {0}`.
pub fn combine(outer: &str, inner: &[Pattern]) -> Pattern {
    let mut out = Pattern::new();
    let mut rest = outer;
    while let Some(i) = rest.find('{') {
        out.extend(parse(&rest[..i]));
        let index = rest[i + 1..]
            .bytes()
            .next()
            .map_or(0, |b| b.wrapping_sub(b'0') as usize);
        if let Some(pattern) = inner.get(index) {
            out.extend(pattern.iter().cloned());
        }
        rest = rest.get(i + 3..).unwrap_or("");
    }
    out.extend(parse(rest));
    out
}

/// The kinds of fields, in ICU's order.
pub const ERA: usize = 0;
pub const YEAR: usize = 1;
const QUARTER: usize = 2;
pub const MONTH: usize = 3;
const WEEK: usize = 4;
pub const WEEKDAY: usize = 5;
pub const DAY: usize = 6;
pub const DAY_PERIOD: usize = 7;
pub const HOUR: usize = 8;
pub const MINUTE: usize = 9;
pub const SECOND: usize = 10;
pub const FRACTION: usize = 11;
pub const ZONE: usize = 12;
const FIELDS: usize = 13;
const DATE_MASK: u32 = (1 << DAY_PERIOD) - 1;
const TIME_MASK: u32 = ((1 << FIELDS) - 1) & !DATE_MASK;

/// The field of a letter, and a number for its form. Positive ones are
/// numeric; the closer two are, the more alike the forms.
pub fn classify(c: char, len: usize) -> Option<(usize, i32)> {
    const DELTA: i32 = 0x10;
    const NUMERIC: i32 = 0x100;
    let numeric = |field, extra: i32| Some((field, NUMERIC + extra + len as i32));
    let text = |field, extra: i32| {
        let form = match len {
            0..=3 => -0x103,
            4 => -0x104,
            5 => -0x101,
            _ => -0x102,
        };
        Some((field, form - extra))
    };
    match c {
        'G' => text(ERA, 0),
        'y' | 'u' | 'r' => numeric(YEAR, 0),
        'Y' => numeric(YEAR, DELTA),
        'U' => text(YEAR, 0),
        'Q' | 'q' if len < 3 => numeric(QUARTER, 0),
        'Q' | 'q' => text(QUARTER, 0),
        'M' if len < 3 => numeric(MONTH, 0),
        'M' => text(MONTH, 0),
        'L' if len < 3 => numeric(MONTH, DELTA),
        'L' => text(MONTH, DELTA),
        'w' | 'W' => numeric(WEEK, 0),
        'E' => text(WEEKDAY, 0),
        'c' if len < 3 => numeric(WEEKDAY, 2 * DELTA),
        'c' => text(WEEKDAY, 2 * DELTA),
        'e' if len < 3 => numeric(WEEKDAY, DELTA),
        'e' => text(WEEKDAY, DELTA),
        'd' => numeric(DAY, 0),
        'a' => text(DAY_PERIOD, 0),
        'b' => text(DAY_PERIOD, DELTA),
        'B' => text(DAY_PERIOD, 3 * DELTA),
        'H' => numeric(HOUR, 10 * DELTA),
        'k' => numeric(HOUR, 11 * DELTA),
        'h' => numeric(HOUR, 0),
        'K' => numeric(HOUR, DELTA),
        'm' => numeric(MINUTE, 0),
        's' => numeric(SECOND, 0),
        'S' => numeric(FRACTION, 0),
        'v' => text(ZONE, 2 * DELTA),
        'z' => text(ZONE, 0),
        'O' => text(ZONE, DELTA),
        'Z' | 'V' | 'X' | 'x' => text(ZONE, 3 * DELTA),
        _ => None,
    }
}

/// For each field, its letter, length and form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skeleton {
    fields: [Option<(char, usize, i32)>; FIELDS],
}

impl Skeleton {
    pub fn parse(text: &str) -> Skeleton {
        Skeleton::of(&parse(text))
    }

    pub fn of(pattern: &Pattern) -> Skeleton {
        let mut skeleton = Skeleton::default();
        for token in pattern {
            if let Token::Field(c, len) = *token {
                skeleton.set(c, len);
            }
        }
        // Twelve-hour clocks show halves of the day; others never do.
        match skeleton.fields[HOUR] {
            Some(('h' | 'K', ..)) if skeleton.fields[DAY_PERIOD].is_none() => skeleton.set('a', 1),
            Some(('H' | 'k', ..)) => skeleton.fields[DAY_PERIOD] = None,
            _ => {}
        }
        skeleton
    }

    fn set(&mut self, c: char, len: usize) {
        if let Some((field, form)) = classify(c, len) {
            self.fields[field] = Some((c, len, form));
        }
    }

    /// What it asks for apart from the number of digits.
    fn base(&self) -> [Option<(char, usize)>; FIELDS] {
        let base = |(c, len, form): (char, usize, i32)| match form > 0 {
            true => (c, 1),
            false => (c, len.max(3)),
        };
        self.fields.map(|field| field.map(base))
    }

    pub fn has(&self, field: usize) -> bool {
        self.fields[field].is_some()
    }

    fn mask(&self) -> u32 {
        (0..FIELDS).filter(|&i| self.has(i)).map(|i| 1 << i).sum()
    }

    /// The letters, in the order of the fields. `a` is left out.
    pub fn text(&self) -> String {
        let shown = self.fields.iter().flatten().filter(|(c, ..)| *c != 'a');
        shown
            .map(|&(c, len, _)| c.to_string().repeat(len))
            .collect()
    }

    /// The part with only dates, and that with only times.
    pub fn split(&self) -> (Skeleton, Skeleton) {
        let (mut date, mut time) = (*self, *self);
        date.fields[DAY_PERIOD..].fill(None);
        time.fields[..DAY_PERIOD].fill(None);
        (date, time)
    }

    /// How far it is from what is `wanted` among the fields in `mask`, and
    /// which of those it lacks and has too many.
    fn distance(&self, wanted: &Skeleton, mask: u32) -> (i32, u32, u32) {
        let (mut distance, mut missing, mut extra) = (0, 0, 0);
        for i in 0..FIELDS {
            let wanted = wanted.fields[i].filter(|_| mask & 1 << i != 0);
            match (wanted, self.fields[i]) {
                (None, None) => {}
                (None, Some(_)) => {
                    distance += 0x10000;
                    extra |= 1 << i;
                }
                (Some(_), None) => {
                    distance += 0x1000;
                    missing |= 1 << i;
                }
                (Some(a), Some(b)) => distance += (a.2 - b.2).abs(),
            }
        }
        (distance, missing, extra)
    }
}

/// One of the patterns a locale has.
struct Entry {
    skeleton: Skeleton,
    pattern: Pattern,
    /// The skeleton was given, not taken from the pattern.
    specified: bool,
    /// How ICU orders entries that are equally near: by the first field.
    order: (u8, usize),
}

/// The patterns of a locale and calendar.
#[derive(Default)]
pub struct Generator {
    entries: Vec<Entry>,
    /// For dates with times: from full to short.
    pub date_time: [String; 4],
    /// How to add a field there is no pattern with; by field.
    append: [Option<(String, String)>; FIELDS],
    pub decimal: String,
    /// Keep the number of digits that patterns have for hours, whatever was
    /// asked for.
    pub keep_hours: bool,
}

impl Generator {
    /// Adds a pattern under its skeleton. Those given explicitly win.
    pub fn add(&mut self, skeleton: Option<&str>, pattern: Pattern) {
        let specified = skeleton.is_some();
        let skeleton = skeleton.map_or_else(|| Skeleton::of(&pattern), Skeleton::parse);
        if !specified
            && self
                .entries
                .iter()
                .any(|e| e.skeleton.base() == skeleton.base())
        {
            return;
        }
        if let Some(old) = self.entries.iter_mut().find(|e| e.skeleton == skeleton) {
            if specified && !old.specified {
                old.pattern = pattern;
                old.specified = true;
            }
            return;
        }
        let first = skeleton
            .fields
            .iter()
            .flatten()
            .next()
            .map_or(0, |f| f.0 as u8);
        let order = (first, self.entries.len());
        self.entries.push(Entry {
            skeleton,
            pattern,
            specified,
            order,
        });
    }

    /// Says how to add a field: a pattern, and the field's name.
    pub fn add_append(&mut self, letter: char, pattern: &str, name: &str) {
        if let Some((field, _)) = classify(letter, 1) {
            self.append[field] = Some((pattern.to_owned(), name.to_owned()));
        }
    }

    /// The nearest pattern, adapted, and the fields it lacks and has too many.
    fn nearest(&self, wanted: &Skeleton, mask: u32) -> (Pattern, u32, u32) {
        let rate = |e: &Entry| (e.skeleton.distance(wanted, mask).0, e.order);
        let Some(entry) = self.entries.iter().min_by_key(|e| rate(e)) else {
            return (Pattern::new(), 0, 0);
        };
        let (_, missing, extra) = entry.skeleton.distance(wanted, mask);
        let specified = entry.specified.then_some(&entry.skeleton);
        (
            adjust(&entry.pattern, wanted, specified, self.keep_hours),
            missing,
            extra,
        )
    }

    /// Adds the fraction after the seconds.
    fn add_fraction(&self, pattern: Pattern, wanted: &Skeleton) -> Pattern {
        let mut out = Pattern::new();
        for token in pattern {
            let is_second = matches!(token, Token::Field('s', _));
            out.push(token);
            if let (true, Some((c, len, _))) = (is_second, wanted.fields[FRACTION]) {
                out.push(Token::Text(self.decimal.clone()));
                out.push(Token::Field(c, len));
            }
        }
        out
    }

    /// A pattern with the fields in `mask`, putting several together if need
    /// be.
    fn appending(&self, wanted: &Skeleton, mask: u32) -> Pattern {
        if mask == 0 {
            return Pattern::new();
        }
        let (mut pattern, mut missing, _) = self.nearest(wanted, mask);
        while missing != 0 {
            let seconds = 1 << SECOND | 1 << FRACTION;
            if missing & seconds == 1 << FRACTION && mask & seconds == seconds {
                pattern = self.add_fraction(pattern, wanted);
                missing &= !(1 << FRACTION);
                continue;
            }
            let (part, still_missing, _) = self.nearest(wanted, missing);
            let found = missing & !still_missing;
            if found == 0 {
                break;
            }
            let field = 31 - found.leading_zeros() as usize;
            let default = ("{0} {1}".to_owned(), String::new());
            let (outer, name) = self.append[field].as_ref().unwrap_or(&default);
            let name = vec![Token::Text(name.clone())];
            pattern = combine(outer, &[pattern, part, name]);
            missing = still_missing;
        }
        pattern
    }

    /// The best pattern for a skeleton.
    pub fn best(&self, wanted: &Skeleton) -> Pattern {
        let (pattern, missing, extra) = self.nearest(wanted, u32::MAX);
        if missing == 0 && extra == 0 {
            return pattern;
        }
        let mask = wanted.mask();
        let date = self.appending(wanted, mask & DATE_MASK);
        let time = self.appending(wanted, mask & TIME_MASK);
        if date.is_empty() {
            return time;
        }
        if time.is_empty() {
            return date;
        }
        let style = match wanted.fields[MONTH].map_or(0, |f| f.1) {
            4 if wanted.has(WEEKDAY) => 0,
            4 => 1,
            3 => 2,
            _ => 3,
        };
        combine(&self.date_time[style], &[time, date])
    }
}

/// Gives the fields of a pattern the lengths that are wanted, unless the
/// pattern has its reasons.
fn adjust(
    pattern: &Pattern,
    wanted: &Skeleton,
    specified: Option<&Skeleton>,
    keep_hours: bool,
) -> Pattern {
    let adjust_field = |c: char, len: usize| {
        let Some((field, form)) = classify(c, len) else {
            return (c, len);
        };
        let Some((want_letter, want_len, _)) = wanted.fields[field] else {
            return (c, len);
        };
        let want_len = if want_letter == 'E' {
            want_len.max(3)
        } else {
            want_len
        };
        let mut new_len = want_len;
        if field == MINUTE || field == SECOND || field == HOUR && keep_hours {
            new_len = len;
        } else if let Some(specified) = specified
            && !matches!(want_letter, 'c' | 'e')
        {
            let (own_len, own_form) = specified.fields[field].map_or((0, 0), |f| (f.1, f.2));
            let own_len = if want_letter == 'E' && own_len > 0 {
                own_len.max(3)
            } else {
                own_len
            };
            if own_len == want_len || (form > 0) != (own_form > 0) {
                new_len = len;
            }
        }
        let keeps_letter = matches!(field, HOUR | MONTH | WEEKDAY | YEAR);
        let mut letter = if keeps_letter { c } else { want_letter };
        if letter == 'E' && new_len < 3 {
            letter = 'e';
        }
        (letter, new_len)
    };
    let each = pattern.iter().map(|token| match token {
        Token::Field(c, len) => {
            let (c, len) = adjust_field(*c, *len);
            Token::Field(c, len)
        }
        text => text.clone(),
    });
    each.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        let text = |s: &str| Token::Text(s.to_owned());
        assert_eq!(
            parse("h 'o''clock' a, zzzz"),
            [
                Token::Field('h', 1),
                text(" o'clock "),
                Token::Field('a', 1),
                text(", "),
                Token::Field('z', 4)
            ]
        );
        let combined = combine("{1} 'at' {0}", &[parse("H"), parse("d")]);
        assert_eq!(combined[0], Token::Field('d', 1));
        assert_eq!(combined[2..].last(), Some(&Token::Field('H', 1)));
        assert_eq!(Skeleton::parse("yMMMd").text(), "yMMMd");
    }
}
