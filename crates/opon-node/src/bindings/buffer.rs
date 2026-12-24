//! `buffer`: the byte work of `Buffer`.

use crate::encoding::{self, Encoding};
use crate::env::env;
use crate::support::{
    Binding, bool_arg, bytes_of, methods, number_arg, set_number, slice_of, throw_code,
};
use opon_vm::error::ErrorKind;
use opon_vm::string::{MAX_LENGTH, Text};
use opon_vm::typed_array::{BufferData, Bytes, Storage};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::cmp::Ordering;

pub static BINDING: Binding = Binding {
    name: "buffer",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("setBufferPrototype", |rt, args| {
                env(rt).buffer_prototype = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("atob", atob),
            ("btoa", btoa),
            ("byteLengthUtf8", |rt, args| {
                Ok(match args.get(0).as_string() {
                    Some(s) => encoding::utf8_length(s).into(),
                    None => return rt.throw_type("argument must be a string"),
                })
            }),
            ("copy", copy),
            ("compare", |rt, args| {
                let (Some(a), Some(b)) = (slice_of(args.get(0)), slice_of(args.get(1))) else {
                    return not_a_buffer(rt);
                };
                Ok(order(a[..].cmp(&b[..])))
            }),
            ("compareOffset", compare_offset),
            ("fill", fill),
            ("indexOfBuffer", index_of_buffer),
            ("indexOfNumber", index_of_number),
            ("indexOfString", index_of_string),
            ("copyArrayBuffer", copy_array_buffer),
            ("createUnsafeArrayBuffer", create_unsafe),
            ("swap16", |rt, args| swap::<2>(rt, args)),
            ("swap32", |rt, args| swap::<4>(rt, args)),
            ("swap64", |rt, args| swap::<8>(rt, args)),
            ("isUtf8", |rt, args| {
                is_valid(rt, args, |bytes| std::str::from_utf8(bytes).is_ok())
            }),
            ("isAscii", |rt, args| {
                is_valid(rt, args, |bytes| bytes.is_ascii())
            }),
            ("asciiSlice", |rt, args| slice(rt, args, Encoding::Ascii)),
            ("base64Slice", |rt, args| slice(rt, args, Encoding::Base64)),
            ("base64urlSlice", |rt, args| {
                slice(rt, args, Encoding::Base64Url)
            }),
            ("latin1Slice", |rt, args| slice(rt, args, Encoding::Latin1)),
            ("hexSlice", |rt, args| slice(rt, args, Encoding::Hex)),
            ("ucs2Slice", |rt, args| slice(rt, args, Encoding::Utf16)),
            ("utf8Slice", |rt, args| slice(rt, args, Encoding::Utf8)),
            ("base64Write", |rt, args| write(rt, args, Encoding::Base64)),
            ("base64urlWrite", |rt, args| {
                write(rt, args, Encoding::Base64Url)
            }),
            ("hexWrite", |rt, args| write(rt, args, Encoding::Hex)),
            ("ucs2Write", |rt, args| write(rt, args, Encoding::Utf16)),
            ("asciiWriteStatic", |rt, args| {
                write(rt, args, Encoding::Latin1)
            }),
            ("latin1WriteStatic", |rt, args| {
                write(rt, args, Encoding::Latin1)
            }),
            ("utf8WriteStatic", |rt, args| {
                write(rt, args, Encoding::Utf8)
            }),
            // Whether a buffer can be detached is up to `structuredClone` here.
            ("setDetachKey", |_, _| Ok(Value::UNDEFINED)),
        ],
    );
    set_number(rt, target, "kMaxLength", 9007199254740991.0);
    set_number(rt, target, "kStringMaxLength", MAX_LENGTH as f64);
    Ok(())
}

#[cold]
fn not_a_buffer<T>(rt: &mut Runtime) -> Result<T> {
    throw_code(
        rt,
        ErrorKind::Type,
        "ERR_INVALID_ARG_TYPE",
        "argument must be a buffer",
    )
}
#[cold]
fn out_of_range<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(rt, ErrorKind::Range, "ERR_OUT_OF_RANGE", message)
}
fn order(ordering: Ordering) -> Value {
    Value::int(ordering as i32)
}

/// `ParseArrayIndex`: an offset, or `default` for undefined.
fn index(rt: &mut Runtime, value: Value, default: usize) -> Result<usize> {
    if value.is_int() && value.as_int() >= 0 {
        return Ok(value.as_int() as usize);
    }
    if value.is_undefined() {
        return Ok(default);
    }
    let n = rt.to_integer(value)?;
    if n < 0.0 {
        return out_of_range(rt, "The value of \"offset\" is out of range.");
    }
    Ok(if n > usize::MAX as f64 {
        usize::MAX
    } else {
        n as usize
    })
}

fn slice(rt: &mut Runtime, args: &Args, encoding: Encoding) -> Result {
    let Some(bytes) = slice_of(args.get(0)) else {
        return not_a_buffer(rt);
    };
    if bytes.is_empty() {
        return Ok(rt.empty_string().into());
    }
    let start = index(rt, args.get(1), 0)?;
    let end = index(rt, args.get(2), bytes.len())?.min(bytes.len());
    let bytes = if start < end { &bytes[start..end] } else { &[] };
    encoding::decode(rt, bytes, encoding)
}

fn write(rt: &mut Runtime, args: &Args, encoding: Encoding) -> Result {
    let Some(s) = args.get(1).as_string() else {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_INVALID_ARG_TYPE",
            "argument must be a string",
        );
    };
    let Some(bytes) = slice_of(args.get(0)) else {
        return not_a_buffer(rt);
    };
    let offset = index(rt, args.get(2), 0)?;
    if offset > bytes.len() {
        return throw_code(
            rt,
            ErrorKind::Range,
            "ERR_BUFFER_OUT_OF_BOUNDS",
            "\"offset\" is outside of buffer bounds",
        );
    }
    let length = index(rt, args.get(3), bytes.len() - offset)?.min(bytes.len() - offset);
    Ok(encoding::write(s, &mut bytes[offset..offset + length], encoding).into())
}

/// (source, target, targetStart, sourceStart, count)
fn copy(rt: &mut Runtime, args: &Args) -> Result {
    let source = args.get(0).as_object().and_then(bytes_of);
    let target = args.get(1).as_object().and_then(bytes_of);
    let (Some((source, source_len)), Some((target, target_len))) = (source, target) else {
        return not_a_buffer(rt);
    };
    let to = (number_arg(args, 2) as usize).min(target_len);
    let from = (number_arg(args, 3) as usize).min(source_len);
    let count = (number_arg(args, 4) as usize)
        .min(source_len - from)
        .min(target_len - to);
    // SAFETY: both ranges are inside their buffers, which may overlap.
    unsafe { target.add(to).copy_from(source.add(from), count) };
    Ok(count.into())
}

/// (target, targetOffset, source, sourceOffset, count), all of array buffers.
fn copy_array_buffer(rt: &mut Runtime, args: &Args) -> Result {
    let target = args.get(0).as_object().and_then(bytes_of);
    let source = args.get(2).as_object().and_then(bytes_of);
    let (Some((source, source_len)), Some((target, target_len))) = (source, target) else {
        return not_a_buffer(rt);
    };
    let (to, from) = (number_arg(args, 1) as usize, number_arg(args, 3) as usize);
    let count = number_arg(args, 4) as usize;
    if to.saturating_add(count) > target_len || from.saturating_add(count) > source_len {
        return out_of_range(rt, "The range is outside of the buffer");
    }
    // SAFETY: as in `copy`.
    unsafe { target.add(to).copy_from(source.add(from), count) };
    Ok(Value::UNDEFINED)
}

/// (source, target, targetStart, sourceStart, targetEnd, sourceEnd)
fn compare_offset(rt: &mut Runtime, args: &Args) -> Result {
    let (Some(source), Some(target)) = (slice_of(args.get(0)), slice_of(args.get(1))) else {
        return not_a_buffer(rt);
    };
    let target_start = index(rt, args.get(2), 0)?;
    let source_start = index(rt, args.get(3), 0)?;
    let target_length = index(rt, args.get(4), target.len())?;
    let source_length = index(rt, args.get(5), source.len())?;
    if source_start > source.len() {
        return out_of_range(rt, "The value of \"sourceStart\" is out of range.");
    }
    if target_start > target.len() {
        return out_of_range(rt, "The value of \"targetStart\" is out of range.");
    }
    let part = |bytes: &'static [u8], start: usize, end: usize| {
        &bytes[start..end.max(start).min(bytes.len())]
    };
    // The library passes ends.
    let source = part(source, source_start, source_length);
    let target = part(target, target_start, target_length);
    Ok(order(source.cmp(target)))
}

/// (buffer, value, offset, end, encoding). -2 means out of bounds, -1 that
/// there is nothing to fill with.
fn fill(rt: &mut Runtime, args: &Args) -> Result {
    let Some(bytes) = slice_of(args.get(0)) else {
        return not_a_buffer(rt);
    };
    let start = index(rt, args.get(2), 0)?;
    let end = index(rt, args.get(3), bytes.len())?;
    if start >= end {
        return Ok(Value::UNDEFINED);
    }
    if end > bytes.len() {
        return Ok(Value::int(-2));
    }
    let bytes = &mut bytes[start..end];
    let value = args.get(1);
    let pattern = if let Some(s) = value.as_string() {
        encoding::encode(s, Encoding::from_value(args.get(4), Encoding::Utf8))
    } else if let Some(pattern) = slice_of(value) {
        pattern.to_vec()
    } else {
        bytes.fill(rt.to_uint32(value)? as u8);
        return Ok(Value::UNDEFINED);
    };
    if pattern.is_empty() {
        return Ok(Value::int(-1));
    }
    if let [byte] = pattern[..] {
        bytes.fill(byte);
        return Ok(Value::UNDEFINED);
    }
    // Doubles what is there already.
    let mut done = pattern.len().min(bytes.len());
    bytes[..done].copy_from_slice(&pattern[..done]);
    while done < bytes.len() {
        let count = done.min(bytes.len() - done);
        bytes.copy_within(..count, done);
        done += count;
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Searching

/// Where a search begins, or the answer if there is nothing to search.
fn start_of(
    length: usize,
    offset: f64,
    needle: usize,
    forward: bool,
) -> std::result::Result<usize, i64> {
    let length = length as i64;
    let offset = if offset.is_nan() {
        if forward { 0 } else { length }
    } else {
        offset as i64
    };
    let mut start = if offset < 0 { offset + length } else { offset };
    if start < 0 {
        if !forward {
            return Err(-1);
        }
        start = 0;
    }
    if needle == 0 {
        return Err(start.min(length));
    }
    if start >= length {
        if forward {
            return Err(-1);
        }
        start = length - 1;
    }
    Ok(start as usize)
}

/// Finds `needle` at a multiple of `step` bytes from the start.
fn search(bytes: &[u8], needle: &[u8], offset: f64, end: usize, forward: bool, step: usize) -> i64 {
    let bytes = &bytes[..end.min(bytes.len())];
    let start = match start_of(bytes.len(), offset, needle.len(), forward) {
        Ok(start) => start,
        Err(answer) => return answer,
    };
    if needle.len() > bytes.len() {
        return -1;
    }
    let last = bytes.len() - needle.len();
    let is_match = |&i: &usize| bytes[i..].starts_with(needle);
    let found = if !forward {
        (0..=start.min(last))
            .rev()
            .filter(|i| i % step == 0)
            .find(is_match)
    } else if step == 1 {
        find(&bytes[start..], needle).map(|i| i + start)
    } else {
        (start.next_multiple_of(step)..=last)
            .step_by(step)
            .find(is_match)
    };
    found.map_or(-1, |i| i as i64)
}

/// The first place of `needle`, by looking for its first byte with `memchr`.
fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut from = 0;
    while from + needle.len() <= bytes.len() {
        let rest = &bytes[from..=bytes.len() - needle.len()];
        // SAFETY: a valid slice.
        let found = unsafe { libc::memchr(rest.as_ptr().cast(), first as i32, rest.len()) };
        if found.is_null() {
            return None;
        }
        let at = from + (found as usize - rest.as_ptr() as usize);
        if bytes[at..].starts_with(needle) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

fn end_arg(args: &Args, i: usize) -> usize {
    let end = args.get(i);
    if end.is_number() && end.as_number() >= 0.0 {
        end.as_number() as usize
    } else {
        usize::MAX
    }
}

/// (buffer, string, offset, encoding, forward, end)
fn index_of_string(rt: &mut Runtime, args: &Args) -> Result {
    let Some(bytes) = slice_of(args.get(0)) else {
        return not_a_buffer(rt);
    };
    let Some(s) = args.get(1).as_string() else {
        return rt.throw_type("argument must be a string");
    };
    let encoding = Encoding::from_value(args.get(3), Encoding::Utf8);
    let needle = encoding::encode(s, encoding);
    if needle.is_empty() && !s.is_empty() {
        return Ok(Value::int(-1));
    }
    let step = if encoding == Encoding::Utf16 { 2 } else { 1 };
    let (offset, end) = (number_arg(args, 2), end_arg(args, 5));
    Ok((search(bytes, &needle, offset, end, bool_arg(args, 4), step) as f64).into())
}
fn index_of_buffer(rt: &mut Runtime, args: &Args) -> Result {
    let (Some(bytes), Some(needle)) = (slice_of(args.get(0)), slice_of(args.get(1))) else {
        return not_a_buffer(rt);
    };
    let encoding = Encoding::from_value(args.get(3), Encoding::Utf8);
    let step = if encoding == Encoding::Utf16 { 2 } else { 1 };
    let (offset, end) = (number_arg(args, 2), end_arg(args, 5));
    if step == 2 && needle.len() < 2 && !needle.is_empty() {
        return Ok(Value::int(-1));
    }
    Ok((search(bytes, needle, offset, end, bool_arg(args, 4), step) as f64).into())
}
/// (buffer, number, offset, forward, end)
fn index_of_number(rt: &mut Runtime, args: &Args) -> Result {
    let Some(bytes) = slice_of(args.get(0)) else {
        return not_a_buffer(rt);
    };
    let needle = [number_arg(args, 1) as u32 as u8];
    let (offset, end) = (number_arg(args, 2), end_arg(args, 4));
    Ok((search(bytes, &needle, offset, end, bool_arg(args, 3), 1) as f64).into())
}

// ---------------------------------------------------------------------------

fn swap<const N: usize>(rt: &mut Runtime, args: &Args) -> Result {
    let Some(bytes) = slice_of(args.get(0)) else {
        return not_a_buffer(rt);
    };
    for part in bytes.as_chunks_mut::<N>().0 {
        part.reverse();
    }
    Ok(args.get(0))
}

fn is_valid(rt: &mut Runtime, args: &Args, f: fn(&[u8]) -> bool) -> Result {
    let object = args.get(0).as_object();
    let buffer = object.map(|o| match opon_vm::typed_array::view(o) {
        Some(view) => view.buffer,
        None => o,
    });
    if buffer.is_some_and(|b| b.data::<BufferData>().is_some_and(|b| b.is_detached())) {
        return throw_code(
            rt,
            ErrorKind::Error,
            "ERR_INVALID_STATE",
            "Invalid state: Cannot validate on a detached buffer",
        );
    }
    match slice_of(args.get(0)) {
        Some(bytes) => Ok(f(bytes).into()),
        None => not_a_buffer(rt),
    }
}

/// An `ArrayBuffer` whose bytes are whatever was in memory.
fn create_unsafe(rt: &mut Runtime, args: &Args) -> Result {
    let size = number_arg(args, 0);
    if size > 9007199254740991.0 || size.is_nan() || size < 0.0 {
        return rt.throw_range("Array buffer allocation failed");
    }
    // `calloc` gives fresh pages without writing to them, which is as fast.
    let Some(storage) = Storage::new(size as usize, size as usize) else {
        return rt.throw_range("Array buffer allocation failed");
    };
    let proto = rt.intrinsic(opon_vm::realm::Intrinsic::ArrayBufferPrototype);
    let data = BufferData::new(Bytes::Owned(storage), None, false);
    Ok(rt.new_buffer_object(Some(proto), data).into())
}

/// Latin-1 to base64. -1 if a character does not fit into a byte.
fn btoa(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    match s.text() {
        Text::Latin1(t) => encoding::decode(rt, t, Encoding::Base64),
        Text::Utf16(t) => {
            let bytes: Option<Vec<u8>> = t.iter().map(|&u| u8::try_from(u).ok()).collect();
            match bytes {
                Some(bytes) => encoding::decode(rt, &bytes, Encoding::Base64),
                None => Ok(Value::int(-1)),
            }
        }
    }
}

/// The web's forgiving base64. Negative numbers are errors: -1 for a character
/// that does not belong, -2 for one too many, -3 for anything else.
fn atob(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    let mut digits = Vec::with_capacity(s.len());
    for unit in s.text().units() {
        match unit {
            0x20 | 0x09 | 0x0A | 0x0C | 0x0D => {}
            0..0x80 => digits.push(unit as u8),
            _ => return Ok(Value::int(-1)),
        }
    }
    if digits.len() % 4 == 0 {
        for _ in 0..2 {
            if digits.last() == Some(&b'=') {
                digits.pop();
            }
        }
    }
    if digits
        .iter()
        .any(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'+' | b'/'))
    {
        return Ok(Value::int(-1));
    }
    if digits.len() % 4 == 1 {
        return Ok(Value::int(-3));
    }
    let digits = rt.new_latin1(&digits);
    let bytes = encoding::encode(digits, Encoding::Base64);
    Ok(rt.new_latin1(&bytes).into())
}
