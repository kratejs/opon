//! Methods that look for or join elements and call nothing in the usual case.

use super::{
    dense_get, get, get_present, is_dense, number, skip_holes, skip_holes_down, this_object,
};
use crate::convert::{same_value_zero, strict_equals};
use crate::function::{Args, is_callable};
use crate::object::Object;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::string::{MAX_LENGTH, StringBuilder};
use crate::value::Value;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 5] = {
    use crate::simple::Simple;
    [
        (includes, Simple::Search),
        (index_of, Simple::Search),
        (last_index_of, Simple::Search),
        (at, Simple::PlainArray),
        (join, Simple::Join),
    ]
};

pub(super) fn init(rt: &mut Runtime, proto: Object) {
    rt.define_methods(
        proto,
        &[
            ("at", 1, at),
            ("includes", 1, includes),
            ("indexOf", 1, index_of),
            ("join", 1, join),
            ("lastIndexOf", 1, last_index_of),
            ("toLocaleString", 0, to_locale_string),
        ],
    );
    let to_string = rt.define_method_fn(proto, "toString", 0, to_string, 0);
    rt.realm.set(Intrinsic::ArrayToString, to_string);
}

pub(super) fn at(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "at")?;
    let length = rt.length_of(o)?;
    let relative = rt.to_integer(args.get(0))?;
    let k = if relative >= 0.0 {
        relative
    } else {
        length as f64 + relative
    };
    if k < 0.0 || k >= length as f64 {
        return Ok(Value::UNDEFINED);
    }
    get(rt, o, k as u64)
}

/// The position of `target` in `values` by strict equality.
fn find(values: &[Value], target: Value) -> Option<usize> {
    if target.is_number() {
        let n = target.as_number();
        if n.is_nan() {
            return None;
        }
        // An integer may be stored either way.
        let (int, double) = (Value::number(n), Value::double(n));
        if n == 0.0 {
            return values
                .iter()
                .position(|v| v.is_number() && v.as_number() == 0.0);
        }
        return values.iter().position(|&v| v == int || v == double);
    }
    if let Some(target) = target.as_string() {
        let length = target.len();
        return values.iter().position(|v| {
            v.as_string()
                .is_some_and(|s| s == target || s.len() == length && s.equals(target))
        });
    }
    if target.is_bigint() {
        return values.iter().position(|&v| strict_equals(v, target));
    }
    values.iter().position(|&v| v == target)
}

fn index_of(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "indexOf")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    if length == 0 {
        return Ok(Value::int(-1));
    }
    let target = args.get(0);
    let mut k = rt.relative_index(args.get(1), length, 0)?;
    if is_dense(rt, o) {
        // The conversion above may have shortened the array.
        let from = o.elements().get(k as usize..).unwrap_or(&[]);
        return Ok(match find(from, target) {
            Some(i) if k + (i as u64) < length => number(k + i as u64),
            _ => Value::int(-1),
        });
    }
    while k < length {
        match get_present(rt, o, k)? {
            Some(value) if strict_equals(value, target) => return Ok(number(k)),
            Some(_) => k += 1,
            None => k = skip_holes(rt, o, k + 1, length),
        }
    }
    Ok(Value::int(-1))
}

fn last_index_of(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "lastIndexOf")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    if length == 0 {
        return Ok(Value::int(-1));
    }
    let target = args.get(0);
    let mut end = length;
    if args.len() > 1 {
        let n = rt.to_integer(args.get(1))?;
        let last = if n >= 0.0 {
            n.min(length as f64 - 1.0)
        } else {
            length as f64 + n
        };
        if last < 0.0 {
            return Ok(Value::int(-1));
        }
        end = last as u64 + 1;
    }
    if is_dense(rt, o) {
        let elements = o.elements();
        let until = &elements[..elements.len().min(end as usize)];
        let found = until.iter().rposition(|&v| strict_equals(v, target));
        return Ok(found.map_or(Value::int(-1), |i| number(i as u64)));
    }
    while end > 0 {
        match get_present(rt, o, end - 1)? {
            Some(value) if strict_equals(value, target) => return Ok(number(end - 1)),
            Some(_) => end -= 1,
            None => end = skip_holes_down(rt, o, end - 1),
        }
    }
    Ok(Value::int(-1))
}

fn includes(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "includes")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    if length == 0 {
        return Ok(Value::FALSE);
    }
    let target = args.get(0);
    let mut k = rt.relative_index(args.get(1), length, 0)?;
    if is_dense(rt, o) {
        let all = o.elements();
        let from = &all[(k as usize).min(all.len())..(length as usize).min(all.len())];
        let found = if target.is_undefined() {
            // A hole counts, and so does every position past the elements.
            (all.len() as u64) < length && k < length
                || from.iter().any(|v| v.is_undefined() || v.is_empty())
        } else if target == Value::NAN {
            from.contains(&Value::NAN)
        } else {
            find(from, target).is_some()
        };
        return Ok(found.into());
    }
    while k < length {
        if same_value_zero(get(rt, o, k)?, target) {
            return Ok(Value::TRUE);
        }
        k += 1;
    }
    Ok(Value::FALSE)
}

// --- Strings -------------------------------------------------------------------------

/// Appends what `join` shows for an element.
#[inline]
fn append(rt: &mut Runtime, out: &mut StringBuilder, value: Value) -> Result<()> {
    if value.is_int() {
        let mut buffer = [0; 11];
        out.push_text(crate::string::Text::Latin1(format_int(
            value.as_int(),
            &mut buffer,
        )));
    } else if !value.is_nullish() {
        let s = rt.to_string(value)?;
        out.push_text(s.text());
    }
    if out.len() > MAX_LENGTH {
        rt.throw_range("Invalid string length")
    } else {
        Ok(())
    }
}

pub(crate) fn format_int(n: i32, buffer: &mut [u8; 11]) -> &[u8] {
    let mut rest = n.unsigned_abs();
    let mut at = buffer.len();
    loop {
        at -= 1;
        buffer[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if n < 0 {
        at -= 1;
        buffer[at] = b'-';
    }
    &buffer[at..]
}

/// Runs `f` unless `o` is being joined already: an array inside itself shows
/// as nothing.
fn without_cycles(rt: &mut Runtime, o: Object, f: impl FnOnce(&mut Runtime) -> Result) -> Result {
    if rt.joining.contains(&o) {
        return Ok(rt.empty_string().into());
    }
    rt.check_stack()?;
    // The object stays reachable from the caller's stack.
    rt.joining.push(o);
    let result = f(rt);
    rt.joining.pop();
    result
}

fn join(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "join")?;
    without_cycles(rt, o, |rt| {
        let length = rt.length_of(o)?;
        rt.work(length as usize)?;
        let separator = match args.get(0) {
            Value::UNDEFINED => rt.char_string(b',' as u16),
            value => rt.to_string(value)?,
        };
        if (length.saturating_sub(1)).saturating_mul(separator.len() as u64) > MAX_LENGTH as u64 {
            return rt.throw_range("Invalid string length");
        }
        if length == 1
            && let Some(value) = dense_get(o, 0)
        {
            return if value.is_nullish() {
                Ok(rt.empty_string().into())
            } else {
                rt.to_string(value).map(Value::from)
            };
        }
        let mut out = StringBuilder::new();
        for k in 0..length {
            if k > 0 {
                out.push_text(separator.text());
            }
            let value = get(rt, o, k)?;
            append(rt, &mut out, value)?;
        }
        Ok(out.finish(rt).into())
    })
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "toString")?;
    let join = rt.get(o, rt.names.join)?;
    if is_callable(join) {
        return rt.call(join, o.into(), &[]);
    }
    let f = rt.intrinsic(Intrinsic::ObjectToString);
    rt.call(f.into(), o.into(), &[])
}

fn to_locale_string(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "toLocaleString")?;
    without_cycles(rt, o, |rt| {
        let length = rt.length_of(o)?;
        let key = rt.key("toLocaleString");
        // ECMA-402 passes its arguments on, ECMA-262 does not.
        let (global, intl) = (rt.realm.global, rt.key("Intl"));
        let extra = if rt.ordinary_own_property(global, intl).is_some() {
            &[args.get(0), args.get(1)][..]
        } else {
            &[]
        };
        let mut out = StringBuilder::new();
        for k in 0..length {
            if k > 0 {
                out.push_unit(b',' as u16);
            }
            let value = get(rt, o, k)?;
            if !value.is_nullish() {
                let text = rt.invoke(value, key, extra)?;
                let text = rt.to_string(text)?;
                append(rt, &mut out, text.into())?;
            }
        }
        Ok(out.finish(rt).into())
    })
}
