//! Formatted text whose parts are known, for the `formatToParts` methods.

macro_rules! part_kinds {
    ($($name:ident = $text:literal,)*) => {
        /// The `type` of a part.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Kind { $($name),* }
        impl Kind {
            pub const ALL: &[Kind] = &[$(Kind::$name),*];
            pub fn name(self) -> &'static str {
                match self { $(Kind::$name => $text),* }
            }
        }
    };
}
part_kinds! {
    Literal = "literal", Integer = "integer", Group = "group", Decimal = "decimal",
    Fraction = "fraction", MinusSign = "minusSign", PlusSign = "plusSign",
    ApproximatelySign = "approximatelySign", PercentSign = "percentSign", Currency = "currency",
    Compact = "compact", Unit = "unit", ExponentSeparator = "exponentSeparator",
    ExponentMinusSign = "exponentMinusSign", ExponentInteger = "exponentInteger",
    Infinity = "infinity", Nan = "nan", Element = "element",
    Era = "era", Year = "year", RelatedYear = "relatedYear", YearName = "yearName",
    Month = "month", Weekday = "weekday", Day = "day", DayPeriod = "dayPeriod", Hour = "hour",
    Minute = "minute", Second = "second", FractionalSecond = "fractionalSecond",
    TimeZoneName = "timeZoneName",
}

/// Which end of a range a part belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Source {
    #[default]
    Shared,
    Start,
    End,
}
impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Shared => "shared",
            Source::Start => "startRange",
            Source::End => "endRange",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    kind: Kind,
    source: Source,
    end: usize,
}

/// Text made of parts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    spans: Vec<Span>,
    /// What added parts belong to.
    pub source: Source,
}

/// White space and characters without a shape, which are never at the ends of
/// a part that is not a literal.
fn is_ignorable(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}'
        | '\u{3000}' | '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}' | '\u{FE00}'..='\u{FE0F}')
}

impl Formatted {
    pub fn new() -> Formatted {
        Formatted::default()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Adds a part as it is. Neighbouring literals become one.
    pub fn push(&mut self, kind: Kind, text: &str) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        self.close(kind);
    }

    /// Makes what was added to `text` since the last part a part.
    pub fn close(&mut self, kind: Kind) {
        let (source, end) = (self.source, self.text.len());
        match self.spans.last_mut() {
            Some(last) if last.end == end => {}
            Some(last) if kind == Kind::Literal && last.kind == kind && last.source == source => {
                last.end = end;
            }
            _ => self.spans.push(Span { kind, source, end }),
        }
    }

    /// Adds a part without the ignorable characters around it, which become
    /// literals.
    pub fn push_trimmed(&mut self, kind: Kind, text: &str) {
        let rest = text.trim_start_matches(is_ignorable);
        let inner = rest.trim_end_matches(is_ignorable);
        self.push(Kind::Literal, &text[..text.len() - rest.len()]);
        self.push(kind, inner);
        self.push(Kind::Literal, &rest[inner.len()..]);
    }

    pub fn parts(&self) -> impl Iterator<Item = (Kind, Source, &str)> {
        let mut start = 0;
        self.spans.iter().map(move |span| {
            let text = &self.text[start..span.end];
            start = span.end;
            (span.kind, span.source, text)
        })
    }

    /// Adds all parts of another text.
    pub fn append(&mut self, other: &Formatted) {
        for (kind, _, text) in other.parts() {
            self.push(kind, text);
        }
    }
}
