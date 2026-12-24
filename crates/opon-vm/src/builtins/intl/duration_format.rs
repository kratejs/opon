//! `Intl.DurationFormat`.

use super::number_format::{formatter, width, width_name};
use super::options::{Allowed, ExtensionKey, Options, supported_locales_of};
use super::{define_class, intl_class, this};
use crate::Args;
use crate::object::{List, Object};
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_intl::duration::{DurationFormat, Part, UNITS, UnitOptions, UnitStyle};
use opon_intl::number::Width;

struct DurationFormatData {
    locale: String,
    data: String,
    system: String,
    style: &'static str,
    format: DurationFormat,
}
intl_class!(
    DurationFormatData,
    "DurationFormat",
    IntlDurationFormatPrototype
);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("resolvedOptions", 0, resolved_options),
        ("format", 1, format),
        ("formatToParts", 1, format_to_parts),
    ];
    let (ctor, _) = define_class::<DurationFormatData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
}

/// `GetDurationUnitOptions` for unit `i`.
fn unit_options(
    rt: &mut Runtime,
    options: Options,
    i: usize,
    base: &'static str,
    previous: Option<UnitStyle>,
) -> Result<UnitOptions> {
    let name = format!("{}s", UNITS[i]);
    let is_time = (4..=6).contains(&i);
    let is_fraction = i > 6;
    let styles: &[&'static str] = match (is_time, is_fraction) {
        (true, _) => &["long", "short", "narrow", "numeric", "2-digit"],
        (_, true) => &["long", "short", "narrow", "numeric"],
        _ => &["long", "short", "narrow"],
    };
    let given = rt.intl_choice(options, &name, styles)?;
    let follows_number = matches!(
        previous,
        Some(UnitStyle::Numeric | UnitStyle::TwoDigit | UnitStyle::Fractional)
    );
    let mut always = true;
    let style = match given {
        Some(style) => style,
        None if base == "digital" => {
            always = is_time;
            if is_time || is_fraction {
                "numeric"
            } else {
                "short"
            }
        }
        None if follows_number => {
            always = matches!(i, 5 | 6);
            "numeric"
        }
        None => {
            always = false;
            base
        }
    };
    let mut style = match style {
        "numeric" if is_fraction => {
            always = false;
            UnitStyle::Fractional
        }
        "numeric" => UnitStyle::Numeric,
        "2-digit" => UnitStyle::TwoDigit,
        text => UnitStyle::Text(width(text)),
    };
    let display = rt.intl_choice(options, &format!("{name}Display"), &["auto", "always"])?;
    if let Some(display) = display {
        always = display == "always";
    }
    // `ValidateDurationUnitStyle`
    let is_valid = match (previous, style) {
        _ if always && style == UnitStyle::Fractional => false,
        (Some(UnitStyle::Fractional), style) => style == UnitStyle::Fractional,
        (Some(UnitStyle::Numeric | UnitStyle::TwoDigit), UnitStyle::Text(_)) => false,
        _ => true,
    };
    if !is_valid {
        return rt.throw_range(&format!("Invalid option : {name}"));
    }
    let after_clock = matches!(previous, Some(UnitStyle::Numeric | UnitStyle::TwoDigit));
    if matches!(i, 5 | 6) && after_clock {
        style = UnitStyle::TwoDigit;
    }
    Ok(UnitOptions { style, always })
}

/// The constructor without its `newTarget`.
fn create(rt: &mut Runtime, locales: Value, options: Value) -> Result<DurationFormatData> {
    let requested = rt.canonical_locales(locales)?;
    let options = rt.intl_options(options)?;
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
    let styles = ["long", "short", "narrow", "digital"];
    let style = rt
        .intl_choice(options, "style", &styles)?
        .unwrap_or("short");
    let none = UnitOptions {
        style: UnitStyle::Numeric,
        always: false,
    };
    let mut units = [none; 10];
    let mut previous = None;
    for (i, unit) in units.iter_mut().enumerate() {
        *unit = unit_options(rt, options, i, style, previous)?;
        if i >= 4 {
            previous = Some(unit.style);
        }
    }
    let digits = rt.intl_option(options, "fractionalDigits")?;
    let digits = rt
        .intl_number(digits, "fractionalDigits", 0..=9)?
        .map(|d| d as u8);
    let system = resolved.values.into_iter().next().unwrap_or_default();
    // Clocks are joined to other units like short texts.
    let width = if style == "digital" {
        Width::Short
    } else {
        width(style)
    };
    let store = &mut rt.intl.store;
    Ok(DurationFormatData {
        format: DurationFormat::new(store, &resolved.data, &system, width, units, digits),
        locale: resolved.locale,
        data: resolved.data,
        system,
        style,
    })
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Intl.DurationFormat")?;
    let proto = rt.intl_prototype::<DurationFormatData>(args.new_target)?;
    let data = create(rt, args.get(0), args.get(1))?;
    Ok(rt.new_native(Some(proto), data).into())
}

impl DurationFormatData {
    fn parts(&self, rt: &mut Runtime, fields: &[f64; 10]) -> Vec<Part> {
        let make = |options| formatter(rt, &self.data, &self.system, options);
        self.format.format(fields, make)
    }
    fn text(&self, rt: &mut Runtime, fields: &[f64; 10]) -> Value {
        let text: String = self.parts(rt, fields).into_iter().map(|p| p.text).collect();
        rt.string_value(&text)
    }
}

/// `ToDurationRecord`
fn to_duration(rt: &mut Runtime, value: Value) -> Result<opon_temporal::duration::Duration> {
    // Its keys are made with `Temporal`.
    rt.temporal_object();
    rt.to_duration(value)
}

fn format(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<DurationFormatData>(rt, args, "format")?;
    let duration = to_duration(rt, args.get(0))?;
    Ok(data.text(rt, &duration.fields))
}

fn format_to_parts(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<DurationFormatData>(rt, args, "formatToParts")?;
    let duration = to_duration(rt, args.get(0))?;
    let parts = data.parts(rt, &duration.fields);
    let mut list = List::new(rt);
    for part in parts {
        let o = rt.new_object();
        list.push(rt, o.into());
        rt.put_text(o, "type", part.kind.name());
        rt.put_text(o, "value", &part.text);
        if let Some(unit) = part.unit {
            rt.put_text(o, "unit", unit);
        }
    }
    Ok(list.into_array(rt).into())
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<DurationFormatData>(rt, args, "resolvedOptions")?;
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    rt.put_text(o, "numberingSystem", &data.system);
    rt.put_text(o, "style", data.style);
    for (name, unit) in UNITS.into_iter().zip(data.format.units) {
        let style = match unit.style {
            UnitStyle::Text(width) => width_name(width),
            UnitStyle::TwoDigit => "2-digit",
            UnitStyle::Numeric | UnitStyle::Fractional => "numeric",
        };
        rt.put_text(o, &format!("{name}s"), style);
        rt.put_text(
            o,
            &format!("{name}sDisplay"),
            if unit.always { "always" } else { "auto" },
        );
    }
    if let Some(digits) = data.format.fraction_digits {
        rt.put_result(o, "fractionalDigits", Value::int(digits as i32));
    }
    Ok(o.into())
}

/// `Temporal.Duration.prototype.toLocaleString`
pub(super) fn to_locale_string(rt: &mut Runtime, fields: &[f64; 10], args: &Args) -> Result {
    let data = create(rt, args.get(0), args.get(1))?;
    Ok(data.text(rt, fields))
}
