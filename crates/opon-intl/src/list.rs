//! Joining lists.

use crate::data::{Section, Store};
use crate::number::Width;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Conjunction,
    Disjunction,
    Unit,
}

/// What an element is joined with depends on how it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Special {
    None,
    /// Spanish `y` becomes `e` before the same sound.
    SpanishAnd,
    /// Likewise `o` and `u`.
    SpanishOr,
    /// Hebrew and gets a hyphen before other scripts.
    Hebrew,
}

/// Text before, between and after two elements.
type Pattern = [String; 3];

#[derive(Clone, Debug)]
pub struct ListFormat {
    start: Pattern,
    middle: Pattern,
    end: Pattern,
    pair: Pattern,
    special: Special,
}

/// A part of a joined list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Literal(String),
    /// The element with this index.
    Element(usize),
}

fn starts_with_i(text: &[u16]) -> bool {
    let at = |i: usize| {
        text.get(i)
            .and_then(|&u| char::from_u32(u as u32))
            .map(|c| c.to_ascii_lowercase())
    };
    match at(0) {
        Some('i') => true,
        // Not in "hielo" or "hiato", where it is a glide.
        Some('h') => at(1) == Some('i') && !matches!(at(2), Some('a' | 'e')),
        _ => false,
    }
}

fn starts_with_o(text: &[u16]) -> bool {
    let at = |i: usize| {
        text.get(i)
            .and_then(|&u| char::from_u32(u as u32))
            .map(|c| c.to_ascii_lowercase())
    };
    match at(0) {
        Some('o' | '8') => true,
        Some('h') => at(1) == Some('o'),
        // "once"
        Some('1') => at(1) == Some('1') && matches!(at(2), None | Some(' ')),
        _ => false,
    }
}

impl ListFormat {
    pub fn new(store: &mut Store, locale: &str, kind: Type, width: Width) -> ListFormat {
        let table = store.table(locale, Section::Lists);
        let letter = match kind {
            Type::Conjunction => "c",
            Type::Disjunction => "d",
            Type::Unit => "u",
        };
        let suffixes: &[&str] = match width {
            Width::Long => &[""],
            Width::Short => &["s", ""],
            Width::Narrow => &["n", "s", ""],
        };
        let keys = suffixes.iter().map(|s| format!("list.{letter}{s}"));
        let text = keys
            .into_iter()
            .find_map(|key| table.get(&key).map(str::to_owned));
        let text = text.unwrap_or_else(|| ["{0}, {1}"; 4].join("\x1f"));
        let mut patterns = text
            .split(crate::data::SEPARATOR)
            .map(crate::number::split_range);
        let mut next = || patterns.next().unwrap_or_default();
        let (start, middle, end, pair) = (next(), next(), next(), next());
        let special = match (locale.split('-').next(), pair[1].as_str()) {
            (Some("es"), " y ") => Special::SpanishAnd,
            (Some("es"), " o ") => Special::SpanishOr,
            (Some("he"), " ו") => Special::Hebrew,
            _ => Special::None,
        };
        ListFormat {
            start,
            middle,
            end,
            pair,
            special,
        }
    }

    /// The text between the last two elements.
    fn last_between(&self, between: &str, after: &[u16]) -> String {
        match self.special {
            Special::SpanishAnd if starts_with_i(after) => between.replace(" y ", " e "),
            Special::SpanishOr if starts_with_o(after) => between.replace(" o ", " u "),
            Special::Hebrew if !after.first().is_some_and(|u| (0x0590..0x0600).contains(u)) => {
                format!("{between}-")
            }
            _ => between.to_owned(),
        }
    }

    /// Joins elements given as UTF-16.
    pub fn format(&self, elements: &[Vec<u16>]) -> Vec<Piece> {
        let mut out = Vec::new();
        let mut before = String::new();
        let count = elements.len();
        for (i, element) in elements.iter().enumerate() {
            if i > 0 {
                let pattern = match i {
                    1 if count == 2 => &self.pair,
                    _ if i == count - 1 => &self.end,
                    1 => &self.start,
                    _ => &self.middle,
                };
                let between = match i == count - 1 {
                    true => self.last_between(&pattern[1], element),
                    false => pattern[1].clone(),
                };
                before.insert_str(0, &pattern[0]);
                match out.last_mut() {
                    Some(Piece::Literal(last)) => last.push_str(&between),
                    _ => out.push(Piece::Literal(between)),
                }
                out.push(Piece::Element(i));
                out.push(Piece::Literal(pattern[2].clone()));
            } else {
                out.push(Piece::Element(0));
            }
        }
        out.insert(0, Piece::Literal(before));
        out.retain(|p| !matches!(p, Piece::Literal(text) if text.is_empty()));
        out
    }

    /// Joins texts.
    pub fn join(&self, elements: &[&str]) -> Vec<Piece> {
        let units: Vec<Vec<u16>> = elements
            .iter()
            .map(|e| e.encode_utf16().collect())
            .collect();
        self.format(&units)
    }
}
