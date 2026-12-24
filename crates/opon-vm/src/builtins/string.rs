//! `String` and string iterators.

use super::regexp;
use super::string_case;
use crate::cell::Kind;
use crate::function::{Args, is_callable};
use crate::heap::Marker;
use crate::object::{List, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::{JsString, MAX_LENGTH, StringBuilder, Text};
use crate::symbol::{PropertyKey, Symbol};
use crate::value::Value;
use opon_num::parse::is_white_space;
use opon_regexp::unicode::Form;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 35] = {
    use crate::simple::Simple;
    [
        (constructor, Simple::Primitives),
        (from_char_code, Simple::PrimitiveArguments),
        (from_code_point, Simple::PrimitiveArguments),
        (at, Simple::Primitives),
        (char_at, Simple::Primitives),
        (char_code_at, Simple::Primitives),
        (code_point_at, Simple::Primitives),
        (concat, Simple::Primitives),
        (ends_with, Simple::Primitives),
        (includes, Simple::Primitives),
        (index_of, Simple::Primitives),
        (is_well_formed, Simple::Primitives),
        (last_index_of, Simple::Primitives),
        (locale_compare, Simple::Primitives),
        (normalize, Simple::Primitives),
        (pad_end, Simple::Primitives),
        (pad_start, Simple::Primitives),
        (repeat, Simple::Primitives),
        (replace, Simple::Pattern),
        (replace_all, Simple::Pattern),
        (slice, Simple::Primitives),
        (split, Simple::Pattern),
        // From a string these make a regular expression, whose methods others may
        // have changed.
        (match_, Simple::RegExpArgument),
        (search, Simple::RegExpArgument),
        (starts_with, Simple::Primitives),
        (substr, Simple::Primitives),
        (substring, Simple::Primitives),
        (to_lower_case, Simple::Primitives),
        (to_upper_case, Simple::Primitives),
        (to_string, Simple::Primitives),
        (trim, Simple::Primitives),
        (trim_start, Simple::Primitives),
        (trim_end, Simple::Primitives),
        (to_locale_lower_case, Simple::Primitives),
        (to_locale_upper_case, Simple::Primitives),
    ]
};

/// Which function of these compiled code knows.
pub(crate) fn identify(f: crate::function::NativeFn) -> Option<crate::native::Builtin> {
    use crate::native::Builtin;
    let known: [(crate::function::NativeFn, Builtin); 6] = [
        (char_code_at, Builtin::CharCodeAt),
        (code_point_at, Builtin::CodePointAt),
        (from_char_code, Builtin::FromCharCode),
        (char_at, Builtin::CharAt),
        (slice, Builtin::Slice),
        (substring, Builtin::Substring),
    ];
    known
        .into_iter()
        .find(|k| std::ptr::fn_addr_eq(f, k.0))
        .map(|k| k.1)
}

pub(crate) fn init(rt: &mut Runtime) {
    // The prototype is itself a String object.
    let object_proto = rt.intrinsic(Intrinsic::ObjectPrototype);
    let empty = rt.empty_string();
    let proto = rt.new_wrapper(empty.into(), object_proto);
    rt.set_prototype_intrinsic(Intrinsic::StringPrototype, proto, 53);
    let which = Intrinsic::StringConstructor;
    let ctor = rt.new_builtin_class(which, "String", 1, constructor, proto, 3);
    rt.define_methods(
        ctor,
        &[
            ("fromCharCode", 1, from_char_code),
            ("fromCodePoint", 1, from_code_point),
            ("raw", 1, raw),
        ],
    );
    rt.define_methods(
        proto,
        &[
            ("at", 1, at),
            ("charAt", 1, char_at),
            ("charCodeAt", 1, char_code_at),
            ("codePointAt", 1, code_point_at),
            ("concat", 1, concat),
            ("endsWith", 1, ends_with),
            ("includes", 1, includes),
            ("indexOf", 1, index_of),
            ("isWellFormed", 0, is_well_formed),
            ("lastIndexOf", 1, last_index_of),
            ("localeCompare", 1, locale_compare),
            ("match", 1, match_),
            ("matchAll", 1, match_all),
            ("normalize", 0, normalize),
            ("padEnd", 1, pad_end),
            ("padStart", 1, pad_start),
            ("repeat", 1, repeat),
            ("replace", 2, replace),
            ("replaceAll", 2, replace_all),
            ("search", 1, search),
            ("slice", 2, slice),
            ("split", 2, split),
            ("startsWith", 1, starts_with),
            ("substr", 2, substr),
            ("substring", 2, substring),
            ("toLocaleLowerCase", 0, to_locale_lower_case),
            ("toLocaleUpperCase", 0, to_locale_upper_case),
            ("toLowerCase", 0, to_lower_case),
            ("toString", 0, to_string),
            ("toUpperCase", 0, to_upper_case),
            ("toWellFormed", 0, to_well_formed),
            ("trim", 0, trim),
            ("valueOf", 0, to_string),
        ],
    );
    for (name, alias, f) in [
        (
            "trimStart",
            "trimLeft",
            trim_start as crate::function::NativeFn,
        ),
        ("trimEnd", "trimRight", trim_end),
    ] {
        let f = rt.define_method_fn(proto, name, 0, f, 0);
        rt.define_builtin(proto, alias, f.into(), attr::HIDDEN);
    }
    for (i, &(name, _, attribute)) in HTML.iter().enumerate() {
        rt.define_method_fn(proto, name, !attribute.is_empty() as u32, html, i as i32);
    }
    let symbol = rt.symbols.iterator;
    rt.define_symbol_method(proto, symbol, 0, iterator, attr::HIDDEN);
}

pub(crate) fn init_iterator(rt: &mut Runtime) {
    let which = Intrinsic::StringIteratorPrototype;
    let proto = rt.new_prototype(which, Intrinsic::IteratorPrototype, 2);
    let next = rt.define_method_fn(proto, "next", 0, iterator_next, 0);
    rt.realm.set(Intrinsic::StringIteratorNext, next);
    rt.define_tag(proto, "String Iterator");
}

// --- The constructor and its functions -------------------------------------------

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    let value = args.get(0);
    if value.is_int() && !args.is_construct() {
        return Ok(rt.int_string(value.as_int()).into());
    }
    let s = if args.is_empty() {
        rt.empty_string()
    } else if let (false, Some(symbol)) = (args.is_construct(), value.as_symbol()) {
        let mut b = StringBuilder::new();
        b.push_str("Symbol(");
        if let Some(description) = symbol.description().as_string() {
            b.push_text(description.text());
        }
        b.push_str(")");
        b.finish(rt)
    } else {
        rt.to_string(value)?
    };
    if !args.is_construct() {
        return Ok(s.into());
    }
    let proto = rt.prototype_for(args.new_target, Intrinsic::StringPrototype)?;
    Ok(rt.new_wrapper(s.into(), proto).into())
}

fn from_char_code(rt: &mut Runtime, args: &Args) -> Result {
    if let [code] = args.list {
        let unit = rt.to_int32(*code)? as u16;
        return Ok(rt.char_string(unit).into());
    }
    let mut b = StringBuilder::new();
    for &code in args.list {
        b.push_unit(rt.to_int32(code)? as u16);
    }
    Ok(b.finish(rt).into())
}

fn from_code_point(rt: &mut Runtime, args: &Args) -> Result {
    if let [one] = args.list
        && let Some(c @ ..0x11_0000) = one.as_index()
    {
        return Ok(match u16::try_from(c) {
            Ok(unit) => rt.char_string(unit).into(),
            Err(_) => {
                let c = c - 0x1_0000;
                let pair = [0xD800 | (c >> 10) as u16, 0xDC00 | (c & 0x3FF) as u16];
                rt.new_utf16(&pair).into()
            }
        });
    }
    let mut b = StringBuilder::new();
    for &value in args.list {
        let n = rt.to_number(value)?;
        // False for NaN as well.
        if !((0.0..=1_114_111.0).contains(&n) && n.trunc() == n) {
            let what = rt.to_string(value)?.to_rust_string();
            return rt.throw_range(&format!("Invalid code point {what}"));
        }
        b.push_code_point(n as u32);
    }
    Ok(b.finish(rt).into())
}

fn raw(rt: &mut Runtime, args: &Args) -> Result {
    let cooked = rt.to_object(args.get(0))?;
    let literals = rt.get(cooked, rt.names.raw)?;
    let literals = rt.to_object(literals)?;
    let count = rt.length_of(literals)?;
    let mut b = StringBuilder::new();
    for i in 0..count {
        let literal = rt.get_index(literals, i)?;
        b.push_text(rt.to_string(literal)?.text());
        if i + 1 < count && (i as usize + 1) < args.len() {
            b.push_text(rt.to_string(args.get(i as usize + 1))?.text());
        }
        if b.len() > MAX_LENGTH {
            return rt.throw_string_length();
        }
        rt.tick()?;
    }
    Ok(b.finish(rt).into())
}

// --- Helpers -----------------------------------------------------------------------

/// `ToString(RequireObjectCoercible(this))`
#[inline(always)]
fn this_string(rt: &mut Runtime, args: &Args, method: &str) -> Result<JsString> {
    match args.this.as_string() {
        Some(s) => Ok(s),
        None => this_string_slow(rt, args.this, method),
    }
}

#[cold]
#[inline(never)]
fn this_string_slow(rt: &mut Runtime, this: Value, method: &str) -> Result<JsString> {
    this_coercible(rt, this, method)?;
    rt.to_string(this)
}

fn this_coercible(rt: &mut Runtime, this: Value, method: &str) -> Result<()> {
    if this.is_nullish() {
        return rt.throw_type(&format!(
            "String.prototype.{method} called on null or undefined"
        ));
    }
    Ok(())
}

/// `ToIntegerOrInfinity`, saturated, which no comparison with a string's
/// length can tell apart.
#[inline(always)]
fn integer(rt: &mut Runtime, value: Value) -> Result<i64> {
    if value.is_int() {
        return Ok(value.as_int() as i64);
    }
    Ok(rt.to_integer(value)? as i64)
}

#[inline(always)]
fn unit_at(s: JsString, i: i64) -> Option<u16> {
    if (i as u64) < s.len() as u64 {
        Some(s.text().at(i as usize))
    } else {
        None
    }
}

/// The symbol method of an argument, which only objects are asked for.
fn symbol_method(rt: &mut Runtime, value: Value, symbol: Symbol) -> Result<Option<Value>> {
    if !value.is_object() {
        return Ok(None);
    }
    rt.get_method(value, PropertyKey::symbol(symbol))
}

// --- Characters --------------------------------------------------------------------

fn char_code_at(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "charCodeAt")?;
    let i = integer(rt, args.get(0))?;
    Ok(unit_at(s, i).map_or(Value::NAN, |unit| Value::int(unit as i32)))
}

fn char_at(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "charAt")?;
    let i = integer(rt, args.get(0))?;
    Ok(match unit_at(s, i) {
        Some(unit) => rt.char_string(unit).into(),
        None => rt.empty_string().into(),
    })
}

fn at(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "at")?;
    let i = integer(rt, args.get(0))?;
    let i = if i < 0 {
        i.saturating_add(s.len() as i64)
    } else {
        i
    };
    Ok(match unit_at(s, i) {
        Some(unit) => rt.char_string(unit).into(),
        None => Value::UNDEFINED,
    })
}

fn code_point_at(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "codePointAt")?;
    let i = integer(rt, args.get(0))?;
    if i as u64 >= s.len() as u64 {
        return Ok(Value::UNDEFINED);
    }
    Ok(Value::int(match s.text() {
        Text::Latin1(t) => t[i as usize] as i32,
        text => text.code_point_at(i as usize).0 as i32,
    }))
}

fn is_well_formed(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "isWellFormed")?;
    Ok(is_well_formed_text(s.text()).into())
}

fn is_well_formed_text(text: Text) -> bool {
    match text {
        Text::Latin1(_) => true,
        Text::Utf16(t) => char::decode_utf16(t.iter().copied()).all(|c| c.is_ok()),
    }
}

fn to_well_formed(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "toWellFormed")?;
    if is_well_formed_text(s.text()) {
        return Ok(s.into());
    }
    let mut units = Vec::with_capacity(s.len());
    let mut buffer = [0; 2];
    for c in char::decode_utf16(s.text().units()) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        units.extend_from_slice(c.encode_utf16(&mut buffer));
    }
    Ok(rt.new_utf16(&units).into())
}

// --- Searching ---------------------------------------------------------------------

/// The argument of `includes` and its like, which must not be a RegExp.
#[inline]
fn search_string(rt: &mut Runtime, value: Value, method: &str) -> Result<JsString> {
    if let Some(s) = value.as_string() {
        return Ok(s);
    }
    if regexp::is_regexp(rt, value)? {
        return rt.throw_type(&format!(
            "First argument to String.prototype.{method} must not be a regular expression"
        ));
    }
    rt.to_string(value)
}

fn index_of(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "indexOf")?;
    rt.work(s.len())?;
    let needle = rt.to_string(args.get(0))?;
    let from = integer(rt, args.get(1))?.clamp(0, s.len() as i64) as usize;
    let found = s.text().find(needle.text(), from);
    Ok(found.map_or(Value::int(-1), Value::from))
}

fn last_index_of(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "lastIndexOf")?;
    rt.work(s.len())?;
    let needle = rt.to_string(args.get(0))?;
    let from = rt.to_number(args.get(1))?;
    // NaN means the end. The cast saturates.
    let from = if from.is_nan() {
        usize::MAX
    } else {
        from as usize
    };
    let found = s.text().rfind(needle.text(), from);
    Ok(found.map_or(Value::int(-1), Value::from))
}

fn includes(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "includes")?;
    rt.work(s.len())?;
    let needle = search_string(rt, args.get(0), "includes")?;
    let from = integer(rt, args.get(1))?.clamp(0, s.len() as i64) as usize;
    Ok(s.text().find(needle.text(), from).is_some().into())
}

fn starts_with(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "startsWith")?;
    let needle = search_string(rt, args.get(0), "startsWith")?;
    let start = integer(rt, args.get(1))?.clamp(0, s.len() as i64) as usize;
    let end = start + needle.len();
    Ok((end <= s.len() && s.text().slice(start, end) == needle.text()).into())
}

fn ends_with(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "endsWith")?;
    let needle = search_string(rt, args.get(0), "endsWith")?;
    let len = s.len();
    let end = match args.get(1) {
        Value::UNDEFINED => len,
        end => integer(rt, end)?.clamp(0, len as i64) as usize,
    };
    let start = end.checked_sub(needle.len());
    Ok(start
        .is_some_and(|start| s.text().slice(start, end) == needle.text())
        .into())
}

fn locale_compare(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "localeCompare")?;
    let that = rt.to_string(args.get(0))?;
    rt.work(s.len().min(that.len()))?;
    #[cfg(feature = "intl")]
    return super::intl::locale_compare(rt, s, that, args);
    #[cfg(not(feature = "intl"))]
    Ok(Value::int(
        string_case::collate(s.text(), that.text()) as i32
    ))
}

// --- Parts -------------------------------------------------------------------------

/// A relative position, as `slice` takes it.
#[inline(always)]
fn relative(rt: &mut Runtime, value: Value, len: usize) -> Result<usize> {
    let i = integer(rt, value)?;
    let i = if i < 0 {
        i.saturating_add(len as i64)
    } else {
        i
    };
    Ok(i.clamp(0, len as i64) as usize)
}

fn slice(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "slice")?;
    let len = s.len();
    let start = relative(rt, args.get(0), len)?;
    let end = if args.get(1).is_undefined() {
        len
    } else {
        relative(rt, args.get(1), len)?
    };
    Ok(rt.substring(s, start, end.max(start)).into())
}

fn substring(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "substring")?;
    let len = s.len() as i64;
    let start = integer(rt, args.get(0))?.clamp(0, len) as usize;
    let end = match args.get(1) {
        Value::UNDEFINED => len as usize,
        end => integer(rt, end)?.clamp(0, len) as usize,
    };
    Ok(rt.substring(s, start.min(end), start.max(end)).into())
}

fn substr(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "substr")?;
    let len = s.len();
    let start = relative(rt, args.get(0), len)?;
    let count = match args.get(1) {
        Value::UNDEFINED => len - start,
        count => integer(rt, count)?.clamp(0, (len - start) as i64) as usize,
    };
    Ok(rt.substring(s, start, start + count).into())
}

fn trimmed(rt: &mut Runtime, s: JsString, at_start: bool, at_end: bool) -> Value {
    #[inline(always)]
    fn bounds<U: Copy>(
        t: &[U],
        at_start: bool,
        at_end: bool,
        is_space: impl Fn(&U) -> bool,
    ) -> (usize, usize) {
        let start = if at_start {
            t.iter().take_while(|u| is_space(u)).count()
        } else {
            0
        };
        let rest = &t[start..];
        let tail = if at_end {
            rest.iter().rev().take_while(|u| is_space(u)).count()
        } else {
            0
        };
        (start, t.len() - tail)
    }
    let (start, end) = match s.text() {
        // White space in Latin-1: a test without a call.
        Text::Latin1(t) => bounds(t, at_start, at_end, |&c| {
            matches!(c, b' ' | 0x09..=0x0D | 0xA0)
        }),
        Text::Utf16(t) => bounds(t, at_start, at_end, |&u| is_white_space(u as u32)),
    };
    rt.substring(s, start, end).into()
}

fn trim(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "trim")?;
    Ok(trimmed(rt, s, true, true))
}

fn trim_start(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "trimStart")?;
    Ok(trimmed(rt, s, true, false))
}

fn trim_end(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "trimEnd")?;
    Ok(trimmed(rt, s, false, true))
}

fn split(rt: &mut Runtime, args: &Args) -> Result {
    let (separator, limit) = (args.get(0), args.get(1));
    this_coercible(rt, args.this, "split")?;
    if separator.is_object() {
        if let Some(r) = regexp::pristine(rt, separator)
            && regexp::has_pristine_species(rt)
        {
            return regexp::split(rt, r, args.this, limit);
        }
        if let Some(method) = symbol_method(rt, separator, rt.symbols.split)? {
            return rt.call(method, separator, &[args.this, limit]);
        }
    }
    let s = rt.to_string(args.this)?;
    let limit = if limit.is_undefined() {
        u32::MAX
    } else {
        rt.to_uint32(limit)?
    } as usize;
    let sep = rt.to_string(separator)?;
    if limit == 0 {
        return Ok(rt.new_array().into());
    }
    if separator.is_undefined() {
        return Ok(rt.new_array_from(&[s.into()]).into());
    }
    rt.work(s.len())?;
    let (text, sep) = (s.text(), sep.text());
    if sep.is_empty() {
        let count = text.len().min(limit);
        let mut parts = List::with_capacity(rt, count);
        if let Text::Latin1(t) = text {
            // Strings of one such unit are there already.
            for &c in &t[..count] {
                let c = rt.char_string(c as u16);
                parts.push(rt, c.into());
            }
            return Ok(parts.into_array(rt).into());
        }
        for i in 0..count {
            rt.tick()?;
            let c = rt.char_string(text.at(i));
            parts.push(rt, c.into());
        }
        return Ok(parts.into_array(rt).into());
    }
    // Most have few parts, which an array can hold in its own cell. The
    // collector sees them on the stack.
    let mut few = [Value::UNDEFINED; 8];
    let mut count = 0;
    let mut from = 0;
    let mut many: Option<List> = None;
    loop {
        let found = text.find(sep, from);
        let end = found.unwrap_or(text.len());
        let part = if end - from == 1 {
            rt.char_string(text.at(from))
        } else {
            rt.substring(s, from, end)
        };
        if let Some(parts) = &mut many {
            parts.push(rt, part.into());
        } else if count < few.len() {
            few[count] = part.into();
        } else {
            let mut parts = List::with_capacity(rt, 24);
            few.iter().for_each(|&v| parts.push(rt, v));
            parts.push(rt, part.into());
            many = Some(parts);
        }
        count += 1;
        if found.is_none() || count == limit {
            break;
        }
        rt.tick()?;
        from = end + sep.len();
    }
    match many {
        Some(parts) => Ok(parts.into_array(rt).into()),
        None => Ok(rt.new_array_from(&few[..count]).into()),
    }
}

// --- Building ----------------------------------------------------------------------

fn concat(rt: &mut Runtime, args: &Args) -> Result {
    let mut s = Value::from(this_string(rt, args, "concat")?);
    for &value in args.list {
        let next = rt.to_string(value)?;
        s = rt.concat(s.as_string().expect("a string so far"), next)?;
    }
    Ok(s)
}

/// Fills `out` with copies of `pattern`, the last one cut short.
fn fill_repeating<U: Copy>(out: &mut [U], pattern: &[U]) {
    if let [unit] = pattern {
        return out.fill(*unit);
    }
    let mut done = pattern.len().min(out.len());
    out[..done].copy_from_slice(&pattern[..done]);
    while done < out.len() {
        let n = done.min(out.len() - done);
        out.copy_within(..n, done);
        done += n;
    }
}

/// `len` units of `pattern` over and over. RangeError if that is too long.
fn repeated(rt: &mut Runtime, pattern: Text, len: usize) -> Result<JsString> {
    if len > MAX_LENGTH {
        return rt.throw_string_length();
    }
    rt.work(len)?;
    Ok(match pattern {
        Text::Latin1(t) => rt.new_latin1_to_extend(len, |out| fill_repeating(out, t)),
        Text::Utf16(t) => {
            let mut units = vec![0; len];
            fill_repeating(&mut units, t);
            rt.new_utf16(&units)
        }
    })
}

fn repeat(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "repeat")?;
    let count = rt.to_integer(args.get(0))?;
    if !(0.0..f64::INFINITY).contains(&count) {
        let what = rt.number_to_string(Value::number(count)).to_rust_string();
        return rt.throw_range(&format!("Invalid count value: {what}"));
    }
    if s.is_empty() || count == 0.0 {
        return Ok(rt.empty_string().into());
    }
    if count == 1.0 {
        return Ok(s.into());
    }
    // The cast and the product saturate, which is too long as well.
    let len = (count as usize).saturating_mul(s.len());
    Ok(repeated(rt, s.text(), len)?.into())
}

fn pad(rt: &mut Runtime, args: &Args, method: &str, at_start: bool) -> Result {
    let s = this_string(rt, args, method)?;
    let len = rt.to_length(args.get(0))?.min(usize::MAX as u64) as usize;
    if len <= s.len() {
        return Ok(s.into());
    }
    let filler = match args.get(1) {
        Value::UNDEFINED => rt.char_string(b' ' as u16),
        filler => rt.to_string(filler)?,
    };
    if filler.is_empty() {
        return Ok(s.into());
    }
    if len > MAX_LENGTH {
        return rt.throw_string_length();
    }
    rt.work(len)?;
    let (text, fill) = (s.text(), filler.text());
    let n = len - text.len();
    if let (Text::Latin1(text), Text::Latin1(fill)) = (text, fill) {
        let padded = rt.new_latin1_with(len, |out| {
            let (padding, rest) = if at_start {
                out.split_at_mut(n)
            } else {
                let (rest, padding) = out.split_at_mut(text.len());
                (padding, rest)
            };
            fill_repeating(padding, fill);
            rest.copy_from_slice(text);
        });
        return Ok(padded.into());
    }
    let padding = repeated(rt, fill, n)?.text();
    let parts = if at_start {
        [padding, text]
    } else {
        [text, padding]
    };
    Ok(rt.concat_texts(&parts)?.into())
}

fn pad_start(rt: &mut Runtime, args: &Args) -> Result {
    pad(rt, args, "padStart", true)
}

fn pad_end(rt: &mut Runtime, args: &Args) -> Result {
    pad(rt, args, "padEnd", false)
}

fn to_lower_case(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "toLowerCase")?;
    rt.work(s.len())?;
    Ok(string_case::to_lower(rt, s)?.into())
}

fn to_upper_case(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "toUpperCase")?;
    rt.work(s.len())?;
    Ok(string_case::to_upper(rt, s)?.into())
}

fn to_locale_lower_case(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "toLocaleLowerCase")?;
    rt.work(s.len())?;
    #[cfg(feature = "intl")]
    return super::intl::to_locale_case(rt, s, args, false);
    #[cfg(not(feature = "intl"))]
    Ok(string_case::to_lower(rt, s)?.into())
}

fn to_locale_upper_case(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "toLocaleUpperCase")?;
    rt.work(s.len())?;
    #[cfg(feature = "intl")]
    return super::intl::to_locale_case(rt, s, args, true);
    #[cfg(not(feature = "intl"))]
    Ok(string_case::to_upper(rt, s)?.into())
}

fn normalize(rt: &mut Runtime, args: &Args) -> Result {
    let s = this_string(rt, args, "normalize")?;
    rt.work(s.len())?;
    let form = match args.get(0) {
        Value::UNDEFINED => Form::Nfc,
        form => {
            let form = rt.to_string(form)?;
            match form.text() {
                t if t == *"NFC" => Form::Nfc,
                t if t == *"NFD" => Form::Nfd,
                t if t == *"NFKC" => Form::Nfkc,
                t if t == *"NFKD" => Form::Nfkd,
                _ => {
                    return rt.throw_range(
                        "The normalization form should be one of NFC, NFD, NFKC, NFKD.",
                    );
                }
            }
        }
    };
    let text = s.text();
    if let Text::Latin1(t) = text
        && (form == Form::Nfc || t.is_ascii())
    {
        return Ok(s.into());
    }
    let units = opon_regexp::unicode::normalize(&text.to_vec(), form);
    if units.len() > MAX_LENGTH {
        return rt.throw_string_length();
    }
    Ok(rt.new_utf16(&units).into())
}

/// Annex B: method, tag and attribute.
const HTML: [(&str, &str, &str); 13] = [
    ("anchor", "a", "name"),
    ("big", "big", ""),
    ("blink", "blink", ""),
    ("bold", "b", ""),
    ("fixed", "tt", ""),
    ("fontcolor", "font", "color"),
    ("fontsize", "font", "size"),
    ("italics", "i", ""),
    ("link", "a", "href"),
    ("small", "small", ""),
    ("strike", "strike", ""),
    ("sub", "sub", ""),
    ("sup", "sup", ""),
];

/// `CreateHTML`
fn html(rt: &mut Runtime, args: &Args) -> Result {
    let (method, tag, attribute) = HTML[args.magic() as usize];
    let s = this_string(rt, args, method)?;
    let mut b = StringBuilder::new();
    b.push_str("<");
    b.push_str(tag);
    if !attribute.is_empty() {
        let value = rt.to_string(args.get(0))?;
        b.push_str(" ");
        b.push_str(attribute);
        b.push_str("=\"");
        for unit in value.text().units() {
            if unit == b'"' as u16 {
                b.push_str("&quot;")
            } else {
                b.push_unit(unit)
            }
        }
        b.push_str("\"");
    }
    b.push_str(">");
    b.push_text(s.text());
    b.push_str("</");
    b.push_str(tag);
    b.push_str(">");
    Ok(b.finish_checked(rt)?.into())
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    if args.this.is_string() {
        return Ok(args.this);
    }
    if let Some(o) = args.this.as_object() {
        let value = rt.primitive_value(o);
        if value.is_string() {
            return Ok(value);
        }
    }
    rt.throw_type("String.prototype.toString requires that 'this' be a String")
}

// --- Regular expressions and replacing -----------------------------------------------

fn match_(rt: &mut Runtime, args: &Args) -> Result {
    this_coercible(rt, args.this, "match")?;
    let pattern = args.get(0);
    if let Some(r) = regexp::pristine(rt, pattern) {
        return regexp::match_(rt, r, args.this, true);
    }
    if let Some(method) = symbol_method(rt, pattern, rt.symbols.match_)? {
        return rt.call(method, pattern, &[args.this]);
    }
    let s = rt.to_string(args.this)?;
    let r = regexp::create(rt, pattern, Value::UNDEFINED)?;
    if regexp::pristine(rt, r.into()).is_some() {
        return regexp::match_(rt, r, s.into(), true);
    }
    rt.invoke(
        r.into(),
        PropertyKey::symbol(rt.symbols.match_),
        &[s.into()],
    )
}

fn search(rt: &mut Runtime, args: &Args) -> Result {
    this_coercible(rt, args.this, "search")?;
    let pattern = args.get(0);
    if let Some(r) = regexp::pristine(rt, pattern) {
        return regexp::search(rt, r, args.this);
    }
    if let Some(method) = symbol_method(rt, pattern, rt.symbols.search)? {
        return rt.call(method, pattern, &[args.this]);
    }
    let s = rt.to_string(args.this)?;
    let r = regexp::create(rt, pattern, Value::UNDEFINED)?;
    rt.invoke(
        r.into(),
        PropertyKey::symbol(rt.symbols.search),
        &[s.into()],
    )
}

/// `matchAll` and `replaceAll` refuse a RegExp without the flag `g`.
fn require_global(rt: &mut Runtime, value: Value, message: &str) -> Result<()> {
    let Some(o) = value.as_object() else {
        return Ok(());
    };
    if !regexp::is_regexp(rt, value)? {
        return Ok(());
    }
    let flags = rt.get(o, rt.names.flags)?;
    if flags.is_nullish() {
        return rt.throw_type(message);
    }
    if !rt
        .to_string(flags)?
        .text()
        .units()
        .any(|u| u == b'g' as u16)
    {
        return rt.throw_type(message);
    }
    Ok(())
}

fn match_all(rt: &mut Runtime, args: &Args) -> Result {
    this_coercible(rt, args.this, "matchAll")?;
    let pattern = args.get(0);
    if args.this.is_string()
        && let Some(r) = regexp::pristine(rt, pattern)
        && regexp::is_global(r)
        && regexp::has_pristine_species(rt)
    {
        let s = rt.to_string(args.this)?;
        return regexp::match_all(rt, r, s);
    }
    if pattern.is_object() {
        require_global(
            rt,
            pattern,
            "String.prototype.matchAll called with a non-global RegExp argument",
        )?;
        if let Some(method) = symbol_method(rt, pattern, rt.symbols.match_all)? {
            return rt.call(method, pattern, &[args.this]);
        }
    }
    let s = rt.to_string(args.this)?;
    let flags = rt.char_string(b'g' as u16);
    let r = regexp::create(rt, pattern, flags.into())?;
    rt.invoke(
        r.into(),
        PropertyKey::symbol(rt.symbols.match_all),
        &[s.into()],
    )
}

fn replace(rt: &mut Runtime, args: &Args) -> Result {
    this_coercible(rt, args.this, "replace")?;
    let (pattern, replacement) = (args.get(0), args.get(1));
    if let Some(r) = regexp::pristine(rt, pattern) {
        return regexp::replace(rt, r, args.this, replacement, true);
    }
    if let Some(method) = symbol_method(rt, pattern, rt.symbols.replace)? {
        return rt.call(method, pattern, &[args.this, replacement]);
    }
    let s = rt.to_string(args.this)?;
    let needle = rt.to_string(pattern)?;
    rt.work(s.len())?;
    let replacement = Replacement::new(rt, replacement)?;
    let (text, needle) = (s.text(), needle.text());
    let Some(at) = text.find(needle, 0) else {
        return Ok(s.into());
    };
    let end = at + needle.len();
    let middle = replacement.expand(rt, s, at, end)?;
    let (before, after) = (text.slice(0, at), text.slice(end, text.len()));
    Ok(rt.concat_texts(&[before, middle.text(), after])?.into())
}

fn replace_all(rt: &mut Runtime, args: &Args) -> Result {
    this_coercible(rt, args.this, "replaceAll")?;
    let (pattern, replacement) = (args.get(0), args.get(1));
    if let Some(r) = regexp::pristine(rt, pattern)
        && regexp::is_global(r)
    {
        return regexp::replace(rt, r, args.this, replacement, true);
    }
    if pattern.is_object() {
        require_global(
            rt,
            pattern,
            "String.prototype.replaceAll called with a non-global RegExp argument",
        )?;
        if let Some(method) = symbol_method(rt, pattern, rt.symbols.replace)? {
            return rt.call(method, pattern, &[args.this, replacement]);
        }
    }
    let s = rt.to_string(args.this)?;
    let needle = rt.to_string(pattern)?;
    rt.work(s.len())?;
    let replacement = Replacement::new(rt, replacement)?;
    let (text, needle) = (s.text(), needle.text());
    let mut b = StringBuilder::new();
    let (mut copied, mut from) = (0, 0);
    let mut found = false;
    while let Some(at) = text.find(needle, from) {
        rt.tick()?;
        found = true;
        let end = at + needle.len();
        b.push_text(text.slice(copied, at));
        match replacement {
            Replacement::Plain(plain) => b.push_text(plain.text()),
            _ => b.push_text(replacement.expand(rt, s, at, end)?.text()),
        }
        if b.len() > MAX_LENGTH {
            return rt.throw_string_length();
        }
        copied = end;
        from = at + needle.len().max(1);
    }
    if !found {
        return Ok(s.into());
    }
    b.push_text(text.slice(copied, text.len()));
    Ok(b.finish_checked(rt)?.into())
}

/// The second argument of `replace`.
#[derive(Clone, Copy)]
pub enum Replacement {
    Function(Value),
    /// Text without a `$`.
    Plain(JsString),
    Template(JsString),
}

impl Replacement {
    pub fn new(rt: &mut Runtime, value: Value) -> Result<Replacement> {
        if is_callable(value) {
            return Ok(Replacement::Function(value));
        }
        let s = rt.to_string(value)?;
        let dollar = Text::Latin1(b"$");
        Ok(match s.text().find(dollar, 0) {
            Some(_) => Replacement::Template(s),
            None => Replacement::Plain(s),
        })
    }

    /// What replaces `s[start..end]`, a match of a plain string.
    fn expand(self, rt: &mut Runtime, s: JsString, start: usize, end: usize) -> Result<JsString> {
        match self {
            Replacement::Plain(text) => Ok(text),
            Replacement::Function(f) => {
                let matched = rt.substring(s, start, end);
                let args = [matched.into(), start.into(), s.into()];
                let result = rt.call(f, Value::UNDEFINED, &args)?;
                rt.to_string(result)
            }
            Replacement::Template(template) => {
                let mut b = StringBuilder::new();
                let matched = s.text().slice(start, end);
                let place = Place {
                    matched,
                    string: s.text(),
                    position: start,
                };
                let template = Template::parse(template.text(), 0, false);
                template.expand(rt, &mut b, &place, |_| None, None)?;
                b.finish_checked(rt)
            }
        }
    }
}

/// What a replacement template may refer to.
pub struct Place<'a> {
    pub matched: Text<'a>,
    pub string: Text<'a>,
    pub position: usize,
}

/// A piece of a replacement template. Ranges are of the template.
enum Part {
    Literal(usize, usize),
    Matched,
    Before,
    After,
    /// From 1 on.
    Capture(usize),
    Named(usize, usize),
}

/// A parsed replacement template, for `GetSubstitution`.
pub struct Template<'a> {
    text: Text<'a>,
    parts: Vec<Part>,
}

impl<'a> Template<'a> {
    /// What `text` means where there are `count` captures and, with
    /// `has_names`, an object of named ones.
    pub fn parse(text: Text<'a>, count: usize, has_names: bool) -> Template<'a> {
        let dollar = Text::Latin1(b"$");
        let digit = |i: usize| {
            let d = text.get(i)?.wrapping_sub(b'0' as u16);
            (d < 10).then_some(d as usize)
        };
        let mut parts = Vec::new();
        // Text from `plain` on is literal, as far as it has been looked at.
        let (mut plain, mut from) = (0, 0);
        while let Some(at) = text.find(dollar, from) {
            let (part, len) = match text.get(at + 1).and_then(|u| u8::try_from(u).ok()) {
                Some(b'$') => (Part::Literal(at, at + 1), 2),
                Some(b'&') => (Part::Matched, 2),
                Some(b'`') => (Part::Before, 2),
                Some(b'\'') => (Part::After, 2),
                Some(b'0'..=b'9') => {
                    let one = digit(at + 1).unwrap_or(0);
                    // Two digits if there is such a capture, else one.
                    let two = digit(at + 2).map(|second| one * 10 + second);
                    match two.filter(|n| (1..=count).contains(n)) {
                        Some(n) => (Part::Capture(n), 3),
                        // `$00` stays, although `$0` is no capture either.
                        None if (1..=count).contains(&one) => (Part::Capture(one), 2),
                        None => {
                            from = at + 1;
                            continue;
                        }
                    }
                }
                Some(b'<') if has_names => match text.find(Text::Latin1(b">"), at + 2) {
                    Some(close) => (Part::Named(at + 2, close), close + 1 - at),
                    None => {
                        from = at + 1;
                        continue;
                    }
                },
                _ => {
                    from = at + 1;
                    continue;
                }
            };
            if plain < at {
                parts.push(Part::Literal(plain, at));
            }
            parts.push(part);
            (plain, from) = (at + len, at + len);
        }
        if plain < text.len() {
            parts.push(Part::Literal(plain, text.len()));
        }
        Template { text, parts }
    }

    pub fn has_named_parts(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::Named(..)))
    }

    /// Appends the replacement for one match. `capture` gives the captures
    /// from 1 on, `named` is the object of named ones.
    pub fn expand<'t>(
        &self,
        rt: &mut Runtime,
        b: &mut StringBuilder,
        place: &Place,
        capture: impl Fn(usize) -> Option<Text<'t>>,
        named: Option<Object>,
    ) -> Result<()> {
        let string = place.string;
        for part in &self.parts {
            match *part {
                Part::Literal(start, end) => b.push_text(self.text.slice(start, end)),
                Part::Matched => b.push_text(place.matched),
                Part::Before => b.push_text(string.slice(0, place.position)),
                Part::After => {
                    let end = (place.position + place.matched.len()).min(string.len());
                    b.push_text(string.slice(end, string.len()));
                }
                Part::Capture(n) => {
                    if let Some(text) = capture(n) {
                        b.push_text(text);
                    }
                }
                Part::Named(start, end) => {
                    let groups = named.expect("the template was parsed for names");
                    let name = rt.new_text(self.text.slice(start, end));
                    let key = rt.string_key(name);
                    let value = rt.get(groups, key)?;
                    if !value.is_undefined() {
                        b.push_text(rt.to_string(value)?.text());
                    }
                }
            }
            if b.len() > MAX_LENGTH {
                return rt.throw_string_length();
            }
        }
        Ok(())
    }
}

// --- Iterators ---------------------------------------------------------------------

pub struct StringIteratorData {
    string: JsString,
    /// Past the end once done.
    position: usize,
}
impl NativeData for StringIteratorData {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.string.into());
    }
}

fn iterator(rt: &mut Runtime, args: &Args) -> Result {
    let string = this_string(rt, args, "[Symbol.iterator]")?;
    let proto = rt.intrinsic(Intrinsic::StringIteratorPrototype);
    Ok(rt
        .new_native(
            Some(proto),
            StringIteratorData {
                string,
                position: 0,
            },
        )
        .into())
}

fn iterator_next(rt: &mut Runtime, args: &Args) -> Result {
    match args.this.as_object().and_then(|o| step(rt, o)) {
        Some(result) => {
            let value = result?;
            Ok(rt
                .iter_result(value.unwrap_or(Value::UNDEFINED), value.is_none())
                .into())
        }
        None => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!(
                "next method called on incompatible receiver {what}"
            ))
        }
    }
}

/// The next code point of a string iterator. `None` for other objects.
pub(crate) fn step(rt: &mut Runtime, iterator: Object) -> Option<Result<Option<Value>>> {
    advance(rt, iterator).map(Ok)
}
/// The same as a step that cannot fail.
#[inline]
pub(crate) fn advance(rt: &mut Runtime, iterator: Object) -> Option<Option<Value>> {
    let mut data = iterator.data::<StringIteratorData>()?;
    let (s, i) = (data.string, data.position);
    if i >= s.len() {
        // Lets go of the string.
        data.string = rt.empty_string();
        return Some(None);
    }
    let text = s.text();
    let (_, n) = text.code_point_at(i);
    data.position = i + n;
    let c = if n == 1 {
        rt.char_string(text.at(i))
    } else {
        rt.substring(s, i, i + n)
    };
    Some(Some(c.into()))
}
