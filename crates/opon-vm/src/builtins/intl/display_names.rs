//! `Intl.DisplayNames`.

use super::number_format::{width, width_name};
use super::options::supported_locales_of;
use super::{define_class, intl_class, this};
use crate::Args;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_intl::names::{Names, currency, date_time_field};
use opon_intl::number::Width;
use opon_intl::tag::{self, LanguageId};

struct DisplayNamesData {
    locale: String,
    /// The locale with the data.
    data: String,
    width: Width,
    /// One of `TYPES`.
    kind: &'static str,
    /// Whether to return the code if there is no name.
    fallback: bool,
    dialect: bool,
    names: Names,
}
intl_class!(DisplayNamesData, "DisplayNames", IntlDisplayNamesPrototype);

const TYPES: [&str; 6] = [
    "language",
    "region",
    "script",
    "currency",
    "calendar",
    "dateTimeField",
];
const FIELDS: [&str; 12] = [
    "era",
    "year",
    "quarter",
    "month",
    "weekOfYear",
    "weekday",
    "day",
    "dayPeriod",
    "hour",
    "minute",
    "second",
    "timeZoneName",
];

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] =
        &[("resolvedOptions", 0, resolved_options), ("of", 1, of)];
    let (ctor, _) = define_class::<DisplayNamesData>(rt, intl, 2, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Intl.DisplayNames")?;
    let proto = rt.intl_prototype::<DisplayNamesData>(args.new_target)?;
    let requested = rt.canonical_locales(args.get(0))?;
    if args.get(1).is_undefined() {
        return rt.throw_type("Cannot convert undefined or null to object");
    }
    let options = rt.intl_options(args.get(1))?;
    rt.locale_matcher(options)?;
    let resolved = rt.resolve_locale(&requested, Vec::new());
    let style = rt.intl_choice(options, "style", &["narrow", "short", "long"])?;
    let width = width(style.unwrap_or("long"));
    let Some(kind) = rt.intl_choice(options, "type", &TYPES)? else {
        return rt.throw_type("Required option \"type\" must not be undefined");
    };
    let fallback = rt.intl_choice(options, "fallback", &["code", "none"])? != Some("none");
    let displays = ["dialect", "standard"];
    let dialect = rt.intl_choice(options, "languageDisplay", &displays)? != Some("standard");
    let data = DisplayNamesData {
        locale: resolved.locale,
        width,
        kind,
        fallback,
        dialect,
        names: Names::new(&mut rt.intl.store, &resolved.data, width),
        data: resolved.data,
    };
    Ok(rt.new_native(Some(proto), data).into())
}

fn of(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<DisplayNamesData>(rt, args, "of")?;
    let given = rt.to_string(args.get(0))?.to_rust_string();
    let names = &data.names;
    // `CanonicalCodeForDisplayNames`, and the name.
    let found = match data.kind {
        "language" => LanguageId::parse(&given).map(|mut id| {
            id.canonicalize(&mut rt.intl.store);
            (
                id.to_string(),
                names.language(&id, data.dialect, data.fallback),
            )
        }),
        "region" => tag::is_region(&given).then(|| {
            let code = given.to_ascii_uppercase();
            let name = names.region(&code).map(str::to_owned);
            (code, name)
        }),
        "script" => tag::is_script(&given).then(|| {
            let code = tag::title_case(&given);
            let name = names.script(&code).map(str::to_owned);
            (code, name)
        }),
        "calendar" => tag::is_type(&given).then(|| {
            let code = given.to_ascii_lowercase();
            let canonical = tag::canonical_value(&mut rt.intl.store, "ca", &code);
            let name = names.calendar(&canonical).map(str::to_owned);
            (code, name)
        }),
        "dateTimeField" => FIELDS.contains(&given.as_str()).then(|| {
            let name = date_time_field(&mut rt.intl.store, &data.data, &given, data.width);
            (given.clone(), name)
        }),
        _ => (given.len() == 3 && given.bytes().all(|b| b.is_ascii_alphabetic())).then(|| {
            let code = given.to_ascii_uppercase();
            // Always the name, as in V8, although a short style could ask for the
            // symbol.
            let name = currency(&mut rt.intl.store, &data.data, &code);
            (code, name)
        }),
    };
    let Some((code, name)) = found else {
        return rt.throw_range("Invalid argument to Intl.DisplayNames.prototype.of");
    };
    Ok(match name {
        Some(name) => rt.string_value(&name),
        None if data.fallback => rt.string_value(&code),
        None => Value::UNDEFINED,
    })
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<DisplayNamesData>(rt, args, "resolvedOptions")?;
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    rt.put_text(o, "style", width_name(data.width));
    rt.put_text(o, "type", data.kind);
    rt.put_text(o, "fallback", if data.fallback { "code" } else { "none" });
    if data.kind == "language" {
        rt.put_text(
            o,
            "languageDisplay",
            if data.dialect { "dialect" } else { "standard" },
        );
    }
    Ok(o.into())
}
