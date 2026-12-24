//! `RegExp.prototype[Symbol.match]`, `matchAll`, `replace`, `search`, `split`.
//!
//! Each has the specification's steps, for objects user code has a hand in,
//! and before them a short way for pristine ones.

use super::regexp::{
    self, Compiled, RegExpData, State, all_matches, capture_in, exec_raw, groups_object,
    last_index, new_instance, pristine, pristine_for_exec, record_last, record_match, recycle,
    regexp_exec, result_array, run, set_last_index,
};
use super::regexp_memo::{Found, MAX_VALUES};
use super::string::{Place, Replacement, Template};
use crate::cell::Kind;
use crate::convert::same_value;
use crate::function::Args;
use crate::heap::Marker;
use crate::object::{Internal, List, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::string::{JsString, MAX_LENGTH, StringBuilder, Text, copy_bytes};
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_regexp::UNSET;

fn this_object(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    match args.this.as_object() {
        Some(o) => Ok(o),
        None => regexp::throw_receiver(rt, method, args.this),
    }
}

fn compiled_of(o: Object) -> Internal<Compiled> {
    o.data::<RegExpData>().expect("a pristine RegExp").compiled
}

/// `AdvanceStringIndex`
#[inline]
fn advance(text: Text, i: usize, full_unicode: bool) -> usize {
    if full_unicode && i < text.len() {
        i + text.code_point_at(i).1
    } else {
        i + 1
    }
}

/// The `flags` of any object, as text.
fn flags_of(rt: &mut Runtime, o: Object) -> Result<JsString> {
    let flags = rt.get(o, rt.names.flags)?;
    rt.to_string(flags)
}

fn contains(flags: JsString, letters: &[u8]) -> bool {
    flags
        .text()
        .units()
        .any(|u| letters.iter().any(|&l| l as u16 == u))
}

/// Moves `lastIndex` on after an empty match, so that the next one differs.
fn step_over_empty(rt: &mut Runtime, o: Object, s: JsString, full_unicode: bool) -> Result<()> {
    let index = rt.get(o, rt.names.last_index)?;
    let index = rt.to_length(index)?;
    let next = match usize::try_from(index) {
        Ok(i) if i < s.len() => advance(s.text(), i, full_unicode) as f64,
        _ => index as f64 + 1.0,
    };
    rt.set(o, rt.names.last_index, next.into())
}

// --- match -------------------------------------------------------------------------------

pub fn symbol_match(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "[Symbol.match]")?;
    match_(rt, o, args.get(0), false)
}

/// `checked` if `o` is pristine; it still is then unless `string` has to be
/// converted.
pub fn match_(rt: &mut Runtime, o: Object, string: Value, checked: bool) -> Result {
    let s = rt.to_string(string)?;
    if checked && string.is_string() || pristine(rt, o.into()).is_some() {
        let compiled = compiled_of(o);
        if !compiled.flags.global {
            return Ok(match exec_raw(rt, o, s)? {
                Some(compiled) => result_array(rt, compiled, s).into(),
                None => Value::NULL,
            });
        }
        set_last_index(rt, o, 0)?;
        let mut again = None;
        match rt.regexp.memo.find(s, compiled, MATCH) {
            Found::Known(n) => {
                return Ok(recall(rt, n, o, s, |rt, values| {
                    if values.is_empty() {
                        Value::NULL
                    } else {
                        rt.new_array_from(values).into()
                    }
                }));
            }
            Found::Again(n) => again = Some(n),
            Found::New => {}
        }
        let slots = 2 * (compiled.capture_count() + 1);
        let found = all_matches(rt, compiled, s, compiled.flags.sticky)?;
        record_last(rt, o, compiled, s, &found);
        if found.is_empty() {
            if let Some(n) = again {
                rt.regexp.memo.store(n, s, compiled, MATCH, &[], &[]);
            }
            recycle(rt, found);
            return Ok(Value::NULL);
        }
        let count = found.len() / slots;
        let array = rt.new_array();
        rt.reserve_elements(array, count);
        for m in found.chunks_exact(slots) {
            let value = capture_in(rt, s, m, 0);
            rt.push_element(array, value);
            rt.check_memory()?;
        }
        array.set_array_length(count as u32);
        if let Some(n) = again {
            let last = last_of(&found, slots);
            let memo = &mut rt.regexp.memo;
            memo.store(n, s, compiled, MATCH, array.elements(), last);
        }
        recycle(rt, found);
        return Ok(array.into());
    }
    let flags = flags_of(rt, o)?;
    if !contains(flags, b"g") {
        return regexp_exec(rt, o, s);
    }
    let full_unicode = contains(flags, b"uv");
    rt.set(o, rt.names.last_index, Value::ZERO)?;
    let mut found = List::new(rt);
    while let Some(result) = regexp_exec(rt, o, s)?.as_object() {
        let matched = rt.get(result, PropertyKey::index(0))?;
        let matched = rt.to_string(matched)?;
        found.push(rt, matched.into());
        if matched.is_empty() {
            step_over_empty(rt, o, s, full_unicode)?;
        }
        rt.tick()?;
        rt.check_memory()?;
    }
    if found.is_empty() {
        return Ok(Value::NULL);
    }
    Ok(found.into_array(rt).into())
}

// --- search --------------------------------------------------------------------------------

pub fn symbol_search(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "[Symbol.search]")?;
    search(rt, o, args.get(0))
}

pub fn search(rt: &mut Runtime, o: Object, string: Value) -> Result {
    let s = rt.to_string(string)?;
    if pristine(rt, o.into()).is_some() {
        // `lastIndex` ends up as it was.
        let compiled = compiled_of(o);
        if !run(rt, compiled, s, 0, compiled.flags.sticky)? {
            return Ok(Value::int(-1));
        }
        record_match(rt, o, s);
        return Ok(rt.regexp.captures[0].into());
    }
    let key = rt.names.last_index;
    let previous = rt.get(o, key)?;
    if !same_value(previous, Value::ZERO) {
        rt.set(o, key, Value::ZERO)?;
    }
    let result = regexp_exec(rt, o, s)?;
    let current = rt.get(o, key)?;
    if !same_value(current, previous) {
        rt.set(o, key, previous)?;
    }
    match result.as_object() {
        Some(result) => rt.get(result, rt.names.index),
        None => Ok(Value::int(-1)),
    }
}

// --- replace ---------------------------------------------------------------------------------

pub fn symbol_replace(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "[Symbol.replace]")?;
    replace(rt, o, args.get(0), args.get(1), false)
}

/// `checked` as for `match_`.
pub fn replace(
    rt: &mut Runtime,
    o: Object,
    string: Value,
    replacement: Value,
    checked: bool,
) -> Result {
    let s = rt.to_string(string)?;
    let is_text = replacement.is_string();
    let replacement = Replacement::new(rt, replacement)?;
    let quiet = string.is_string() && (is_text || matches!(replacement, Replacement::Function(_)));
    if checked && quiet || pristine(rt, o.into()).is_some() {
        return match replacement {
            Replacement::Function(f) => replace_with_function(rt, o, s, f),
            _ => replace_with_text(rt, o, s, replacement),
        };
    }
    replace_observably(rt, o, s, replacement)
}

/// Stands for `split` and `match` in the memory of results.
const SPLIT: Value = Value::UNDEFINED;
const MATCH: Value = Value::NULL;

/// Leaves everything as the step does whose result entry `n` remembers, and
/// calls `f` with that result, which the collector sees.
fn recall<T>(
    rt: &mut Runtime,
    n: usize,
    o: Object,
    s: JsString,
    f: impl FnOnce(&mut Runtime, &[Value]) -> T,
) -> T {
    let mut values = [Value::UNDEFINED; MAX_VALUES];
    let State { memo, captures, .. } = &mut rt.regexp;
    let (known, last) = memo.get(n);
    let count = known.len();
    values[..count].copy_from_slice(known);
    if !last.is_empty() {
        captures.clear();
        captures.extend_from_slice(last);
        record_match(rt, o, s);
    }
    f(rt, &values[..count])
}

/// The slots of the last of all matches.
fn last_of(found: &[u32], slots: usize) -> &[u32] {
    &found[found.len().saturating_sub(slots)..]
}

/// The matches that `replace` is about. Afterwards `lastIndex` is as the last
/// step leaves it.
fn matches_to_replace(
    rt: &mut Runtime,
    o: Object,
    compiled: Internal<Compiled>,
    s: JsString,
) -> Result<Vec<u32>> {
    if compiled.flags.global {
        set_last_index(rt, o, 0)?;
        let found = all_matches(rt, compiled, s, compiled.flags.sticky)?;
        record_last(rt, o, compiled, s, &found);
        return Ok(found);
    }
    Ok(match exec_raw(rt, o, s)? {
        Some(_) => rt.regexp.captures.clone(),
        None => Vec::new(),
    })
}

fn replace_with_text(rt: &mut Runtime, o: Object, s: JsString, replacement: Replacement) -> Result {
    let compiled = compiled_of(o);
    let (Replacement::Plain(text) | Replacement::Template(text)) = replacement else {
        unreachable!("functions are handled by the caller")
    };
    let mut again = None;
    // `lastIndex` decides where a sticky one looks.
    if !compiled.flags.sticky {
        match rt.regexp.memo.find(s, compiled, text.into()) {
            Found::Known(n) => {
                if compiled.flags.global {
                    set_last_index(rt, o, 0)?;
                }
                return Ok(recall(rt, n, o, s, |_, values| values[0]));
            }
            Found::Again(n) => again = Some(n),
            Found::New => {}
        }
    }
    if !compiled.flags.global
        && let Replacement::Plain(_) = replacement
    {
        let (result, matched) = replace_one(rt, o, s, text)?;
        if let Some(n) = again {
            let State { memo, captures, .. } = &mut rt.regexp;
            let last: &[u32] = if matched { captures } else { &[] };
            memo.store(n, s, compiled, text.into(), &[result.into()], last);
        }
        return Ok(result.into());
    }
    let found = matches_to_replace(rt, o, compiled, s)?;
    let slots = 2 * (compiled.capture_count() + 1);
    let result = if found.is_empty() {
        s
    } else if let Replacement::Plain(_) = replacement {
        insert(rt, s, text.text(), &found, slots)?
    } else {
        expand_all(rt, s, compiled, text.text(), &found, slots)?
    };
    if let Some(n) = again {
        let last = last_of(&found, slots);
        let memo = &mut rt.regexp.memo;
        memo.store(n, s, compiled, text.into(), &[result.into()], last);
    }
    recycle(rt, found);
    Ok(result.into())
}

/// `s` with `text` in the place of the first match, and whether there was one.
fn replace_one(
    rt: &mut Runtime,
    o: Object,
    s: JsString,
    text: JsString,
) -> Result<(JsString, bool)> {
    if exec_raw(rt, o, s)?.is_none() {
        return Ok((s, false));
    }
    let bounds = [rt.regexp.captures[0], rt.regexp.captures[1]];
    let (start, end) = (bounds[0] as usize, bounds[1] as usize);
    if text.is_empty() && start < end {
        // What is cut off at an end leaves a part that need not be copied.
        if end == s.len() {
            return Ok((rt.substring(s, 0, start), true));
        }
        if start == 0 {
            return Ok((rt.substring(s, end, s.len()), true));
        }
    }
    Ok((insert(rt, s, text.text(), &bounds, 2)?, true))
}

/// `s` with `text` in the place of each match.
fn insert(
    rt: &mut Runtime,
    s: JsString,
    text: Text,
    found: &[u32],
    slots: usize,
) -> Result<JsString> {
    let all = s.text();
    let count = found.len() / slots;
    let gone: usize = found
        .chunks_exact(slots)
        .map(|m| (m[1] - m[0]) as usize)
        .sum();
    let len = (all.len() - gone).saturating_add(count.saturating_mul(text.len()));
    if len > MAX_LENGTH {
        return rt.throw_string_length();
    }
    if let (Text::Latin1(all), Text::Latin1(text)) = (all, text) {
        return Ok(rt.new_latin1_with(len, |out| {
            let mut at = 0;
            let mut put = |piece: &[u8]| {
                let to = &mut out[at..at + piece.len()];
                // SAFETY: both are as long as the piece.
                unsafe { copy_bytes(piece.as_ptr(), to.as_mut_ptr(), piece.len()) };
                at += piece.len();
            };
            let mut copied = 0;
            for m in found.chunks_exact(slots) {
                put(&all[copied..m[0] as usize]);
                put(text);
                copied = m[1] as usize;
            }
            put(&all[copied..]);
        }));
    }
    let mut b = StringBuilder::new();
    let mut copied = 0;
    for m in found.chunks_exact(slots) {
        b.push_text(all.slice(copied, m[0] as usize));
        b.push_text(text);
        copied = m[1] as usize;
    }
    b.push_text(all.slice(copied, all.len()));
    Ok(b.finish(rt))
}

/// `s` with what the template makes of it in the place of each match.
fn expand_all(
    rt: &mut Runtime,
    s: JsString,
    compiled: Internal<Compiled>,
    template: Text,
    found: &[u32],
    slots: usize,
) -> Result<JsString> {
    let text = s.text();
    let template = Template::parse(template, compiled.capture_count(), compiled.has_names());
    let needs_groups = template.has_named_parts();
    let mut b = StringBuilder::new();
    let mut copied = 0;
    for m in found.chunks_exact(slots) {
        let (start, end) = (m[0] as usize, m[1] as usize);
        b.push_text(text.slice(copied, start));
        copied = end;
        let named = if needs_groups {
            groups_object(rt, compiled, m, |rt, n| capture_in(rt, s, m, n))
        } else {
            None
        };
        let place = Place {
            matched: text.slice(start, end),
            string: text,
            position: start,
        };
        let group = |i: usize| {
            let (start, end) = (m[2 * i], m[2 * i + 1]);
            (start != UNSET).then(|| text.slice(start as usize, end as usize))
        };
        template.expand(rt, &mut b, &place, group, named)?;
        if b.len() > MAX_LENGTH {
            return rt.throw_string_length();
        }
        rt.tick()?;
    }
    b.push_text(text.slice(copied, text.len()));
    b.finish_checked(rt)
}

fn replace_with_function(rt: &mut Runtime, o: Object, s: JsString, f: Value) -> Result {
    let text = s.text();
    let compiled = compiled_of(o);
    // All matches are found before the first call, which may do anything to
    // the RegExp.
    let found = matches_to_replace(rt, o, compiled, s)?;
    if found.is_empty() {
        recycle(rt, found);
        return Ok(s.into());
    }
    let count = compiled.capture_count() + 1;
    let mut b = StringBuilder::new();
    let mut copied = 0;
    for m in found.chunks_exact(2 * count) {
        let (start, end) = (m[0] as usize, m[1] as usize);
        let groups = groups_object(rt, compiled, m, |rt, n| capture_in(rt, s, m, n));
        let mut few = [Value::UNDEFINED; 8];
        let result = if count + 3 <= few.len() {
            for (i, value) in few[..count].iter_mut().enumerate() {
                *value = capture_in(rt, s, m, i);
            }
            few[count] = start.into();
            few[count + 1] = s.into();
            let mut len = count + 2;
            if let Some(groups) = groups {
                few[len] = groups.into();
                len += 1;
            }
            rt.call(f, Value::UNDEFINED, &few[..len])?
        } else {
            let mut args = List::with_capacity(rt, count + 3);
            for i in 0..count {
                let value = capture_in(rt, s, m, i);
                args.push(rt, value);
            }
            args.push(rt, start.into());
            args.push(rt, s.into());
            if let Some(groups) = groups {
                args.push(rt, groups.into());
            }
            rt.call(f, Value::UNDEFINED, &args)?
        };
        let result = rt.to_string(result)?;
        b.push_text(text.slice(copied, start));
        b.push_text(result.text());
        copied = end;
        if b.len() > MAX_LENGTH {
            return rt.throw_string_length();
        }
    }
    recycle(rt, found);
    b.push_text(text.slice(copied, text.len()));
    Ok(b.finish_checked(rt)?.into())
}

/// The steps as the specification has them.
fn replace_observably(
    rt: &mut Runtime,
    o: Object,
    s: JsString,
    replacement: Replacement,
) -> Result {
    let text = s.text();
    let flags = flags_of(rt, o)?;
    let global = contains(flags, b"g");
    let full_unicode = contains(flags, b"uv");
    if global {
        rt.set(o, rt.names.last_index, Value::ZERO)?;
    }
    let mut results = List::new(rt);
    while let Some(result) = regexp_exec(rt, o, s)?.as_object() {
        results.push(rt, result.into());
        if !global {
            break;
        }
        let matched = rt.get(result, PropertyKey::index(0))?;
        if rt.to_string(matched)?.is_empty() {
            step_over_empty(rt, o, s, full_unicode)?;
        }
        rt.tick()?;
        rt.check_memory()?;
    }
    let mut b = StringBuilder::new();
    let mut copied = 0;
    for &result in results.iter() {
        let result = result.as_object().expect("only objects are in the list");
        let count = rt.length_of(result)?.saturating_sub(1);
        let matched = rt.get(result, PropertyKey::index(0))?;
        let matched = rt.to_string(matched)?;
        let position = rt.get(result, rt.names.index)?;
        let position = rt.to_integer(position)?.clamp(0.0, s.len() as f64) as usize;
        // The arguments of a function: the match, the captures, ...
        let mut args = List::new(rt);
        args.push(rt, matched.into());
        for n in 1..=count {
            let mut value = rt.get_index(result, n)?;
            if !value.is_undefined() {
                value = rt.to_string(value)?.into();
            }
            args.push(rt, value);
            rt.tick()?;
            rt.check_memory()?;
        }
        let named = rt.get(result, rt.names.groups)?;
        let replaced = if let Replacement::Function(f) = replacement {
            args.push(rt, position.into());
            args.push(rt, s.into());
            if !named.is_undefined() {
                args.push(rt, named);
            }
            let value = rt.call(f, Value::UNDEFINED, &args)?;
            rt.to_string(value)?
        } else {
            let named = if named.is_undefined() {
                None
            } else {
                Some(rt.to_object(named)?)
            };
            let (Replacement::Plain(template) | Replacement::Template(template)) = replacement
            else {
                unreachable!("functions are handled above")
            };
            let place = Place {
                matched: matched.text(),
                string: text,
                position,
            };
            let mut one = StringBuilder::new();
            let group = |i: usize| args[i].as_string().map(|s| s.text());
            let template = Template::parse(template.text(), args.len() - 1, named.is_some());
            template.expand(rt, &mut one, &place, group, named)?;
            one.finish_checked(rt)?
        };
        if position >= copied {
            b.push_text(text.slice(copied, position));
            b.push_text(replaced.text());
            copied = position + matched.len();
            if b.len() > MAX_LENGTH {
                return rt.throw_string_length();
            }
        }
    }
    if copied < text.len() {
        b.push_text(text.slice(copied, text.len()));
    }
    Ok(b.finish_checked(rt)?.into())
}

// --- split ---------------------------------------------------------------------------------------

pub fn symbol_split(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "[Symbol.split]")?;
    split(rt, o, args.get(0), args.get(1))
}

fn limit_of(rt: &mut Runtime, limit: Value) -> Result<usize> {
    Ok(if limit.is_undefined() {
        u32::MAX
    } else {
        rt.to_uint32(limit)?
    } as usize)
}

pub fn split(rt: &mut Runtime, o: Object, string: Value, limit: Value) -> Result {
    let s = rt.to_string(string)?;
    if pristine(rt, o.into()).is_some()
        && regexp::has_pristine_species(rt)
        && (limit.is_undefined() || limit.is_number())
    {
        let limit = limit_of(rt, limit)?;
        return split_pristine(rt, o, s, limit);
    }
    let default = rt.intrinsic(Intrinsic::RegExpConstructor);
    let ctor = rt.species_constructor(o, default)?;
    let flags = flags_of(rt, o)?;
    let full_unicode = contains(flags, b"uv");
    let new_flags = if contains(flags, b"y") {
        flags
    } else {
        rt.concat_texts(&[flags.text(), Text::Latin1(b"y")])?
    };
    let splitter = rt.construct(ctor, &[o.into(), new_flags.into()], ctor)?;
    let splitter = splitter.as_object().expect("constructors return objects");
    let limit = limit_of(rt, limit)?;
    if limit == 0 {
        return Ok(rt.new_array().into());
    }
    if s.is_empty() {
        let is_match = !regexp_exec(rt, splitter, s)?.is_null();
        return Ok(if is_match {
            rt.new_array()
        } else {
            rt.new_array_from(&[s.into()])
        }
        .into());
    }
    let (text, size) = (s.text(), s.len());
    let mut parts = List::new(rt);
    let (mut p, mut q) = (0, 0);
    while q < size {
        rt.set(splitter, rt.names.last_index, q.into())?;
        let Some(result) = regexp_exec(rt, splitter, s)?.as_object() else {
            rt.tick()?;
            q = advance(text, q, full_unicode);
            continue;
        };
        let end = rt.get(splitter, rt.names.last_index)?;
        let end = rt.to_length(end)?.min(size as u64) as usize;
        if end == p {
            q = advance(text, q, full_unicode);
            continue;
        }
        let part = rt.substring(s, p, q);
        parts.push(rt, part.into());
        if parts.len() == limit {
            return Ok(parts.into_array(rt).into());
        }
        p = end;
        let count = rt.length_of(result)?.saturating_sub(1);
        for i in 1..=count {
            let value = rt.get_index(result, i)?;
            parts.push(rt, value);
            if parts.len() == limit {
                return Ok(parts.into_array(rt).into());
            }
            rt.tick()?;
            rt.check_memory()?;
        }
        q = p;
    }
    let rest = rt.substring(s, p, size);
    parts.push(rt, rest.into());
    Ok(parts.into_array(rt).into())
}

/// Searches for the separators, where the specification tries each position
/// with a sticky copy of the RegExp.
fn split_pristine(rt: &mut Runtime, o: Object, s: JsString, limit: usize) -> Result {
    let compiled = compiled_of(o);
    if limit == 0 {
        return Ok(rt.new_array().into());
    }
    let (text, size) = (s.text(), s.len());
    if size == 0 {
        let is_match = run(rt, compiled, s, 0, true)?;
        if is_match {
            record_match(rt, o, s);
            return Ok(rt.new_array().into());
        }
        return Ok(rt.new_array_from(&[s.into()]).into());
    }
    if limit == u32::MAX as usize {
        return split_everywhere(rt, o, compiled, s);
    }
    let full_unicode = compiled.flags.full_unicode();
    let mut parts = List::new(rt);
    let (mut p, mut q) = (0, 0);
    let (mut found, mut previous) = (false, 0);
    while q < size && run(rt, compiled, s, q, false)? {
        let (start, end) = (
            rt.regexp.captures[0] as usize,
            rt.regexp.captures[1] as usize,
        );
        if start >= size {
            // No position there is ever tried: bring back the match before.
            if found {
                run(rt, compiled, s, previous, false)?;
            }
            break;
        }
        found = true;
        previous = q;
        if end == p {
            q = advance(text, start.max(q), full_unicode);
            continue;
        }
        let part = rt.substring(s, p, start);
        parts.push(rt, part.into());
        for i in 1..rt.regexp.captures.len() / 2 {
            if parts.len() == limit {
                break;
            }
            let captures = std::mem::take(&mut rt.regexp.captures);
            let value = capture_in(rt, s, &captures, i);
            rt.regexp.captures = captures;
            parts.push(rt, value);
        }
        if parts.len() == limit {
            record_match(rt, o, s);
            return Ok(parts.into_array(rt).into());
        }
        (p, q) = (end, end);
        rt.tick()?;
        rt.check_memory()?;
    }
    if found {
        record_match(rt, o, s);
    }
    let rest = rt.substring(s, p, size);
    parts.push(rt, rest.into());
    Ok(parts.into_array(rt).into())
}

/// The same without a limit. The separators are the matches that a global
/// expression has, but for empty ones where a part would begin, and at the end.
fn split_everywhere(
    rt: &mut Runtime,
    o: Object,
    compiled: Internal<Compiled>,
    s: JsString,
) -> Result {
    let mut again = None;
    match rt.regexp.memo.find(s, compiled, SPLIT) {
        Found::Known(n) => {
            return Ok(recall(rt, n, o, s, |rt, values| {
                rt.new_array_from(values).into()
            }));
        }
        Found::Again(n) => again = Some(n),
        Found::New => {}
    }
    let size = s.len();
    let mut found = all_matches(rt, compiled, s, false)?;
    let slots = 2 * (compiled.capture_count() + 1);
    // Nothing looks for one at the very end.
    if let Some(last) = found.len().checked_sub(slots)
        && found[last] as usize >= size
    {
        found.truncate(last);
    }
    record_last(rt, o, compiled, s, &found);
    let array = rt.new_array();
    rt.reserve_elements(array, found.len() / 2 + 1);
    let mut p = 0;
    for m in found.chunks_exact(slots) {
        let (start, end) = (m[0] as usize, m[1] as usize);
        if end == p {
            continue;
        }
        let part = rt.substring(s, p, start);
        rt.push_element(array, part.into());
        for i in 1..slots / 2 {
            let value = capture_in(rt, s, m, i);
            rt.push_element(array, value);
        }
        p = end;
        rt.check_memory()?;
    }
    let rest = rt.substring(s, p, size);
    rt.push_element(array, rest.into());
    array.set_array_length(array.elements().len() as u32);
    if let Some(n) = again {
        let last = last_of(&found, slots);
        let memo = &mut rt.regexp.memo;
        memo.store(n, s, compiled, SPLIT, array.elements(), last);
    }
    recycle(rt, found);
    Ok(array.into())
}

// --- matchAll --------------------------------------------------------------------------------------

/// State of a `%RegExpStringIteratorPrototype%` object.
pub struct MatchIterator {
    matcher: Object,
    string: JsString,
    global: bool,
    full_unicode: bool,
    done: bool,
}
impl NativeData for MatchIterator {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.matcher.into(), self.string.into()]);
    }
}

pub(crate) fn init_iterator(rt: &mut Runtime) {
    let which = Intrinsic::RegExpStringIteratorPrototype;
    let proto = rt.new_prototype(which, Intrinsic::IteratorPrototype, 2);
    let next = rt.define_method_fn(proto, "next", 0, match_iterator_next, 0);
    rt.realm.set(Intrinsic::RegExpStringIteratorNext, next);
    rt.define_tag(proto, "RegExp String Iterator");
}

pub fn symbol_match_all(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "[Symbol.matchAll]")?;
    let string = rt.to_string(args.get(0))?;
    if pristine(rt, o.into()).is_some() && regexp::has_pristine_species(rt) {
        return match_all(rt, o, string);
    }
    let default = rt.intrinsic(Intrinsic::RegExpConstructor);
    let ctor = rt.species_constructor(o, default)?;
    let flags = flags_of(rt, o)?;
    let matcher = rt.construct(ctor, &[o.into(), flags.into()], ctor)?;
    let matcher = matcher.as_object().expect("constructors return objects");
    let index = rt.get(o, rt.names.last_index)?;
    let index = rt.to_length(index)? as f64;
    rt.set(matcher, rt.names.last_index, index.into())?;
    let data = MatchIterator {
        matcher,
        string,
        global: contains(flags, b"g"),
        full_unicode: contains(flags, b"uv"),
        done: false,
    };
    let proto = rt.intrinsic(Intrinsic::RegExpStringIteratorPrototype);
    Ok(rt.new_native(Some(proto), data).into())
}

/// `matchAll` of a pristine RegExp with a pristine constructor.
pub fn match_all(rt: &mut Runtime, o: Object, string: JsString) -> Result {
    let compiled = compiled_of(o);
    let index = rt.to_length(last_index(rt, o))? as f64;
    let matcher = new_instance(rt, compiled);
    rt.set(matcher, rt.names.last_index, index.into())?;
    let data = MatchIterator {
        matcher,
        string,
        global: compiled.flags.global,
        full_unicode: compiled.flags.full_unicode(),
        done: false,
    };
    let proto = rt.intrinsic(Intrinsic::RegExpStringIteratorPrototype);
    Ok(rt.new_native(Some(proto), data).into())
}

fn match_iterator_next(rt: &mut Runtime, args: &Args) -> Result {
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

/// The next result of a `matchAll` iterator. `None` for other objects.
pub(crate) fn step(rt: &mut Runtime, iterator: Object) -> Option<Result<Option<Value>>> {
    let mut data = iterator.data::<MatchIterator>()?;
    if data.done {
        return Some(Ok(None));
    }
    // An error ends the iteration, so it counts as done until all went well.
    data.done = true;
    let (matcher, s) = (data.matcher, data.string);
    if pristine_for_exec(rt, matcher.into()).is_some() {
        let compiled = match exec_raw(rt, matcher, s) {
            Ok(Some(compiled)) => compiled,
            Ok(None) => return Some(Ok(None)),
            Err(throw) => return Some(Err(throw)),
        };
        if data.global {
            let (start, end) = (rt.regexp.captures[0], rt.regexp.captures[1]);
            // An expression with `g` or `y` has moved the index to `end`.
            if start == end
                && let Err(throw) = step_over_empty(rt, matcher, s, data.full_unicode)
            {
                return Some(Err(throw));
            }
            data.done = false;
        }
        return Some(Ok(Some(result_array(rt, compiled, s).into())));
    }
    let result = match regexp_exec(rt, matcher, s) {
        Ok(result) => result,
        Err(throw) => return Some(Err(throw)),
    };
    let Some(o) = result.as_object() else {
        return Some(Ok(None));
    };
    if data.global {
        if let Err(throw) = step_past(rt, matcher, s, o, data.full_unicode) {
            return Some(Err(throw));
        }
        data.done = false;
    }
    Some(Ok(Some(result)))
}

/// Makes sure that the search after `result` starts further on.
fn step_past(
    rt: &mut Runtime,
    matcher: Object,
    s: JsString,
    result: Object,
    full_unicode: bool,
) -> Result<()> {
    let matched = rt.get(result, PropertyKey::index(0))?;
    if rt.to_string(matched)?.is_empty() {
        step_over_empty(rt, matcher, s, full_unicode)?;
    }
    Ok(())
}
