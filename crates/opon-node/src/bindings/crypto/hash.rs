//! `Hash`, `Hmac`, `Mac` and hashing in one step.

use super::errors::{OrThrow, invalid_arg_type, throw};
use super::{
    construct, data_arg, define, encoded, keys, optional_length, optional_text, plain_data,
    text_arg, this,
};
use crate::support::{methods, throw_code, throw_plain};
use opon_node_crypto::error::CryptoError;
use opon_node_crypto::hash::{self, HashAlg, Hasher};
use opon_node_crypto::mac;
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Object, Result, Runtime, Value};
use zeroize::Zeroizing;

struct Hash(Hasher);
/// `None` until `init`.
struct Hmac(Option<mac::Hmac>);
struct Mac(mac::Mac);
plain_data!(Hash, Hmac, Mac);

pub fn algorithm(rt: &mut Runtime, name: &str) -> Result<HashAlg> {
    match HashAlg::from_name(name) {
        Some(alg) => Ok(alg),
        None => throw(rt, &HashAlg::unknown(name)),
    }
}
/// For `createSign()`, which does not repeat the name.
pub fn signing_digest(rt: &mut Runtime, name: &str) -> Result<HashAlg> {
    match HashAlg::from_name(name) {
        Some(alg) => Ok(alg),
        None => throw_code(
            rt,
            ErrorKind::Type,
            "ERR_CRYPTO_INVALID_DIGEST",
            "Invalid digest",
        ),
    }
}
/// For a hash that is an argument of something else.
pub fn digest_arg(rt: &mut Runtime, name: &str) -> Result<HashAlg> {
    match HashAlg::from_name(name) {
        Some(alg) => Ok(alg),
        None => throw(rt, &CryptoError::invalid_digest(name)),
    }
}

pub fn init(rt: &mut Runtime, target: Object) {
    // (algorithm or another hash, length, -, -, function name, customization)
    define(
        rt,
        target,
        "Hash",
        |rt, args| {
            let length = optional_length(args.get(1));
            let other = args.get(0).as_object().and_then(|o| o.data::<Hash>());
            let hasher = match other {
                Some(other) => match other.0.copy(length).or_throw(rt)? {
                    Some(copy) => copy,
                    None => return throw_plain(rt, "Digest copy error"),
                },
                None => {
                    let name = text_arg(rt, args.get(0))?;
                    let alg = algorithm(rt, &name)?;
                    // So this version of Node answers, with OpenSSL 3.5.
                    if !args.get(4).is_undefined() || !args.get(5).is_undefined() {
                        return throw_plain(rt, "Digest method not supported");
                    }
                    Hasher::new(alg, length).or_throw(rt)?
                }
            };
            construct(rt, args, Hash(hasher))
        },
        &[
            ("update", |rt, args| {
                let data = data_arg(rt, args.get(0), args.get(1))?;
                Ok(this::<Hash>(rt, args)?.0.update(&data).into())
            }),
            ("digest", |rt, args| {
                let mut hash = this::<Hash>(rt, args)?;
                encoded(rt, hash.0.digest(), args.get(0))
            }),
        ],
    );
    define(
        rt,
        target,
        "Hmac",
        |rt, args| construct(rt, args, Hmac(None)),
        &[
            ("init", |rt, args| {
                let name = text_arg(rt, args.get(0))?;
                let key = keys::secret_arg(rt, args.get(1))?;
                let hmac = digest_arg(rt, &name)?;
                let Some(hmac) = mac::Hmac::new(hmac, &key) else {
                    return throw(rt, &CryptoError::invalid_digest(&name));
                };
                this::<Hmac>(rt, args)?.0 = Some(hmac);
                Ok(Value::UNDEFINED)
            }),
            ("update", |rt, args| {
                let data = data_arg(rt, args.get(0), args.get(1))?;
                Ok(this::<Hmac>(rt, args)?
                    .0
                    .as_mut()
                    .is_some_and(|h| h.update(&data))
                    .into())
            }),
            ("digest", |rt, args| {
                let digest = this::<Hmac>(rt, args)?
                    .0
                    .as_mut()
                    .map_or(Vec::new(), |h| h.digest());
                encoded(rt, &digest, args.get(0))
            }),
        ],
    );
    // (name, -, -, key, digest, cipher, iv, customization, salt, length)
    define(
        rt,
        target,
        "Mac",
        |rt, args| {
            let name = text_arg(rt, args.get(0))?;
            let key = keys::secret_arg(rt, args.get(3))?;
            let (digest, cipher) = (optional_text(args.get(4)), optional_text(args.get(5)));
            let [iv, customization, salt] = [6, 7, 8].map(|i| keys::optional_bytes(args.get(i)));
            let options = mac::MacOptions {
                digest: digest.as_deref(),
                cipher: cipher.as_deref(),
                iv: iv.as_ref().map(|b| &b[..]),
                customization: customization.as_ref().map(|b| &b[..]),
                salt: salt.as_ref().map(|b| &b[..]),
                output_length: optional_length(args.get(9)),
            };
            let mac = mac::Mac::new(&name, &key, &options).or_throw(rt)?;
            construct(rt, args, Mac(mac))
        },
        &[
            ("update", |rt, args| {
                let data = data_arg(rt, args.get(0), args.get(1))?;
                Ok(this::<Mac>(rt, args)?.0.update(&data).into())
            }),
            ("final", |rt, args| {
                match this::<Mac>(rt, args)?.0.finish() {
                    Some(result) => encoded(rt, &Zeroizing::new(result), args.get(0)),
                    None => {
                        let code = "ERR_CRYPTO_MAC_FINALIZED";
                        throw_code(rt, ErrorKind::Error, code, "MAC already finalized")
                    }
                }
            }),
        ],
    );
    methods(rt, target, &[("oneShotDigest", one_shot)]);
}

/// (algorithm, -, -, data, encoding, -, length, function name, customization)
fn one_shot(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(0))?;
    let Some(alg) = HashAlg::from_name(&name) else {
        return throw_plain(rt, &format!("Digest method {name} is not supported"));
    };
    if !args.get(7).is_undefined() || !args.get(8).is_undefined() {
        return throw_plain(rt, "Digest options are not supported");
    }
    let Some(data) = crate::bindings::bytes::borrow_or_text(args.get(3)) else {
        return invalid_arg_type(rt, "The input must be a string or a buffer");
    };
    let digest = hash::one_shot(alg, &data, optional_length(args.get(6))).or_throw(rt)?;
    encoded(rt, &digest, args.get(4))
}
