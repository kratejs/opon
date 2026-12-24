//! Locale data, made from CLDR by `tools/generate.py`.
//!
//! A container is a list of named blocks. A block is LZMA-compressed text; one
//! named `de.n` has the numbers section of every locale whose language is `de`:
//!
//! ```text
//! \x02de-AT\n
//! key\tvalue\n      sorted by key
//! ```
//!
//! A locale only has the entries in which it differs from its parent. Blocks
//! other than those of English are compressed with the English block of their
//! section as a dictionary, so that comes with them.

use crate::lzma;
use std::collections::HashMap;
use std::sync::Arc;

/// Separates the parts of a value.
pub const SEPARATOR: char = '\x1f';
/// The value of a key that the parent has and the locale does not.
const ABSENT: &str = "\x7f";

static CORE: &[u8] = include_bytes!("../data/core.bin");
#[cfg(not(feature = "full-locales"))]
static LOCALES: &[u8] = include_bytes!("../data/locales.bin");
#[cfg(feature = "full-locales")]
static LOCALES: &[u8] = include_bytes!("../data/locales-full.bin");
#[cfg(not(feature = "full-locales"))]
static LOCALE_NAMES: &str = include_str!("../data/locales.txt");
#[cfg(feature = "full-locales")]
static LOCALE_NAMES: &str = include_str!("../data/locales-full.txt");

/// The kinds of locale data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Numbers,
    Currencies,
    Units,
    /// List patterns and the direction of text.
    Lists,
    Relative,
    /// Names and patterns of the Gregorian calendar.
    Gregorian,
    /// Those of the other calendars, where they differ.
    Calendars,
    Zones,
    /// Display names.
    Names,
}

impl Section {
    fn letter(self) -> &'static str {
        match self {
            Section::Numbers => "n",
            Section::Currencies => "c",
            Section::Units => "u",
            Section::Lists => "l",
            Section::Relative => "r",
            Section::Gregorian => "d",
            Section::Calendars => "k",
            Section::Zones => "z",
            Section::Names => "o",
        }
    }
}

/// The compressed bytes of a block and its full size.
fn find_block(container: &'static [u8], name: &str) -> Option<(&'static [u8], usize)> {
    let word = |at: usize| {
        let bytes = container[at..at + 4].try_into().expect("four bytes");
        u32::from_le_bytes(bytes) as usize
    };
    let (count, body) = (word(0), word(4));
    let mut at = 8;
    for _ in 0..count {
        let len = container[at] as usize;
        let numbers = at + 1 + len;
        if &container[at + 1..numbers] == name.as_bytes() {
            let start = body + word(numbers);
            return Some((
                &container[start..start + word(numbers + 4)],
                word(numbers + 8),
            ));
        }
        at = numbers + 12;
    }
    None
}

fn unpack(container: &'static [u8], name: &str, preset: &str) -> Option<Arc<str>> {
    let (data, size) = find_block(container, name)?;
    let text = lzma::decode(data, preset.as_bytes(), size);
    Some(String::from_utf8(text).expect("data is UTF-8").into())
}

/// Where in sorted lines of `key\tvalue` the first is whose key is not less
/// than `key`.
fn lower_bound(text: &str, key: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut low, mut high) = (0, bytes.len());
    while low < high {
        let start = memrchr(&bytes[low..(low + high) / 2]).map_or(low, |i| low + i + 1);
        let line = &bytes[start..];
        let end = line.iter().position(|&b| b == b'\n').unwrap_or(line.len());
        let tab = line.iter().position(|&b| b == b'\t').unwrap_or(end);
        if line[..tab] < *key.as_bytes() {
            low = start + end + 1;
        } else {
            high = start;
        }
    }
    low
}

/// The value of `key`.
fn lookup<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let line = text[lower_bound(text, key)..].strip_prefix(key)?;
    let value = line.strip_prefix('\t')?;
    Some(value.split_once('\n').map_or(value, |(value, _)| value))
}

/// The entries whose key starts with `prefix`, without it.
fn with_prefix<'a, 'p>(
    text: &'a str,
    prefix: &'p str,
) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a, 'p> {
    entries(&text[lower_bound(text, prefix)..])
        .map_while(move |(key, value)| Some((key.strip_prefix(prefix)?, value)))
}

/// The last line feed.
fn memrchr(bytes: &[u8]) -> Option<usize> {
    bytes.iter().rposition(|&b| b == b'\n')
}

fn entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| line.split_once('\t'))
}

/// A sorted table that does not depend on the locale.
#[derive(Clone)]
pub struct Table(Arc<str>);
impl Table {
    pub fn get(&self, key: &str) -> Option<&str> {
        lookup(&self.0, key)
    }
    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        entries(&self.0)
    }
    /// The entries whose key starts with `prefix`, without it.
    pub fn with_prefix<'a, 'p>(
        &'a self,
        prefix: &'p str,
    ) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a, 'p> {
        with_prefix(&self.0, prefix)
    }
}

/// One section for one locale, with what it inherits.
#[derive(Clone)]
pub struct LocaleTable {
    /// The locale first, then its ancestors.
    chain: Arc<[(Arc<str>, std::ops::Range<usize>)]>,
}
impl LocaleTable {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.get_or_absent(key).flatten()
    }
    /// `Some(None)` if the data says that there is no such value, so that
    /// there is no need to look elsewhere.
    pub fn get_or_absent(&self, key: &str) -> Option<Option<&str>> {
        let mut found = self
            .chain
            .iter()
            .map(|(text, range)| lookup(&text[range.clone()], key));
        let value = found.find_map(|value| value)?;
        Some(Some(value).filter(|&value| value != ABSENT))
    }
    /// The parts of a value.
    pub fn parts(&self, key: &str) -> Option<std::str::Split<'_, char>> {
        Some(self.get(key)?.split(SEPARATOR))
    }
    /// The non-empty part `i` of a value.
    pub fn part(&self, key: &str, i: usize) -> Option<&str> {
        self.parts(key)?.nth(i).filter(|s| !s.is_empty())
    }
    /// The entries whose key starts with `prefix`, without it. The nearest
    /// locale's come first; keys are not repeated.
    pub fn with_prefix(&self, prefix: &str) -> Vec<(&str, &str)> {
        let mut seen = std::collections::HashSet::new();
        let mut found = Vec::new();
        for (text, range) in &*self.chain {
            for (key, value) in with_prefix(&text[range.clone()], prefix) {
                if seen.insert(key) && value != ABSENT {
                    found.push((key, value));
                }
            }
        }
        found
    }
}

/// Unpacks data on demand and keeps it.
#[derive(Default)]
pub struct Store {
    blocks: HashMap<String, Option<Arc<str>>>,
    core: HashMap<&'static str, Table>,
    /// The tables used last, by locale.
    tables: Vec<(String, Section, LocaleTable)>,
    plurals: Vec<(String, bool, Arc<crate::plural::Rules>)>,
}

impl Store {
    pub fn new() -> Store {
        Store::default()
    }

    fn core_table(&mut self, name: &'static str) -> Table {
        let table = self
            .core
            .entry(name)
            .or_insert_with(|| Table(unpack(CORE, name, "").expect("a known block")));
        table.clone()
    }
    /// Aliases, plural rules, week data and the like.
    pub fn core(&mut self) -> Table {
        self.core_table("core")
    }
    pub fn likely_subtags(&mut self) -> Table {
        self.core_table("likely")
    }
    /// Time zones by metazone and region.
    pub fn zones(&mut self) -> Table {
        self.core_table("zones")
    }

    fn block(&mut self, language: &str, section: Section) -> Option<Arc<str>> {
        let name = format!("{language}.{}", section.letter());
        if let Some(block) = self.blocks.get(&name) {
            return block.clone();
        }
        let preset = match language {
            "en" => None,
            _ => self.block("en", section),
        };
        let block = unpack(LOCALES, &name, preset.as_deref().unwrap_or(""));
        self.blocks.insert(name, block.clone());
        block
    }

    /// The locale that `locale`, which has data, inherits from.
    pub fn parent(&mut self, locale: &str) -> String {
        let core = self.core();
        let mut exceptions = core.get("parents").unwrap_or("").split(' ');
        while let (Some(name), Some(parent)) = (exceptions.next(), exceptions.next()) {
            if name == locale {
                return parent.to_owned();
            }
        }
        match locale.rsplit_once('-') {
            Some((parent, _)) => parent.to_owned(),
            None => "root".to_owned(),
        }
    }

    /// A section for a locale with data, or for "root".
    pub fn table(&mut self, locale: &str, section: Section) -> LocaleTable {
        let known = self
            .tables
            .iter()
            .find(|(l, s, _)| l == locale && *s == section);
        if let Some((_, _, table)) = known {
            return table.clone();
        }
        let table = self.find_table(locale, section);
        // Programs use few locales; this only keeps one that goes through all
        // of them from collecting everything.
        if self.tables.len() >= 64 {
            self.tables.clear();
        }
        self.tables
            .push((locale.to_owned(), section, table.clone()));
        table
    }

    /// The plural rules of a locale, cardinal or ordinal.
    pub fn plural_rules(&mut self, locale: &str, ordinal: bool) -> Arc<crate::plural::Rules> {
        let known = self
            .plurals
            .iter()
            .find(|(l, o, _)| l == locale && *o == ordinal);
        if let Some((_, _, rules)) = known {
            return rules.clone();
        }
        let rules = Arc::new(crate::plural::Rules::new(self, locale, ordinal));
        if self.plurals.len() >= 64 {
            self.plurals.clear();
        }
        self.plurals
            .push((locale.to_owned(), ordinal, rules.clone()));
        rules
    }

    fn find_table(&mut self, locale: &str, section: Section) -> LocaleTable {
        let mut chain = Vec::new();
        let mut name = locale.to_owned();
        loop {
            let language = name.split('-').next().unwrap_or_default();
            if let Some(text) = self.block(language, section) {
                let header = format!("\x02{name}\n");
                if let Some(start) = text.find(&header) {
                    let start = start + header.len();
                    let end = text[start..].find('\x02').map_or(text.len(), |i| start + i);
                    chain.push((text, start..end));
                }
            }
            if name == "root" {
                return LocaleTable {
                    chain: chain.into(),
                };
            }
            name = self.parent(&name);
        }
    }
}

/// The locales there is data for, sorted.
pub fn locales() -> impl Iterator<Item = &'static str> {
    LOCALE_NAMES.lines()
}

pub fn has_locale(name: &str) -> bool {
    lookup_line(LOCALE_NAMES, name)
}

/// Whether one of the sorted lines is `line`.
fn lookup_line(text: &str, line: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut low, mut high) = (0, bytes.len());
    while low < high {
        let start = memrchr(&bytes[low..(low + high) / 2]).map_or(low, |i| low + i + 1);
        let end = start + bytes[start..].iter().position(|&b| b == b'\n').unwrap_or(0);
        match bytes[start..end].cmp(line.as_bytes()) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => low = end + 1,
            std::cmp::Ordering::Greater => high = start,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_block_unpacks_sorted() {
        let mut store = Store::new();
        for section in [
            Section::Numbers,
            Section::Currencies,
            Section::Units,
            Section::Lists,
            Section::Relative,
            Section::Gregorian,
            Section::Calendars,
            Section::Zones,
            Section::Names,
        ] {
            for locale in locales() {
                let table = store.table(locale, section);
                for (text, range) in &table.chain[..1] {
                    let keys: Vec<_> = entries(&text[range.clone()]).map(|(k, _)| k).collect();
                    assert!(keys.is_sorted(), "{locale} {section:?}");
                    for key in keys.iter().step_by(37) {
                        assert!(
                            lookup(&text[range.clone()], key).is_some(),
                            "{locale} {key}"
                        );
                    }
                }
            }
        }
        for table in [store.core(), store.likely_subtags(), store.zones()] {
            assert!(table.entries().map(|(k, _)| k).is_sorted());
        }
    }

    #[test]
    fn values_are_inherited() {
        let mut store = Store::new();
        let mut get =
            |locale, section, key: &str| store.table(locale, section).get(key).map(str::to_owned);
        let first = |v: Option<String>| v.map(|v| v.split(SEPARATOR).next().unwrap().to_owned());
        assert_eq!(
            first(get("de", Section::Gregorian, "M.fw")).as_deref(),
            Some("Januar")
        );
        assert_eq!(
            first(get("de-AT", Section::Gregorian, "M.fw")).as_deref(),
            Some("Jänner")
        );
        assert_eq!(
            get("de-CH", Section::Gregorian, "E.fw"),
            get("de", Section::Gregorian, "E.fw")
        );
        assert_eq!(
            first(get("fr", Section::Currencies, "EUR")).as_deref(),
            Some("euro")
        );
        assert_eq!(
            first(get("ja", Section::Lists, "list.c")).as_deref(),
            Some("{0}、{1}")
        );
        assert_eq!(
            first(get("en-GB", Section::Gregorian, "df")).as_deref(),
            Some("EEEE, d MMMM y")
        );
        assert!(
            has_locale("zh-Hant-HK") && !has_locale("xx") && has_locale("zu") && has_locale("af")
        );
    }
}
