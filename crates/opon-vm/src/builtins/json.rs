//! `JSON`.

mod parse;
pub(crate) mod stringify;

use crate::cell::{Kind, flag};
use crate::error::ErrorKind;
use crate::function::{Args, is_callable};
use crate::object::NativeData;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::{JsString, Text};

pub(crate) fn init(rt: &mut Runtime) {
    let json = rt.new_object();
    rt.expect_properties(json, 5);
    rt.define_methods(
        json,
        &[
            ("isRawJSON", 1, is_raw_json),
            ("parse", 2, parse),
            ("rawJSON", 1, raw_json),
            ("stringify", 3, stringify::stringify),
        ],
    );
    rt.define_tag(json, "JSON");
    rt.realm.set(crate::realm::Intrinsic::Json, json);
}

fn parse(rt: &mut Runtime, args: &Args) -> Result {
    let source = rt.to_string(args.get(0))?;
    let result = if is_callable(args.get(1)) {
        parse::parse_with_reviver(rt, source, args.get(1))
    } else {
        parse::parse(rt, source, None)
    };
    crate::heap::keep_alive(source);
    result
}

impl Runtime {
    /// `JSON.parse(source)`, for hosts.
    pub fn parse_json(&mut self, source: JsString) -> Result {
        let result = parse::parse(self, source, None);
        crate::heap::keep_alive(source);
        result
    }
}

/// Marks an object made by `JSON.rawJSON`.
struct RawJson;
impl NativeData for RawJson {
    const KIND: Kind = Kind::Native;
}

fn raw_json(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    let text = s.text();
    let is_space = |unit: Option<u16>| matches!(unit, None | Some(0x09 | 0x0A | 0x0D | 0x20));
    if is_space(text.get(0)) || is_space(text.get(text.len().wrapping_sub(1))) {
        return rt.throw_error(ErrorKind::Syntax, "Invalid value for JSON.rawJSON");
    }
    if [b'{' as u16, b'[' as u16].contains(&text.at(0)) {
        return rt.throw_error(ErrorKind::Syntax, "Invalid value for JSON.rawJSON");
    }
    parse::parse(rt, s, None)?;
    let o = rt.new_native(None, RawJson);
    let key = rt.key("rawJSON");
    rt.add_slot(o, key, s.into(), attr::ENUMERABLE);
    o.set_flag(flag::NON_EXTENSIBLE);
    Ok(o.into())
}

fn is_raw_json(_: &mut Runtime, args: &Args) -> Result {
    let o = args.get(0).as_object();
    Ok(o.is_some_and(|o| o.data::<RawJson>().is_some()).into())
}

/// A code unit of the text to parse or quote.
trait Unit: opon_num::parse::Unit {
    fn text(slice: &[Self]) -> Text<'_>;
    /// The unit with this value, if there is one.
    fn from_code(code: u16) -> Option<Self>;
    /// The position of the first unit at or after `from` that a JSON string
    /// cannot hold as it is: a quote, a backslash or a control character.
    fn find_special(slice: &[Self], from: usize) -> usize;
}

#[inline(always)]
fn is_special(c: u32) -> bool {
    c < 0x20 || c == b'"' as u32 || c == b'\\' as u32
}

impl Unit for u8 {
    #[inline(always)]
    fn text(slice: &[u8]) -> Text<'_> {
        Text::Latin1(slice)
    }
    #[inline(always)]
    fn from_code(code: u16) -> Option<u8> {
        u8::try_from(code).ok()
    }
    #[inline(always)]
    fn find_special(slice: &[u8], from: usize) -> usize {
        const ONES: u64 = u64::from_ne_bytes([1; 8]);
        const HIGH: u64 = ONES << 7;
        const QUOTES: u64 = ONES * b'"' as u64;
        const BACKSLASHES: u64 = ONES * b'\\' as u64;
        #[inline(always)]
        fn first(x: u64) -> Option<usize> {
            // The high bit of each byte that is zero in `v`. Borrows can set
            // wrong bits, but only above a right one.
            let zero = |v: u64| v.wrapping_sub(ONES) & !v & HIGH;
            let control = x.wrapping_sub(ONES * 0x20) & !x & HIGH;
            let found = control | zero(x ^ QUOTES) | zero(x ^ BACKSLASHES);
            (found != 0).then(|| found.trailing_zeros() as usize / 8)
        }
        let mut i = from;
        while let Some(chunk) = slice.get(i..i + 8) {
            if let Some(n) = first(u64::from_le_bytes(chunk.try_into().unwrap())) {
                return i + n;
            }
            i += 8;
        }
        let rest = slice.len() - i;
        if rest == 0 {
            return i;
        }
        if let Some(chunk) = slice.last_chunk::<8>() {
            // Shifting out what was seen shifts in zeros, which end the search
            // at the end of the text.
            let x = u64::from_le_bytes(*chunk) >> (8 * (8 - rest));
            return i + first(x).unwrap_or(rest);
        }
        while i < slice.len() && !is_special(slice[i] as u32) {
            i += 1;
        }
        i
    }
}
impl Unit for u16 {
    fn text(slice: &[u16]) -> Text<'_> {
        Text::Utf16(slice)
    }
    fn from_code(code: u16) -> Option<u16> {
        Some(code)
    }
    fn find_special(slice: &[u16], from: usize) -> usize {
        slice[from..]
            .iter()
            .position(|&u| is_special(u as u32))
            .map_or(slice.len(), |n| from + n)
    }
}
