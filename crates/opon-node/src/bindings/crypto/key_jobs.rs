//! Jobs that make keys, and key encapsulation.

use super::errors::{OrThrow, invalid_arg_type, invalid_arg_value};
use super::hash::digest_arg;
use super::job::{self, Mode, Output, pair};
use super::keys::{self, Form, KEY_ARGS, Protection, new_crypto_key, private_arg, public_arg};
use super::{length_arg, optional_length, optional_text, text_arg};
use crate::bindings::bytes;
use crate::support::{set, throw_code};
use opon_node_crypto::error::CryptoError;
use opon_node_crypto::hash::HashAlg;
use opon_node_crypto::keys::modp::DhGroup;
use opon_node_crypto::keys::{self as native, Key, PrivateKey, PssLimits, RsaUse, ops};
use opon_node_crypto::random;
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::sync::Arc;
use zeroize::Zeroizing;

pub fn init(rt: &mut Runtime, target: Object) {
    job::define(
        rt,
        target,
        &[
            ("SecretKeyGenJob", secret_key),
            ("RsaKeyPairGenJob", rsa),
            ("DsaKeyPairGenJob", dsa),
            ("EcKeyPairGenJob", ec),
            ("DhKeyPairGenJob", dh),
            ("NamedKeyPairGenJob", named),
            ("KEMEncapsulateJob", encapsulate),
            ("KEMDecapsulateJob", decapsulate),
        ],
    );
}

fn usages(rt: &mut Runtime, value: Value) -> Result<u32> {
    rt.to_uint32(value)
}

/// (mode, bits), and for WebCrypto (algorithm, usages, extractable)
fn secret_key(rt: &mut Runtime, args: &Args) -> Result {
    let bits = length_arg(rt, args.get(1))?;
    let usages = usages(rt, args.get(3))?;
    let extractable = args.get(4) == Value::TRUE;
    let is_web = Mode::of(args) == Mode::Web;
    job::construct(rt, args, "KEYGENREQUEST", args.get(2), move || {
        // `lib/` has HMAC keys of any number of bits only for WebCrypto, which
        // wants the superfluous ones to be zero.
        let mut bytes = Zeroizing::new(random::bytes(if is_web {
            bits.div_ceil(8)
        } else {
            bits / 8
        })?);
        if is_web && bits % 8 != 0 {
            *bytes.last_mut().expect("there are bits") &= 0xff << (8 - bits % 8);
        }
        let key = Key::secret(&bytes);
        Ok(Output::make(move |rt, mode, algorithm| match mode {
            Mode::Web => new_crypto_key(rt, key, algorithm, usages, extractable),
            _ => Ok(keys::new_handle(rt, key)),
        }))
    })
}

/// Arguments from `at` on are for the result: formats and types of public and
/// private key, cipher and passphrase; or for WebCrypto the algorithm, the
/// usages of both, and whether the private one can be exported.
fn key_pair(
    rt: &mut Runtime,
    args: &Args,
    at: usize,
    generate: impl FnOnce() -> std::result::Result<PrivateKey, CryptoError> + Send + 'static,
) -> Result {
    let provider = "KEYPAIRGENREQUEST";
    if Mode::of(args) == Mode::Web {
        let (public_usages, private_usages) =
            (usages(rt, args.get(at + 1))?, usages(rt, args.get(at + 2))?);
        let extractable = args.get(at + 3) == Value::TRUE;
        return job::construct(rt, args, provider, args.get(at), move || {
            let private = generate()?;
            let public = Key::Public(Arc::new(private.public.clone()));
            let private = Key::Private(Arc::new(private));
            Ok(Output::make(move |rt, _, algorithm| {
                let public = new_crypto_key(rt, public, algorithm, public_usages, true)?;
                let private = new_crypto_key(rt, private, algorithm, private_usages, extractable)?;
                let both = rt.new_object();
                set(rt, both, "publicKey", public);
                set(rt, both, "privateKey", private);
                Ok(both.into())
            }))
        });
    }
    let public_form = Form::of(rt, args.get(at), args.get(at + 1))?;
    let private_form = Form::of(rt, args.get(at + 2), args.get(at + 3))?;
    let protection: Protection = keys::protection(rt, args.get(at + 4), args.get(at + 5))?;
    job::construct(rt, args, provider, Value::UNDEFINED, move || {
        let private = generate()?;
        let public = Key::Public(Arc::new(private.public.clone()));
        let private = Key::Private(Arc::new(private));
        // Written here, as a passphrase makes that slow on purpose.
        let public = keys::write(&public, public_form, &None)?;
        let private = keys::write(&private, private_form, &protection)?;
        Ok(Output::make(move |rt, _, _| {
            let public = public.into_value(rt)?;
            let private = private.into_value(rt)?;
            Ok(pair(rt, public, private))
        }))
    })
}

/// (mode, variant, bits, exponent), for RSA-PSS (hash, MGF1 hash, salt length)
fn rsa(rt: &mut Runtime, args: &Args) -> Result {
    const PSS: i32 = 1;
    let bits = length_arg(rt, args.get(2))?;
    let exponent = rt.to_uint32(args.get(3))? as u64;
    if args.get(1) != Value::int(PSS) || Mode::of(args) == Mode::Web {
        return key_pair(rt, args, 4, move || {
            native::generate_rsa(bits, exponent, RsaUse::Any)
        });
    }
    let mut digest = |i: usize| match optional_text(args.get(i)) {
        Some(name) => digest_arg(rt, &name).map(Some),
        None => Ok(None),
    };
    let (hash, mgf) = (digest(4)?, digest(5)?);
    let salt = optional_length(args.get(6));
    let usage = if hash.is_none() && mgf.is_none() && salt.is_none() {
        RsaUse::Pss(None)
    } else {
        // What is not said is SHA-1 to OpenSSL, unless there is a hash.
        let default = hash.unwrap_or(HashAlg::Sha1);
        RsaUse::Pss(Some(PssLimits {
            hash: default,
            mgf: mgf.unwrap_or(default),
            salt: salt.unwrap_or(default.size()),
        }))
    };
    key_pair(rt, args, 7, move || {
        native::generate_rsa(bits, exponent, usage)
    })
}

/// (mode, bits, bits of the divisor or -1)
fn dsa(rt: &mut Runtime, args: &Args) -> Result {
    let bits = length_arg(rt, args.get(1))?;
    let divisor = optional_length(args.get(2));
    key_pair(rt, args, 3, move || native::generate_dsa(bits, divisor))
}

/// (mode, curve, encoding of the parameters)
fn ec(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(1))?;
    if native::Curve::from_name(&name).is_none() {
        return Err::<(), _>(native::invalid_curve())
            .or_throw(rt)
            .map(|_| Value::UNDEFINED);
    }
    let explicit = args.get(2) == Value::int(0);
    key_pair(rt, args, 3, move || native::generate_ec(&name, explicit))
}

/// (mode, group) or (mode, prime or its bits, generator)
fn dh(rt: &mut Runtime, args: &Args) -> Result {
    let first = args.get(1);
    if let Some(name) = first.as_string() {
        let Some(group) = DhGroup::named(&name.to_rust_string()) else {
            let code = "ERR_CRYPTO_UNKNOWN_DH_GROUP";
            return throw_code(rt, ErrorKind::Error, code, "Unknown DH group");
        };
        return key_pair(rt, args, 2, move || native::generate_dh(group));
    }
    let generator = rt.to_uint32(args.get(2))?;
    if first.is_number() {
        let bits = length_arg(rt, first)?;
        return key_pair(rt, args, 3, move || {
            native::generate_dh(DhGroup::generate(bits, generator)?)
        });
    }
    let Some(prime) = bytes::copy(first) else {
        return invalid_arg_type(rt, "The prime must be a buffer");
    };
    key_pair(rt, args, 3, move || {
        native::generate_dh(DhGroup::new(&prime, &generator.to_be_bytes())?)
    })
}

/// (mode, name)
fn named(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(1))?;
    let is_known = native::cfrg::Kind::ALL
        .iter()
        .any(|k| k.name().eq_ignore_ascii_case(&name))
        || native::pqc::Kind::from_name(&name).is_some();
    if !is_known {
        return invalid_arg_value(rt, "Invalid key type");
    }
    key_pair(rt, args, 2, move || native::generate_named(&name))
}

/// (mode, key...)
fn encapsulate(rt: &mut Runtime, args: &Args) -> Result {
    let key = public_arg(rt, args, 1)?;
    job::construct(rt, args, "DERIVEBITSREQUEST", Value::UNDEFINED, move || {
        let (shared, sealed) = ops::encapsulate(key.public().expect("no secret key"))?;
        let shared = Zeroizing::new(shared);
        Ok(Output::make(move |rt, mode, _| {
            if mode != Mode::Web {
                let shared = bytes::buffer(rt, &shared)?;
                let sealed = bytes::buffer(rt, &sealed)?;
                return Ok(pair(rt, shared, sealed));
            }
            let both = rt.new_object();
            let shared = bytes::array_buffer(rt, &shared)?;
            set(rt, both, "sharedKey", shared);
            let sealed = bytes::array_buffer(rt, &sealed)?;
            set(rt, both, "ciphertext", sealed);
            Ok(both.into())
        }))
    })
}

/// (mode, key..., ciphertext)
fn decapsulate(rt: &mut Runtime, args: &Args) -> Result {
    let key = private_arg(rt, args, 1)?;
    let Some(sealed) = bytes::copy(args.get(1 + KEY_ARGS)) else {
        return invalid_arg_type(rt, "The ciphertext must be a buffer");
    };
    job::construct(rt, args, "DERIVEBITSREQUEST", Value::UNDEFINED, move || {
        Ok(Output::buffer(ops::decapsulate(&key, &sealed)?))
    })
}
