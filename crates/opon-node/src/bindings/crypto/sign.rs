//! `Sign` and `Verify`, which hash first, and the job for signatures in one
//! step.

use super::errors::{OrThrow, invalid_arg_type};
use super::hash::{digest_arg, signing_digest};
use super::job::{self, Output};
use super::keys::{self, KEY_ARGS, optional_bytes, private_arg, public_arg};
use super::{construct, data_arg, define, optional_int, optional_text, plain_data, text_arg, this};
use crate::bindings::bytes;
use crate::support::throw_code;
use opon_node_crypto::hash::Hasher;
use opon_node_crypto::keys::ops::{self, SignOptions};
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::{Args, Object, Result, Runtime, Value};

/// The hash of what is to be signed or verified, until that is done.
struct Signing(Option<Hasher>);
plain_data!(Signing);

pub fn init(rt: &mut Runtime, target: Object) {
    let new: NativeFn = |rt, args| construct(rt, args, Signing(None));
    let init: NativeFn = |rt, args| {
        let name = text_arg(rt, args.get(0))?;
        let hasher = Hasher::new(signing_digest(rt, &name)?, None).or_throw(rt)?;
        this::<Signing>(rt, args)?.0 = Some(hasher);
        Ok(Value::UNDEFINED)
    };
    let update: NativeFn = |rt, args| {
        let data = data_arg(rt, args.get(0), args.get(1))?;
        match &mut this::<Signing>(rt, args)?.0 {
            Some(hasher) => Ok(hasher.update(&data).into()),
            None => not_initialised(rt),
        }
    };
    define(
        rt,
        target,
        "Sign",
        new,
        &[("init", init), ("update", update), ("sign", sign)],
    );
    define(
        rt,
        target,
        "Verify",
        new,
        &[("init", init), ("update", update), ("verify", verify)],
    );
    job::define(rt, target, &[("SignJob", sign_job)]);
}

fn not_initialised<T>(rt: &mut Runtime) -> Result<T> {
    throw_code(
        rt,
        ErrorKind::Error,
        "ERR_CRYPTO_INVALID_STATE",
        "Not initialised",
    )
}
fn take(rt: &mut Runtime, args: &Args) -> Result<Hasher> {
    match this::<Signing>(rt, args)?.0.take() {
        Some(hasher) => Ok(hasher),
        None => not_initialised(rt),
    }
}

/// (key..., padding, salt length, encoding)
fn sign(rt: &mut Runtime, args: &Args) -> Result {
    if this::<Signing>(rt, args)?.0.is_none() {
        return not_initialised(rt);
    }
    let key = private_arg(rt, args, 0)?;
    let mut hasher = take(rt, args)?;
    let options = options(args, KEY_ARGS);
    let signature = ops::sign_digest(&key, hasher.alg(), hasher.digest(), &options).or_throw(rt)?;
    bytes::buffer(rt, &signature)
}
/// (key..., signature, padding, salt length, encoding)
fn verify(rt: &mut Runtime, args: &Args) -> Result {
    if this::<Signing>(rt, args)?.0.is_none() {
        return not_initialised(rt);
    }
    let key = public_arg(rt, args, 0)?;
    let Some(signature) = bytes::copy(args.get(KEY_ARGS)) else {
        return invalid_arg_type(rt, "The signature must be a buffer");
    };
    let mut hasher = take(rt, args)?;
    let options = options(args, KEY_ARGS + 1);
    let key = key.public().expect("no secret key");
    let result = ops::verify_digest(key, hasher.alg(), hasher.digest(), &signature, &options);
    Ok(result.or_throw(rt)?.into())
}
fn options<'a>(args: &Args, at: usize) -> SignOptions<'a> {
    SignOptions {
        padding: optional_int(args.get(at)),
        salt_length: optional_int(args.get(at + 1)),
        p1363: args.get(at + 2) == Value::int(1),
        context: None,
    }
}

/// (mode, sign or verify, key..., data, digest, salt length, padding, encoding,
/// context, signature)
fn sign_job(rt: &mut Runtime, args: &Args) -> Result {
    let verifies = args.get(1) == Value::int(1);
    let key = if verifies {
        public_arg(rt, args, 2)?
    } else {
        opon_node_crypto::keys::Key::Private(private_arg(rt, args, 2)?)
    };
    let at = 2 + KEY_ARGS;
    let Some(data) = keys::optional_bytes(args.get(at)) else {
        return invalid_arg_type(rt, "The data must be a buffer");
    };
    let alg = match optional_text(args.get(at + 1)) {
        Some(name) => Some(digest_arg(rt, &name)?),
        None => None,
    };
    let salt_length = optional_int(args.get(at + 2));
    let padding = optional_int(args.get(at + 3));
    let p1363 = args.get(at + 4) == Value::int(1) || is_web_ec(args, &key);
    let context = optional_bytes(args.get(at + 5));
    let signature = optional_bytes(args.get(at + 6));
    if verifies && signature.is_none() {
        return invalid_arg_type(rt, "The signature must be a buffer");
    }
    let provider = if verifies {
        "VERIFYREQUEST"
    } else {
        "SIGNREQUEST"
    };
    job::construct(rt, args, provider, Value::UNDEFINED, move || {
        let options = SignOptions {
            padding,
            salt_length,
            p1363,
            context: context.as_ref().map(|c| &c[..]),
        };
        if let Some(signature) = signature.filter(|_| verifies) {
            let key = key.public().expect("no secret key");
            return Ok(Output::Bool(ops::verify(
                key, alg, &data, &signature, &options,
            )?));
        }
        let key = key.private().expect("a private key");
        Ok(Output::bytes(ops::sign(key, alg, &data, &options)?))
    })
}
/// WebCrypto's signatures of ECDSA are always two numbers side by side, whether
/// the library says so or not.
fn is_web_ec(args: &Args, key: &opon_node_crypto::keys::Key) -> bool {
    job::Mode::of(args) == job::Mode::Web
        && matches!(
            key.public(),
            Some(opon_node_crypto::keys::PublicKey::Ec { .. })
        )
}
