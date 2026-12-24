//! `Intl.Locale`, and the functions of `Intl` itself.

use super::options::Options;
use super::{define_class, intl_class, this};
use crate::Args;
use crate::object::{List, Object};
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_intl::data::{Section, Store};
use opon_intl::tag::{self, LanguageId, Tag};

/// A canonical locale identifier.
pub(super) struct LocaleData {
    pub tag: Tag,
}
intl_class!(LocaleData, "Locale", IntlLocalePrototype);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("maximize", 0, maximize),
        ("minimize", 0, minimize),
        ("toString", 0, to_string),
        ("getCalendars", 0, get_calendars),
        ("getCollations", 0, get_collations),
        ("getHourCycles", 0, get_hour_cycles),
        ("getNumberingSystems", 0, get_numbering_systems),
        ("getTimeZones", 0, get_time_zones),
        ("getTextInfo", 0, get_text_info),
        ("getWeekInfo", 0, get_week_info),
    ];
    let (_, proto) = define_class::<LocaleData>(rt, intl, 1, constructor, methods);
    rt.define_getter(proto, "baseName", base_name);
    rt.define_getter(proto, "language", language);
    rt.define_getter(proto, "script", script);
    rt.define_getter(proto, "region", region);
    rt.define_getter(proto, "variants", variants);
    rt.define_getter(proto, "numeric", numeric);
    for (i, (name, _)) in KEYWORDS.iter().enumerate() {
        let key = rt.key(name);
        rt.define_accessor(proto, key, Some(keyword), None, i as i32);
    }
}

/// Getters whose value is that of a keyword.
const KEYWORDS: [(&str, &str); 6] = [
    ("calendar", "ca"),
    ("caseFirst", "kf"),
    ("collation", "co"),
    ("firstDayOfWeek", "fw"),
    ("hourCycle", "hc"),
    ("numberingSystem", "nu"),
];

// --- Locales the engine knows ----------------------------------------------------------

/// The best available locale for one that may have extensions.
pub(super) fn supported(store: &mut Store, locale: &str) -> Option<String> {
    let tag = Tag::canonical(store, locale)?;
    tag::best_available(store, &tag.without_unicode_extension().to_string())
}

/// The default locale, from the same variables the C library uses.
pub(super) fn from_environment(store: &mut Store) -> String {
    let variables = ["LC_ALL", "LC_MESSAGES", "LANG"];
    let set = variables
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()));
    let name = set.unwrap_or_default();
    let name = name
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .replace('_', "-");
    let found = if name.is_empty() || name == "C" || name == "POSIX" {
        None
    } else {
        supported(store, &name)
    };
    found.unwrap_or_else(|| "en-US".to_owned())
}

pub(super) fn default_numbering_system(store: &mut Store, locale: &str) -> String {
    let table = store.table(locale, Section::Numbers);
    table.get("ns").unwrap_or("latn").to_owned()
}

/// The collations of a language besides the standard one.
pub(super) fn collations(language: &str) -> &'static [&'static str] {
    match language {
        "ar" => &["compat", "emoji", "eor"],
        "bn" | "es" | "fi" | "kn" | "sv" | "vi" => &["emoji", "eor", "trad"],
        "de" => &["emoji", "eor", "phonebk"],
        "ja" => &["emoji", "eor", "unihan"],
        "ko" => &["emoji", "eor", "searchjl", "unihan"],
        "ln" => &["emoji", "eor", "phonetic"],
        "si" => &["dict", "emoji", "eor"],
        "yue" | "zh" => &["emoji", "eor", "pinyin", "stroke", "unihan", "zhuyin"],
        _ => &["emoji", "eor"],
    }
}
/// The units `Intl.NumberFormat` must know.
pub(super) const UNITS: [&str; 45] = [
    "acre",
    "bit",
    "byte",
    "celsius",
    "centimeter",
    "day",
    "degree",
    "fahrenheit",
    "fluid-ounce",
    "foot",
    "gallon",
    "gigabit",
    "gigabyte",
    "gram",
    "hectare",
    "hour",
    "inch",
    "kilobit",
    "kilobyte",
    "kilogram",
    "kilometer",
    "liter",
    "megabit",
    "megabyte",
    "meter",
    "microsecond",
    "mile",
    "mile-scandinavian",
    "milliliter",
    "millimeter",
    "millisecond",
    "minute",
    "month",
    "nanosecond",
    "ounce",
    "percent",
    "petabyte",
    "pound",
    "second",
    "stone",
    "terabit",
    "terabyte",
    "week",
    "yard",
    "year",
];

// --- Functions of `Intl` ------------------------------------------------------------------

pub(super) fn get_canonical_locales(rt: &mut Runtime, args: &Args) -> Result {
    let locales = rt.canonical_locales(args.get(0))?;
    Ok(rt.intl_array(locales).into())
}

pub(super) fn supported_values_of(rt: &mut Runtime, args: &Args) -> Result {
    let key = rt.to_string(args.get(0))?.to_rust_string();
    let mut values: Vec<String> = match key.as_str() {
        "calendar" => {
            let all = opon_temporal::calendar::Calendar::all();
            all.map(|c| c.id().to_owned()).collect()
        }
        "collation" => {
            // Only those that some locale there is data for has.
            let languages = opon_intl::data::locales().filter(|l| !l.contains('-'));
            languages
                .flat_map(collations)
                .map(|&c| c.to_owned())
                .collect()
        }
        "currency" => {
            // Those with a name, current or not.
            let names = rt.intl.store.table("en", Section::Currencies);
            let codes = names.with_prefix("").into_iter().map(|(code, _)| code);
            codes
                .filter(|code| code.len() == 3)
                .map(str::to_owned)
                .collect()
        }
        "numberingSystem" => {
            let core = rt.intl.store.core();
            core.with_prefix("nu.")
                .map(|(name, _)| name.to_owned())
                .collect()
        }
        "timeZone" => rt
            .time_zones
            .available()
            .iter()
            .map(|z| z.to_string())
            .collect(),
        "unit" => UNITS.iter().map(|&u| u.to_owned()).collect(),
        _ => return rt.throw_range(&format!("Invalid key : {key}")),
    };
    values.sort();
    values.dedup();
    Ok(rt.intl_array(values).into())
}

// --- The constructor ----------------------------------------------------------------------

fn new_locale(rt: &mut Runtime, tag: Tag) -> Value {
    let proto = rt.intrinsic(crate::realm::Intrinsic::IntlLocalePrototype);
    rt.new_native(Some(proto), LocaleData { tag }).into()
}

/// Reads a subtag from the options and checks it.
fn subtag(
    rt: &mut Runtime,
    options: Options,
    name: &str,
    is_valid: fn(&str) -> bool,
) -> Result<Option<String>> {
    let text = rt.intl_text_option(options, name)?;
    if let Some(text) = &text
        && !is_valid(text)
    {
        return rt.throw_locale(text);
    }
    Ok(text)
}

fn are_variants(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let mut seen = Vec::new();
    lower.split('-').all(|v| {
        let is_new = !seen.contains(&v);
        seen.push(v);
        is_new && tag::is_variant(v)
    })
}

/// `UpdateLanguageId`
fn update_language(rt: &mut Runtime, id: &mut LanguageId, options: Options) -> Result<()> {
    if let Some(language) = subtag(rt, options, "language", tag::is_language)? {
        id.language = language.to_ascii_lowercase();
    }
    if let Some(script) = subtag(rt, options, "script", tag::is_script)? {
        id.script = Some(tag::title_case(&script));
    }
    if let Some(region) = subtag(rt, options, "region", tag::is_region)? {
        id.region = Some(region.to_ascii_uppercase());
    }
    if let Some(variants) = subtag(rt, options, "variants", are_variants)? {
        id.variants = variants
            .to_ascii_lowercase()
            .split('-')
            .map(str::to_owned)
            .collect();
    }
    Ok(())
}

/// `WeekdayToUValue`
fn weekday_value(text: String) -> String {
    const DAYS: [&str; 8] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    match text.as_bytes() {
        [digit @ b'0'..=b'7'] => DAYS[(digit - b'0') as usize].to_owned(),
        _ => text,
    }
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Intl.Locale")?;
    let proto = rt.intl_prototype::<LocaleData>(args.new_target)?;
    let value = args.get(0);
    if !value.is_string() && !value.is_object() {
        return rt
            .throw_type("First argument to Intl.Locale constructor can't be empty or missing");
    }
    let options = rt.coerce_intl_options_of(args.get(1), value)?;
    let (value, options) = (options.0, options.1);
    let mut tag = rt.canonical_tag(&value)?;
    update_language(rt, &mut tag.id, options)?;
    tag.id.canonicalize(&mut rt.intl.store);

    let calendar = rt.intl_type_option(options, "calendar")?;
    let collation = rt.intl_type_option(options, "collation")?;
    let first_day = rt
        .intl_text_option(options, "firstDayOfWeek")?
        .map(weekday_value);
    if let Some(day) = &first_day
        && !tag::is_type(day)
    {
        return rt.throw_range(&format!("Invalid firstDayOfWeek : {day}"));
    }
    let hours = rt.intl_choice(options, "hourCycle", &["h11", "h12", "h23", "h24"])?;
    let case_first = rt.intl_choice(options, "caseFirst", &["upper", "lower", "false"])?;
    let numeric = rt.intl_bool_option(options, "numeric")?;
    let system = rt.intl_type_option(options, "numberingSystem")?;
    let store = &mut rt.intl.store;
    for (key, value) in [
        ("ca", calendar),
        ("co", collation),
        ("fw", first_day),
        ("hc", hours.map(str::to_owned)),
        ("kf", case_first.map(str::to_owned)),
        ("kn", numeric.map(|n| n.to_string())),
        ("nu", system),
    ] {
        if let Some(value) = value {
            let value = tag::canonical_value(store, key, &value);
            tag.set_keyword(key, Some(&value));
        }
    }
    Ok(rt.new_native(Some(proto), LocaleData { tag }).into())
}

impl Runtime {
    /// The tag and the options of the constructor, converted in that order.
    fn coerce_intl_options_of(&mut self, options: Value, tag: Value) -> Result<(String, Options)> {
        let tag = match tag.as_object().and_then(|o| o.data::<LocaleData>()) {
            Some(locale) => locale.tag.to_string(),
            None => self.to_string(tag)?.to_rust_string(),
        };
        Ok((tag, self.coerce_intl_options(options)?))
    }
}

// --- Methods ----------------------------------------------------------------------------------

fn this_tag(rt: &mut Runtime, args: &Args, method: &str) -> Result<Tag> {
    Ok(this::<LocaleData>(rt, args, method)?.tag.clone())
}

fn maximize(rt: &mut Runtime, args: &Args) -> Result {
    let mut tag = this_tag(rt, args, "maximize")?;
    tag.id.maximize(&mut rt.intl.store);
    Ok(new_locale(rt, tag))
}
fn minimize(rt: &mut Runtime, args: &Args) -> Result {
    let mut tag = this_tag(rt, args, "minimize")?;
    tag.id.minimize(&mut rt.intl.store);
    Ok(new_locale(rt, tag))
}
fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let text = this_tag(rt, args, "toString")?.to_string();
    Ok(rt.string_value(&text))
}

fn text_or_undefined(rt: &mut Runtime, text: Option<&str>) -> Result {
    Ok(match text {
        Some(text) => rt.string_value(text),
        None => Value::UNDEFINED,
    })
}

fn base_name(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "baseName")?;
    Ok(rt.string_value(&tag.id.to_string()))
}
fn language(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "language")?;
    Ok(rt.string_value(&tag.id.language))
}
fn script(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "script")?;
    text_or_undefined(rt, tag.id.script.as_deref())
}
fn region(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "region")?;
    text_or_undefined(rt, tag.id.region.as_deref())
}
fn variants(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "variants")?;
    let text = tag.id.variants.join("-");
    text_or_undefined(rt, Some(text.as_str()).filter(|t| !t.is_empty()))
}
fn numeric(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "numeric")?;
    Ok((tag.keyword("kn") == Some("")).into())
}
fn keyword(rt: &mut Runtime, args: &Args) -> Result {
    let (name, key) = KEYWORDS[args.magic() as usize];
    let tag = this_tag(rt, args, name)?;
    text_or_undefined(rt, tag.keyword(key))
}

// --- Locale information -----------------------------------------------------------------------

/// The regions whose preferences count, the most important first.
fn regions(store: &mut Store, tag: &Tag) -> Vec<String> {
    let of_subdivision = |key: &str| {
        let value = tag.keyword(key)?;
        let len = if value.starts_with(|c: char| c.is_ascii_digit()) {
            3
        } else {
            2
        };
        Some(value.get(..len)?.to_ascii_uppercase())
    };
    let mut likely = LanguageId {
        region: None,
        ..tag.id.clone()
    };
    likely.maximize(store);
    let own = tag.id.region.clone();
    let mut all: Vec<String> = of_subdivision("rg").into_iter().collect();
    all.extend(own.or_else(|| of_subdivision("sd")).or(likely.region));
    all.push("001".to_owned());
    all
}

/// The first of some data for the regions of a locale.
pub(super) fn for_region(store: &mut Store, tag: &Tag, prefix: &str) -> Option<String> {
    let core = store.core();
    let regions = regions(store, tag);
    regions
        .iter()
        .find_map(|r| core.get(&format!("{prefix}.{r}")).map(str::to_owned))
}

/// The calendars used in a region.
pub(super) fn preferred_calendars(store: &mut Store, tag: &Tag) -> Vec<String> {
    let all = for_region(store, tag, "cp").unwrap_or_default();
    let known = all.split(' ').filter_map(|name| {
        let name = if name == "gregorian" { "gregory" } else { name };
        opon_temporal::calendar::Calendar::from_id(name.as_bytes())
    });
    let mut names: Vec<String> = known.map(|c| c.id().to_owned()).collect();
    if names.is_empty() {
        names.push("gregory".to_owned());
    }
    names
}

/// The hour cycle people use, as "h12".
pub(super) fn preferred_hours(store: &mut Store, tag: &Tag) -> Vec<&'static str> {
    let core = store.core();
    let found = regions(store, tag).iter().find_map(|region| {
        // What people do in a language only says something about a region it is
        // used in, not about the world.
        let own = (region != "001" || tag.id.region.as_deref() == Some("001"))
            .then(|| core.get(&format!("hc.{}-{region}", tag.id.language)));
        own.flatten()
            .or_else(|| core.get(&format!("hc.{region}")))
            .map(str::to_owned)
    });
    let found = found.unwrap_or_else(|| "H H".to_owned());
    let cycle = match found.as_bytes().first() {
        Some(b'h') => "h12",
        Some(b'K') => "h11",
        Some(b'k') => "h24",
        _ => "h23",
    };
    vec![cycle]
}

/// The hour cycle for `hour12: true`: people in Japan count from 0.
fn half_day_cycle(store: &mut Store, tag: &Tag) -> &'static str {
    let regions = regions(store, tag);
    let is_japan = tag.id.language == "ja" || regions.first().is_some_and(|r| r == "JP");
    if is_japan { "h11" } else { "h12" }
}

/// What is usual where a locale is used.
#[derive(Clone)]
pub struct Habits {
    pub calendar: String,
    pub hours: &'static str,
    /// The hour cycle for `hour12: true`.
    pub half_day: &'static str,
}

impl Runtime {
    /// `locale` may have extensions.
    pub(super) fn locale_habits(&mut self, locale: &str) -> Habits {
        let state = &mut self.intl;
        if let Some(habits) = state.habits.get(locale) {
            return habits.clone();
        }
        let tag = Tag::parse(locale).unwrap_or_default();
        let store = &mut state.store;
        let habits = Habits {
            calendar: preferred_calendars(store, &tag).swap_remove(0),
            hours: preferred_hours(store, &tag)[0],
            half_day: half_day_cycle(store, &tag),
        };
        state.habits.insert(locale.to_owned(), habits.clone());
        habits
    }
}

/// The value of a keyword alone, or a list.
fn list_or_keyword(rt: &mut Runtime, tag: &Tag, key: &str, list: Vec<String>) -> Result {
    let own = tag.keyword(key).map(|v| vec![v.to_owned()]);
    Ok(rt.intl_array(own.unwrap_or(list)).into())
}

fn get_calendars(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "getCalendars")?;
    let list = preferred_calendars(&mut rt.intl.store, &tag);
    list_or_keyword(rt, &tag, "ca", list)
}
fn get_collations(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "getCollations")?;
    let list = collations(&tag.id.language)
        .iter()
        .map(|&c| c.to_owned())
        .collect();
    list_or_keyword(rt, &tag, "co", list)
}
fn get_hour_cycles(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "getHourCycles")?;
    let list = preferred_hours(&mut rt.intl.store, &tag);
    list_or_keyword(
        rt,
        &tag,
        "hc",
        list.into_iter().map(str::to_owned).collect(),
    )
}
fn get_numbering_systems(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "getNumberingSystems")?;
    let store = &mut rt.intl.store;
    let best = tag::best_available(store, &tag.id.to_string());
    let data = best.and_then(|best| tag::data_locale(store, &best));
    let table = store.table(data.as_deref().unwrap_or("root"), Section::Numbers);
    let mut systems: Vec<String> = Vec::new();
    for name in ["ns", "ns.native"]
        .into_iter()
        .filter_map(|key| table.get(key))
    {
        if !name.is_empty() && !systems.iter().any(|s| s == name) {
            systems.push(name.to_owned());
        }
    }
    list_or_keyword(rt, &tag, "nu", systems)
}

fn get_time_zones(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "getTimeZones")?;
    let Some(region) = &tag.id.region else {
        return Ok(Value::UNDEFINED);
    };
    let zones = rt.intl.store.zones();
    let names = zones.get(&format!("c.{region}")).unwrap_or("");
    let mut names: Vec<String> = names
        .split(' ')
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    names.sort();
    Ok(rt.intl_array(names).into())
}

fn get_text_info(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "getTextInfo")?;
    let store = &mut rt.intl.store;
    let mut id = tag.id.clone();
    if id.script.is_none() {
        id.maximize(store);
    }
    let core = store.core();
    let has = |key: &str, script: &str| {
        core.get(key)
            .is_some_and(|l| l.split(' ').any(|s| s == script))
    };
    let direction = id.script.as_deref().and_then(|script| {
        if has("rtl", script) {
            Some("rtl")
        } else if has("ltr", script) {
            Some("ltr")
        } else {
            None
        }
    });
    let info = rt.new_object();
    let direction = text_or_undefined(rt, direction)?;
    rt.put_result(info, "direction", direction);
    Ok(info.into())
}

fn get_week_info(rt: &mut Runtime, args: &Args) -> Result {
    let tag = this_tag(rt, args, "getWeekInfo")?;
    let store = &mut rt.intl.store;
    let mut day = |key: &str| {
        let day = for_region(store, &tag, key).and_then(|d| d.parse::<i32>().ok());
        day.unwrap_or(7)
    };
    let (mut first, start, end) = (day("wf"), day("ws"), day("we"));
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    if let Some(i) = tag
        .keyword("fw")
        .and_then(|fw| DAYS.iter().position(|&d| d == fw))
    {
        first = i as i32 + 1;
    }
    let mut weekend = List::new(rt);
    for day in 1..=7 {
        let is_in = if start <= end {
            (start..=end).contains(&day)
        } else {
            day >= start || day <= end
        };
        if is_in {
            weekend.push(rt, Value::int(day));
        }
    }
    let info = rt.new_object();
    rt.put_result(info, "firstDay", Value::int(first));
    let weekend = weekend.into_array(rt);
    rt.put_result(info, "weekend", weekend.into());
    Ok(info.into())
}
