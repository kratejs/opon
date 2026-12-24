//! Completion: names that exist where the cursor is. Never runs getters or
//! other code of the program.

use super::highlight;
use opon_vm::cell::Kind;
use opon_vm::object::Object;
use opon_vm::props::KeyFilter;
use opon_vm::{Runtime, Value};

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

/// What can stand at the end of `text`, and how much of it is there already.
pub fn complete(rt: &mut Runtime, text: &str) -> (Vec<String>, usize) {
    let start = text.rfind(|c| !is_word(c)).map_or(0, |i| {
        i + text[i..].chars().next().map_or(1, char::len_utf8)
    });
    let (before, prefix) = text.split_at(start);
    let mut names = Vec::new();
    if let Some(path) = before
        .strip_suffix("?.")
        .or_else(|| before.strip_suffix('.'))
    {
        if let Some(value) = value_of(rt, path) {
            collect(rt, value, &mut names);
        }
    } else if prefix.is_empty() {
        return (names, 0);
    } else {
        names.extend(highlight::keywords().map(String::from));
        let (global, lexicals) = (rt.realm.global, rt.realm.lexicals);
        collect(rt, global.into(), &mut names);
        collect(rt, lexicals.into(), &mut names);
    }
    names.retain(|n| {
        n.starts_with(prefix)
            && n.chars().all(is_word)
            && !n.starts_with(|c: char| c.is_ascii_digit())
    });
    names.sort();
    names.dedup();
    (names, prefix.len())
}

/// The value of `a.b.c` at the end of a text.
fn value_of(rt: &mut Runtime, text: &str) -> Option<Value> {
    let start = text.rfind(|c| !is_word(c) && c != '.').map_or(0, |i| {
        i + text[i..].chars().next().map_or(1, char::len_utf8)
    });
    let path = &text[start..];
    if path.is_empty() {
        // Behind a literal.
        return match text.chars().last()? {
            '"' | '\'' | '`' => Some(rt.empty_string().into()),
            ']' => Some(rt.new_array().into()),
            '/' => Some(
                rt.intrinsic(opon_vm::realm::Intrinsic::RegExpPrototype)
                    .into(),
            ),
            _ => None,
        };
    }
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut value = if first.starts_with(|c: char| c.is_ascii_digit()) {
        Value::ZERO
    } else {
        let (global, lexicals) = (rt.realm.global, rt.realm.lexicals);
        peek(rt, lexicals.into(), first).or_else(|| peek(rt, global.into(), first))?
    };
    for part in parts {
        value = peek(rt, value, part)?;
    }
    Some(value)
}

fn object_of(rt: &mut Runtime, value: Value) -> Option<Object> {
    match value.as_object() {
        Some(o) => Some(o),
        None if value.is_nullish() || value.is_empty() => None,
        None => Some(rt.prototype_of_primitive(value)),
    }
}

/// The object, then its prototypes. Stops at proxies, which would run code.
fn chain(rt: &mut Runtime, value: Value) -> Vec<Object> {
    let mut out = Vec::new();
    let mut next = object_of(rt, value);
    while let Some(o) = next {
        if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) || out.len() > 64 {
            break;
        }
        // Each is alive as long as the one before it.
        out.push(o);
        next = rt.get_prototype_of(o).ok().flatten();
    }
    out
}

fn peek(rt: &mut Runtime, value: Value, name: &str) -> Option<Value> {
    let key = rt.key(name);
    for o in chain(rt, value) {
        match rt.get_own_property(o, key) {
            Ok(Some(p)) if p.accessor().is_none() => return Some(p.value),
            Ok(Some(_)) => return None,
            Ok(None) => {}
            Err(_) => {
                rt.catch_any();
                return None;
            }
        }
    }
    None
}

fn collect(rt: &mut Runtime, value: Value, out: &mut Vec<String>) {
    for o in chain(rt, value) {
        if o.kind() == Kind::TypedArray {
            continue;
        }
        let Ok(keys) = rt.own_keys(o, KeyFilter::Strings) else {
            rt.catch_any();
            continue;
        };
        out.extend(
            keys.iter()
                .filter_map(|k| k.as_string())
                .map(|s| s.to_rust_string()),
        );
    }
}

/// The longest beginning that all have.
pub fn common_prefix(names: &[String]) -> &str {
    let Some(first) = names.first() else {
        return "";
    };
    let mut length = first.len();
    for name in names {
        length = first
            .char_indices()
            .zip(name.chars())
            .find(|((_, a), b)| a != b)
            .map_or(first.len().min(name.len()), |((i, _), _)| i)
            .min(length);
    }
    &first[..length]
}
