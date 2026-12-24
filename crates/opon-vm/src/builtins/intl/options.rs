//! Locale arguments and options bags.

use super::locale::LocaleData;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_intl::data::Store;
use opon_intl::tag::{self, Tag};
use opon_temporal::calendar::Calendar;

/// An options bag, if there is one.
pub(super) type Options = Option<Object>;

/// What `ResolveLocale` finds.
pub(super) struct Resolved {
    /// With the extension keywords that had an effect.
    pub locale: String,
    /// The locale that has the data.
    pub data: String,
    /// For each relevant key, its value.
    pub values: Vec<String>,
}

/// A key of the Unicode extension that matters to a constructor.
pub(super) struct ExtensionKey<'a> {
    pub key: &'static str,
    /// The value of the option of the same meaning. An empty one overrides
    /// the locale's.
    pub option: Option<String>,
    pub values: Allowed<'a>,
}

/// The values a key can have, and which it has by default.
pub(super) enum Allowed<'a> {
    /// The first is the default.
    List(&'a [&'static str]),
    /// Those of `Calendar`, and the default.
    Calendars(String),
    /// Numbering systems. The default is that of the locale.
    Systems,
    /// The collations of the language. By default there is none.
    Collations,
    /// "false", "lower" or "upper". The default is that of the language.
    CaseFirst,
}
impl Allowed<'_> {
    fn default(&self, store: &mut Store, data: &str) -> String {
        match self {
            Allowed::List(all) => all.first().copied().unwrap_or_default().to_owned(),
            Allowed::Calendars(default) => default.clone(),
            Allowed::Systems => super::locale::default_numbering_system(store, data),
            Allowed::Collations => String::new(),
            Allowed::CaseFirst => match data.split('-').next() {
                Some("da" | "mt") => "upper".to_owned(),
                _ => "false".to_owned(),
            },
        }
    }
    fn contains(&self, store: &mut Store, data: &str, value: &str) -> bool {
        match self {
            Allowed::List(all) => all.contains(&value),
            Allowed::Calendars(_) => {
                Calendar::from_id(value.as_bytes()).is_some_and(|c| c.id() == value)
            }
            Allowed::Systems => opon_intl::number::is_numbering_system(store, value),
            Allowed::Collations => {
                let language = data.split('-').next().unwrap_or_default();
                super::locale::collations(language).contains(&value)
            }
            Allowed::CaseFirst => matches!(value, "false" | "lower" | "upper"),
        }
    }
}

/// A requested locale with the best there is for it.
#[derive(Clone)]
pub struct Found {
    /// The requested tag, with the language, script and region of the best.
    tag: Tag,
    data: String,
}
impl Found {
    /// For plural rules, which there are for more languages than have other
    /// data.
    pub fn of_language(tag: &Tag) -> Found {
        let mut found = Found {
            tag: Tag::default(),
            data: "root".to_owned(),
        };
        found.tag.id.language = tag.id.language.clone();
        found
    }
}

impl Runtime {
    /// `GetOptionsObject`
    pub(super) fn intl_options(&mut self, value: Value) -> Result<Options> {
        match value.as_object() {
            Some(o) => Ok(Some(o)),
            None if value.is_undefined() => Ok(None),
            None => self.throw_type("Incorrect options information provided"),
        }
    }

    /// `CoerceOptionsToObject`
    pub(super) fn coerce_intl_options(&mut self, value: Value) -> Result<Options> {
        if value.is_undefined() {
            return Ok(None);
        }
        Ok(Some(self.to_object(value)?))
    }

    pub(super) fn intl_option(&mut self, options: Options, name: &str) -> Result {
        match options {
            Some(o) => {
                let key = self.key(name);
                self.get(o, key)
            }
            None => Ok(Value::UNDEFINED),
        }
    }

    #[cold]
    pub(super) fn throw_intl_option<T>(&mut self, name: &str, value: &str) -> Result<T> {
        self.throw_range(&format!(
            "Value {value} out of range for Intl options property {name}"
        ))
    }

    /// `GetOption` for a string that may be anything.
    pub(super) fn intl_text_option(
        &mut self,
        options: Options,
        name: &str,
    ) -> Result<Option<String>> {
        let value = self.intl_option(options, name)?;
        if value.is_undefined() {
            return Ok(None);
        }
        Ok(Some(self.to_string(value)?.to_rust_string()))
    }

    /// `GetOption` for one of some strings.
    pub(super) fn intl_choice(
        &mut self,
        options: Options,
        name: &str,
        choices: &[&'static str],
    ) -> Result<Option<&'static str>> {
        let Some(text) = self.intl_text_option(options, name)? else {
            return Ok(None);
        };
        match choices.iter().find(|&&c| c == text) {
            Some(choice) => Ok(Some(choice)),
            None => self.throw_intl_option(name, &text),
        }
    }

    pub(super) fn intl_bool_option(
        &mut self,
        options: Options,
        name: &str,
    ) -> Result<Option<bool>> {
        let value = self.intl_option(options, name)?;
        Ok((!value.is_undefined()).then(|| crate::convert::to_boolean(value)))
    }

    /// `DefaultNumberOption`
    pub(super) fn intl_number(
        &mut self,
        value: Value,
        name: &str,
        range: std::ops::RangeInclusive<u32>,
    ) -> Result<Option<u32>> {
        if value.is_undefined() {
            return Ok(None);
        }
        let n = self.to_number(value)?;
        if !(n >= *range.start() as f64 && n <= *range.end() as f64) {
            return self.throw_range(&format!("{name} value is out of range."));
        }
        Ok(Some(n.floor() as u32))
    }

    /// An option whose value goes into a Unicode extension.
    pub(super) fn intl_type_option(
        &mut self,
        options: Options,
        name: &str,
    ) -> Result<Option<String>> {
        let text = self.intl_text_option(options, name)?;
        if let Some(text) = &text
            && !tag::is_type(text)
        {
            return self.throw_range(&format!("Invalid {name} : {text}"));
        }
        Ok(text)
    }

    #[cold]
    pub(super) fn throw_locale<T>(&mut self, text: &str) -> Result<T> {
        self.throw_range(&format!("Incorrect locale information provided: {text}"))
    }

    pub(super) fn canonical_tag(&mut self, text: &str) -> Result<Tag> {
        match Tag::canonical(&mut self.intl.store, text) {
            Some(tag) => Ok(tag),
            None => self.throw_locale(text),
        }
    }

    /// `CanonicalizeLocaleList`
    pub(super) fn canonical_locales(&mut self, locales: Value) -> Result<Vec<String>> {
        if locales.is_undefined() {
            return Ok(Vec::new());
        }
        if locales.is_string() {
            return Ok(vec![self.canonical_locale(locales)?]);
        }
        if let Some(locale) = locales.as_object().and_then(|o| o.data::<LocaleData>()) {
            return Ok(vec![locale.tag.to_string()]);
        }
        let o = self.to_object(locales)?;
        let length = self.length_of(o)?;
        let mut seen: Vec<String> = Vec::new();
        for i in 0..length {
            let key = self.index_key(i);
            if !self.has_property(o, key)? {
                continue;
            }
            let value = self.get(o, key)?;
            if !value.is_string() && !value.is_object() {
                return self.throw_type("Incorrect locale information provided");
            }
            let locale = self.canonical_locale(value)?;
            if !seen.contains(&locale) {
                seen.push(locale);
            }
        }
        Ok(seen)
    }

    /// One locale: a string, a `Locale` or what becomes a string.
    fn canonical_locale(&mut self, value: Value) -> Result<String> {
        if let Some(locale) = value.as_object().and_then(|o| o.data::<LocaleData>()) {
            return Ok(locale.tag.to_string());
        }
        let text = self.to_string(value)?.to_rust_string();
        if let Some(known) = self.intl.canonical.get(&text) {
            return Ok(known.clone());
        }
        let canonical = self.canonical_tag(&text)?.to_string();
        self.intl.canonical.insert(text, canonical.clone());
        Ok(canonical)
    }

    /// Reads the option `localeMatcher`, which makes no difference.
    pub(super) fn locale_matcher(&mut self, options: Options) -> Result<()> {
        self.intl_choice(options, "localeMatcher", &["lookup", "best fit"])?;
        Ok(())
    }

    /// `ResolveLocale`
    pub(super) fn resolve_locale(
        &mut self,
        requested: &[String],
        keys: Vec<ExtensionKey>,
    ) -> Resolved {
        let found = requested.iter().find_map(|locale| self.find_locale(locale));
        self.resolve_found(found, keys)
    }

    /// The rest of `ResolveLocale`, once the best locale is known.
    pub(super) fn resolve_found(
        &mut self,
        found: Option<Found>,
        keys: Vec<ExtensionKey>,
    ) -> Resolved {
        let Found { tag, data } = found.unwrap_or_else(|| {
            let default = self.default_locale();
            let tag = Tag::parse(&default).unwrap_or_default();
            let data = tag::data_locale(&mut self.intl.store, &tag.id.to_string());
            Found {
                tag,
                data: data.unwrap_or_else(|| "root".to_owned()),
            }
        });
        let store = &mut self.intl.store;
        let mut result = Tag {
            id: tag.id.clone(),
            ..Tag::default()
        };
        let mut values = Vec::new();
        for ExtensionKey {
            key,
            option,
            values: allowed,
        } in keys
        {
            let mut value = allowed.default(store, &data);
            let mut keyword = None;
            if let Some(requested) = tag.keyword(key) {
                let full = if requested.is_empty() {
                    "true"
                } else {
                    requested
                };
                if allowed.contains(store, &data, full) {
                    value = full.to_owned();
                    keyword = Some(requested);
                }
            }
            if let Some(option) = option {
                // An empty one asks for "", which is what no value stands for.
                let is_none = option.is_empty();
                let option = tag::canonical_value(store, key, &option);
                let option = if option.is_empty() && !is_none {
                    "true".to_owned()
                } else {
                    option
                };
                if option != value && allowed.contains(store, &data, &option) {
                    value = option;
                    keyword = None;
                }
            }
            if keyword.is_some() {
                result.set_keyword(key, keyword);
            }
            values.push(value);
        }
        Resolved {
            locale: result.to_string(),
            data,
            values,
        }
    }

    /// The best available locale for a requested one.
    pub(super) fn find_locale(&mut self, locale: &str) -> Option<Found> {
        let state = &mut self.intl;
        if let Some(found) = state.found.get(locale) {
            return found.clone();
        }
        let store = &mut state.store;
        let mut find = || {
            let mut tag = Tag::parse(locale)?;
            let plain = tag.without_unicode_extension().to_string();
            let best = tag::best_available(store, &plain)?;
            tag.id = tag::LanguageId::parse(&best)?;
            let data = tag::data_locale(store, &best)?;
            Some(Found { tag, data })
        };
        let found = find();
        state.found.insert(locale.to_owned(), found.clone());
        found
    }
}

/// `supportedLocalesOf`, the same for all constructors.
pub(super) fn supported_locales_of(rt: &mut Runtime, args: &crate::Args) -> Result {
    let requested = rt.canonical_locales(args.get(0))?;
    let options = rt.coerce_intl_options(args.get(1))?;
    rt.locale_matcher(options)?;
    let store = &mut rt.intl.store;
    let supported: Vec<_> = requested
        .iter()
        .filter(|locale| super::locale::supported(store, locale).is_some())
        .collect();
    Ok(rt.intl_array(supported).into())
}

/// A function that remembers an object, for the `format` getters: each object
/// has one, made at the first use. `slot` is where it is kept.
pub(super) fn bound_function(
    rt: &mut Runtime,
    slot: Value,
    object: Object,
    f: crate::function::NativeFn,
    length: u32,
) -> Value {
    if slot.is_object() {
        return slot;
    }
    rt.new_native_closure(f, length, [object.into(), Value::UNDEFINED])
        .into()
}
