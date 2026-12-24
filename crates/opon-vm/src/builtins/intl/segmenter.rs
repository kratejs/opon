//! `Intl.Segmenter`.

use super::options::supported_locales_of;
use super::{define_class, intl_class, this};
use crate::Args;
use crate::cell::Kind;
use crate::heap::Marker;
use crate::object::{NativeData, Object};
use crate::realm::{Intrinsic, Realm};
use crate::runtime::{Result, Runtime};
use crate::shape::{Shape, attr};
use crate::string::JsString;
use crate::value::Value;
use opon_intl::segment::{Boundary, Granularity, boundaries};
use std::sync::Arc;

struct SegmenterData {
    locale: String,
    granularity: Granularity,
}
intl_class!(SegmenterData, "Segmenter", IntlSegmenterPrototype);

/// A text to be taken apart: what `segment` returns.
struct Segments {
    /// A string.
    text: Value,
    granularity: Granularity,
    /// Found when first needed.
    ends: Option<Arc<[Boundary]>>,
    /// That of the objects for segments, once there was one, and the realm it
    /// is from.
    shape: Option<(Shape, Realm)>,
}
impl NativeData for Segments {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.text);
        if let Some((shape, realm)) = self.shape {
            marker.mark(shape.as_cell());
            marker.mark(realm.as_cell());
        }
        marker.external += self.ends.as_ref().map_or(0, |e| size_of_val(&**e));
    }
}

struct SegmentIterator {
    segments: Object,
    next: usize,
}
impl NativeData for SegmentIterator {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.segments.into());
    }
}

pub(super) fn init(rt: &mut Runtime, intl: Object) {
    let methods: &[(&str, u32, crate::function::NativeFn)] = &[
        ("resolvedOptions", 0, resolved_options),
        ("segment", 1, segment),
    ];
    let (ctor, _) = define_class::<SegmenterData>(rt, intl, 0, constructor, methods);
    rt.define_methods(ctor, &[("supportedLocalesOf", 1, supported_locales_of)]);

    let segments = rt.new_object();
    rt.realm.set(Intrinsic::IntlSegmentsPrototype, segments);
    rt.define_methods(segments, &[("containing", 1, containing)]);
    let symbol = rt.symbols.iterator;
    rt.define_symbol_method(segments, symbol, 0, iterator, attr::HIDDEN);

    let parent = rt.intrinsic(Intrinsic::IteratorPrototype);
    let iterator = rt.new_object_with_proto(Some(parent));
    rt.realm
        .set(Intrinsic::IntlSegmentIteratorPrototype, iterator);
    rt.define_methods(iterator, &[("next", 0, next)]);
    rt.define_tag(iterator, "Segmenter String Iterator");
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Intl.Segmenter")?;
    let proto = rt.intl_prototype::<SegmenterData>(args.new_target)?;
    let requested = rt.canonical_locales(args.get(0))?;
    let options = rt.intl_options(args.get(1))?;
    rt.locale_matcher(options)?;
    let resolved = rt.resolve_locale(&requested, Vec::new());
    let granularity = rt.intl_choice(options, "granularity", &["grapheme", "word", "sentence"])?;
    let data = SegmenterData {
        locale: resolved.locale,
        granularity: match granularity {
            Some("word") => Granularity::Word,
            Some("sentence") => Granularity::Sentence,
            _ => Granularity::Grapheme,
        },
    };
    Ok(rt.new_native(Some(proto), data).into())
}

fn resolved_options(rt: &mut Runtime, args: &Args) -> Result {
    let data = this::<SegmenterData>(rt, args, "resolvedOptions")?;
    let o = rt.new_object();
    rt.put_text(o, "locale", &data.locale);
    let granularity = match data.granularity {
        Granularity::Grapheme => "grapheme",
        Granularity::Word => "word",
        Granularity::Sentence => "sentence",
    };
    rt.put_text(o, "granularity", granularity);
    Ok(o.into())
}

fn segment(rt: &mut Runtime, args: &Args) -> Result {
    let granularity = this::<SegmenterData>(rt, args, "segment")?.granularity;
    let text = rt.to_string(args.get(0))?;
    let proto = rt.intrinsic(Intrinsic::IntlSegmentsPrototype);
    let data = Segments {
        text: text.into(),
        granularity,
        ends: None,
        shape: None,
    };
    Ok(rt.new_native(Some(proto), data).into())
}

/// The text and the ends of its segments.
fn ends_of(rt: &mut Runtime, o: Object) -> (JsString, Arc<[Boundary]>, Granularity) {
    let mut data = o.data::<Segments>().expect("the segments");
    let text = data.text.as_string().expect("a string");
    let ends = match &data.ends {
        Some(ends) => ends.clone(),
        None => {
            let ends: Arc<[Boundary]> = boundaries(&text.text().to_vec(), data.granularity).into();
            data.ends = Some(ends.clone());
            rt.note_external(size_of_val(&*ends));
            ends
        }
    };
    (text, ends, data.granularity)
}

/// `CreateSegmentDataObject` for segment `i` of `segments`.
fn segment_data(rt: &mut Runtime, segments: Object, i: usize) -> Object {
    let (text, ends, granularity) = ends_of(rt, segments);
    let start = if i == 0 { 0 } else { ends[i - 1].0 };
    let (end, is_word) = ends[i];
    let part = rt.substring(text, start as usize, end as usize);
    let values = [
        part.into(),
        Value::int(start as i32),
        text.into(),
        is_word.into(),
    ];
    let count = if granularity == Granularity::Word {
        4
    } else {
        3
    };
    let mut data = segments.data::<Segments>().expect("the segments");
    if let Some((shape, realm)) = data.shape
        && realm == rt.realm
    {
        return rt.new_object_with_values(shape, &values[..count]);
    }
    // The first shows what shape they all have.
    let o = rt.new_object();
    let names = ["segment", "index", "input", "isWordLike"];
    for (name, value) in names.into_iter().zip(values).take(count) {
        rt.put_result(o, name, value);
    }
    data.shape = Some((o.shape(rt), rt.realm));
    o
}

fn throw_receiver<T>(rt: &mut Runtime, value: Value, name: &str) -> Result<T> {
    let what = rt.describe(value);
    rt.throw_type(&format!(
        "Method {name} called on incompatible receiver {what}"
    ))
}

fn containing(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args
        .this
        .as_object()
        .filter(|o| o.data::<Segments>().is_some())
    else {
        return throw_receiver(rt, args.this, "%SegmentsPrototype%.containing");
    };
    let n = rt.to_integer(args.get(0))?;
    let (text, ends, _) = ends_of(rt, o);
    if n < 0.0 || n >= text.len() as f64 {
        return Ok(Value::UNDEFINED);
    }
    let i = ends.partition_point(|&(end, _)| end as f64 <= n);
    Ok(segment_data(rt, o, i).into())
}

fn iterator(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args
        .this
        .as_object()
        .filter(|o| o.data::<Segments>().is_some())
    else {
        return throw_receiver(rt, args.this, "%SegmentsPrototype%[Symbol.iterator]");
    };
    let proto = rt.intrinsic(Intrinsic::IntlSegmentIteratorPrototype);
    Ok(rt
        .new_native(
            Some(proto),
            SegmentIterator {
                segments: o,
                next: 0,
            },
        )
        .into())
}

fn next(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut data) = args
        .this
        .as_object()
        .and_then(|o| o.data::<SegmentIterator>())
    else {
        return throw_receiver(rt, args.this, "%SegmentIteratorPrototype%.next");
    };
    let segments = data.segments;
    let (text, ends, _) = ends_of(rt, segments);
    let i = data.next;
    if i >= ends.len() || text.is_empty() {
        return Ok(rt.iter_result(Value::UNDEFINED, true).into());
    }
    data.next = i + 1;
    let value = segment_data(rt, segments, i);
    Ok(rt.iter_result(value.into(), false).into())
}
