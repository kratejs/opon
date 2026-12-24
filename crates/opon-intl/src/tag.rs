//! Unicode BCP 47 locale identifiers: syntax, canonical form (UTS 35, annex
//! C), likely subtags, and which locale's data to use.

use crate::data::{self, Store, Table};
use std::fmt::{self, Display, Write};

/// Language, script, region and variants, in canonical case. The language is
/// "und" if there is none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanguageId {
    pub language: String,
    pub script: Option<String>,
    pub region: Option<String>,
    pub variants: Vec<String>,
}

/// A locale identifier. Extensions are in lower case and in canonical order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tag {
    pub id: LanguageId,
    pub attributes: Vec<String>,
    /// The keywords of the `u` extension. "true" is the empty string.
    pub keywords: Vec<(String, String)>,
    pub transform: Option<Transform>,
    /// Extensions with other singletons.
    pub others: Vec<(char, String)>,
    /// What follows `x-`.
    pub private: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transform {
    pub language: Option<LanguageId>,
    pub fields: Vec<(String, String)>,
}

// --- Syntax ----------------------------------------------------------------------------

fn all(s: &str, test: fn(&u8) -> bool) -> bool {
    s.bytes().all(|b| test(&b))
}
fn is_alnum(s: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    lengths.contains(&s.len()) && all(s, u8::is_ascii_alphanumeric)
}
pub fn is_language(s: &str) -> bool {
    matches!(s.len(), 2 | 3 | 5..=8) && all(s, u8::is_ascii_alphabetic)
}
pub fn is_script(s: &str) -> bool {
    s.len() == 4 && all(s, u8::is_ascii_alphabetic)
}
pub fn is_region(s: &str) -> bool {
    s.len() == 2 && all(s, u8::is_ascii_alphabetic) || s.len() == 3 && all(s, u8::is_ascii_digit)
}
pub fn is_variant(s: &str) -> bool {
    is_alnum(s, 5..=8) || is_alnum(s, 4..=4) && s.as_bytes()[0].is_ascii_digit()
}
/// Whether it can be the value of a keyword: `(3*8alphanum) *("-" (3*8alphanum))`.
pub fn is_type(s: &str) -> bool {
    s.split('-').all(|part| is_alnum(part, 3..=8))
}
fn is_key(s: &str) -> bool {
    is_alnum(s, 2..=2) && s.as_bytes()[1].is_ascii_alphabetic()
}
fn is_field_key(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1].is_ascii_digit()
}

pub fn title_case(s: &str) -> String {
    let mut s = s.to_ascii_lowercase();
    if let Some(first) = s.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    s
}

type Subtags<'a> = std::iter::Peekable<std::str::Split<'a, char>>;

/// Joins the subtags that pass a test.
fn take_while(subtags: &mut Subtags, test: impl Fn(&str) -> bool) -> String {
    let mut out = String::new();
    while let Some(s) = subtags.next_if(|s| test(s)) {
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&s.to_ascii_lowercase());
    }
    out
}

impl LanguageId {
    fn read(subtags: &mut Subtags) -> Option<LanguageId> {
        let language = subtags.next_if(|s| is_language(s))?.to_ascii_lowercase();
        let script = subtags.next_if(|s| is_script(s)).map(title_case);
        let region = subtags.next_if(|s| is_region(s));
        let mut variants = Vec::new();
        while let Some(s) = subtags.next_if(|s| is_variant(s)) {
            let s = s.to_ascii_lowercase();
            if variants.contains(&s) {
                return None;
            }
            variants.push(s);
        }
        Some(LanguageId {
            language,
            script,
            region: region.map(str::to_ascii_uppercase),
            variants,
        })
    }

    /// `unicode_language_id`, and nothing else.
    pub fn parse(text: &str) -> Option<LanguageId> {
        let mut subtags = text.split('-').peekable();
        let id = LanguageId::read(&mut subtags)?;
        subtags.next().is_none().then_some(id)
    }
}

impl Tag {
    /// `unicode_bcp47_locale_id` without repeated variants or singletons.
    /// Not canonical yet but for case.
    pub fn parse(text: &str) -> Option<Tag> {
        let mut subtags = text.split('-').peekable();
        let mut tag = Tag {
            id: LanguageId::read(&mut subtags)?,
            ..Tag::default()
        };
        let mut seen = String::new();
        while let Some(s) = subtags.next() {
            if !is_alnum(s, 1..=1) {
                return None;
            }
            let singleton = s.to_ascii_lowercase().chars().next()?;
            if singleton == 'x' {
                let rest = take_while(&mut subtags, |s| is_alnum(s, 1..=8));
                tag.private = Some(rest).filter(|s| !s.is_empty());
                return (tag.private.is_some() && subtags.next().is_none()).then_some(tag);
            }
            if seen.contains(singleton) {
                return None;
            }
            seen.push(singleton);
            match singleton {
                'u' => {
                    while let Some(s) = subtags.next_if(|s| is_alnum(s, 3..=8)) {
                        tag.attributes.push(s.to_ascii_lowercase());
                    }
                    while let Some(key) = subtags.next_if(|s| is_key(s)) {
                        let value = take_while(&mut subtags, |s| is_alnum(s, 3..=8));
                        tag.keywords.push((key.to_ascii_lowercase(), value));
                    }
                    if tag.attributes.is_empty() && tag.keywords.is_empty() {
                        return None;
                    }
                }
                't' => {
                    let mut t = Transform::default();
                    if subtags.peek().is_some_and(|s| is_language(s)) {
                        t.language = Some(LanguageId::read(&mut subtags)?);
                    }
                    while let Some(key) = subtags.next_if(|s| is_field_key(s)) {
                        let value = take_while(&mut subtags, |s| is_alnum(s, 3..=8));
                        if value.is_empty() {
                            return None;
                        }
                        t.fields.push((key.to_ascii_lowercase(), value));
                    }
                    if t.language.is_none() && t.fields.is_empty() {
                        return None;
                    }
                    tag.transform = Some(t);
                }
                _ => {
                    let value = take_while(&mut subtags, |s| is_alnum(s, 2..=8));
                    if value.is_empty() {
                        return None;
                    }
                    tag.others.push((singleton, value));
                }
            }
        }
        Some(tag)
    }

    pub fn keyword(&self, key: &str) -> Option<&str> {
        let found = self.keywords.iter().find(|(k, _)| k == key);
        found.map(|(_, value)| value.as_str())
    }

    /// Sets a keyword of a canonical tag, or removes it.
    pub fn set_keyword(&mut self, key: &str, value: Option<&str>) {
        let place = self.keywords.binary_search_by(|(k, _)| k.as_str().cmp(key));
        match (place, value) {
            (Ok(i), Some(value)) => self.keywords[i].1 = value.to_owned(),
            (Ok(i), None) => drop(self.keywords.remove(i)),
            (Err(i), Some(value)) => self.keywords.insert(i, (key.to_owned(), value.to_owned())),
            (Err(_), None) => {}
        }
    }

    /// The tag without its `u` extension.
    pub fn without_unicode_extension(&self) -> Tag {
        Tag {
            attributes: Vec::new(),
            keywords: Vec::new(),
            ..self.clone()
        }
    }
}

impl Display for LanguageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.language)?;
        let rest = self.script.iter().chain(&self.region).chain(&self.variants);
        rest.into_iter().try_for_each(|s| write!(f, "-{s}"))
    }
}

impl Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.id)?;
        let mut extensions = self.others.clone();
        if !self.attributes.is_empty() || !self.keywords.is_empty() {
            let mut text = self.attributes.join("-");
            for (key, value) in &self.keywords {
                for part in [key, value] {
                    if !part.is_empty() {
                        text.push_str(if text.is_empty() { "" } else { "-" });
                        text.push_str(part);
                    }
                }
            }
            extensions.push(('u', text));
        }
        if let Some(t) = &self.transform {
            let mut text = String::new();
            if let Some(language) = &t.language {
                write!(text, "{language}")?;
                text.make_ascii_lowercase();
            }
            for (key, value) in &t.fields {
                text.push_str(if text.is_empty() { "" } else { "-" });
                write!(text, "{key}-{value}")?;
            }
            extensions.push(('t', text));
        }
        extensions.sort();
        for (singleton, text) in &extensions {
            write!(f, "-{singleton}-{text}")?;
        }
        match &self.private {
            Some(text) => write!(f, "-x-{text}"),
            None => Ok(()),
        }
    }
}

// --- Canonical form ----------------------------------------------------------------------

/// Whether a rule for `rule` applies to `id`.
fn rule_matches(rule: &LanguageId, id: &LanguageId) -> bool {
    (rule.language == "und" || rule.language == id.language)
        && (rule.script.is_none() || rule.script == id.script)
        && (rule.region.is_none() || rule.region == id.region)
        && rule.variants.iter().all(|v| id.variants.contains(v))
}

fn replace(id: &mut LanguageId, rule: &LanguageId, by: LanguageId) {
    if by.language != "und" {
        id.language = by.language;
    }
    if rule.script.is_some() {
        id.script = None;
    }
    if rule.region.is_some() {
        id.region = None;
    }
    id.variants.retain(|v| !rule.variants.contains(v));
    id.script = id.script.take().or(by.script);
    id.region = id.region.take().or(by.region);
    for v in by.variants {
        if !id.variants.contains(&v) {
            id.variants.push(v);
        }
    }
}

/// Applies the first language alias that fits, those that say more first.
fn apply_language_alias(core: &Table, id: &mut LanguageId) -> bool {
    if id.region.is_some() || !id.variants.is_empty() {
        let mut rules: Vec<(LanguageId, &str)> = Vec::new();
        for language in [id.language.as_str(), "und"] {
            let prefix = format!("la.{language}-");
            let found = core.with_prefix(&prefix).filter_map(|(rest, by)| {
                let rule = LanguageId::parse(&format!("{language}-{rest}"))?;
                rule_matches(&rule, id).then_some((rule, by))
            });
            rules.extend(found);
        }
        rules.sort_by_key(|(rule, _)| std::cmp::Reverse(rule.variants.len()));
        if let Some((rule, by)) = rules.into_iter().next()
            && let Some(by) = LanguageId::parse(by)
        {
            replace(id, &rule, by);
            return true;
        }
    }
    let by = core.get(&format!("la.{}", id.language));
    let Some(by) = by.and_then(LanguageId::parse) else {
        return false;
    };
    let rule = LanguageId {
        language: id.language.clone(),
        ..LanguageId::default()
    };
    replace(id, &rule, by);
    true
}

impl LanguageId {
    pub fn canonicalize(&mut self, store: &mut Store) {
        let core = store.core();
        // Aliases do not form cycles, but nothing here should depend on it.
        for _ in 0..8 {
            if !apply_language_alias(&core, self) {
                break;
            }
        }
        if let Some(script) = &mut self.script
            && let Some(by) = core.get(&format!("sa.{script}"))
        {
            *script = by.to_owned();
        }
        if let Some(region) = &self.region
            && let Some(by) = core.get(&format!("ta.{region}"))
        {
            let mut choices = by.split(' ');
            let first = choices.clone().next().unwrap_or(region).to_owned();
            // One that became several: the likely one for the language.
            let by = if choices.clone().count() > 1 {
                let mut likely = LanguageId {
                    region: None,
                    ..self.clone()
                };
                likely.maximize(store);
                let likely = likely.region.unwrap_or_default();
                choices.find(|&c| c == likely).map_or(first, str::to_owned)
            } else {
                first
            };
            self.region = Some(by);
        }
        for variant in &mut self.variants {
            if let Some(by) = core
                .get(&format!("va.{variant}"))
                .filter(|by| is_variant(by))
            {
                *variant = by.to_ascii_lowercase();
            }
        }
        self.variants.sort();
        self.variants.dedup();
    }

    // --- Likely subtags ----------------------------------------------------------------

    /// "Add Likely Subtags". Returns whether there was an entry for it.
    pub fn maximize(&mut self, store: &mut Store) -> bool {
        if self.language != "und" && self.script.is_some() && self.region.is_some() {
            return true;
        }
        let likely = store.likely_subtags();
        let language = &self.language;
        let (script, region) = (self.script.as_deref(), self.region.as_deref());
        let find = |key: String| likely.get(&key).and_then(LanguageId::parse);
        let mut found = None;
        if let (Some(script), Some(region)) = (script, region) {
            found = find(format!("{language}-{script}-{region}"));
        }
        if let (None, Some(script)) = (&found, script) {
            found = find(format!("{language}-{script}"));
        }
        if let (None, Some(region)) = (&found, region) {
            found = find(format!("{language}-{region}"));
        }
        let found = found.or_else(|| find(language.clone()));
        let found = found.or_else(|| find(format!("und-{}", script?)));
        let Some(found) = found else { return false };
        if self.language == "und" {
            self.language = found.language;
        }
        self.script = self.script.take().or(found.script);
        self.region = self.region.take().or(found.region);
        true
    }

    /// "Remove Likely Subtags"
    pub fn minimize(&mut self, store: &mut Store) {
        let mut max = self.clone();
        if !max.maximize(store) {
            return;
        }
        let language = LanguageId {
            language: max.language.clone(),
            ..LanguageId::default()
        };
        let with_region = LanguageId {
            region: max.region.clone(),
            ..language.clone()
        };
        let with_script = LanguageId {
            script: max.script.clone(),
            ..language.clone()
        };
        for trial in [language, with_region, with_script] {
            let mut full = trial.clone();
            full.maximize(store);
            if (&full.language, &full.script, &full.region)
                == (&max.language, &max.script, &max.region)
            {
                self.language = trial.language;
                self.script = trial.script;
                self.region = trial.region;
                return;
            }
        }
        *self = max;
    }
}

/// The canonical form of a keyword's value: `true` is empty.
pub fn canonical_value(store: &mut Store, key: &str, value: &str) -> String {
    let mut value = value.to_ascii_lowercase();
    if value == "true" {
        return String::new();
    }
    match key {
        "rg" | "sd" => {
            if let Some(by) = store.core().get(&format!("da.{value}")) {
                let by = by.split(' ').next().unwrap_or_default();
                value = by.to_ascii_lowercase();
                if value.len() == 2 {
                    value.push_str("zzzz");
                }
            }
        }
        "tz" => {
            if let Some(by) = store.zones().get(&format!("p.{value}")) {
                value = by.to_owned();
            }
        }
        _ => {
            if let Some(by) = store.core().get(&format!("ua.{key}.{value}")) {
                value = by.to_owned();
            }
        }
    }
    if value == "true" {
        String::new()
    } else {
        value
    }
}

impl Tag {
    /// `CanonicalizeUnicodeLocaleId`
    pub fn canonicalize(&mut self, store: &mut Store) {
        self.id.canonicalize(store);
        self.attributes.sort();
        self.attributes.dedup();
        // Of a repeated key, the first counts; the sort is stable.
        self.keywords.sort_by(|a, b| a.0.cmp(&b.0));
        self.keywords.dedup_by(|b, a| a.0 == b.0);
        for (key, value) in &mut self.keywords {
            *value = canonical_value(store, key, value);
        }
        if let Some(t) = &mut self.transform {
            if let Some(language) = &mut t.language {
                language.canonicalize(store);
            }
            t.fields.sort_by(|a, b| a.0.cmp(&b.0));
            t.fields.dedup_by(|b, a| a.0 == b.0);
            for (key, value) in &mut t.fields {
                if let Some(by) = store.core().get(&format!("ta.{key}.{value}")) {
                    *value = by.to_owned();
                }
            }
        }
    }

    /// Parses and canonicalizes.
    pub fn canonical(store: &mut Store, text: &str) -> Option<Tag> {
        let mut tag = Tag::parse(text)?;
        tag.canonicalize(store);
        Some(tag)
    }
}

// --- Data ------------------------------------------------------------------------------------

/// The locale whose data `locale`, a canonical `language[-script][-region]`,
/// has, if it is an available one.
pub fn data_locale(store: &mut Store, locale: &str) -> Option<String> {
    if locale == "root" || locale == "und" {
        return None;
    }
    if data::has_locale(locale) {
        return Some(locale.to_owned());
    }
    // `en-US` has the data of `en`.
    let core = store.core();
    let is_default = |name: &str| {
        core.get("default")
            .is_some_and(|l| l.split(' ').any(|l| l == name))
    };
    let default_of = |name: &str| {
        let (parent, _) = name.rsplit_once('-')?;
        (is_default(name) && data::has_locale(parent)).then(|| parent.to_owned())
    };
    if let Some(parent) = default_of(locale) {
        return Some(parent);
    }
    // `zh-TW` has the data of `zh-Hant-TW`.
    let mut id = LanguageId::parse(locale)?;
    if id.script.is_some() || id.region.is_none() || !id.variants.is_empty() {
        return None;
    }
    id.maximize(store);
    let full = id.to_string();
    if data::has_locale(&full) {
        return Some(full);
    }
    default_of(&full)
}

/// `BestAvailableLocale`, for a tag without a `u` extension.
pub fn best_available(store: &mut Store, locale: &str) -> Option<String> {
    let mut candidate = locale;
    loop {
        if data_locale(store, candidate).is_some() {
            return Some(candidate.to_owned());
        }
        let (rest, _) = candidate.rsplit_once('-')?;
        // A singleton goes with what it introduces.
        candidate = match rest.rsplit_once('-') {
            Some((shorter, last)) if last.len() == 1 => shorter,
            _ => rest,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical(text: &str) -> String {
        let tag = Tag::canonical(&mut Store::new(), text);
        tag.unwrap_or_else(|| panic!("{text}")).to_string()
    }

    #[test]
    fn canonical_forms() {
        for (from, to) in [
            ("EN-latn-us", "en-Latn-US"),
            ("cmn-hans-cn", "zh-Hans-CN"),
            ("sh", "sr-Latn"),
            ("sh-Cyrl", "sr-Cyrl"),
            ("cnr-BA", "sr-BA"),
            ("art-lojban", "jbo"),
            ("zh-guoyu", "zh"),
            ("hy-arevmda", "hyw"),
            ("ja-Latn-hepburn-heploc", "ja-Latn-alalc97"),
            ("sl-rozaj-biske-1994", "sl-1994-biske-rozaj"),
            ("ru-SU", "ru-RU"),
            ("hy-SU", "hy-AM"),
            ("az-NT", "az-SA"),
            ("sgn-GR", "gss"),
            (
                "en-u-foo-bar-nu-thai-ca-buddhist-kk-true",
                "en-u-bar-foo-ca-buddhist-kk-nu-thai",
            ),
            ("und-u-kn-yes", "und-u-kn"),
            ("und-u-ca-islamicc", "und-u-ca-islamic-civil"),
            ("und-u-ca-ethiopic-amete-alem", "und-u-ca-ethioaa"),
            ("und-u-ks-primary", "und-u-ks-level1"),
            ("und-u-ms-imperial", "und-u-ms-uksystem"),
            ("und-u-rg-no23", "und-u-rg-no50"),
            ("und-u-sd-fi01", "und-u-sd-axzzzz"),
            ("und-u-tz-cnckg", "und-u-tz-cnsha"),
            ("en-t-iw-m0-names", "en-t-he-m0-prprname"),
            ("en-x-u-foo", "en-x-u-foo"),
            ("de-a-foo-U-CO-phonebk-0-bar", "de-0-bar-a-foo-u-co-phonebk"),
        ] {
            assert_eq!(canonical(from), to, "{from}");
        }
    }

    #[test]
    fn invalid_tags() {
        for text in [
            "",
            "i",
            "x",
            "u",
            "419",
            "hans-cmn-cn",
            "cmn-hans-cn-u-u",
            "de-gregory-gregory",
            "de_DE",
            "de-u",
            "de-u-ca-",
            "si-x",
            "x-foo",
            "it-IT-Latn",
            "en-t",
            "en-t-m0",
            "en-a",
            " en",
            "en-ß",
            "en-t-en-foo",
            "de-1996-1996",
        ] {
            assert!(Tag::parse(text).is_none(), "{text}");
        }
    }

    #[test]
    fn likely_subtags() {
        let mut store = Store::new();
        for (from, max, min) in [
            ("en", "en-Latn-US", "en"),
            ("zh-Hant", "zh-Hant-TW", "zh-TW"),
            ("und-Thai", "th-Thai-TH", "th"),
            ("und-150", "en-Latn-150", "en-150"),
            ("und-Cyrl-RO", "bg-Cyrl-RO", "bg-RO"),
            ("aae-Latn-IT", "aae-Latn-IT", "aae"),
            ("und", "en-Latn-US", "en"),
        ] {
            let mut id = LanguageId::parse(from).unwrap();
            id.maximize(&mut store);
            assert_eq!(id.to_string(), max, "{from}");
            id.minimize(&mut store);
            assert_eq!(id.to_string(), min, "{from}");
        }
    }

    #[test]
    fn locale_lookup() {
        let mut store = Store::new();
        for (from, best, data) in [
            ("en-US", "en-US", "en"),
            ("de-DE-1996", "de-DE", "de"),
            ("zh-TW", "zh-TW", "zh-Hant"),
            ("zh-Hant-TW", "zh-Hant-TW", "zh-Hant"),
            ("sr-RS", "sr-RS", "sr-Cyrl"),
            ("en-Thai", "en", "en"),
            ("nb-NO", "nb-NO", "nb"),
        ] {
            let found = best_available(&mut store, from).unwrap();
            assert_eq!(found, best);
            let found = data_locale(&mut store, &found).unwrap();
            assert!(found == data, "{from}: {found}");
        }
        assert_eq!(best_available(&mut store, "zxx"), None);
    }
}
