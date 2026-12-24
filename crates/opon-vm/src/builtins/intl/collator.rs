//! `Intl.Collator`, and `localeCompare`.

use super::options::{Allowed, ExtensionKey, bound_function, supported_locales_of};
use super::{define_class, intl_class, this};
use crate::Args;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::string::{JsString, Text};
use crate::value::Value;
use opon_intl::collate::{Collator, Options, Sensitivity};
use std::cmp::Ordering;
use std::sync::Arc;

pub(super) type Key = Options;

struct CollatorData {
    locale: String,
    is_search: bool,
    /// "default" if none was chosen.
    collation: String,
    options: Options,
    collator: Arc<Collator>,
    /// The function that the getter `compare` returns, once it was used.
    bound: Value,
}
intl_class!(CollatorData, "Collator", IntlCollatorPrototype, bound);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] =
        &[("resolvedOptions", 0, resolved_options)];
    let (ctor, proto) = define_class::<CollatorData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
    rt.define_getter(proto, "compare", compare_getter);
}

const SENSITIVITIES: [(&str, Sensitivity); 4] = [
    ("base", Sensitivity::Base),
    ("accent", Sensitivity::Accent),
    ("case", Sensitivity::Case),
    ("variant", Sensitivity::Variant),
];

fn create(rt: &mut Runtime, locales: Value, options: Value) -> Result<CollatorData> {
    let requested = rt.canonical_locales(locales)?;
    let options = rt.coerce_intl_options(options)?;
    let is_search = rt.intl_choice(options, "usage", &["sort", "search"])? == Some("search");
    rt.locale_matcher(options)?;
    let collation = rt.intl_type_option(options, "collation")?;
    let numeric = rt.intl_bool_option(options, "numeric")?;
    let cases = ["upper", "lower", "false"];
    let case_first = rt.intl_choice(options, "caseFirst", &cases)?;
    let resolved = rt.resolve_locale(
        &requested,
        vec![
            ExtensionKey {
                key: "co",
                option: collation,
                values: if is_search {
                    Allowed::List(&[""])
                } else {
                    Allowed::Collations
                },
            },
            ExtensionKey {
                key: "kn",
                option: numeric.map(|n| n.to_string()),
                values: Allowed::List(&["false", "true"]),
            },
            ExtensionKey {
                key: "kf",
                option: case_first.map(str::to_owned),
                values: Allowed::CaseFirst,
            },
        ],
    );
    let sensitivity = rt.intl_choice(options, "sensitivity", &SENSITIVITIES.map(|s| s.0))?;
    let sensitivity = SENSITIVITIES.iter().find(|s| Some(s.0) == sensitivity);
    let ignore = rt.intl_bool_option(options, "ignorePunctuation")?;
    let [collation, numeric, case_first] = &resolved.values[..] else {
        unreachable!("one for each key")
    };
    let is_thai = resolved.data == "th" || resolved.data.starts_with("th-");
    let special = match (is_search, collation.as_str()) {
        // In German, a search for "ä" finds "ae" too. This is the one language
        // where that is another order that there is data for.
        (true, _) if resolved.data.starts_with("de") => "-u-co-phonebk".to_owned(),
        (true, _) => String::new(),
        (_, "") => String::new(),
        (_, name) => format!("-u-co-{name}"),
    };
    // The locale itself, as its script or region can matter.
    let plain = resolved.locale.split("-u-").next().unwrap_or_default();
    let options = Options {
        locale: format!("{plain}{special}"),
        sensitivity: sensitivity.map_or(Sensitivity::Variant, |s| s.1),
        ignore_punctuation: ignore.unwrap_or(is_thai),
        numeric: numeric == "true",
        case_first: cases
            .into_iter()
            .find(|c| c == case_first)
            .unwrap_or("false"),
    };
    let state = &mut rt.intl;
    let collator = match state.collators.get(&options) {
        Some(collator) => collator,
        None => state
            .collators
            .add(options.clone(), Collator::new(&options)),
    };
    Ok(CollatorData {
        collation: if collation.is_empty() {
            "default".to_owned()
        } else {
            collation.clone()
        },
        locale: resolved.locale,
        is_search,
        options,
        collator,
        bound: Value::UNDEFINED,
    })
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    let proto = rt.intl_prototype::<CollatorData>(args.new_target)?;
    let data = create(rt, args.get(0), args.get(1))?;
    Ok(rt.new_native(Some(proto), data).into())
}

fn compare_strings(collator: &Collator, a: JsString, b: JsString) -> Ordering {
    match (a.text(), b.text()) {
        (a, b) if a == b => Ordering::Equal,
        (Text::Latin1(a), Text::Latin1(b)) => collator.compare_latin1(a, b),
        (Text::Utf16(a), Text::Utf16(b)) => collator.compare_utf16(a, b),
        (a, b) => collator.compare_utf16(&a.to_vec(), &b.to_vec()),
    }
}

fn compare_getter(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = this::<CollatorData>(rt, args, "compare")?;
    let o = args.this.as_object().expect("checked");
    let f = bound_function(rt, data.bound, o, compare, 2);
    data.bound = f;
    Ok(f)
}

fn compare(rt: &mut Runtime, args: &Args) -> Result {
    let o = args.data(0).as_object().expect("the collator");
    let a = rt.to_string(args.get(0))?;
    let b = rt.to_string(args.get(1))?;
    let data = o.data::<CollatorData>().expect("the collator");
    Ok(Value::int(compare_strings(&data.collator, a, b) as i32))
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<CollatorData>(rt, args, "resolvedOptions")?;
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    rt.put_text(o, "usage", if data.is_search { "search" } else { "sort" });
    let sensitivity = SENSITIVITIES
        .iter()
        .find(|s| s.1 == data.options.sensitivity);
    rt.put_text(o, "sensitivity", sensitivity.map_or("", |s| s.0));
    rt.put_result(
        o,
        "ignorePunctuation",
        data.options.ignore_punctuation.into(),
    );
    rt.put_text(o, "collation", &data.collation);
    rt.put_result(o, "numeric", data.options.numeric.into());
    rt.put_text(o, "caseFirst", data.options.case_first);
    Ok(o.into())
}

/// `String.prototype.localeCompare` once both are strings.
pub(crate) fn locale_compare(rt: &mut Runtime, a: JsString, b: JsString, args: &Args) -> Result {
    let (locales, options) = (args.get(1), args.get(2));
    let plain = rt.plain_locale(locales, options);
    let known = plain
        .as_ref()
        .and_then(|locale| rt.intl.plain_collators.get(locale));
    let collator = match known {
        Some(collator) => collator.clone(),
        None => {
            let collator = create(rt, locales, options)?.collator;
            if let Some(plain) = plain {
                rt.intl.plain_collators.insert(plain, collator.clone());
            }
            collator
        }
    };
    Ok(Value::int(compare_strings(&collator, a, b) as i32))
}
