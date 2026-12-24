//! `crypto`: what Node's `lib/internal/crypto` calls. The computing is in
//! `opon-node-crypto`; here arguments are read and results made.
//!
//! | file | |
//! |---|---|
//! | `keys` | key handles, native halves of `KeyObject` and `CryptoKey` |
//! | `hash`, `sign`, `cipher`, `exchange` | the classes that work step by step |
//! | `job` | jobs: at once, or on another thread |
//! | `derive_jobs`, `key_jobs`, `web_jobs` | the job classes |
//! | `x509`, `context` | certificates, `SecureContext` and roots |
//!
//! Lengths and offsets from JavaScript are checked against the buffers as they
//! are when they are used. Secrets are copied into memory that is wiped.

mod cipher;
pub mod context;
mod derive_jobs;
pub mod errors;
mod exchange;
mod hash;
mod job;
mod key_jobs;
pub mod keys;
mod sign;
mod web_jobs;
pub mod x509;

use crate::support::{Binding, class, methods, push, set, throw_code};
use errors::invalid_arg_type;
use opon_node_crypto::{cipher as ciphers, hash as hashes, keys as native_keys, mac as macs};
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::{Args, Object, Result, Runtime, Value};
use subtle::ConstantTimeEq;

pub use keys::require;

pub static BINDING: Binding = Binding {
    name: "crypto",
    init,
};

/// A class that is kept for making objects of it later.
macro_rules! class_extension {
    ($name:ident) => {
        pub struct $name(pub opon_vm::Object);
        impl opon_vm::object::NativeData for $name {
            const KIND: opon_vm::cell::Kind = opon_vm::cell::Kind::Internal;
            fn trace(&self, marker: &mut opon_vm::heap::Marker) {
                marker.value(self.0.into());
            }
        }
    };
}
pub(super) use class_extension;

/// Rust data of an object that refers to no values.
macro_rules! plain_data {
    ($($name:ty),+) => {
        $(impl opon_vm::object::NativeData for $name {
            const KIND: opon_vm::cell::Kind = opon_vm::cell::Kind::Native;
            fn trace(&self, _: &mut opon_vm::heap::Marker) {}
        })+
    };
}
use plain_data;

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    crate::bindings::add_values(rt, target, "crypto")?;
    keys::init(rt, target);
    hash::init(rt, target);
    sign::init(rt, target);
    cipher::init(rt, target);
    exchange::init(rt, target);
    derive_jobs::init(rt, target);
    key_jobs::init(rt, target);
    web_jobs::init(rt, target);
    x509::init(rt, target);
    context::init(rt, target);
    methods(rt, target, FUNCTIONS);
    Ok(())
}

const FUNCTIONS: &[(&str, NativeFn)] = &[
    ("getCiphers", |rt, _| {
        names(rt, ciphers::CIPHERS.iter().map(|c| c.alias))
    }),
    ("getHashes", |rt, _| {
        names(rt, hashes::HASH_NAMES.iter().copied())
    }),
    ("getMacs", |rt, _| {
        names(rt, macs::MAC_NAMES.iter().copied())
    }),
    ("getCurves", |rt, _| {
        names(rt, native_keys::ec::CURVE_NAMES.iter().copied())
    }),
    ("getPqcKeyTypes", |rt, _| {
        // `generateKeyPair` looks them up by their lower case.
        let list: Vec<String> = native_keys::pqc::Kind::all()
            .map(|k| k.jwk_name())
            .collect();
        names(rt, list.iter().map(String::as_str))
    }),
    // The library passes numbers from these back to save looking names up.
    // Names are looked up quickly enough here.
    ("getCachedAliases", |rt, _| {
        Ok(rt.new_object_with_proto(None).into())
    }),
    ("getCachedMacAliases", |rt, _| {
        Ok(rt.new_object_with_proto(None).into())
    }),
    ("getFipsCrypto", |_, _| Ok(Value::int(0))),
    ("testFipsCrypto", |_, _| Ok(Value::int(0))),
    ("getFipsCryptoGeneration", |_, _| Ok(Value::int(0))),
    ("setupFipsIndicatorChannel", |_, _| Ok(Value::UNDEFINED)),
    ("setFipsCrypto", |rt, args| {
        if !crate::support::bool_arg(args, 0) {
            return Ok(Value::UNDEFINED);
        }
        // Nothing here is certified: to agree would be a lie.
        let message = "Cannot set FIPS mode in a non-FIPS build.";
        throw_code(rt, ErrorKind::Error, "ERR_CRYPTO_FIPS_UNAVAILABLE", message)
    }),
    // There are no engines, so none is ever found.
    ("setEngine", |_, _| Ok(Value::FALSE)),
    ("getOpenSSLSecLevelCrypto", |_, _| {
        Ok(Value::int(
            opon_node_crypto::tls::context::DEFAULT_LEVEL as i32,
        ))
    }),
    // Without OpenSSL's secure heap, as if it had not been asked for.
    ("secureHeapUsed", |_, _| Ok(Value::UNDEFINED)),
    ("secureBuffer", |rt, args| {
        let length = crate::support::number_arg(args, 0);
        if !(0.0..=i32::MAX as f64).contains(&length) {
            return errors::out_of_range(rt, "The length is out of range");
        }
        Ok(rt
            .new_zeroed_array(opon_vm::typed_array::Element::Uint8, length as usize)?
            .into())
    }),
    ("timingSafeEqual", |rt, args| {
        let mut sides = Vec::with_capacity(2);
        for i in 0..2 {
            let Some(bytes) = super::bytes::borrow(args.get(i)) else {
                return invalid_arg_type(
                    rt,
                    &format!(
                        "The \"buf{}\" argument must be an instance of ArrayBuffer, Buffer, \
                     TypedArray, or DataView.",
                        i + 1
                    ),
                );
            };
            sides.push(bytes);
        }
        if sides[0].len() != sides[1].len() {
            let message = "Input buffers must have the same byte length";
            return throw_code(
                rt,
                ErrorKind::Range,
                "ERR_CRYPTO_TIMING_SAFE_EQUAL_LENGTH",
                message,
            );
        }
        Ok(bool::from(sides[0].ct_eq(&sides[1])).into())
    }),
];

/// An array of strings.
pub fn names<'a>(rt: &mut Runtime, list: impl Iterator<Item = &'a str>) -> Result {
    let array = rt.new_array();
    for name in list {
        let name = rt.string_value(name);
        push(rt, array, name);
    }
    Ok(array.into())
}

/// A class of objects with Rust data.
fn define(
    rt: &mut Runtime,
    target: Object,
    name: &str,
    construct: NativeFn,
    list: &[(&str, NativeFn)],
) {
    let ctor = class(rt, name, None, construct, list);
    set(rt, target, name, ctor.into());
}
/// Makes such an object in its constructor.
fn construct(rt: &mut Runtime, args: &Args, data: impl opon_vm::object::NativeData) -> Result {
    if !args.is_construct() {
        return crate::support::illegal(rt);
    }
    let proto = crate::support::new_target_prototype(rt, args)?;
    Ok(rt.new_native(Some(proto), data).into())
}
/// The data of `this`.
fn this<T: opon_vm::object::NativeData>(
    rt: &mut Runtime,
    args: &Args,
) -> Result<opon_vm::object::Data<T>> {
    match args.this.as_object().and_then(|o| o.data::<T>()) {
        Some(data) => Ok(data),
        None => rt.throw_type("Illegal invocation"),
    }
}

/// An argument that has to be a string.
fn text_arg(rt: &mut Runtime, value: Value) -> Result<String> {
    match value.as_string() {
        Some(text) => Ok(text.to_rust_string()),
        None => invalid_arg_type(rt, "A string is needed"),
    }
}
fn optional_text(value: Value) -> Option<String> {
    value.as_string().map(|text| text.to_rust_string())
}
/// A number that is there and not negative; the library writes -1 for none.
fn optional_length(value: Value) -> Option<usize> {
    let number = value.is_number().then(|| value.as_number())?;
    (0.0..=u32::MAX as f64)
        .contains(&number)
        .then_some(number as usize)
}
fn optional_int(value: Value) -> Option<i32> {
    value.is_number().then(|| value.as_number() as i32)
}
/// A length of something to be made; it is limited to 2 GiB, as in Node.
fn length_arg(rt: &mut Runtime, value: Value) -> Result<usize> {
    match optional_length(value).filter(|&n| n <= i32::MAX as usize) {
        Some(length) => Ok(length),
        None => errors::out_of_range(rt, "length is too large"),
    }
}
fn invalid_this<T>(rt: &mut Runtime, class: &str) -> Result<T> {
    let message = format!("Value of \"this\" must be of type {class}");
    throw_code(rt, ErrorKind::Type, "ERR_INVALID_THIS", &message)
}
/// The data of an `update()`: a string in an encoding, or bytes.
fn data_arg<'a>(
    rt: &mut Runtime,
    data: Value,
    encoding: Value,
) -> Result<std::borrow::Cow<'a, [u8]>> {
    use crate::encoding::{Encoding, bytes_or_string};
    if data.is_string() {
        let encoding = Encoding::from_value(encoding, Encoding::Utf8);
        return Ok(bytes_or_string(rt, data, encoding)?.into());
    }
    match super::bytes::borrow(data) {
        Some(bytes) => Ok(bytes),
        None => invalid_arg_type(rt, "The data must be a string or a buffer"),
    }
}
/// A result in the encoding asked for, or as a `Buffer`.
fn encoded(rt: &mut Runtime, bytes: &[u8], encoding: Value) -> Result {
    use crate::encoding::{Encoding, decode};
    decode(rt, bytes, Encoding::from_value(encoding, Encoding::Buffer))
}
