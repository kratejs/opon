//! `icu`: the encodings of `TextDecoder` and `buffer.transcode`, and how wide
//! text is on a terminal.

use crate::encoding::{self, Encoding};
use crate::support::{Binding, bool_arg, int_arg, methods, slice_of, string_arg, throw_code};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::string::Text;
use opon_vm::{Args, Result, Runtime, Value};
use unicode_width::UnicodeWidthChar;

pub static BINDING: Binding = Binding {
    name: "icu",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                ("getStringWidth", string_width),
                ("icuErrName", |rt, args| {
                    let name = match int_arg(args, 0) {
                        0 => "U_ZERO_ERROR",
                        1 => "U_ILLEGAL_ARGUMENT_ERROR",
                        10 => "U_INVALID_CHAR_FOUND",
                        11 => "U_TRUNCATED_CHAR_FOUND",
                        12 => "U_ILLEGAL_CHAR_FOUND",
                        _ => "[BOGUS UErrorCode]",
                    };
                    Ok(rt.string_value(name))
                }),
                ("transcode", transcode),
                ("hasConverter", |rt, args| {
                    let name = string_arg(rt, args, 0)?;
                    Ok(encoding_rs::Encoding::for_label(name.as_bytes())
                        .is_some()
                        .into())
                }),
                ("getConverter", get_converter),
                ("decode", decode),
            ],
        );
        Ok(())
    },
};

/// (string, are ambiguous characters wide, expand emoji sequences)
fn string_width(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(0))?;
    if let Text::Latin1(t) = s.text()
        && t.is_ascii()
    {
        return Ok(t
            .iter()
            .filter(|b| (0x20..0x7F).contains(*b))
            .count()
            .into());
    }
    let is_wide = bool_arg(args, 1);
    let width = |c: char| if is_wide { c.width_cjk() } else { c.width() }.unwrap_or(0);
    Ok(s.to_rust_string().chars().map(width).sum::<usize>().into())
}

/// (source, from, to): a buffer, or an error's number.
fn transcode(rt: &mut Runtime, args: &Args) -> Result {
    let Some(source) = slice_of(args.get(0)) else {
        return rt.throw_type("source must be a buffer");
    };
    let (from, to) = (string_arg(rt, args, 1)?, string_arg(rt, args, 2)?);
    let (Some(from), Some(to)) = (Encoding::from_name(&from), Encoding::from_name(&to)) else {
        return Ok(Value::int(1));
    };
    let is_known = |e| {
        matches!(
            e,
            Encoding::Ascii | Encoding::Latin1 | Encoding::Utf16 | Encoding::Utf8
        )
    };
    if !is_known(from) || !is_known(to) {
        return Ok(Value::int(1));
    }
    let bytes = source.to_vec();
    let text = encoding::decode(rt, &bytes, from)?
        .as_string()
        .expect("text");
    let bytes = match to {
        // What does not fit becomes a question mark.
        Encoding::Ascii | Encoding::Latin1 => {
            let limit = if to == Encoding::Ascii { 0x80 } else { 0x100 };
            let text = text.text();
            text.code_points()
                .map(|c| if c < limit { c as u8 } else { b'?' })
                .collect()
        }
        _ => encoding::encode(text, to),
    };
    Ok(crate::support::new_buffer(rt, &bytes)?.into())
}

struct Converter {
    decoder: encoding_rs::Decoder,
    encoding: &'static encoding_rs::Encoding,
    is_fatal: bool,
    keeps_bom: bool,
}
impl NativeData for Converter {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}
impl Converter {
    fn reset(&mut self) {
        self.decoder = new_decoder(self.encoding, self.keeps_bom);
    }
}
fn new_decoder(encoding: &'static encoding_rs::Encoding, keeps_bom: bool) -> encoding_rs::Decoder {
    if keeps_bom {
        encoding.new_decoder_without_bom_handling()
    } else {
        encoding.new_decoder_with_bom_removal()
    }
}

const FLUSH: i32 = 1;
const FATAL: i32 = 2;
const IGNORE_BOM: i32 = 4;

/// (name, flags)
fn get_converter(rt: &mut Runtime, args: &Args) -> Result {
    let name = string_arg(rt, args, 0)?;
    let flags = int_arg(args, 1);
    let Some(encoding) = encoding_rs::Encoding::for_label(name.as_bytes()) else {
        return Ok(Value::UNDEFINED);
    };
    let keeps_bom = flags & IGNORE_BOM != 0;
    let converter = Converter {
        decoder: new_decoder(encoding, keeps_bom),
        encoding,
        is_fatal: flags & FATAL != 0,
        keeps_bom,
    };
    Ok(rt.new_native(None, converter).into())
}

/// (converter, bytes, flags, name)
fn decode(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut converter) = args.get(0).as_object().and_then(|o| o.data::<Converter>()) else {
        return rt.throw_type("Illegal invocation");
    };
    let Some(bytes) = slice_of(args.get(1)) else {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_INVALID_ARG_TYPE",
            "The \"input\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView.",
        );
    };
    let is_last = int_arg(args, 2) & FLUSH != 0;
    let room = converter
        .decoder
        .max_utf16_buffer_length(bytes.len())
        .unwrap_or(0);
    let mut units = vec![0u16; room];
    let written = if converter.is_fatal {
        let (result, _, written) = converter
            .decoder
            .decode_to_utf16_without_replacement(bytes, &mut units, is_last);
        if matches!(result, encoding_rs::DecoderResult::Malformed(..)) {
            converter.reset();
            let name = string_arg(rt, args, 3)?;
            let message = format!("The encoded data was not valid for encoding {name}");
            return throw_code(
                rt,
                ErrorKind::Type,
                "ERR_ENCODING_INVALID_ENCODED_DATA",
                &message,
            );
        }
        written
    } else {
        converter
            .decoder
            .decode_to_utf16(bytes, &mut units, is_last)
            .2
    };
    if is_last {
        converter.reset();
    }
    Ok(rt.new_utf16(&units[..written]).into())
}
