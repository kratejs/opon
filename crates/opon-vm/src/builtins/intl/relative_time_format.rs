//! `Intl.RelativeTimeFormat`.

use super::number_format::{width, width_name};
use super::options::{Allowed, ExtensionKey, supported_locales_of};
use super::{define_class, intl_class, this};
use crate::Args;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use opon_intl::number::Width;
use opon_intl::relative::{RelativeTimeFormat, UNITS};

struct RelativeTimeFormatData {
    locale: String,
    width: Width,
    auto: bool,
    system: String,
    format: RelativeTimeFormat,
}
intl_class!(
    RelativeTimeFormatData,
    "RelativeTimeFormat",
    IntlRelativeTimeFormatPrototype
);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("resolvedOptions", 0, resolved_options),
        ("format", 2, format),
        ("formatToParts", 2, format_to_parts),
    ];
    let (ctor, _) = define_class::<RelativeTimeFormatData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Intl.RelativeTimeFormat")?;
    let proto = rt.intl_prototype::<RelativeTimeFormatData>(args.new_target)?;
    let requested = rt.canonical_locales(args.get(0))?;
    let options = rt.coerce_intl_options(args.get(1))?;
    rt.locale_matcher(options)?;
    let system = rt.intl_type_option(options, "numberingSystem")?;
    let resolved = rt.resolve_locale(
        &requested,
        vec![ExtensionKey {
            key: "nu",
            option: system,
            values: Allowed::Systems,
        }],
    );
    let style = rt.intl_choice(options, "style", &["long", "short", "narrow"])?;
    let width = width(style.unwrap_or("long"));
    let auto = rt.intl_choice(options, "numeric", &["always", "auto"])? == Some("auto");
    let system = resolved.values.into_iter().next().unwrap_or_default();
    let store = &mut rt.intl.store;
    let data = RelativeTimeFormatData {
        format: RelativeTimeFormat::new(store, &resolved.data, &system, width, auto),
        locale: resolved.locale,
        width,
        auto,
        system,
    };
    Ok(rt.new_native(Some(proto), data).into())
}

/// The value and unit of the arguments.
fn arguments(rt: &mut Runtime, args: &Args) -> Result<(f64, &'static str)> {
    let value = rt.to_number(args.get(0))?;
    let unit = rt.to_string(args.get(1))?.to_rust_string();
    let singular = unit.strip_suffix('s').unwrap_or(&unit);
    let Some(unit) = UNITS.iter().find(|&&u| u == singular) else {
        return rt.throw_range(&format!("Invalid unit argument for format() '{unit}'"));
    };
    if !value.is_finite() {
        return rt.throw_range("Invalid time value: it must be finite");
    }
    Ok((value, unit))
}

fn format(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<RelativeTimeFormatData>(rt, args, "format")?;
    let (value, unit) = arguments(rt, args)?;
    let text = data.format.format(value, unit).text;
    Ok(rt.string_value(&text))
}

fn format_to_parts(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<RelativeTimeFormatData>(rt, args, "formatToParts")?;
    let (value, unit) = arguments(rt, args)?;
    let text = data.format.format(value, unit);
    Ok(rt.intl_parts(&text, false, Some(("unit", unit))).into())
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<RelativeTimeFormatData>(rt, args, "resolvedOptions")?;
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    rt.put_text(o, "style", width_name(data.width));
    rt.put_text(o, "numeric", if data.auto { "auto" } else { "always" });
    rt.put_text(o, "numberingSystem", &data.system);
    Ok(o.into())
}
