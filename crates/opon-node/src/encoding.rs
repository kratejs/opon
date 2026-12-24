//! Strings to bytes and back, in the encodings of `Buffer`.

use opon_vm::error::ErrorKind;
use opon_vm::string::{JsString, MAX_LENGTH, Text};
use opon_vm::{Result, Runtime, Value};

/// Node's numbers for encodings; `encodings` in the `string_decoder` binding
/// lists the names in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Encoding {
    Ascii,
    Utf8,
    Base64,
    Utf16,
    Latin1,
    Hex,
    Buffer,
    Base64Url,
}
pub const NAMES: [&str; 8] = [
    "ascii",
    "utf8",
    "base64",
    "utf16le",
    "latin1",
    "hex",
    "buffer",
    "base64url",
];

impl Encoding {
    pub fn from_number(n: i32) -> Option<Encoding> {
        use Encoding::*;
        [Ascii, Utf8, Base64, Utf16, Latin1, Hex, Buffer, Base64Url]
            .get(n as usize)
            .copied()
    }
    /// An encoding by any of its names, in any case.
    pub fn from_name(name: &str) -> Option<Encoding> {
        Some(match &*name.to_ascii_lowercase() {
            "utf8" | "utf-8" => Encoding::Utf8,
            "ucs2" | "ucs-2" | "utf16le" | "utf-16le" => Encoding::Utf16,
            "latin1" | "binary" => Encoding::Latin1,
            "ascii" => Encoding::Ascii,
            "base64" => Encoding::Base64,
            "base64url" => Encoding::Base64Url,
            "hex" => Encoding::Hex,
            "buffer" => Encoding::Buffer,
            _ => return None,
        })
    }
    /// `ParseEncoding`: a number or a name; anything else is `default`.
    pub fn from_value(value: Value, default: Encoding) -> Encoding {
        if value.is_number() {
            return Encoding::from_number(value.as_number() as i32).unwrap_or(default);
        }
        value
            .as_string()
            .and_then(|s| Encoding::from_name(&s.to_rust_string()))
            .unwrap_or(default)
    }
}

// ---------------------------------------------------------------------------
// Bytes to strings

#[cold]
fn too_long<T>(rt: &mut Runtime) -> Result<T> {
    let message = format!("Cannot create a string longer than 0x{MAX_LENGTH:x} characters");
    crate::support::throw_code(rt, ErrorKind::Error, "ERR_STRING_TOO_LONG", &message)
}

/// `StringBytes::Encode`. With `Buffer`, a copy of the bytes as a buffer.
pub fn decode(rt: &mut Runtime, bytes: &[u8], encoding: Encoding) -> Result {
    let units = match encoding {
        Encoding::Hex => bytes.len() * 2,
        Encoding::Base64 | Encoding::Base64Url => bytes.len().div_ceil(3) * 4,
        Encoding::Utf16 => bytes.len() / 2,
        Encoding::Buffer => return Ok(crate::support::new_buffer(rt, bytes)?.into()),
        // What it comes to is known later, and at most one unit per byte.
        Encoding::Utf8 | Encoding::Ascii | Encoding::Latin1 => bytes.len(),
    };
    if units > MAX_LENGTH {
        return too_long(rt);
    }
    Ok(match encoding {
        Encoding::Utf8 => decode_utf8(rt, bytes).into(),
        Encoding::Latin1 => rt.new_latin1(bytes).into(),
        Encoding::Ascii => {
            if bytes.is_ascii() {
                return Ok(rt.new_latin1(bytes).into());
            }
            rt.new_latin1_with(bytes.len(), |out| {
                out.iter_mut().zip(bytes).for_each(|(o, b)| *o = b & 0x7F);
            })
            .into()
        }
        Encoding::Utf16 => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            rt.new_utf16(&units).into()
        }
        Encoding::Hex => {
            const DIGITS: &[u8; 16] = b"0123456789abcdef";
            rt.new_latin1_with(bytes.len() * 2, |out| {
                for (o, b) in out.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
                    o[0] = DIGITS[(b >> 4) as usize];
                    o[1] = DIGITS[(b & 15) as usize];
                }
            })
            .into()
        }
        Encoding::Base64 => rt
            .new_latin1_with(units, |out| encode_base64(bytes, out, STANDARD, true))
            .into(),
        Encoding::Base64Url => {
            // Without padding.
            let length = (bytes.len() * 4).div_ceil(3);
            rt.new_latin1_with(length, |out| encode_base64(bytes, out, URL_SAFE, false))
                .into()
        }
        Encoding::Buffer => unreachable!("dealt with above"),
    })
}

/// UTF-8 with U+FFFD for each maximal part of something ill-formed.
pub fn decode_utf8(rt: &mut Runtime, bytes: &[u8]) -> JsString {
    if bytes.is_ascii() {
        return rt.new_latin1(bytes);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => rt.new_string(text),
        Err(_) => rt.new_string(&String::from_utf8_lossy(bytes)),
    }
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode_base64(bytes: &[u8], out: &mut [u8], digits: &[u8; 64], pad: bool) {
    let digit = |n: u32| digits[(n & 63) as usize];
    let mut chunks = bytes.chunks_exact(3);
    let mut at = 0;
    for chunk in &mut chunks {
        let n = (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8 | chunk[2] as u32;
        let four = &mut out[at..at + 4];
        four[0] = digit(n >> 18);
        four[1] = digit(n >> 12);
        four[2] = digit(n >> 6);
        four[3] = digit(n);
        at += 4;
    }
    let rest = chunks.remainder();
    if rest.is_empty() {
        return;
    }
    let n = (rest[0] as u32) << 16 | rest.get(1).map_or(0, |&b| (b as u32) << 8);
    let last = [
        digit(n >> 18),
        digit(n >> 12),
        if rest.len() == 2 { digit(n >> 6) } else { b'=' },
        b'=',
    ];
    let count = if pad { 4 } else { rest.len() + 1 };
    out[at..at + count].copy_from_slice(&last[..count]);
}
pub fn to_base64(bytes: &[u8]) -> String {
    let mut out = vec![0; bytes.len().div_ceil(3) * 4];
    encode_base64(bytes, &mut out, STANDARD, true);
    String::from_utf8(out).expect("it is ASCII")
}

// ---------------------------------------------------------------------------
// Strings to bytes

/// How many bytes UTF-8 takes, with three for a lone surrogate.
pub fn utf8_length(s: JsString) -> usize {
    match s.text() {
        Text::Latin1(t) => t.len() + t.iter().filter(|&&b| b >= 0x80).count(),
        Text::Utf16(t) => {
            let mut length = 0;
            let mut i = 0;
            while i < t.len() {
                let unit = t[i];
                length += match unit {
                    0..0x80 => 1,
                    0x80..0x800 => 2,
                    0xD800..0xDC00
                        if t.get(i + 1).is_some_and(|n| (0xDC00..0xE000).contains(n)) =>
                    {
                        i += 1;
                        4
                    }
                    _ => 3,
                };
                i += 1;
            }
            length
        }
    }
}

/// Writes as many whole characters as fit. Returns units read and bytes
/// written.
pub fn write_utf8(s: JsString, out: &mut [u8]) -> (usize, usize) {
    match s.text() {
        Text::Latin1(t) => {
            // Runs of ASCII are copied whole.
            let (mut read, mut written) = (0, 0);
            while read < t.len() && written < out.len() {
                let limit = (t.len() - read).min(out.len() - written);
                let run = &t[read..read + limit];
                let ascii = run.iter().position(|b| *b >= 0x80).unwrap_or(run.len());
                out[written..written + ascii].copy_from_slice(&run[..ascii]);
                read += ascii;
                written += ascii;
                if ascii < run.len() {
                    if written + 2 > out.len() {
                        break;
                    }
                    let b = run[ascii];
                    out[written] = 0xC0 | b >> 6;
                    out[written + 1] = 0x80 | b & 0x3F;
                    read += 1;
                    written += 2;
                }
            }
            (read, written)
        }
        Text::Utf16(t) => {
            let (mut read, mut written) = (0, 0);
            while read < t.len() {
                let unit = t[read] as u32;
                let (c, count) = match unit {
                    0xD800..0xDC00 => match t.get(read + 1) {
                        Some(&low @ 0xDC00..0xE000) => {
                            (0x10000 + ((unit - 0xD800) << 10) + (low as u32 - 0xDC00), 2)
                        }
                        _ => (0xFFFD, 1),
                    },
                    0xDC00..0xE000 => (0xFFFD, 1),
                    unit => (unit, 1),
                };
                let c = char::from_u32(c).expect("surrogates were replaced");
                if written + c.len_utf8() > out.len() {
                    break;
                }
                c.encode_utf8(&mut out[written..]);
                written += c.len_utf8();
                read += count;
            }
            (read, written)
        }
    }
}

fn hex_digit(unit: u16) -> Option<u8> {
    char::from_u32(unit as u32)?.to_digit(16).map(|d| d as u8)
}

/// Decodes base64 of either alphabet, skipping whatever is no digit and
/// stopping at the first `=`. Returns how many bytes were written.
fn read_base64(units: impl Iterator<Item = u16>, out: &mut [u8]) -> usize {
    let (mut bits, mut count, mut written) = (0u32, 0, 0);
    for unit in units {
        let digit = match unit as u8 {
            _ if unit > 0x7F => continue,
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'a'..=b'z' => c - b'a' + 26,
            c @ b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        bits = bits << 6 | digit as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            if written == out.len() {
                return written;
            }
            out[written] = (bits >> count) as u8;
            written += 1;
        }
    }
    written
}

/// `StringBytes::Write`: returns how many bytes were written.
pub fn write(s: JsString, out: &mut [u8], encoding: Encoding) -> usize {
    let text = s.text();
    match encoding {
        Encoding::Utf8 | Encoding::Buffer => write_utf8(s, out).1,
        Encoding::Latin1 | Encoding::Ascii => {
            let count = text.len().min(out.len());
            match text {
                Text::Latin1(t) => out[..count].copy_from_slice(&t[..count]),
                Text::Utf16(t) => out.iter_mut().zip(t).for_each(|(o, u)| *o = *u as u8),
            }
            count
        }
        Encoding::Utf16 => {
            let count = text.len().min(out.len() / 2);
            for (o, u) in out.as_chunks_mut::<2>().0.iter_mut().zip(text.units()) {
                o.copy_from_slice(&u.to_le_bytes());
            }
            count * 2
        }
        Encoding::Hex => {
            let mut written = 0;
            for o in out.iter_mut().take(text.len() / 2) {
                let (Some(high), Some(low)) = (
                    hex_digit(text.at(written * 2)),
                    hex_digit(text.at(written * 2 + 1)),
                ) else {
                    break;
                };
                *o = high << 4 | low;
                written += 1;
            }
            written
        }
        Encoding::Base64 | Encoding::Base64Url => match text {
            Text::Latin1(t) => read_base64(t.iter().map(|&b| b as u16), out),
            Text::Utf16(t) => read_base64(t.iter().copied(), out),
        },
    }
}

/// An upper bound for what `write` needs.
pub fn storage_size(s: JsString, encoding: Encoding) -> usize {
    match encoding {
        Encoding::Utf8 | Encoding::Buffer => utf8_length(s),
        Encoding::Latin1 | Encoding::Ascii => s.len(),
        Encoding::Utf16 => s.len() * 2,
        Encoding::Hex => s.len() / 2,
        Encoding::Base64 | Encoding::Base64Url => s.len() / 4 * 3 + 3,
    }
}
pub fn encode(s: JsString, encoding: Encoding) -> Vec<u8> {
    let mut out = vec![0; storage_size(s, encoding)];
    let length = write(s, &mut out, encoding);
    out.truncate(length);
    out
}

/// The bytes of a buffer or, in the given encoding, of anything as a string.
pub fn bytes_or_string(rt: &mut Runtime, value: Value, encoding: Encoding) -> Result<Vec<u8>> {
    if let Some(bytes) = crate::support::slice_of(value) {
        return Ok(bytes.to_vec());
    }
    let s = rt.to_string(value)?;
    Ok(encode(s, encoding))
}
