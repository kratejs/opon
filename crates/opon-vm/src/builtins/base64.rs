//! Base64 and hex conversion of `Uint8Array`.

use super::array_buffer::{throw_detached, throw_immutable};
use crate::elem::copy_shared;
use crate::function::Args;
use crate::object::Object;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::{MAX_LENGTH, Text};
use crate::typed_array::{Element, buffer_bytes, is_immutable, is_shared, view};
use crate::value::Value;

pub(crate) fn init(rt: &mut Runtime) {
    let ctor = rt.intrinsic(Intrinsic::Uint8ArrayConstructor);
    let proto = rt.intrinsic(Intrinsic::Uint8ArrayPrototype);
    rt.define_methods(
        ctor,
        &[("fromBase64", 1, from_base64), ("fromHex", 1, from_hex)],
    );
    rt.define_methods(
        proto,
        &[
            ("setFromBase64", 1, set_from_base64),
            ("setFromHex", 1, set_from_hex),
            ("toBase64", 0, to_base64),
            ("toHex", 0, to_hex),
        ],
    );
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
/// Marks characters outside the alphabet.
const BAD: u8 = 0xFF;
static STANDARD_VALUES: [u8; 256] = values_of(STANDARD);
static URL_VALUES: [u8; 256] = values_of(URL);

const fn values_of(alphabet: &[u8; 64]) -> [u8; 256] {
    let mut table = [BAD; 256];
    let mut i = 0;
    while i < 64 {
        table[alphabet[i] as usize] = i as u8;
        i += 1;
    }
    table
}

#[derive(Clone, Copy, PartialEq)]
enum LastChunk {
    Loose,
    Strict,
    StopBeforePartial,
}

/// What decoding gave: the bytes before any error.
struct Decoded {
    read: usize,
    bytes: Vec<u8>,
    error: Option<&'static str>,
}

/// A string's code units, of either width.
trait Unit: Copy {
    /// The unit if it is below 256.
    fn narrow(self) -> Option<u8>;
}
impl Unit for u8 {
    #[inline(always)]
    fn narrow(self) -> Option<u8> {
        Some(self)
    }
}
impl Unit for u16 {
    #[inline(always)]
    fn narrow(self) -> Option<u8> {
        u8::try_from(self).ok()
    }
}

/// `FromBase64`
fn decode_base64<U: Unit>(text: &[U], is_url: bool, last: LastChunk, max: usize) -> Decoded {
    let table = if is_url {
        &URL_VALUES
    } else {
        &STANDARD_VALUES
    };
    let value = |u: U| u.narrow().map_or(BAD, |b| table[b as usize]);
    let skip = |mut i: usize| {
        while i < text.len()
            && matches!(text[i].narrow(), Some(b'\t' | b'\n' | 0x0C | b'\r' | b' '))
        {
            i += 1;
        }
        i
    };
    let is_padding = |i: usize| text[i].narrow() == Some(b'=');
    let mut bytes = Vec::with_capacity((text.len() / 4 * 3 + 3).min(max));
    let (mut read, mut index) = (0, 0);
    let (mut chunk, mut chunk_length) = (0u32, 0);
    let done = |read, bytes| Decoded {
        read,
        bytes,
        error: None,
    };
    let fail = |read, bytes, error| Decoded {
        read,
        bytes,
        error: Some(error),
    };
    if max == 0 {
        return done(0, bytes);
    }
    loop {
        if chunk_length == 0 {
            // Whole chunks without whitespace.
            while let Some(&[a, b, c, d]) = text.get(index..index + 4)
                && max - bytes.len() >= 3
            {
                let (a, b, c, d) = (value(a), value(b), value(c), value(d));
                if (a | b | c | d) & 0x80 != 0 {
                    break;
                }
                let n = (a as u32) << 18 | (b as u32) << 12 | (c as u32) << 6 | d as u32;
                bytes.extend_from_slice(&n.to_be_bytes()[1..]);
                index += 4;
                read = index;
            }
            if bytes.len() == max {
                return done(read, bytes);
            }
        }
        index = skip(index);
        if index == text.len() {
            if chunk_length > 0 {
                match last {
                    LastChunk::StopBeforePartial => return done(read, bytes),
                    LastChunk::Strict => {
                        return fail(read, bytes, "Missing padding in base64 string");
                    }
                    LastChunk::Loose if chunk_length == 1 => {
                        return fail(
                            read,
                            bytes,
                            "The base64 input terminates with a single character",
                        );
                    }
                    LastChunk::Loose => push_final(&mut bytes, chunk, chunk_length),
                }
            }
            return done(text.len(), bytes);
        }
        if is_padding(index) {
            if chunk_length < 2 {
                return fail(read, bytes, "Unexpected padding in base64 string");
            }
            index = skip(index + 1);
            if chunk_length == 2 {
                if index == text.len() {
                    if last == LastChunk::StopBeforePartial {
                        return done(read, bytes);
                    }
                    return fail(read, bytes, "Missing padding in base64 string");
                }
                if is_padding(index) {
                    index = skip(index + 1);
                }
            }
            if index < text.len() {
                return fail(read, bytes, "Unexpected character after base64 padding");
            }
            let extra = if chunk_length == 2 {
                chunk & 0xF
            } else {
                chunk & 0x3
            };
            if last == LastChunk::Strict && extra != 0 {
                return fail(
                    read,
                    bytes,
                    "Extra bits in the last base64 chunk are not zero",
                );
            }
            push_final(&mut bytes, chunk, chunk_length);
            return done(text.len(), bytes);
        }
        let digit = value(text[index]);
        index += 1;
        if digit == BAD {
            return fail(
                read,
                bytes,
                "Found a character that cannot be part of a valid base64 string",
            );
        }
        let left = max - bytes.len();
        if left == 1 && chunk_length == 2 || left == 2 && chunk_length == 3 {
            return done(read, bytes);
        }
        chunk = chunk << 6 | digit as u32;
        chunk_length += 1;
        if chunk_length == 4 {
            bytes.extend_from_slice(&chunk.to_be_bytes()[1..]);
            (chunk, chunk_length) = (0, 0);
            read = index;
            if bytes.len() == max {
                return done(read, bytes);
            }
        }
    }
}

/// The one or two bytes of a chunk of two or three characters.
fn push_final(bytes: &mut Vec<u8>, chunk: u32, length: usize) {
    if length == 2 {
        bytes.push((chunk >> 4) as u8);
    } else {
        bytes.extend_from_slice(&((chunk >> 2) as u16).to_be_bytes());
    }
}

/// `FromHex`
fn decode_hex<U: Unit>(text: &[U], max: usize) -> Decoded {
    if !text.len().is_multiple_of(2) {
        let error = Some("Input string must contain hex characters in even length");
        return Decoded {
            read: 0,
            bytes: Vec::new(),
            error,
        };
    }
    let digit = |u: U| match u.narrow() {
        Some(b @ b'0'..=b'9') => b - b'0',
        Some(b @ (b'a'..=b'f' | b'A'..=b'F')) => (b | 0x20) - b'a' + 10,
        _ => BAD,
    };
    let mut bytes = Vec::with_capacity((text.len() / 2).min(max));
    for &[high, low] in text.as_chunks().0.iter().take(max) {
        let (high, low) = (digit(high), digit(low));
        if (high | low) & 0x80 != 0 {
            let error = Some("Input string must contain only hex characters");
            return Decoded {
                read: bytes.len() * 2,
                bytes,
                error,
            };
        }
        bytes.push(high << 4 | low);
    }
    Decoded {
        read: bytes.len() * 2,
        bytes,
        error: None,
    }
}

// ---------------------------------------------------------------------------

/// `ValidateUint8Array`
fn this_uint8_array(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    match args.this.as_object() {
        Some(o) if view(o).is_some_and(|v| v.element == Element::Uint8) => Ok(o),
        _ => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!(
                "Method Uint8Array.prototype.{method} called on incompatible receiver {what}"
            ))
        }
    }
}

fn current_length(rt: &mut Runtime, o: Object, method: &str) -> Result<usize> {
    let view = view(o).expect("a typed array");
    match view.current_length() {
        Some(length) => Ok(length),
        None if buffer_bytes(view.buffer).2 => {
            throw_detached(rt, &format!("Uint8Array.prototype.{method}"))
        }
        None => rt.throw_type("The typed array is out of bounds"),
    }
}

fn string_argument<'a>(rt: &mut Runtime, value: Value) -> Result<Text<'a>> {
    match value.as_string() {
        Some(s) => Ok(s.text()),
        None => rt.throw_type("Input argument must be a string"),
    }
}

/// `GetOptionsObject`
fn options(rt: &mut Runtime, value: Value) -> Result<Option<Object>> {
    match value.as_object() {
        None if !value.is_undefined() => rt.throw_type("Options must be an object"),
        options => Ok(options),
    }
}
/// An option that is one of `names`. Returns its index; the first is the
/// default.
fn choice(rt: &mut Runtime, options: Option<Object>, name: &str, names: &[&str]) -> Result<usize> {
    let Some(options) = options else { return Ok(0) };
    let value = rt.get_str(options, name)?;
    if value.is_undefined() {
        return Ok(0);
    }
    let text = value.as_string().map(|s| s.to_rust_string());
    match names.iter().position(|n| text.as_deref() == Some(*n)) {
        Some(i) => Ok(i),
        None => rt.throw_type(&format!("Invalid {name} option")),
    }
}

fn decode_base64_argument(
    rt: &mut Runtime,
    text: Text,
    options: Option<Object>,
    max: impl FnOnce(&mut Runtime) -> Result<usize>,
) -> Result<Decoded> {
    let is_url = choice(rt, options, "alphabet", &["base64", "base64url"])? == 1;
    let last = choice(
        rt,
        options,
        "lastChunkHandling",
        &["loose", "strict", "stop-before-partial"],
    )?;
    let last = [
        LastChunk::Loose,
        LastChunk::Strict,
        LastChunk::StopBeforePartial,
    ][last];
    let max = max(rt)?;
    Ok(match text {
        Text::Latin1(t) => decode_base64(t, is_url, last, max),
        Text::Utf16(t) => decode_base64(t, is_url, last, max),
    })
}

fn from_base64(rt: &mut Runtime, args: &Args) -> Result {
    let text = string_argument(rt, args.get(0))?;
    let options = options(rt, args.get(1))?;
    let decoded = decode_base64_argument(rt, text, options, |_| Ok(usize::MAX))?;
    new_array(rt, decoded)
}
fn from_hex(rt: &mut Runtime, args: &Args) -> Result {
    let decoded = match string_argument(rt, args.get(0))? {
        Text::Latin1(t) => decode_hex(t, usize::MAX),
        Text::Utf16(t) => decode_hex(t, usize::MAX),
    };
    new_array(rt, decoded)
}
fn new_array(rt: &mut Runtime, decoded: Decoded) -> Result {
    match decoded.error {
        Some(error) => rt.throw_syntax(error),
        None => Ok(rt.new_uint8_array(&decoded.bytes)?.into()),
    }
}

fn set_from_base64(rt: &mut Runtime, args: &Args) -> Result {
    let o = writable_receiver(rt, args, "setFromBase64")?;
    let text = string_argument(rt, args.get(0))?;
    let options = options(rt, args.get(1))?;
    let decoded = decode_base64_argument(rt, text, options, |rt| {
        current_length(rt, o, "setFromBase64")
    })?;
    store(rt, o, decoded)
}
fn set_from_hex(rt: &mut Runtime, args: &Args) -> Result {
    let o = writable_receiver(rt, args, "setFromHex")?;
    let text = string_argument(rt, args.get(0))?;
    let max = current_length(rt, o, "setFromHex")?;
    let decoded = match text {
        Text::Latin1(t) => decode_hex(t, max),
        Text::Utf16(t) => decode_hex(t, max),
    };
    store(rt, o, decoded)
}
fn writable_receiver(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    let o = this_uint8_array(rt, args, method)?;
    if is_immutable(view(o).expect("checked").buffer) {
        return throw_immutable(rt, &format!("Uint8Array.prototype.{method}"));
    }
    Ok(o)
}

/// Writes what was decoded, even before an error, and returns the counts.
fn store(rt: &mut Runtime, o: Object, decoded: Decoded) -> Result {
    let view = view(o).expect("checked");
    let count = decoded.bytes.len();
    assert!(count <= view.length);
    // SAFETY: checked just now.
    unsafe {
        if is_shared(view.buffer) {
            copy_shared(decoded.bytes.as_ptr(), view.ptr, count);
        } else if count > 0 {
            decoded
                .bytes
                .as_ptr()
                .copy_to_nonoverlapping(view.ptr, count);
        }
    }
    if let Some(error) = decoded.error {
        return rt.throw_syntax(error);
    }
    let result = rt.new_object();
    let (read, written) = (rt.key("read"), rt.key("written"));
    rt.put_own(result, read, decoded.read.into(), attr::ALL);
    rt.put_own(result, written, count.into(), attr::ALL);
    Ok(result.into())
}

/// Runs `f` on the bytes, or on a copy if other threads can change them.
fn with_bytes<R>(o: Object, length: usize, f: impl FnOnce(&[u8]) -> R) -> R {
    let view = view(o).expect("checked");
    if length == 0 {
        return f(&[]);
    }
    if is_shared(view.buffer) {
        let mut copy = vec![0; length];
        // SAFETY: both have `length` bytes.
        unsafe { copy_shared(view.ptr, copy.as_mut_ptr(), length) };
        return f(&copy);
    }
    // SAFETY: inside the view; `f` runs no user code.
    f(unsafe { std::slice::from_raw_parts(view.ptr, length) })
}

fn to_base64(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_uint8_array(rt, args, "toBase64")?;
    let options = options(rt, args.get(0))?;
    let is_url = choice(rt, options, "alphabet", &["base64", "base64url"])? == 1;
    let omit_padding = match options {
        Some(options) => crate::convert::to_boolean(rt.get_str(options, "omitPadding")?),
        None => false,
    };
    let length = current_length(rt, o, "toBase64")?;
    if length.div_ceil(3) * 4 > MAX_LENGTH {
        return rt.throw_range("Invalid string length");
    }
    let alphabet = if is_url { URL } else { STANDARD };
    let digit = |n: u32| alphabet[(n & 63) as usize];
    let out = with_bytes(o, length, |bytes| {
        let mut out = Vec::with_capacity(length.div_ceil(3) * 4);
        let (chunks, rest) = bytes.as_chunks();
        for &[a, b, c] in chunks {
            let n = (a as u32) << 16 | (b as u32) << 8 | c as u32;
            out.extend_from_slice(&[digit(n >> 18), digit(n >> 12), digit(n >> 6), digit(n)]);
        }
        let padding = match *rest {
            [a] => {
                let n = (a as u32) << 4;
                out.extend_from_slice(&[digit(n >> 6), digit(n)]);
                2
            }
            [a, b] => {
                let n = (a as u32) << 10 | (b as u32) << 2;
                out.extend_from_slice(&[digit(n >> 12), digit(n >> 6), digit(n)]);
                1
            }
            _ => 0,
        };
        if !omit_padding {
            out.extend(std::iter::repeat_n(b'=', padding));
        }
        out
    });
    Ok(rt.new_latin1(&out).into())
}

fn to_hex(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_uint8_array(rt, args, "toHex")?;
    let length = current_length(rt, o, "toHex")?;
    if length > MAX_LENGTH / 2 {
        return rt.throw_range("Invalid string length");
    }
    // Arithmetic rather than a table, so that it vectorises.
    let digit = |n: u8| n + b'0' + (n > 9) as u8 * (b'a' - b'0' - 10);
    let out = with_bytes(o, length, |bytes| {
        let mut out = vec![0; length * 2];
        for (out, &b) in out.as_chunks_mut().0.iter_mut().zip(bytes) {
            *out = [digit(b >> 4), digit(b & 15)];
        }
        out
    });
    Ok(rt.new_latin1(&out).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(text: &str, last: LastChunk, max: usize) -> (Vec<u8>, usize, bool) {
        let d = decode_base64(text.as_bytes(), false, last, max);
        (d.bytes, d.read, d.error.is_some())
    }

    #[test]
    fn decodes_partial_chunks() {
        use LastChunk::*;
        assert_eq!(
            decode("Zm9vYmFy", Loose, 99),
            (b"foobar".to_vec(), 8, false)
        );
        assert_eq!(decode("Zm9v YmFy", Loose, 5), (b"foo".to_vec(), 4, false));
        assert_eq!(decode("Zg", Loose, 99), (b"f".to_vec(), 2, false));
        assert_eq!(decode("Zg", Strict, 99), (vec![], 0, true));
        assert_eq!(decode("Zm9vZg==", Strict, 99), (b"foof".to_vec(), 8, false));
        assert_eq!(decode("Zm9vZh==", Strict, 99), (b"foo".to_vec(), 4, true));
        assert_eq!(
            decode("Zm9vZg", StopBeforePartial, 99),
            (b"foo".to_vec(), 4, false)
        );
        assert_eq!(decode("Zm9vZg==", Loose, 4), (b"foof".to_vec(), 8, false));
    }
}
