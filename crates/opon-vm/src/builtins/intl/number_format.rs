//! `Intl.NumberFormat`.

use super::options::{Allowed, ExtensionKey, Options, bound_function, supported_locales_of};
use super::{define_class, intl_class};
use crate::Args;
use crate::bigint;
use crate::cell::Kind;
use crate::convert::Hint;
use crate::object::{Data, Object};
use crate::runtime::{Result, Runtime};
use crate::string::JsString;
use crate::value::Value;
use opon_intl::decimal::{self, Decimal, Digits, Priority, RoundingMode};
use opon_intl::number::{
    CurrencyDisplay, Grouping, Notation, NumberFormat, Options as Format, SignDisplay, Style,
    Width, currency_digits,
};
use std::sync::Arc;

/// Data locale, numbering system and options.
pub(super) type Key = (String, String, Format);

pub(super) struct NumberFormatData {
    pub locale: String,
    pub system: String,
    pub options: Format,
    pub format: Arc<NumberFormat>,
    /// The function that the getter `format` returns, once it was used.
    pub bound: Value,
}
intl_class!(
    NumberFormatData,
    "NumberFormat",
    IntlNumberFormatPrototype,
    bound
);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("resolvedOptions", 0, resolved_options),
        ("formatToParts", 1, format_to_parts),
        ("formatRange", 2, format_range),
        ("formatRangeToParts", 2, format_range_to_parts),
    ];
    let (ctor, proto) = define_class::<NumberFormatData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
    rt.define_getter(proto, "format", format_getter);
    rt.keep_intl_constructor(ctor, proto);
}

// --- Digit options, which other formatters have too -----------------------------------------

const ROUNDING_MODES: [(&str, RoundingMode); 9] = [
    ("ceil", RoundingMode::Ceil),
    ("floor", RoundingMode::Floor),
    ("expand", RoundingMode::Expand),
    ("trunc", RoundingMode::Trunc),
    ("halfCeil", RoundingMode::HalfCeil),
    ("halfFloor", RoundingMode::HalfFloor),
    ("halfExpand", RoundingMode::HalfExpand),
    ("halfTrunc", RoundingMode::HalfTrunc),
    ("halfEven", RoundingMode::HalfEven),
];
const INCREMENTS: [u32; 15] = [
    1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
];

/// `SetNumberFormatDigitOptions`
pub(super) fn digit_options(
    rt: &mut Runtime,
    options: Options,
    default_min: u32,
    default_max: u32,
    is_compact: bool,
) -> Result<Digits> {
    let min_integer = rt.intl_option(options, "minimumIntegerDigits")?;
    let min_integer = rt
        .intl_number(min_integer, "minimumIntegerDigits", 1..=21)?
        .unwrap_or(1);
    let min_fraction = rt.intl_option(options, "minimumFractionDigits")?;
    let max_fraction = rt.intl_option(options, "maximumFractionDigits")?;
    let min_significant = rt.intl_option(options, "minimumSignificantDigits")?;
    let max_significant = rt.intl_option(options, "maximumSignificantDigits")?;
    let increment = rt.intl_option(options, "roundingIncrement")?;
    let increment = rt
        .intl_number(increment, "roundingIncrement", 1..=5000)?
        .unwrap_or(1);
    if !INCREMENTS.contains(&increment) {
        return rt.throw_range("roundingIncrement value is out of range.");
    }
    let mode = rt.intl_choice(options, "roundingMode", &ROUNDING_MODES.map(|m| m.0))?;
    let mode = ROUNDING_MODES.iter().find(|m| Some(m.0) == mode);
    let mode = mode.map_or(RoundingMode::HalfExpand, |m| m.1);
    let priorities = ["auto", "morePrecision", "lessPrecision"];
    let priority = rt
        .intl_choice(options, "roundingPriority", &priorities)?
        .unwrap_or("auto");
    let zeros = rt.intl_choice(options, "trailingZeroDisplay", &["auto", "stripIfInteger"])?;

    let default_max = if increment != 1 {
        default_min
    } else {
        default_max
    };
    let mut digits = Digits {
        min_integer: min_integer as usize,
        increment,
        mode,
        strip_if_integer: zeros == Some("stripIfInteger"),
        ..Digits::default()
    };
    let has_significant = !min_significant.is_undefined() || !max_significant.is_undefined();
    let has_fraction = !min_fraction.is_undefined() || !max_fraction.is_undefined();
    let mut need_significant = true;
    let mut need_fraction = true;
    if priority == "auto" {
        need_significant = has_significant;
        if need_significant || !has_fraction && is_compact {
            need_fraction = false;
        }
    }
    if need_significant && has_significant {
        let min = rt
            .intl_number(min_significant, "minimumSignificantDigits", 1..=21)?
            .unwrap_or(1);
        let max = rt.intl_number(max_significant, "maximumSignificantDigits", min..=21)?;
        digits.min_significant = min as usize;
        digits.max_significant = max.unwrap_or(21) as usize;
    }
    if need_fraction {
        let (mut min, mut max) = (default_min, default_max);
        if has_fraction {
            let own_min = rt.intl_number(min_fraction, "minimumFractionDigits", 0..=100)?;
            let own_max = rt.intl_number(max_fraction, "maximumFractionDigits", 0..=100)?;
            (min, max) = match (own_min, own_max) {
                (None, max) => (default_min.min(max.unwrap_or(0)), max.unwrap_or(0)),
                (Some(min), None) => (min, default_max.max(min)),
                (Some(min), Some(max)) if min > max => {
                    return rt.throw_range("maximumFractionDigits value is out of range.");
                }
                (Some(min), Some(max)) => (min, max),
            };
        }
        digits.min_fraction = min as usize;
        digits.max_fraction = max as usize;
    }
    digits.priority = if !need_significant && !need_fraction {
        digits.min_fraction = 0;
        digits.max_fraction = 0;
        digits.min_significant = 1;
        digits.max_significant = 2;
        Priority::MorePrecision
    } else {
        match priority {
            "morePrecision" => Priority::MorePrecision,
            "lessPrecision" => Priority::LessPrecision,
            _ if has_significant => Priority::Significant,
            _ => Priority::Fraction,
        }
    };
    if increment != 1 {
        if digits.priority != Priority::Fraction {
            return rt.throw_type("roundingIncrement value is invalid.");
        }
        if digits.min_fraction != digits.max_fraction {
            return rt.throw_range("roundingIncrement value is out of range.");
        }
    }
    Ok(digits)
}

/// The part of `resolvedOptions` for `minimumIntegerDigits` and the like.
pub(super) fn put_digit_options(rt: &mut Runtime, o: Object, digits: &Digits) {
    let mut put = |name: &str, n: usize| rt.put_result(o, name, Value::int(n as i32));
    put("minimumIntegerDigits", digits.min_integer);
    if digits.priority != Priority::Significant {
        put("minimumFractionDigits", digits.min_fraction);
        put("maximumFractionDigits", digits.max_fraction);
    }
    if digits.priority != Priority::Fraction {
        put("minimumSignificantDigits", digits.min_significant);
        put("maximumSignificantDigits", digits.max_significant);
    }
}
pub(super) fn put_rounding_options(rt: &mut Runtime, o: Object, digits: &Digits) {
    rt.put_result(o, "roundingIncrement", Value::int(digits.increment as i32));
    let mode = ROUNDING_MODES.iter().find(|m| m.1 == digits.mode);
    rt.put_text(o, "roundingMode", mode.map_or("", |m| m.0));
    let priority = match digits.priority {
        Priority::MorePrecision => "morePrecision",
        Priority::LessPrecision => "lessPrecision",
        _ => "auto",
    };
    rt.put_text(o, "roundingPriority", priority);
    let zeros = if digits.strip_if_integer {
        "stripIfInteger"
    } else {
        "auto"
    };
    rt.put_text(o, "trailingZeroDisplay", zeros);
}

pub(super) const NOTATIONS: [&str; 4] = ["standard", "scientific", "engineering", "compact"];

/// Combines the options `notation` and `compactDisplay`.
pub(super) fn notation(name: &str, is_long: bool) -> Notation {
    match name {
        "scientific" => Notation::Scientific,
        "engineering" => Notation::Engineering,
        "compact" if is_long => Notation::CompactLong,
        "compact" => Notation::CompactShort,
        _ => Notation::Standard,
    }
}
pub(super) fn put_notation(rt: &mut Runtime, o: Object, notation: Notation) {
    let (name, display) = match notation {
        Notation::Standard => ("standard", None),
        Notation::Scientific => ("scientific", None),
        Notation::Engineering => ("engineering", None),
        Notation::CompactShort => ("compact", Some("short")),
        Notation::CompactLong => ("compact", Some("long")),
    };
    rt.put_text(o, "notation", name);
    if let Some(display) = display {
        rt.put_text(o, "compactDisplay", display);
    }
}

pub(super) fn width(name: &str) -> Width {
    match name {
        "long" => Width::Long,
        "narrow" => Width::Narrow,
        _ => Width::Short,
    }
}
pub(super) fn width_name(width: Width) -> &'static str {
    match width {
        Width::Long => "long",
        Width::Short => "short",
        Width::Narrow => "narrow",
    }
}

// --- The constructor --------------------------------------------------------------------------

/// `IsWellFormedUnitIdentifier`
fn is_unit(name: &str) -> bool {
    let is_simple = |name: &str| super::locale::UNITS.contains(&name);
    is_simple(name)
        || name
            .split_once("-per-")
            .is_some_and(|(top, bottom)| is_simple(top) && is_simple(bottom))
}

/// `SetNumberFormatUnitOptions`
fn style_option(rt: &mut Runtime, options: Options) -> Result<Style> {
    let styles = ["decimal", "percent", "currency", "unit"];
    let style = rt
        .intl_choice(options, "style", &styles)?
        .unwrap_or("decimal");
    let currency = rt.intl_text_option(options, "currency")?;
    match &currency {
        Some(code) if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) => {
            return rt.throw_range(&format!("Invalid currency code : {code}"));
        }
        None if style == "currency" => {
            return rt.throw_type("Currency code is required with currency style.");
        }
        _ => {}
    }
    let displays = ["code", "symbol", "narrowSymbol", "name"];
    let display = rt
        .intl_choice(options, "currencyDisplay", &displays)?
        .unwrap_or("symbol");
    let sign = rt.intl_choice(options, "currencySign", &["standard", "accounting"])?;
    let unit = rt.intl_text_option(options, "unit")?;
    match &unit {
        Some(unit) if !is_unit(unit) => {
            return rt.throw_range(&format!(
                "Invalid unit argument for Intl.NumberFormat() '{unit}'"
            ));
        }
        None if style == "unit" => {
            return rt.throw_type("Required option \"unit\" must not be undefined");
        }
        _ => {}
    }
    let widths = ["short", "narrow", "long"];
    let unit_display = rt
        .intl_choice(options, "unitDisplay", &widths)?
        .unwrap_or("short");
    Ok(match style {
        "percent" => Style::Percent,
        "currency" => Style::Currency {
            code: currency.unwrap_or_default().to_ascii_uppercase(),
            display: match display {
                "code" => CurrencyDisplay::Code,
                "narrowSymbol" => CurrencyDisplay::NarrowSymbol,
                "name" => CurrencyDisplay::Name,
                _ => CurrencyDisplay::Symbol,
            },
            accounting: sign == Some("accounting"),
        },
        "unit" => Style::Unit {
            unit: unit.unwrap_or_default(),
            display: width(unit_display),
        },
        _ => Style::Decimal,
    })
}

/// `GetBooleanOrStringNumberFormatOption` for `useGrouping`
fn grouping_option(rt: &mut Runtime, options: Options, default: Grouping) -> Result<Grouping> {
    let value = rt.intl_option(options, "useGrouping")?;
    if value.is_undefined() {
        return Ok(default);
    }
    if value.is_bool() && value.as_bool() {
        return Ok(Grouping::Always);
    }
    if !crate::convert::to_boolean(value) {
        return Ok(Grouping::Never);
    }
    let text = rt.to_string(value)?.to_rust_string();
    match text.as_str() {
        "min2" => Ok(Grouping::Min2),
        "auto" => Ok(Grouping::Auto),
        "always" => Ok(Grouping::Always),
        "true" | "false" => Ok(default),
        _ => rt.throw_intl_option("useGrouping", &text),
    }
}

/// A formatter for options, new or from the cache.
pub(super) fn formatter(
    rt: &mut Runtime,
    data: &str,
    system: &str,
    options: Format,
) -> Arc<NumberFormat> {
    let key = (data.to_owned(), system.to_owned(), options);
    let state = &mut rt.intl;
    if let Some(format) = state.numbers.get(&key) {
        return format;
    }
    let format = NumberFormat::new(&mut state.store, data, system, key.2.clone());
    state.numbers.add(key, format)
}

/// The constructor without its `newTarget`.
fn create(rt: &mut Runtime, locales: Value, options: Value) -> Result<NumberFormatData> {
    let requested = rt.canonical_locales(locales)?;
    let options = rt.coerce_intl_options(options)?;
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
    let style = style_option(rt, options)?;
    let name = rt
        .intl_choice(options, "notation", &NOTATIONS)?
        .unwrap_or("standard");
    let (min, max) = match &style {
        Style::Currency { code, .. } if name == "standard" => {
            let digits = currency_digits(&mut rt.intl.store, code) as u32;
            (digits, digits)
        }
        Style::Percent => (0, 0),
        _ => (0, 3),
    };
    let digits = digit_options(rt, options, min, max, name == "compact")?;
    let display = rt.intl_choice(options, "compactDisplay", &["short", "long"])?;
    let default = if name == "compact" {
        Grouping::Min2
    } else {
        Grouping::Auto
    };
    let grouping = grouping_option(rt, options, default)?;
    let signs = ["auto", "never", "always", "exceptZero", "negative"];
    let sign = match rt.intl_choice(options, "signDisplay", &signs)? {
        Some("never") => SignDisplay::Never,
        Some("always") => SignDisplay::Always,
        Some("exceptZero") => SignDisplay::ExceptZero,
        Some("negative") => SignDisplay::Negative,
        _ => SignDisplay::Auto,
    };
    let options = Format {
        style,
        notation: notation(name, display == Some("long")),
        sign,
        grouping,
        digits,
    };
    let system = resolved.values.into_iter().next().unwrap_or_default();
    Ok(NumberFormatData {
        format: formatter(rt, &resolved.data, &system, options.clone()),
        locale: resolved.locale,
        system,
        options,
        bound: Value::UNDEFINED,
    })
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    let proto = rt.intl_prototype::<NumberFormatData>(args.new_target)?;
    let data = create(rt, args.get(0), args.get(1))?;
    let made = rt.new_native(Some(proto), data);
    rt.chain_intl::<NumberFormatData>(args, made)
}

// --- Numbers ------------------------------------------------------------------------------------

/// `StringIntlMV` of a string, but for its bounds.
fn parse_text(rt: &mut Runtime, s: JsString) -> Decimal {
    const NAN: Decimal = Decimal::special(decimal::Kind::Nan, false);
    let n = crate::convert::string_to_number(s);
    if !n.is_finite() {
        return Decimal::from_f64(n);
    }
    let text = s.to_rust_string();
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    let bytes = text.as_bytes();
    if n == 0.0 {
        return Decimal::from_f64(n);
    }
    if let [b'0', b'x' | b'X' | b'o' | b'O' | b'b' | b'B', ..] = bytes {
        let value = bigint::parse(rt, s);
        return value.map_or(NAN, from_bigint);
    }
    Decimal::parse(text).unwrap_or(NAN)
}

fn from_bigint(value: Value) -> Decimal {
    let mut text = Vec::new();
    opon_num::bigint::write_text(bigint::int(value), 10, &mut text);
    let text = std::str::from_utf8(&text).expect("digits");
    Decimal::parse(text).expect("digits")
}

/// `ToIntlMathematicalValue`
pub(super) fn to_decimal(rt: &mut Runtime, value: Value) -> Result<Decimal> {
    if value.is_number() {
        return Ok(Decimal::from_f64(value.as_number()));
    }
    let value = rt.to_primitive(value, Hint::Number)?;
    match value.kind() {
        Some(Kind::BigInt) => Ok(from_bigint(value)),
        Some(Kind::String) => {
            let s = value.as_string().expect("a string");
            Ok(parse_text(rt, s))
        }
        _ => Ok(Decimal::from_f64(rt.to_number(value)?)),
    }
}

/// The two ends of a range.
pub(super) fn to_range(rt: &mut Runtime, args: &Args) -> Result<(Decimal, Decimal)> {
    if args.get(0).is_undefined() || args.get(1).is_undefined() {
        return rt.throw_type("Range argument must not be undefined");
    }
    let start = to_decimal(rt, args.get(0))?;
    let end = to_decimal(rt, args.get(1))?;
    if start.kind == decimal::Kind::Nan || end.kind == decimal::Kind::Nan {
        return rt.throw_range("Range argument must not be NaN");
    }
    Ok((start, end))
}

// --- Methods --------------------------------------------------------------------------------------

fn this_format(rt: &mut Runtime, args: &Args, method: &str) -> Result<Data<NumberFormatData>> {
    super::this(rt, args, method)
}

fn format_getter(rt: &mut Runtime, args: &Args) -> Result {
    let (o, mut data) = rt.unwrap_intl::<NumberFormatData>(args.this, "format")?;
    let f = bound_function(rt, data.bound, o, format, 1);
    data.bound = f;
    Ok(f)
}

fn format(rt: &mut Runtime, args: &Args) -> Result {
    let o = args.data(0).as_object().expect("the formatter");
    let n = to_decimal(rt, args.get(0))?;
    let format = o
        .data::<NumberFormatData>()
        .expect("the formatter")
        .format
        .clone();
    Ok(rt.string_value(&format.format(&n).text))
}

fn format_to_parts(rt: &mut Runtime, args: &Args) -> Result {
    let format = this_format(rt, args, "formatToParts")?.format.clone();
    let n = to_decimal(rt, args.get(0))?;
    Ok(rt.intl_parts(&format.format(&n), false, None).into())
}

fn format_range(rt: &mut Runtime, args: &Args) -> Result {
    let format = this_format(rt, args, "formatRange")?.format.clone();
    let (start, end) = to_range(rt, args)?;
    Ok(rt.string_value(&format.format_range(&start, &end).text))
}

fn format_range_to_parts(rt: &mut Runtime, args: &Args) -> Result {
    let format = this_format(rt, args, "formatRangeToParts")?.format.clone();
    let (start, end) = to_range(rt, args)?;
    Ok(rt
        .intl_parts(&format.format_range(&start, &end), true, None)
        .into())
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let (_, data) = rt.unwrap_intl::<NumberFormatData>(args.this, "resolvedOptions")?;
    let options = data.options.clone();
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    rt.put_text(o, "numberingSystem", &data.system);
    match &options.style {
        Style::Decimal => rt.put_text(o, "style", "decimal"),
        Style::Percent => rt.put_text(o, "style", "percent"),
        Style::Currency {
            code,
            display,
            accounting,
        } => {
            rt.put_text(o, "style", "currency");
            rt.put_text(o, "currency", code);
            let display = match display {
                CurrencyDisplay::Code => "code",
                CurrencyDisplay::Symbol => "symbol",
                CurrencyDisplay::NarrowSymbol => "narrowSymbol",
                CurrencyDisplay::Name => "name",
            };
            rt.put_text(o, "currencyDisplay", display);
            rt.put_text(
                o,
                "currencySign",
                if *accounting {
                    "accounting"
                } else {
                    "standard"
                },
            );
        }
        Style::Unit { unit, display } => {
            rt.put_text(o, "style", "unit");
            rt.put_text(o, "unit", unit);
            rt.put_text(o, "unitDisplay", width_name(*display));
        }
    }
    put_digit_options(rt, o, &options.digits);
    let grouping = match options.grouping {
        Grouping::Never => Value::FALSE,
        Grouping::Auto => rt.string_value("auto"),
        Grouping::Always => rt.string_value("always"),
        Grouping::Min2 => rt.string_value("min2"),
    };
    rt.put_result(o, "useGrouping", grouping);
    put_notation(rt, o, options.notation);
    let sign = match options.sign {
        SignDisplay::Auto => "auto",
        SignDisplay::Always => "always",
        SignDisplay::Never => "never",
        SignDisplay::ExceptZero => "exceptZero",
        SignDisplay::Negative => "negative",
    };
    rt.put_text(o, "signDisplay", sign);
    put_rounding_options(rt, o, &options.digits);
    Ok(o.into())
}

/// `toLocaleString` of numbers and BigInts.
pub(crate) fn to_locale_string(rt: &mut Runtime, value: Value, args: &Args) -> Result {
    let plain = rt.plain_locale(args.get(0), args.get(1));
    let known = plain
        .as_ref()
        .and_then(|locale| rt.intl.plain_numbers.get(locale))
        .cloned();
    let format = match (known, plain) {
        (Some(format), _) => format,
        (None, plain) => {
            let format = create(rt, args.get(0), args.get(1))?.format;
            if let Some(plain) = plain {
                rt.intl.plain_numbers.insert(plain, format.clone());
            }
            format
        }
    };
    let n = to_decimal(rt, value)?;
    Ok(rt.string_value(&format.format(&n).text))
}
