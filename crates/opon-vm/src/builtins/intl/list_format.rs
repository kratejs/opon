//! `Intl.ListFormat`.

use super::number_format::{width, width_name};
use super::options::supported_locales_of;
use super::{define_class, intl_class, this};
use crate::Args;
use crate::object::{List, Object};
use crate::runtime::{Result, Runtime};
use crate::string::StringBuilder;
use crate::value::Value;
use opon_intl::list::{ListFormat, Piece, Type};
use opon_intl::number::Width;

struct ListFormatData {
    locale: String,
    kind: Type,
    width: Width,
    format: ListFormat,
}
intl_class!(ListFormatData, "ListFormat", IntlListFormatPrototype);

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("resolvedOptions", 0, resolved_options),
        ("format", 1, format),
        ("formatToParts", 1, format_to_parts),
    ];
    let (ctor, _) = define_class::<ListFormatData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Intl.ListFormat")?;
    let proto = rt.intl_prototype::<ListFormatData>(args.new_target)?;
    let requested = rt.canonical_locales(args.get(0))?;
    let options = rt.intl_options(args.get(1))?;
    rt.locale_matcher(options)?;
    let resolved = rt.resolve_locale(&requested, Vec::new());
    let kind = match rt.intl_choice(options, "type", &["conjunction", "disjunction", "unit"])? {
        Some("disjunction") => Type::Disjunction,
        Some("unit") => Type::Unit,
        _ => Type::Conjunction,
    };
    let style = rt.intl_choice(options, "style", &["long", "short", "narrow"])?;
    let width = width(style.unwrap_or("long"));
    let data = ListFormatData {
        locale: resolved.locale,
        kind,
        width,
        format: ListFormat::new(&mut rt.intl.store, &resolved.data, kind, width),
    };
    Ok(rt.new_native(Some(proto), data).into())
}

/// `StringListFromIterable`, and the pieces of the joined text.
fn pieces(rt: &mut Runtime, args: &Args, method: &str) -> Result<(List, Vec<Piece>)> {
    let data = this::<ListFormatData>(rt, args, method)?;
    let mut list = List::new(rt);
    if !args.get(0).is_undefined() {
        rt.iterate(args.get(0), |rt, value| {
            if !value.is_string() {
                let what = rt.describe(value);
                return rt.throw_type(&format!("Iterable yielded {what} which is not a string"));
            }
            list.push(rt, value);
            Ok(())
        })?;
    }
    let text = |v: &Value| v.as_string().map(|s| s.text().to_vec()).unwrap_or_default();
    let texts: Vec<Vec<u16>> = list.iter().map(text).collect();
    Ok((list, data.format.format(&texts)))
}

fn format(rt: &mut Runtime, args: &Args) -> Result {
    let (list, pieces) = pieces(rt, args, "format")?;
    let mut out = StringBuilder::new();
    for piece in pieces {
        match piece {
            Piece::Literal(text) => out.push_str(&text),
            Piece::Element(i) => out.push_text(list[i].as_string().expect("checked").text()),
        }
    }
    Ok(out.finish_checked(rt)?.into())
}

fn format_to_parts(rt: &mut Runtime, args: &Args) -> Result {
    let (list, pieces) = pieces(rt, args, "formatToParts")?;
    let mut parts = List::new(rt);
    for piece in pieces {
        let part = rt.new_object();
        parts.push(rt, part.into());
        let (kind, value) = match piece {
            Piece::Literal(text) => ("literal", rt.string_value(&text)),
            Piece::Element(i) => ("element", list[i]),
        };
        rt.put_text(part, "type", kind);
        rt.put_result(part, "value", value);
    }
    Ok(parts.into_array(rt).into())
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<ListFormatData>(rt, args, "resolvedOptions")?;
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    let kind = match data.kind {
        Type::Conjunction => "conjunction",
        Type::Disjunction => "disjunction",
        Type::Unit => "unit",
    };
    rt.put_text(o, "type", kind);
    rt.put_text(o, "style", width_name(data.width));
    Ok(o.into())
}
