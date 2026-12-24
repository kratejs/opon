//! `encoding_binding`: `TextEncoder`, UTF-8 for `TextDecoder`, and domain
//! names in ASCII.

use crate::encoding;
use crate::support::{Binding, Shared, bool_arg, methods, set, slice_of, string_arg, throw_code};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Result, Runtime, Value};

struct Results(Shared<u32>);
impl NativeData for Results {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.array);
    }
}

pub static BINDING: Binding = Binding {
    name: "encoding_binding",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                // (string, target): how much was read and written is in an array.
                ("encodeInto", |rt, args| {
                    let Some(s) = args.get(0).as_string() else {
                        return rt.throw_type("source must be a string");
                    };
                    let Some(target) = slice_of(args.get(1)) else {
                        return rt.throw_type("target must be a Uint8Array");
                    };
                    let (read, written) = encoding::write_utf8(s, target);
                    let results = rt.extension::<Results>().expect("made with the binding");
                    results.0.set(0, read as u32);
                    results.0.set(1, written as u32);
                    Ok(Value::UNDEFINED)
                }),
                ("encodeUtf8String", |rt, args| {
                    let s = rt.to_string(args.get(0))?;
                    let bytes = encoding::encode(s, encoding::Encoding::Utf8);
                    Ok(rt.new_uint8_array(&bytes)?.into())
                }),
                ("decodeUTF8", decode_utf8),
                ("toASCII", |rt, args| {
                    let domain = string_arg(rt, args, 0)?;
                    let ascii = opon_std::url::domain_to_ascii(&domain).unwrap_or_default();
                    Ok(rt.string_value(&ascii))
                }),
                ("toUnicode", |rt, args| {
                    let domain = string_arg(rt, args, 0)?;
                    let unicode = super::url::to_unicode(&domain);
                    Ok(rt.string_value(&unicode))
                }),
            ],
        );
        let results = Shared::uint32(rt, 2);
        set(rt, target, "encodeIntoResults", results.array);
        rt.set_extension(Results(results));
        Ok(())
    },
};

/// (bytes, ignoreBOM, fatal)
fn decode_utf8(rt: &mut Runtime, args: &Args) -> Result {
    let Some(bytes) = slice_of(args.get(0)) else {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_INVALID_ARG_TYPE",
            "The \"list\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView.",
        );
    };
    let mut bytes = &bytes[..];
    if bool_arg(args, 2) && std::str::from_utf8(bytes).is_err() {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_ENCODING_INVALID_ENCODED_DATA",
            "The encoded data was not valid for encoding utf-8",
        );
    }
    if !bool_arg(args, 1) {
        bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    }
    encoding::decode(rt, bytes, encoding::Encoding::Utf8)
}
