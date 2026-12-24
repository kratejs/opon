//! Properties of the global object that belong to no other module.

use crate::error::ErrorKind;
use crate::function::Args;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::{StringBuilder, Text};
use crate::value::Value;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 8] = {
    use crate::simple::Simple;
    [
        (parse_int, Simple::Primitives),
        (parse_float, Simple::Primitives),
        (is_nan, Simple::Primitives),
        (is_finite, Simple::Primitives),
        (decode_uri, Simple::Primitives),
        (decode_component, Simple::Primitives),
        (encode_uri, Simple::Primitives),
        (encode_component, Simple::Primitives),
    ]
};

pub(crate) fn init(rt: &mut Runtime) {
    let global = rt.realm.global;
    let this = rt.realm.global_this;
    rt.define_builtin(global, "globalThis", this, attr::HIDDEN);
    rt.define_builtin(global, "undefined", Value::UNDEFINED, attr::NONE);
    rt.define_builtin(global, "NaN", Value::NAN, attr::NONE);
    rt.define_builtin(global, "Infinity", Value::double(f64::INFINITY), attr::NONE);
    let eval = rt.define_method_fn(global, "eval", 1, eval, 0);
    rt.realm.set(Intrinsic::Eval, eval);
    let parse_int = rt.define_method_fn(global, "parseInt", 2, parse_int, 0);
    rt.realm.set(Intrinsic::ParseInt, parse_int);
    let parse_float = rt.define_method_fn(global, "parseFloat", 1, parse_float, 0);
    rt.realm.set(Intrinsic::ParseFloat, parse_float);
    rt.define_methods(
        global,
        &[
            ("isNaN", 1, is_nan),
            ("isFinite", 1, is_finite),
            ("decodeURI", 1, decode_uri),
            ("decodeURIComponent", 1, decode_component),
            ("encodeURI", 1, encode_uri),
            ("encodeURIComponent", 1, encode_component),
            ("escape", 1, escape),
            ("unescape", 1, unescape),
        ],
    );
}

fn decode_uri(rt: &mut Runtime, args: &Args) -> Result {
    decode(rt, args, RESERVED)
}

fn decode_component(rt: &mut Runtime, args: &Args) -> Result {
    decode(rt, args, b"")
}

fn encode_uri(rt: &mut Runtime, args: &Args) -> Result {
    encode(rt, args, const { kept(RESERVED) })
}

fn encode_component(rt: &mut Runtime, args: &Args) -> Result {
    encode(rt, args, const { kept(b"") })
}

/// `eval` when not called directly. Direct calls never get here.
fn eval(rt: &mut Runtime, args: &Args) -> Result {
    rt.indirect_eval(args.get(0))
}

fn parse_int(rt: &mut Runtime, args: &Args) -> Result {
    let value = args.get(0);
    if value.is_int() && args.get(1).is_undefined() {
        return Ok(value);
    }
    let s = rt.to_string(value)?;
    let radix = rt.to_int32(args.get(1))?;
    let n = match s.text() {
        Text::Latin1(t) => opon_num::parse::parse_int(t, radix),
        Text::Utf16(t) => opon_num::parse::parse_int(t, radix),
    };
    Ok(n.into())
}

fn parse_float(rt: &mut Runtime, args: &Args) -> Result {
    let value = args.get(0);
    if value.is_int() {
        return Ok(value);
    }
    let s = rt.to_string(value)?;
    let n = match s.text() {
        Text::Latin1(t) => opon_num::parse::parse_float(t),
        Text::Utf16(t) => opon_num::parse::parse_float(t),
    };
    Ok(n.into())
}

fn is_nan(rt: &mut Runtime, args: &Args) -> Result {
    Ok(rt.to_number(args.get(0))?.is_nan().into())
}
fn is_finite(rt: &mut Runtime, args: &Args) -> Result {
    Ok(rt.to_number(args.get(0))?.is_finite().into())
}

// ---------------------------------------------------------------------------
// URIs

/// What `encodeURI` leaves alone and `decodeURI` leaves encoded, besides
/// letters, digits and marks.
const RESERVED: &[u8] = b";/?:@&=+$,#";
const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn push_escape(out: &mut Vec<u8>, byte: u8) {
    out.extend([b'%', HEX[byte as usize >> 4], HEX[byte as usize & 15]]);
}

/// The characters that stay as they are, a bit for each: letters, digits, some
/// marks and `extra`.
const fn kept(extra: &[u8]) -> u128 {
    let (mut set, mut c) = (0, 0);
    while c < 128 {
        if (c as u8).is_ascii_alphanumeric() {
            set |= 1 << c;
        }
        c += 1;
    }
    let marks = b"-_.!~*'()";
    let mut i = 0;
    while i < marks.len() {
        set |= 1 << marks[i];
        i += 1;
    }
    i = 0;
    while i < extra.len() {
        set |= 1 << extra[i];
        i += 1;
    }
    set
}

fn encode(rt: &mut Runtime, args: &Args, kept: u128) -> Result {
    let s = rt.to_string(args.get(0))?;
    rt.work(s.len())?;
    let is_kept = |c: u32| c < 0x80 && kept >> c & 1 != 0;
    let text = s.text();
    let mut out;
    if let Text::Latin1(t) = text {
        let Some(first) = t.iter().position(|&c| !is_kept(c as u32)) else {
            return Ok(s.into());
        };
        out = Vec::with_capacity(t.len() + t.len() / 2 + 8);
        out.extend_from_slice(&t[..first]);
        for &c in &t[first..] {
            if is_kept(c as u32) {
                out.push(c);
            } else if c < 0x80 {
                push_escape(&mut out, c);
            } else {
                push_escape(&mut out, 0xC0 | c >> 6);
                push_escape(&mut out, 0x80 | c & 0x3F);
            }
        }
        return finish(rt, out);
    }
    out = Vec::with_capacity(text.len() + text.len() / 2);
    for c in text.code_points() {
        if is_kept(c) {
            out.push(c as u8);
            continue;
        }
        let Some(c) = char::from_u32(c) else {
            return rt.throw_error(ErrorKind::Uri, "URI malformed");
        };
        c.encode_utf8(&mut [0; 4])
            .bytes()
            .for_each(|b| push_escape(&mut out, b));
    }
    finish(rt, out)
}

/// Makes a string whose length may have grown past the limit.
fn finish(rt: &mut Runtime, text: Vec<u8>) -> Result {
    if text.len() > crate::string::MAX_LENGTH {
        return rt.throw_range("Invalid string length");
    }
    Ok(rt.new_latin1(&text).into())
}

/// The value of `count` hexadecimal digits at `i`.
fn hex(text: Text, i: usize, count: usize) -> Option<u32> {
    let mut n = 0;
    for k in i..i + count {
        n = n << 4 | char::from_u32(text.get(k)? as u32)?.to_digit(16)?;
    }
    Some(n)
}

fn decode(rt: &mut Runtime, args: &Args, kept: &[u8]) -> Result {
    let s = rt.to_string(args.get(0))?;
    rt.work(s.len())?;
    let text = s.text();
    let percent = Text::Latin1(b"%");
    let Some(first) = text.find(percent, 0) else {
        return Ok(s.into());
    };
    let mut out = StringBuilder::new();
    out.push_text(text.slice(0, first));
    let mut i = first;
    while i < text.len() {
        if text.at(i) != b'%' as u16 {
            out.push_unit(text.at(i));
            i += 1;
            continue;
        }
        let Some((c, used)) = decode_char(text, i) else {
            return rt.throw_error(ErrorKind::Uri, "URI malformed");
        };
        if c < 0x80 && kept.contains(&(c as u8)) {
            out.push_text(text.slice(i, i + used));
        } else {
            out.push_code_point(c);
        }
        i += used;
    }
    Ok(out.finish(rt).into())
}

/// Reads one character written as `%XX` for each byte of its UTF-8.
fn decode_char(text: Text, i: usize) -> Option<(u32, usize)> {
    let mut bytes = [0u8; 4];
    bytes[0] = hex(text, i + 1, 2)? as u8;
    let count = match bytes[0] {
        0..0x80 => 1,
        0xC0..0xE0 => 2,
        0xE0..0xF0 => 3,
        0xF0..0xF8 => 4,
        _ => return None,
    };
    for (k, byte) in bytes.iter_mut().enumerate().take(count).skip(1) {
        if text.get(i + 3 * k)? != b'%' as u16 {
            return None;
        }
        *byte = hex(text, i + 3 * k + 1, 2)? as u8;
    }
    // This also refuses surrogates and overlong forms.
    let c = std::str::from_utf8(&bytes[..count]).ok()?.chars().next()?;
    Some((c as u32, 3 * count))
}

fn escape(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    let mut out = Vec::with_capacity(s.len());
    for unit in s.text().units() {
        match u8::try_from(unit) {
            Ok(c) if c.is_ascii_alphanumeric() || b"@*_+-./".contains(&c) => out.push(c),
            Ok(c) => push_escape(&mut out, c),
            Err(_) => {
                out.extend(b"%u");
                (0..4)
                    .rev()
                    .for_each(|k| out.push(HEX[(unit >> (4 * k)) as usize & 15]));
            }
        }
    }
    finish(rt, out)
}

fn unescape(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    let text = s.text();
    let mut out = StringBuilder::new();
    let mut i = 0;
    while i < text.len() {
        let unit = text.at(i);
        i += 1;
        if unit == b'%' as u16 {
            if text.get(i) == Some(b'u' as u16)
                && let Some(n) = hex(text, i + 1, 4)
            {
                out.push_unit(n as u16);
                i += 5;
                continue;
            }
            if let Some(n) = hex(text, i, 2) {
                out.push_unit(n as u16);
                i += 2;
                continue;
            }
        }
        out.push_unit(unit);
    }
    Ok(out.finish(rt).into())
}
