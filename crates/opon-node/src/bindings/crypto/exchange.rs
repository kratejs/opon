//! `DiffieHellman`, `DiffieHellmanGroup` and `ECDH`: exchanges of keys that hold
//! their state.

use super::errors::{OrThrow, failed, invalid_arg_type};
use super::keys::point_format;
use super::{construct, define, plain_data, text_arg, this};
use crate::bindings::bytes;
use crate::support::{methods, prototype_of, throw_code};
use opon_node_crypto::asn1::trim;
use opon_node_crypto::keys::Curve;
use opon_node_crypto::keys::ec::Point;
use opon_node_crypto::keys::modp::DhGroup;
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::{Args, Object, Result, Runtime, Value};
use zeroize::Zeroizing;

struct Dh {
    group: DhGroup,
    /// What `DH_check` says of the group, once it was asked.
    verdict: Option<u32>,
    public: Option<Vec<u8>>,
    private: Option<Zeroizing<Vec<u8>>>,
}
struct Ecdh {
    curve: Curve,
    public: Option<Point>,
    private: Option<Zeroizing<Vec<u8>>>,
}
plain_data!(Dh, Ecdh);

pub fn init(rt: &mut Runtime, target: Object) {
    define(rt, target, "DiffieHellman", new_dh, DH_METHODS);
    define(
        rt,
        target,
        "DiffieHellmanGroup",
        |rt, args| {
            let name = text_arg(rt, args.get(0))?;
            match DhGroup::named(&name) {
                Some(group) => construct(
                    rt,
                    args,
                    Dh {
                        group,
                        verdict: Some(0),
                        public: None,
                        private: None,
                    },
                ),
                None => throw_code(
                    rt,
                    ErrorKind::Error,
                    "ERR_CRYPTO_UNKNOWN_DH_GROUP",
                    "Unknown DH group",
                ),
            }
        },
        DH_METHODS,
    );
    for name in ["DiffieHellman", "DiffieHellmanGroup"] {
        let key = rt.key(name);
        let ctor = rt
            .ordinary_property(target, key)
            .and_then(|p| p.value.as_object());
        let proto = prototype_of(rt, ctor.expect("just defined"));
        let key = rt.key("verifyError");
        let get: NativeFn = |rt, args| {
            let mut dh = this::<Dh>(rt, args)?;
            let verdict = match dh.verdict {
                Some(verdict) => verdict,
                None => dh.group.check(),
            };
            dh.verdict = Some(verdict);
            Ok(Value::number(verdict as f64))
        };
        rt.define_accessor(proto, key, Some(get), None, 0);
    }
    define(
        rt,
        target,
        "ECDH",
        |rt, args| {
            let name = text_arg(rt, args.get(0))?;
            let curve = curve_arg(rt, &name)?;
            construct(
                rt,
                args,
                Ecdh {
                    curve,
                    public: None,
                    private: None,
                },
            )
        },
        ECDH_METHODS,
    );
    methods(rt, target, &[("ECDHConvertKey", convert_key)]);
}

fn curve_arg(rt: &mut Runtime, name: &str) -> Result<Curve> {
    match Curve::from_name(name) {
        Some(curve) => Ok(curve),
        None => throw_code(
            rt,
            ErrorKind::Type,
            "ERR_CRYPTO_INVALID_CURVE",
            "Invalid EC curve name",
        ),
    }
}

/// (bits or prime, generator)
fn new_dh(rt: &mut Runtime, args: &Args) -> Result {
    let generator = args.get(1);
    let generator = if generator.is_number() {
        // Nothing negative generates anything; 0 is refused below.
        let number = generator.as_number().clamp(0.0, u32::MAX as f64) as u32;
        trim(&number.to_be_bytes()).to_vec()
    } else {
        match bytes::copy(generator) {
            Some(bytes) => trim(&bytes).to_vec(),
            None => return invalid_arg_type(rt, "The generator must be a number or a buffer"),
        }
    };
    let bits = args.get(0);
    let (group, verdict) = if bits.is_number() {
        if generator.len() > 4 {
            return throw_code(
                rt,
                ErrorKind::Type,
                "ERR_INVALID_ARG_VALUE",
                "Invalid DH parameters",
            );
        }
        let bits = bits.as_number().max(0.0) as usize;
        let g = generator.iter().fold(0, |n, b| n << 8 | *b as u32);
        (DhGroup::generate(bits, g).or_throw(rt)?, Some(0))
    } else {
        let Some(prime) = bytes::copy(bits) else {
            return invalid_arg_type(rt, "The prime must be a buffer");
        };
        (DhGroup::new(&prime, &generator).or_throw(rt)?, None)
    };
    construct(
        rt,
        args,
        Dh {
            group,
            verdict,
            public: None,
            private: None,
        },
    )
}

fn no_key<T>(rt: &mut Runtime, which: &str) -> Result<T> {
    let message = format!("No {which} key - did you forget to generate one?");
    throw_code(rt, ErrorKind::Error, "ERR_CRYPTO_INVALID_STATE", &message)
}
fn key_arg(rt: &mut Runtime, args: &Args) -> Result<Zeroizing<Vec<u8>>> {
    match bytes::copy(args.get(0)) {
        Some(key) => Ok(Zeroizing::new(key)),
        None => invalid_arg_type(rt, "The key must be a buffer"),
    }
}

const DH_METHODS: &[(&str, NativeFn)] = &[
    ("generateKeys", |rt, args| {
        let mut dh = this::<Dh>(rt, args)?;
        let private = match dh.private.take() {
            Some(private) => private,
            None => dh.group.generate_private().or_throw(rt)?,
        };
        let Some(public) = dh.group.public_key(&private) else {
            return failed(rt, "Key generation failed");
        };
        let public = trim(&public).to_vec();
        dh.private = Some(private);
        dh.public = Some(public.clone());
        bytes::buffer(rt, &public)
    }),
    ("computeSecret", |rt, args| {
        let dh = this::<Dh>(rt, args)?;
        let peer = key_arg(rt, args)?;
        let Some(private) = &dh.private else {
            return failed(rt, "Failed to compute shared secret");
        };
        let secret = Zeroizing::new(dh.group.compute(private, &peer).or_throw(rt)?);
        bytes::buffer(rt, &secret)
    }),
    ("getPrime", |rt, args| {
        let dh = this::<Dh>(rt, args)?;
        bytes::buffer(rt, &dh.group.p)
    }),
    ("getGenerator", |rt, args| {
        let dh = this::<Dh>(rt, args)?;
        bytes::buffer(rt, &dh.group.g)
    }),
    ("getPublicKey", |rt, args| {
        match &this::<Dh>(rt, args)?.public {
            Some(key) => bytes::buffer(rt, key),
            None => no_key(rt, "public"),
        }
    }),
    ("getPrivateKey", |rt, args| {
        match &this::<Dh>(rt, args)?.private {
            Some(key) => bytes::buffer(rt, trim(key)),
            None => no_key(rt, "private"),
        }
    }),
    ("setPublicKey", |rt, args| {
        let key = key_arg(rt, args)?;
        this::<Dh>(rt, args)?.public = Some(trim(&key).to_vec());
        Ok(Value::UNDEFINED)
    }),
    ("setPrivateKey", |rt, args| {
        let key = key_arg(rt, args)?;
        this::<Dh>(rt, args)?.private = Some(Zeroizing::new(trim(&key).to_vec()));
        Ok(Value::UNDEFINED)
    }),
];

const ECDH_METHODS: &[(&str, NativeFn)] = &[
    ("generateKeys", |rt, args| {
        let mut ecdh = this::<Ecdh>(rt, args)?;
        let private = Zeroizing::new(ecdh.curve.generate().or_throw(rt)?);
        ecdh.public = ecdh.curve.public_key(&private);
        ecdh.private = Some(private);
        Ok(Value::UNDEFINED)
    }),
    // A string says that the peer's key is not valid.
    ("computeSecret", |rt, args| {
        let ecdh = this::<Ecdh>(rt, args)?;
        let peer = key_arg(rt, args)?;
        let Some(peer) = ecdh.curve.decode(&peer) else {
            return Ok(rt.string_value(""));
        };
        let secret = ecdh
            .private
            .as_ref()
            .and_then(|key| ecdh.curve.diffie_hellman(key, &peer));
        match secret {
            Some(secret) => bytes::buffer(rt, &Zeroizing::new(secret)),
            None => failed(rt, "Failed to compute ECDH key"),
        }
    }),
    ("getPublicKey", |rt, args| {
        match &this::<Ecdh>(rt, args)?.public {
            Some(point) => bytes::buffer(rt, &point.encode(point_format(args.get(0)))),
            None => failed(rt, "Failed to get ECDH public key"),
        }
    }),
    ("getPrivateKey", |rt, args| {
        match &this::<Ecdh>(rt, args)?.private {
            Some(key) => bytes::buffer(rt, trim(key)),
            None => failed(rt, "Failed to get ECDH private key"),
        }
    }),
    ("setPrivateKey", |rt, args| {
        let mut ecdh = this::<Ecdh>(rt, args)?;
        let key = key_arg(rt, args)?;
        let Some(private) = ecdh.curve.private_key(trim(&key)).map(Zeroizing::new) else {
            let message = "Private key is not valid for specified curve.";
            return throw_code(rt, ErrorKind::Range, "ERR_CRYPTO_INVALID_KEYTYPE", message);
        };
        ecdh.public = ecdh.curve.public_key(&private);
        ecdh.private = Some(private);
        Ok(Value::UNDEFINED)
    }),
    ("setPublicKey", |rt, args| {
        let mut ecdh = this::<Ecdh>(rt, args)?;
        let key = key_arg(rt, args)?;
        match ecdh.curve.decode(&key) {
            Some(point) => ecdh.public = Some(point),
            None => return failed(rt, "Failed to convert Buffer to EC_POINT"),
        }
        Ok(Value::UNDEFINED)
    }),
];

/// (key, curve, format)
fn convert_key(rt: &mut Runtime, args: &Args) -> Result {
    let key = key_arg(rt, args)?;
    if key.is_empty() {
        return Ok(rt.string_value(""));
    }
    let name = text_arg(rt, args.get(1))?;
    let curve = curve_arg(rt, &name)?;
    match curve.decode(&key) {
        Some(point) => bytes::buffer(rt, &point.encode(point_format(args.get(2)))),
        None => failed(rt, "Failed to convert Buffer to EC_POINT"),
    }
}
