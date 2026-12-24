//! `Intl.PluralRules`.

use super::number_format::{
    NOTATIONS, digit_options, formatter, notation, put_digit_options, put_notation,
    put_rounding_options, to_decimal, to_range,
};
use super::options::Found;
use super::{define_class, intl_class, this};
use crate::Args;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use opon_intl::number::{NumberFormat, Options};
use opon_intl::plural::Rules;
use opon_intl::tag::Tag;
use std::sync::Arc;

struct PluralRulesData {
    locale: String,
    is_ordinal: bool,
    options: Options,
    format: Arc<NumberFormat>,
    rules: Arc<Rules>,
}
intl_class!(PluralRulesData, "PluralRules", IntlPluralRulesPrototype);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("resolvedOptions", 0, resolved_options),
        ("select", 1, select),
        ("selectRange", 2, select_range),
    ];
    let (ctor, _) = define_class::<PluralRulesData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
}

/// The best locale there is, or a language of which only the plural rules are
/// known.
fn find_locale(rt: &mut Runtime, locale: &str) -> Option<Found> {
    if let Some(found) = rt.find_locale(locale) {
        return Some(found);
    }
    let tag = Tag::parse(locale)?;
    let key = format!("pc.{}", tag.id.language);
    let has_rules = rt.intl.store.core().get(&key).is_some();
    has_rules.then(|| Found::of_language(&tag))
}

fn supported_locales_of(rt: &mut Runtime, args: &Args) -> Result {
    let mut locales = rt.canonical_locales(args.get(0))?;
    let options = rt.coerce_intl_options(args.get(1))?;
    rt.locale_matcher(options)?;
    locales.retain(|locale| find_locale(rt, locale).is_some());
    Ok(rt.intl_array(locales).into())
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Intl.PluralRules")?;
    let proto = rt.intl_prototype::<PluralRulesData>(args.new_target)?;
    let requested = rt.canonical_locales(args.get(0))?;
    let options = rt.coerce_intl_options(args.get(1))?;
    rt.locale_matcher(options)?;
    let found = requested.iter().find_map(|locale| find_locale(rt, locale));
    let resolved = rt.resolve_found(found, Vec::new());
    let kind = rt.intl_choice(options, "type", &["cardinal", "ordinal"])?;
    let name = rt
        .intl_choice(options, "notation", &NOTATIONS)?
        .unwrap_or("standard");
    let display = rt.intl_choice(options, "compactDisplay", &["short", "long"])?;
    let digits = digit_options(rt, options, 0, 3, name == "compact")?;
    let options = Options {
        notation: notation(name, display == Some("long")),
        digits,
        ..Options::default()
    };
    let is_ordinal = kind == Some("ordinal");
    // Languages without other data have the rules under their own name.
    let rules_of = if resolved.data == "root" {
        &resolved.locale
    } else {
        &resolved.data
    };
    let data = PluralRulesData {
        is_ordinal,
        format: formatter(rt, &resolved.data, "latn", options.clone()),
        rules: rt.intl.store.plural_rules(rules_of, is_ordinal),
        locale: resolved.locale,
        options,
    };
    Ok(rt.new_native(Some(proto), data).into())
}

fn select(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<PluralRulesData>(rt, args, "select")?;
    let n = to_decimal(rt, args.get(0))?;
    let category = data.format.select(&data.rules, &n);
    Ok(rt.string_value(category.name()))
}

fn select_range(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<PluralRulesData>(rt, args, "selectRange")?;
    let (start, end) = to_range(rt, args)?;
    let start_category = data.format.select(&data.rules, &start);
    let end_category = data.format.select(&data.rules, &end);
    let is_same = data.format.format(&start).text == data.format.format(&end).text;
    let category = match is_same {
        true => start_category,
        false => data.rules.select_range(start_category, end_category),
    };
    Ok(rt.string_value(category.name()))
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<PluralRulesData>(rt, args, "resolvedOptions")?;
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    rt.put_text(
        o,
        "type",
        if data.is_ordinal {
            "ordinal"
        } else {
            "cardinal"
        },
    );
    put_notation(rt, o, data.options.notation);
    put_digit_options(rt, o, &data.options.digits);
    let categories: Vec<_> = data.rules.categories().map(|c| c.name()).collect();
    let categories = rt.intl_array(categories);
    rt.put_result(o, "pluralCategories", categories.into());
    put_rounding_options(rt, o, &data.options.digits);
    Ok(o.into())
}
