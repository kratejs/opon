//! `TextEncoder`, `TextDecoder`, `atob` and `btoa`.

use crate::dom_exception;
use crate::host::{bool_option, class, prototype, slice, view_bytes};
use opon_vm::cell::Kind;
use opon_vm::object::{NativeData, Object};
use opon_vm::shape::attr;
use opon_vm::string::Text;
use opon_vm::{Args, Result, Runtime, Value};

// --- Base64 -----------------------------------------------------------------------

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn btoa(rt: &mut Runtime, args: &Args) -> Result {
    if args.is_empty() {
        return rt.throw_type("The \"data\" argument must be specified");
    }
    let s = rt.to_string(args.get(0))?;
    let bytes: Option<Vec<u8>> = match s.text() {
        Text::Latin1(t) => Some(t.to_vec()),
        Text::Utf16(t) => t.iter().map(|&u| u8::try_from(u).ok()).collect(),
    };
    let Some(bytes) = bytes else {
        return dom_exception::throw(rt, "InvalidCharacterError", "Invalid character");
    };
    let text = to_base64(&bytes);
    Ok(rt.new_latin1(text.as_bytes()).into())
}

pub fn to_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0, |n, &b| n << 8 | b as usize) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            let is_used = i <= chunk.len();
            out.push(if is_used {
                ALPHABET[n >> (18 - 6 * i) & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

pub fn atob(rt: &mut Runtime, args: &Args) -> Result {
    if args.is_empty() {
        return rt.throw_type("The \"data\" argument must be specified");
    }
    let s = rt.to_string(args.get(0))?;
    let units: Vec<u16> = s
        .text()
        .units()
        .filter(|u| !matches!(u, 0x09 | 0x0A | 0x0C | 0x0D | 0x20))
        .collect();
    let Some(bytes) = decode_base64(&units) else {
        let message = "The string to be decoded is not correctly encoded.";
        return dom_exception::throw(rt, "InvalidCharacterError", message);
    };
    Ok(rt.new_latin1(&bytes).into())
}

/// "Forgiving-base64 decode", after white space is gone.
fn decode_base64(mut units: &[u16]) -> Option<Vec<u8>> {
    if units.len().is_multiple_of(4) {
        for _ in 0..2 {
            units = units.strip_suffix(&[b'=' as u16]).unwrap_or(units);
        }
    }
    if units.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(units.len() * 3 / 4);
    for chunk in units.chunks(4) {
        let mut n = 0;
        for &unit in chunk {
            let digit = ALPHABET.iter().position(|&a| a as u16 == unit)?;
            n = n << 6 | digit;
        }
        n <<= 6 * (4 - chunk.len());
        out.extend_from_slice(&(n as u32).to_be_bytes()[1..chunk.len()]);
    }
    Some(out)
}

// --- TextEncoder ------------------------------------------------------------------

fn class_value(rt: &mut Runtime, proto: Object) -> Value {
    let key = rt.names.constructor;
    rt.get(proto, key).expect("a data property")
}

struct Encoder;
impl NativeData for Encoder {
    const KIND: Kind = Kind::Native;
}

pub fn text_encoder(rt: &mut Runtime) -> Value {
    let proto = prototype::<class::TextEncoder>(rt, |rt, proto| {
        rt.new_constructor("TextEncoder", 0, new_encoder, proto);
        rt.define_methods(
            proto,
            &[("encode", 0, encode), ("encodeInto", 2, encode_into)],
        );
        rt.define_getter(proto, "encoding", |rt, _| Ok(rt.string_value("utf-8")));
        rt.define_tag(proto, "TextEncoder");
    });
    class_value(rt, proto)
}

fn new_encoder(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "TextEncoder")?;
    let proto = instance_prototype(rt, args)?;
    Ok(rt.new_native(Some(proto), Encoder).into())
}

/// The prototype for `new`, which subclasses change.
pub fn instance_prototype(rt: &mut Runtime, args: &Args) -> Result<Object> {
    let key = rt.names.prototype;
    for constructor in [args.new_target.as_object(), Some(args.callee)]
        .into_iter()
        .flatten()
    {
        if let Some(proto) = rt.get(constructor, key)?.as_object() {
            return Ok(proto);
        }
    }
    unreachable!("the prototype of a built-in class cannot be changed")
}

fn encode(rt: &mut Runtime, args: &Args) -> Result {
    let s = match args.get(0) {
        Value::UNDEFINED => rt.empty_string(),
        value => rt.to_string(value)?,
    };
    let array = match s.text() {
        Text::Latin1(t) if t.is_ascii() => rt.new_uint8_array(t),
        text => {
            let text = text.to_rust_string();
            rt.new_uint8_array(text.as_bytes())
        }
    };
    Ok(array?.into())
}

fn encode_into(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    let target = args.get(1).as_object().and_then(opon_vm::typed_array::view);
    let Some(view) = target.filter(|v| v.element == opon_vm::typed_array::Element::Uint8) else {
        return rt.throw_type("The \"dest\" argument must be an instance of Uint8Array");
    };
    let room = view.current_length().map_or(0, |_| view.write_length);
    let (mut read, mut written) = (0, 0);
    let text = s.text();
    for c in char::decode_utf16(text.units()) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        if written + c.len_utf8() > room {
            break;
        }
        let mut buffer = [0; 4];
        let bytes = c.encode_utf8(&mut buffer).as_bytes();
        // SAFETY: below the length of the view; no code runs meanwhile.
        unsafe {
            bytes
                .as_ptr()
                .copy_to_nonoverlapping(view.ptr.add(written), bytes.len())
        };
        written += bytes.len();
        read += c.len_utf16();
    }
    let result = rt.new_object();
    rt.define_builtin(result, "read", read.into(), attr::ALL);
    rt.define_builtin(result, "written", written.into(), attr::ALL);
    Ok(result.into())
}

// --- TextDecoder ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
}
impl Encoding {
    fn from_label(label: &str) -> Option<Encoding> {
        let label = label
            .trim_matches(['\t', '\n', '\x0C', '\r', ' '])
            .to_ascii_lowercase();
        Some(match &*label {
            "utf-8" | "utf8" | "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8"
            | "x-unicode20utf8" => Encoding::Utf8,
            "utf-16" | "utf-16le" | "csunicode" | "iso-10646-ucs-2" | "ucs-2" | "unicode"
            | "unicodefeff" => Encoding::Utf16Le,
            "utf-16be" | "unicodefffe" => Encoding::Utf16Be,
            "ansi_x3.4-1968" | "ascii" | "cp1252" | "cp819" | "csisolatin1" | "ibm819"
            | "iso-8859-1" | "iso-ir-100" | "iso8859-1" | "iso88591" | "iso_8859-1"
            | "iso_8859-1:1987" | "l1" | "latin1" | "us-ascii" | "windows-1252" | "x-cp1252" => {
                Encoding::Windows1252
            }
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf-8",
            Encoding::Utf16Le => "utf-16le",
            Encoding::Utf16Be => "utf-16be",
            Encoding::Windows1252 => "windows-1252",
        }
    }
}

/// Windows-1252 from 0x80 to 0x9F; the rest is Latin-1.
const WINDOWS_1252: [u16; 32] = [
    0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
];

struct Decoder {
    encoding: Encoding,
    fatal: bool,
    ignore_bom: bool,
    /// Bytes of a character that the last call cut in two.
    pending: Vec<u8>,
    /// Whether a byte order mark can no longer come.
    bom_seen: bool,
}
impl NativeData for Decoder {
    const KIND: Kind = Kind::Native;
}

pub fn text_decoder(rt: &mut Runtime) -> Value {
    let proto = prototype::<class::TextDecoder>(rt, |rt, proto| {
        rt.new_constructor("TextDecoder", 0, new_decoder, proto);
        rt.define_methods(proto, &[("decode", 0, decode)]);
        rt.define_getter(proto, "encoding", |rt, args| {
            let name = this_decoder(rt, args)?.encoding.name();
            Ok(rt.string_value(name))
        });
        rt.define_getter(proto, "fatal", |rt, args| {
            Ok(this_decoder(rt, args)?.fatal.into())
        });
        rt.define_getter(proto, "ignoreBOM", |rt, args| {
            Ok(this_decoder(rt, args)?.ignore_bom.into())
        });
        rt.define_tag(proto, "TextDecoder");
    });
    class_value(rt, proto)
}

fn this_decoder(rt: &mut Runtime, args: &Args) -> Result<opon_vm::object::Data<Decoder>> {
    match args.this.as_object().and_then(|o| o.data::<Decoder>()) {
        Some(data) => Ok(data),
        None => rt.throw_type("Value of \"this\" must be of type TextDecoder"),
    }
}

fn new_decoder(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "TextDecoder")?;
    let label = match args.get(0) {
        Value::UNDEFINED => "utf-8".to_string(),
        value => rt.to_string(value)?.to_rust_string(),
    };
    let Some(encoding) = Encoding::from_label(&label) else {
        return rt.throw_range(&format!("The \"{label}\" encoding is not supported"));
    };
    let fatal = bool_option(rt, args.get(1), "fatal", false)?;
    let ignore_bom = bool_option(rt, args.get(1), "ignoreBOM", false)?;
    let proto = instance_prototype(rt, args)?;
    let data = Decoder {
        encoding,
        fatal,
        ignore_bom,
        pending: Vec::new(),
        bom_seen: false,
    };
    Ok(rt.new_native(Some(proto), data).into())
}

fn decode(rt: &mut Runtime, args: &Args) -> Result {
    let mut decoder = this_decoder(rt, args)?;
    let stream = bool_option(rt, args.get(1), "stream", false)?;
    let input = match args.get(0) {
        Value::UNDEFINED => &[][..],
        value => match view_bytes(value) {
            // SAFETY: the buffer's bytes; no code runs while they are used.
            Some((ptr, len)) => unsafe { slice(ptr, len) },
            None => {
                return rt.throw_type(
                    "The \"list\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView.",
                );
            }
        },
    };
    let mut bytes = std::mem::take(&mut decoder.pending);
    let bytes = if bytes.is_empty() {
        input
    } else {
        bytes.extend_from_slice(input);
        &bytes[..]
    };
    let mut units = Vec::new();
    let mut out = String::new();
    let mut is_valid = true;
    let used = match decoder.encoding {
        Encoding::Utf8 => decode_utf8(bytes, stream, &mut out, &mut is_valid),
        Encoding::Windows1252 => {
            units.extend(bytes.iter().map(|&b| match b {
                0x80..0xA0 => WINDOWS_1252[b as usize - 0x80],
                _ => b as u16,
            }));
            bytes.len()
        }
        encoding => {
            let read = if encoding == Encoding::Utf16Le {
                u16::from_le_bytes
            } else {
                u16::from_be_bytes
            };
            let mut used = bytes.len() & !1;
            units.extend(bytes.as_chunks::<2>().0.iter().map(|&unit| read(unit)));
            let is_cut = stream && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u));
            if is_cut {
                units.pop();
                used -= 2;
            }
            for c in char::decode_utf16(std::mem::take(&mut units)) {
                is_valid &= c.is_ok();
                out.push(c.unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            if used < bytes.len() && !stream {
                is_valid = false;
                out.push(char::REPLACEMENT_CHARACTER);
            }
            used
        }
    };
    let rest = if stream {
        bytes[used..].to_vec()
    } else {
        Vec::new()
    };
    if !is_valid && decoder.fatal {
        decoder.bom_seen = false;
        let message = format!(
            "The encoded data was not valid for encoding {}",
            decoder.encoding.name()
        );
        return crate::module_loader::throw_code(
            rt,
            opon_vm::error::ErrorKind::Type,
            "ERR_ENCODING_INVALID_ENCODED_DATA",
            &message,
        );
    }
    decoder.pending = rest;
    if decoder.encoding == Encoding::Windows1252 {
        return Ok(rt.new_utf16(&units).into());
    }
    let mut text = &out[..];
    if !decoder.bom_seen && !text.is_empty() {
        if !decoder.ignore_bom {
            text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        }
        decoder.bom_seen = true;
    }
    if !stream {
        decoder.bom_seen = false;
    }
    Ok(rt.string_value(text))
}

/// Returns how many bytes were used: with `stream`, those of an unfinished
/// character at the end are not.
fn decode_utf8(mut bytes: &[u8], stream: bool, out: &mut String, is_valid: &mut bool) -> usize {
    let length = bytes.len();
    loop {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                out.push_str(text);
                return length;
            }
            Err(error) => {
                let (good, bad) = bytes.split_at(error.valid_up_to());
                out.push_str(std::str::from_utf8(good).expect("checked"));
                match error.error_len() {
                    None if stream => return length - bad.len(),
                    skip => {
                        *is_valid = false;
                        out.push(char::REPLACEMENT_CHARACTER);
                        bytes = &bad[skip.unwrap_or(bad.len())..];
                    }
                }
            }
        }
    }
}
