//! Names of languages, regions and so on.

use crate::data::{LocaleTable, SEPARATOR, Section, Store};
use crate::number::Width;
use crate::tag::LanguageId;

/// The names of a locale.
pub struct Names {
    table: LocaleTable,
    width: Width,
}

impl Names {
    pub fn new(store: &mut Store, locale: &str, width: Width) -> Names {
        Names {
            table: store.table(locale, Section::Names),
            width,
        }
    }

    fn get(&self, kind: &str, code: &str) -> Option<&str> {
        let short = || self.table.get(&format!("{kind}.{code}.s"));
        let special = if self.width == Width::Long {
            None
        } else {
            short()
        };
        special.or_else(|| self.table.get(&format!("{kind}.{code}")))
    }

    /// `code` is in canonical case.
    pub fn region(&self, code: &str) -> Option<&str> {
        self.get("r", code)
    }
    pub fn script(&self, code: &str) -> Option<&str> {
        self.get("s", code)
    }
    pub fn calendar(&self, code: &str) -> Option<&str> {
        self.table.get(&format!("c.{code}"))
    }

    /// The name of a canonical language identifier. With `dialect`, "British
    /// English" rather than "English (United Kingdom)". A language without a
    /// name is called by its code if `fallback` allows it.
    pub fn language(&self, id: &LanguageId, dialect: bool, fallback: bool) -> Option<String> {
        let (script, region) = (id.script.as_deref(), id.region.as_deref());
        let find = |script: Option<&str>, region: Option<&str>| {
            let mut key = id.language.clone();
            for part in [script, region].into_iter().flatten() {
                key.push('-');
                key.push_str(part);
            }
            self.get("l", &key)
        };
        let mut found = None;
        if dialect {
            // With both a script and a region, only a name for just that will
            // do: "Chinese (Traditional, Hong Kong)", as other engines have it.
            if script.is_some() || region.is_some() {
                found = find(script, region).map(|name| (name, script, region));
            }
        }
        let (name, named_script, named_region) = match found {
            Some(found) => found,
            None => {
                let code = fallback.then_some(id.language.as_str());
                (find(None, None).or(code)?, None, None)
            }
        };
        let mut rest: Vec<&str> = Vec::new();
        if let (Some(script), None) = (script, named_script) {
            rest.push(self.get("s", script).unwrap_or(script));
        }
        if let (Some(region), None) = (region, named_region) {
            rest.push(self.get("r", region).unwrap_or(region));
        }
        let upper: Vec<String> = id.variants.iter().map(|v| v.to_ascii_uppercase()).collect();
        for (variant, upper) in id.variants.iter().zip(&upper) {
            rest.push(
                self.get("v", upper)
                    .or_else(|| self.get("v", variant))
                    .unwrap_or(upper),
            );
        }
        if rest.is_empty() {
            return Some(name.to_owned());
        }
        let patterns = self.table.get("p").unwrap_or("{0} ({1})\x1f{0}, {1}");
        let (around, between) = patterns
            .split_once(SEPARATOR)
            .unwrap_or((patterns, "{0}, {1}"));
        // Parentheses in names would nest.
        let (open, close) = if around.contains('（') {
            ('（', '）')
        } else {
            ('(', ')')
        };
        let (inner_open, inner_close) = if open == '(' {
            ('[', ']')
        } else {
            ('［', '］')
        };
        let clean = |s: &str| {
            s.replace(open, &inner_open.to_string())
                .replace(close, &inner_close.to_string())
        };
        let mut parts = rest.into_iter().map(clean);
        let first = parts.next().unwrap_or_default();
        let rest = parts.fold(first, |all, part| {
            between.replace("{0}", &all).replace("{1}", &part)
        });
        Some(around.replace("{1}", &rest).replace("{0}", &clean(name)))
    }
}

/// The name of a currency.
pub fn currency(store: &mut Store, locale: &str, code: &str) -> Option<String> {
    let table = store.table(locale, Section::Currencies);
    table.part(code, 0).map(str::to_owned)
}

/// The name of a field of dates, by its ECMAScript name.
pub fn date_time_field(
    store: &mut Store,
    locale: &str,
    field: &str,
    width: Width,
) -> Option<String> {
    let table = store.table(locale, Section::Relative);
    let styles: &[char] = match width {
        Width::Long => &['l'],
        Width::Short => &['s', 'l'],
        Width::Narrow => &['n', 's', 'l'],
    };
    let found = styles
        .iter()
        .find_map(|style| table.get(&format!("f.{style}.{field}")));
    found.map(str::to_owned)
}
