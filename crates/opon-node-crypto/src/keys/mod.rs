//! Keys: what `KeyObjectHandle` holds, in and out of every format, and what can
//! be done with them.

use std::sync::Arc;

use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::error::{CryptoError, ErrorClass, Result};
use crate::hash::HashAlg;

pub mod cfrg;
pub mod ec;
pub mod format;
pub mod jwk;
pub mod modp;
pub mod ops;
pub mod pbe;
pub mod pqc;
pub mod rsa;

pub use self::ec::{Curve, PointFormat};

/// What an RSASSA-PSS key restricts signatures to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PssLimits {
    pub hash: HashAlg,
    pub mgf: HashAlg,
    /// The least length of the salt.
    pub salt: usize,
}

/// Whether an RSA key is for everything or for PSS alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RsaUse {
    Any,
    Pss(Option<PssLimits>),
}

#[derive(Clone, Debug)]
pub enum PublicKey {
    Rsa(rsa::RsaPublic, RsaUse),
    Dsa(modp::DsaGroup, Vec<u8>),
    /// `explicit` keys are written with all parameters of the curve.
    Ec {
        point: ec::Point,
        explicit: bool,
    },
    Cfrg(cfrg::Kind, Vec<u8>),
    Dh(modp::DhGroup, Vec<u8>),
    Pqc(pqc::Kind, Vec<u8>),
}

impl PartialEq for PublicKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Rsa(a, x), Self::Rsa(b, y)) => {
                a == b && matches!(x, RsaUse::Any) == matches!(y, RsaUse::Any)
            }
            (Self::Dsa(a, x), Self::Dsa(b, y)) => a == b && x == y,
            (Self::Ec { point: a, .. }, Self::Ec { point: b, .. }) => a == b,
            (Self::Cfrg(a, x), Self::Cfrg(b, y)) => a == b && x == y,
            (Self::Dh(a, x), Self::Dh(b, y)) => a == b && x == y,
            (Self::Pqc(a, x), Self::Pqc(b, y)) => a == b && x == y,
            _ => false,
        }
    }
}

/// The secret part of a private key.
pub enum Secret {
    Rsa(Box<rsa::RsaPrivate>),
    /// Of DSA, DH, elliptic curves and Curve25519/448.
    Bytes(Zeroizing<Vec<u8>>),
    Pqc(pqc::Private),
}

/// A private key with its public one.
pub struct PrivateKey {
    pub public: PublicKey,
    pub secret: Secret,
}

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PrivateKey({})", self.public.type_name())
    }
}

/// What a `KeyObjectHandle` refers to. Cheap to clone.
#[derive(Clone, Debug)]
pub enum Key {
    Secret(Arc<Zeroizing<Vec<u8>>>),
    Public(Arc<PublicKey>),
    Private(Arc<PrivateKey>),
}

/// `asymmetricKeyDetails`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyDetails {
    pub modulus_length: Option<usize>,
    /// Big-endian.
    pub public_exponent: Option<Vec<u8>>,
    pub hash_algorithm: Option<&'static str>,
    pub mgf1_hash_algorithm: Option<&'static str>,
    pub salt_length: Option<usize>,
    pub divisor_length: Option<usize>,
    pub named_curve: Option<&'static str>,
}

pub fn incompatible_encoding() -> CryptoError {
    CryptoError::node(
        ErrorClass::Error,
        "ERR_CRYPTO_INCOMPATIBLE_KEY_OPTIONS",
        "The selected key encoding is incompatible with the key type",
    )
}

pub fn invalid_curve() -> CryptoError {
    CryptoError::node(
        ErrorClass::TypeError,
        "ERR_CRYPTO_INVALID_CURVE",
        "Invalid EC curve name",
    )
}

fn generation_failed() -> CryptoError {
    CryptoError::plain("Key generation job failed")
}

impl PublicKey {
    /// `asymmetricKeyType`
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Rsa(_, RsaUse::Any) => "rsa",
            Self::Rsa(_, RsaUse::Pss(_)) => "rsa-pss",
            Self::Dsa(..) => "dsa",
            Self::Ec { .. } => "ec",
            Self::Cfrg(kind, _) => kind.name(),
            Self::Dh(..) => "dh",
            Self::Pqc(kind, _) => kind.name(),
        }
    }

    pub fn details(&self) -> KeyDetails {
        let mut d = KeyDetails::default();
        match self {
            Self::Rsa(key, usage) => {
                d.modulus_length = Some(key.bits());
                d.public_exponent = Some(key.e.clone());
                if let RsaUse::Pss(Some(limits)) = usage {
                    d.hash_algorithm = Some(limits.hash.name());
                    d.mgf1_hash_algorithm = Some(limits.mgf.name());
                    d.salt_length = Some(limits.salt);
                }
            }
            Self::Dsa(group, _) => {
                d.modulus_length = Some(rsa::bit_len(&group.p));
                d.divisor_length = Some(rsa::bit_len(&group.q));
            }
            Self::Ec { point, .. } => d.named_curve = Some(point.curve.name()),
            _ => {}
        }
        d
    }

    /// `export({ format: 'raw-public' })`
    pub fn raw(&self, format: PointFormat) -> Result<Vec<u8>> {
        match self {
            Self::Ec { point, .. } => Ok(point.encode(format)),
            Self::Cfrg(_, key) | Self::Pqc(_, key) => Ok(key.clone()),
            _ => Err(incompatible_encoding()),
        }
    }

    /// Reads a raw key; `name` is an `asymmetricKeyType`.
    pub fn from_raw(name: &str, curve: Option<&str>, data: &[u8]) -> Result<Self> {
        match RawKind::from_name(name, curve)? {
            RawKind::Ec(curve) => curve.decode(data).map(|point| Self::Ec {
                point,
                explicit: false,
            }),
            RawKind::Cfrg(kind) if data.len() == kind.key_len() => {
                Some(Self::Cfrg(kind, data.to_vec()))
            }
            RawKind::Pqc(kind) if kind.is_public_key(data) => Some(Self::Pqc(kind, data.to_vec())),
            _ => None,
        }
        .ok_or_else(invalid_data)
    }
}

fn invalid_data() -> CryptoError {
    CryptoError::node(
        ErrorClass::TypeError,
        "ERR_INVALID_ARG_VALUE",
        "Invalid key data",
    )
}

enum RawKind {
    Ec(Curve),
    Cfrg(cfrg::Kind),
    Pqc(pqc::Kind),
}

impl RawKind {
    fn from_name(name: &str, curve: Option<&str>) -> Result<Self> {
        if name == "ec" {
            let curve = curve.and_then(Curve::from_name).ok_or_else(invalid_curve)?;
            return Ok(Self::Ec(curve));
        }
        if let Some(kind) = cfrg::Kind::ALL.into_iter().find(|k| k.name() == name) {
            return Ok(Self::Cfrg(kind));
        }
        if let Some(kind) = pqc::Kind::all().find(|k| k.name() == name) {
            return Ok(Self::Pqc(kind));
        }
        if matches!(name, "rsa" | "rsa-pss" | "dsa" | "dh") {
            return Err(incompatible_encoding());
        }
        Err(CryptoError::node(
            ErrorClass::TypeError,
            "ERR_INVALID_ARG_VALUE",
            format!("Invalid asymmetricKeyType: {name}"),
        ))
    }
}

impl PrivateKey {
    /// A key of DSA or DH from its secret number.
    pub fn from_dsa(group: modp::DsaGroup, x: &[u8]) -> Option<Self> {
        let y = group.public_key(x)?;
        Some(Self {
            public: PublicKey::Dsa(group, y),
            secret: secret(x),
        })
    }

    pub fn from_dh(group: modp::DhGroup, x: &[u8]) -> Option<Self> {
        let y = crate::asn1::trim(&group.public_key(x)?).to_vec();
        Some(Self {
            public: PublicKey::Dh(group, y),
            secret: secret(x),
        })
    }

    pub fn from_ec(curve: Curve, d: &[u8], explicit: bool) -> Option<Self> {
        let d = curve.private_key(d)?;
        let point = curve.public_key(&d)?;
        Some(Self {
            public: PublicKey::Ec { point, explicit },
            secret: secret(&d),
        })
    }

    pub fn from_cfrg(kind: cfrg::Kind, key: &[u8]) -> Option<Self> {
        let public = kind.public_key(key)?;
        Some(Self {
            public: PublicKey::Cfrg(kind, public),
            secret: secret(key),
        })
    }

    pub fn from_pqc(kind: pqc::Kind, key: pqc::Private) -> Option<Self> {
        let public = kind.public_key(&key)?;
        Some(Self {
            public: PublicKey::Pqc(kind, public),
            secret: Secret::Pqc(key),
        })
    }

    pub fn from_rsa(key: rsa::RsaPrivate, usage: RsaUse) -> Self {
        Self {
            public: PublicKey::Rsa(key.public.clone(), usage),
            secret: Secret::Rsa(Box::new(key)),
        }
    }

    /// Reads a raw private key or, with `seed`, the seed of one.
    pub fn from_raw(name: &str, curve: Option<&str>, data: &[u8], seed: bool) -> Result<Self> {
        let key = || Zeroizing::new(data.to_vec());
        match (RawKind::from_name(name, curve)?, seed) {
            (RawKind::Ec(curve), false) if data.len() == curve.field_len() => {
                Self::from_ec(curve, data, false)
            }
            (RawKind::Cfrg(kind), false) if data.len() == kind.key_len() => {
                Self::from_cfrg(kind, data)
            }
            (RawKind::Pqc(kind), true) if kind.seed_len().is_some() => {
                Self::from_pqc(kind, pqc::Private::Seed(key()))
            }
            (RawKind::Pqc(kind @ pqc::Kind::SlhDsa(_)), false) => {
                Self::from_pqc(kind, pqc::Private::Expanded(key()))
            }
            (RawKind::Pqc(_), _) | (_, true) => return Err(incompatible_encoding()),
            _ => None,
        }
        .ok_or_else(invalid_data)
    }

    /// `export({ format: 'raw-private' })`
    pub fn raw(&self) -> Result<Vec<u8>> {
        match (&self.public, &self.secret) {
            (PublicKey::Ec { .. } | PublicKey::Cfrg(..), Secret::Bytes(key)) => Ok(key.to_vec()),
            (PublicKey::Pqc(pqc::Kind::SlhDsa(_), _), Secret::Pqc(pqc::Private::Expanded(key))) => {
                Ok(key.to_vec())
            }
            _ => Err(incompatible_encoding()),
        }
    }

    /// `export({ format: 'raw-seed' })`
    pub fn raw_seed(&self) -> Result<Vec<u8>> {
        match (&self.public, &self.secret) {
            (PublicKey::Pqc(..), Secret::Pqc(pqc::Private::Seed(seed))) => Ok(seed.to_vec()),
            (PublicKey::Pqc(kind, _), _) if kind.seed_len().is_some() => {
                Err(CryptoError::failed("Failed to get raw seed"))
            }
            _ => Err(incompatible_encoding()),
        }
    }
}

fn secret(bytes: &[u8]) -> Secret {
    Secret::Bytes(Zeroizing::new(bytes.to_vec()))
}

impl Key {
    pub fn secret(bytes: &[u8]) -> Self {
        Key::Secret(Arc::new(Zeroizing::new(bytes.to_vec())))
    }

    /// The public part of an asymmetric key.
    pub fn public(&self) -> Option<&PublicKey> {
        match self {
            Key::Secret(_) => None,
            Key::Public(key) => Some(key),
            Key::Private(key) => Some(&key.public),
        }
    }

    pub fn private(&self) -> Option<&PrivateKey> {
        if let Key::Private(key) = self {
            Some(key)
        } else {
            None
        }
    }

    /// `keyObject.equals()`
    pub fn equals(&self, other: &Self) -> bool {
        match (self, other) {
            (Key::Secret(a), Key::Secret(b)) => a.ct_eq(b).into(),
            (Key::Public(a), Key::Public(b)) => a == b,
            (Key::Private(a), Key::Private(b)) => a.public == b.public,
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Generation
// ---------------------------------------------------------------------------

/// The checks of `generateKeyPair('rsa')` that `lib/` leaves to OpenSSL.
pub fn generate_rsa(bits: usize, exponent: u64, usage: RsaUse) -> Result<PrivateKey> {
    use crate::error::{Lib, Ossl};
    let refuse = |error: Ossl| Err(CryptoError::plain(error.message()));
    if bits < 512 {
        return refuse(Ossl::new(Lib::Provider, 171, "key size too small"));
    }
    if exponent < 3 || exponent.is_multiple_of(2) {
        return refuse(Ossl::new(Lib::Rsa, 178, "pub exponent out of range"));
    }
    if bits > 16_384 {
        return refuse(Ossl::new(Lib::Rsa, 105, "modulus too large"));
    }
    Ok(PrivateKey::from_rsa(
        rsa::RsaPrivate::generate(bits, exponent)?,
        usage,
    ))
}

pub fn generate_dsa(bits: usize, divisor: Option<usize>) -> Result<PrivateKey> {
    let group = modp::DsaGroup::generate(bits, divisor)?;
    let x = group.generate_private()?;
    PrivateKey::from_dsa(group, &x).ok_or_else(generation_failed)
}

pub fn generate_ec(curve: &str, explicit: bool) -> Result<PrivateKey> {
    let curve = Curve::from_name(curve).ok_or_else(invalid_curve)?;
    PrivateKey::from_ec(curve, &curve.generate()?, explicit).ok_or_else(generation_failed)
}

pub fn generate_dh(group: modp::DhGroup) -> Result<PrivateKey> {
    let x = group.generate_private()?;
    PrivateKey::from_dh(group, &x).ok_or_else(generation_failed)
}

/// Keys whose name says everything: `ed25519`, `ml-dsa-44` and so on, in any
/// case.
pub fn generate_named(name: &str) -> Result<PrivateKey> {
    if let Some(kind) = cfrg::Kind::ALL
        .into_iter()
        .find(|k| k.name().eq_ignore_ascii_case(name))
    {
        return PrivateKey::from_cfrg(kind, &kind.generate()?).ok_or_else(generation_failed);
    }
    let kind = pqc::Kind::from_name(name).ok_or_else(generation_failed)?;
    PrivateKey::from_pqc(kind, kind.generate()?).ok_or_else(generation_failed)
}
