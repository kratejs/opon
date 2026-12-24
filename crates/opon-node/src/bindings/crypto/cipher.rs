//! `CipherBase`, encryption with RSA in one step, and `getCipherInfo`.

use super::errors::{OrThrow, invalid_arg_type};
use super::keys::{self, KEY_ARGS, private_arg, public_arg};
use super::{
    construct, data_arg, define, optional_length, optional_text, plain_data, text_arg, this,
};
use crate::bindings::bytes;
use crate::support::{methods, set_number, set_string};
use opon_node_crypto::cipher::{Cipher, CipherInfo, CipherOptions, CtsMode, Mode};
use opon_node_crypto::keys::ops::{self, Oaep};
use opon_vm::function::NativeFn;
use opon_vm::{Args, Object, Result, Runtime, Value};
use zeroize::Zeroizing;

struct CipherBase(Cipher);
plain_data!(CipherBase);

pub fn init(rt: &mut Runtime, target: Object) {
    define(rt, target, "CipherBase", new, METHODS);
    methods(
        rt,
        target,
        &[
            ("getCipherInfo", cipher_info),
            ("publicEncrypt", |rt, args| {
                rsa(rt, args, Operation::PublicEncrypt)
            }),
            ("publicDecrypt", |rt, args| {
                rsa(rt, args, Operation::PublicDecrypt)
            }),
            ("privateEncrypt", |rt, args| {
                rsa(rt, args, Operation::PrivateEncrypt)
            }),
            ("privateDecrypt", |rt, args| {
                rsa(rt, args, Operation::PrivateDecrypt)
            }),
        ],
    );
}

/// (encrypts, cipher, key, iv, tag length, CTS mode, XTS standard)
fn new(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(1))?;
    let key = keys::secret_arg(rt, args.get(2))?;
    let iv = if args.get(3).is_null() {
        None
    } else {
        match bytes::borrow_or_text(args.get(3)) {
            Some(iv) => Some(iv.into_owned()),
            None => return invalid_arg_type(rt, "The iv must be a string, a buffer or null"),
        }
    };
    let options = CipherOptions {
        auth_tag_length: optional_length(args.get(4)),
        cts_mode: match optional_text(args.get(5)).as_deref() {
            Some("CS1") => Some(CtsMode::Cs1),
            Some("CS2") => Some(CtsMode::Cs2),
            Some("CS3") => Some(CtsMode::Cs3),
            _ => None,
        },
        xts_ieee: optional_text(args.get(6)).map(|s| s == "IEEE"),
    };
    let encrypts = args.get(0) == Value::TRUE;
    let cipher = Cipher::new(encrypts, &name, &key, iv.as_deref(), &options).or_throw(rt)?;
    construct(rt, args, CipherBase(cipher))
}

const METHODS: &[(&str, NativeFn)] = &[
    ("update", |rt, args| {
        let data = data_arg(rt, args.get(0), args.get(1))?;
        if data.len() > i32::MAX as usize {
            return super::errors::out_of_range(rt, "data is too long");
        }
        let mut cipher = this::<CipherBase>(rt, args)?;
        let out = Zeroizing::new(cipher.0.update(&data).or_throw(rt)?);
        bytes::buffer(rt, &out)
    }),
    ("final", |rt, args| {
        let mut cipher = this::<CipherBase>(rt, args)?;
        let out = Zeroizing::new(cipher.0.finish().or_throw(rt)?);
        bytes::buffer(rt, &out)
    }),
    // For these the crate has the error that the library would make of `false`.
    ("setAutoPadding", |rt, args| {
        let on = args.get(0) != Value::FALSE;
        this::<CipherBase>(rt, args)?
            .0
            .set_auto_padding(on)
            .or_throw(rt)?;
        Ok(Value::TRUE)
    }),
    ("getAuthTag", |rt, args| {
        let cipher = this::<CipherBase>(rt, args)?;
        let tag = cipher.0.auth_tag().map(<[u8]>::to_vec).or_throw(rt)?;
        bytes::buffer(rt, &tag)
    }),
    ("setAuthTag", |rt, args| {
        let tag = data_arg(rt, args.get(0), Value::UNDEFINED)?;
        this::<CipherBase>(rt, args)?
            .0
            .set_auth_tag(&tag)
            .or_throw(rt)?;
        Ok(Value::TRUE)
    }),
    ("setAAD", |rt, args| {
        let aad = data_arg(rt, args.get(0), Value::UNDEFINED)?;
        let plaintext = optional_length(args.get(1));
        this::<CipherBase>(rt, args)?
            .0
            .set_aad(&aad, plaintext)
            .or_throw(rt)?;
        Ok(Value::TRUE)
    }),
];

enum Operation {
    PublicEncrypt,
    PublicDecrypt,
    PrivateEncrypt,
    PrivateDecrypt,
}
/// (key..., data, padding, OAEP hash, OAEP label, MGF1 hash)
fn rsa(rt: &mut Runtime, args: &Args, operation: Operation) -> Result {
    let public = match operation {
        Operation::PublicEncrypt | Operation::PublicDecrypt => Some(public_arg(rt, args, 0)?),
        _ => None,
    };
    let private = match operation {
        Operation::PrivateEncrypt | Operation::PrivateDecrypt => Some(private_arg(rt, args, 0)?),
        _ => None,
    };
    let Some(data) = keys::optional_bytes(args.get(KEY_ARGS)) else {
        return invalid_arg_type(rt, "The data must be a buffer");
    };
    let padding = rt.to_int32(args.get(KEY_ARGS + 1))?;
    let (hash, mgf) = (
        optional_text(args.get(KEY_ARGS + 2)),
        optional_text(args.get(KEY_ARGS + 4)),
    );
    let label = keys::optional_bytes(args.get(KEY_ARGS + 3));
    let oaep = Oaep {
        hash: hash.as_deref(),
        mgf: mgf.as_deref(),
        label: label.as_ref().map_or(&[], |l| &l[..]),
    };
    let public = public.as_ref().and_then(|k| k.public());
    let result = match (operation, public, private.as_deref()) {
        (Operation::PublicEncrypt, Some(key), _) => ops::public_encrypt(key, padding, &oaep, &data),
        (Operation::PublicDecrypt, Some(key), _) => ops::public_decrypt(key, padding, &data),
        (Operation::PrivateEncrypt, _, Some(key)) => ops::private_encrypt(key, padding, &data),
        (_, _, Some(key)) => ops::private_decrypt(key, padding, &oaep, &data),
        _ => unreachable!("each operation has its key"),
    };
    let result = Zeroizing::new(result.or_throw(rt)?);
    bytes::buffer(rt, &result)
}

/// (target, name or number, key length, iv length)
fn cipher_info(rt: &mut Runtime, args: &Args) -> Result {
    let Some(target) = args.get(0).as_object() else {
        return rt.throw_type("getCipherInfo needs an object");
    };
    let which = args.get(1);
    let info = if which.is_number() {
        let nid = which.as_number();
        (nid >= 0.0)
            .then(|| CipherInfo::from_nid(nid as u32))
            .flatten()
    } else {
        optional_text(which).and_then(|name| CipherInfo::from_name(&name))
    };
    let Some(info) = info else {
        return Ok(Value::UNDEFINED);
    };
    // A length that is negative is one no cipher has.
    let length = |i: usize| {
        let value = args.get(i);
        value
            .is_number()
            .then(|| optional_length(value).unwrap_or(usize::MAX))
    };
    let Some(iv_length) = info.check_lengths(length(2), length(3)) else {
        return Ok(Value::UNDEFINED);
    };
    set_string(rt, target, "mode", info.mode.name());
    set_string(rt, target, "name", info.name);
    set_number(rt, target, "nid", info.nid as f64);
    if !matches!(info.mode, Mode::ChaCha | Mode::ChaChaPoly) {
        set_number(rt, target, "blockSize", info.block_size as f64);
    }
    if iv_length != 0 {
        set_number(rt, target, "ivLength", iv_length as f64);
    }
    set_number(
        rt,
        target,
        "keyLength",
        length(2).unwrap_or(info.key_len) as f64,
    );
    Ok(target.into())
}
