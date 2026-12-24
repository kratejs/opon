//! Signing, encrypting and agreeing with keys, by the rules and with the errors
//! of Node and OpenSSL 3.

use super::rsa::{self, Encryption, NOT_ALLOWED, Salt, Signature};
use super::{Curve, PrivateKey, PublicKey, RsaUse, Secret, cfrg, pqc};
use crate::asn1::{Der, Reader, tag, write};
use crate::error::{CryptoError, ErrorClass, Lib, Ossl, Result};
use crate::hash::HashAlg;
use crate::kdf;

const NOT_SUPPORTED: Ossl = Ossl::new(Lib::Evp, 150, "operation not supported for this keytype");
const PROV_NOT_SUPPORTED: Ossl = Ossl::new(
    Lib::Provider,
    178,
    "operation not supported for this keytype",
);
const INVALID_DIGEST: Ossl = Ossl::new(Lib::Provider, 122, "invalid digest");
const INVALID_PADDING_MODE: Ossl = Ossl::new(Lib::Provider, 168, "invalid padding mode");
const ILLEGAL_PADDING: Ossl = Ossl::new(Lib::Provider, 165, "illegal or unsupported padding mode");
const SALT_TOO_SMALL: Ossl = Ossl::new(Lib::Provider, 172, "pss saltlen too small");
const MISMATCHING_DOMAIN: Ossl = Ossl::new(Lib::Provider, 203, "mismatching domain parameters");
const DERIVATION_FAILED: Ossl = Ossl::new(Lib::Provider, 164, "failed during derivation");

pub const RSA_PKCS1_PADDING: i32 = 1;
pub const RSA_NO_PADDING: i32 = 3;
pub const RSA_PKCS1_OAEP_PADDING: i32 = 4;
pub const RSA_PKCS1_PSS_PADDING: i32 = 6;

#[derive(Clone, Copy, Debug, Default)]
pub struct SignOptions<'a> {
    pub padding: Option<i32>,
    pub salt_length: Option<i32>,
    /// r and s side by side instead of in DER.
    pub p1363: bool,
    pub context: Option<&'a [u8]>,
}

fn salt(length: i32) -> Salt {
    match usize::try_from(length) {
        Ok(n) => Salt::Length(n),
        Err(_) if length == -1 => Salt::Digest,
        Err(_) => Salt::Auto,
    }
}

/// The scheme and the hash of an RSA signature.
fn rsa_scheme(
    usage: RsaUse,
    alg: Option<HashAlg>,
    options: &SignOptions<'_>,
    signing: bool,
) -> Result<(Signature, HashAlg)> {
    let limits = if let RsaUse::Pss(limits) = usage {
        limits
    } else {
        None
    };
    let alg = alg.unwrap_or(limits.map_or(HashAlg::Sha256, |l| l.hash));
    if alg != HashAlg::Md5Sha1 && rsa::digest_oid(alg).is_none() {
        return Err(NOT_ALLOWED.into());
    }
    let usual = if usage == RsaUse::Any {
        RSA_PKCS1_PADDING
    } else {
        RSA_PKCS1_PSS_PADDING
    };
    match options.padding.unwrap_or(usual) {
        RSA_PKCS1_PADDING if usage == RsaUse::Any => Ok((Signature::Pkcs1, alg)),
        RSA_PKCS1_PSS_PADDING => {
            let mut length = options.salt_length.map_or(Salt::Auto, salt);
            let mut mgf = alg;
            if let Some(limits) = limits {
                if alg != limits.hash {
                    return Err(NOT_ALLOWED.into());
                }
                mgf = limits.mgf;
                if options.salt_length.is_none() && signing {
                    length = Salt::Length(limits.salt);
                }
                if matches!(length, Salt::Length(n) if n < limits.salt) {
                    return Err(SALT_TOO_SMALL.into());
                }
            }
            Ok((Signature::Pss { mgf, salt: length }, alg))
        }
        RSA_NO_PADDING => Err(INVALID_PADDING_MODE.into()),
        _ => Err(ILLEGAL_PADDING.into()),
    }
}

/// Which hash goes with a key of DSA or an elliptic curve.
fn plain_digest(key: &PublicKey, alg: Option<HashAlg>) -> Result<HashAlg> {
    let alg = alg.unwrap_or(HashAlg::Sha256);
    if matches!(key, PublicKey::Ec { .. }) {
        return if alg.is_xof() {
            Err(INVALID_DIGEST.into())
        } else {
            Ok(alg)
        };
    }
    if rsa::digest_oid(alg).is_none() {
        Err(NOT_ALLOWED.into())
    } else {
        Ok(alg)
    }
}

/// `SEQUENCE { r INTEGER, s INTEGER }`
pub fn signature_der(r: &[u8], s: &[u8]) -> Vec<u8> {
    write::sequence(&[&write::unsigned(r), &write::unsigned(s)])
}

/// Reads r and s, from the one correct encoding only.
fn read_signature(data: &[u8]) -> Der<(Vec<u8>, Vec<u8>)> {
    let mut r = Reader::new(data).expect(tag::SEQUENCE)?.reader();
    let (first, second) = (r.unsigned()?.to_vec(), r.unsigned()?.to_vec());
    if signature_der(&first, &second) == data {
        Ok((first, second))
    } else {
        Err(crate::asn1::DerError::Illegal)
    }
}

fn check_context(key: &PublicKey, options: &SignOptions<'_>) -> Result<()> {
    let context = options.context.unwrap_or_default();
    if context.len() > 255 {
        return Err(CryptoError::node(
            ErrorClass::RangeError,
            "ERR_OUT_OF_RANGE",
            "context string must be at most 255 bytes",
        ));
    }
    let takes = match key {
        PublicKey::Cfrg(kind, _) => matches!(kind, cfrg::Kind::Ed25519 | cfrg::Kind::Ed448),
        PublicKey::Pqc(kind, _) => !kind.is_kem(),
        _ => false,
    };
    if !context.is_empty() && !takes {
        return Err(CryptoError::failed("Context parameter is unsupported"));
    }
    Ok(())
}

/// Whether the key signs messages instead of digests, which excludes
/// `createSign()`.
pub fn signs_whole_messages(key: &PublicKey) -> bool {
    matches!(key, PublicKey::Cfrg(..) | PublicKey::Pqc(..))
}

/// `crypto.sign()`
pub fn sign(
    key: &PrivateKey,
    alg: Option<HashAlg>,
    data: &[u8],
    options: &SignOptions<'_>,
) -> Result<Vec<u8>> {
    check_context(&key.public, options)?;
    let context = options.context.unwrap_or_default();
    let failed = || CryptoError::plain("Signing failed");
    match (&key.public, &key.secret) {
        (
            PublicKey::Cfrg(kind @ (cfrg::Kind::Ed25519 | cfrg::Kind::Ed448), _),
            Secret::Bytes(k),
        ) => {
            if alg.is_some() {
                return Err(INVALID_DIGEST.into());
            }
            kind.sign(k, data, context).ok_or_else(failed)
        }
        (PublicKey::Pqc(kind, _), Secret::Pqc(k)) if !kind.is_kem() => {
            if alg.is_some() {
                return Err(INVALID_DIGEST.into());
            }
            kind.sign(k, data, context).ok_or_else(failed)
        }
        (PublicKey::Cfrg(..) | PublicKey::Pqc(..) | PublicKey::Dh(..), _) => {
            Err(NOT_SUPPORTED.into())
        }
        (public, _) => {
            let alg = effective_digest(public, alg, options, true)?;
            sign_digest(key, alg, &alg.hash(&[data]), options)
        }
    }
}

/// The hash used, which an RSASSA-PSS key may determine.
fn effective_digest(
    key: &PublicKey,
    alg: Option<HashAlg>,
    options: &SignOptions<'_>,
    signing: bool,
) -> Result<HashAlg> {
    match key {
        PublicKey::Rsa(_, usage) => rsa_scheme(*usage, alg, options, signing).map(|(_, alg)| alg),
        _ => plain_digest(key, alg),
    }
}

/// `createSign().sign()`: signs a digest.
pub fn sign_digest(
    key: &PrivateKey,
    alg: HashAlg,
    digest: &[u8],
    options: &SignOptions<'_>,
) -> Result<Vec<u8>> {
    let failed = || CryptoError::plain("Signing failed");
    let both = |(r, s): (Vec<u8>, Vec<u8>)| {
        if options.p1363 {
            [r, s].concat()
        } else {
            signature_der(&r, &s)
        }
    };
    match (&key.public, &key.secret) {
        (PublicKey::Rsa(_, usage), Secret::Rsa(k)) => {
            let (scheme, alg) = rsa_scheme(*usage, Some(alg), options, true)?;
            rsa::sign(k, scheme, alg, digest)
        }
        (PublicKey::Dsa(group, _), Secret::Bytes(x)) => {
            plain_digest(&key.public, Some(alg))?;
            group.sign(x, digest).map(both).ok_or_else(failed)
        }
        (PublicKey::Ec { point, .. }, Secret::Bytes(d)) => {
            plain_digest(&key.public, Some(alg))?;
            point.curve.sign(d, digest).map(both).ok_or_else(failed)
        }
        (public, _) if signs_whole_messages(public) => Err(unsupported_operation()),
        _ => Err(NOT_SUPPORTED.into()),
    }
}

pub fn unsupported_operation() -> CryptoError {
    CryptoError::node(
        ErrorClass::Error,
        "ERR_CRYPTO_UNSUPPORTED_OPERATION",
        "Unsupported crypto operation",
    )
}

/// `crypto.verify()`
pub fn verify(
    key: &PublicKey,
    alg: Option<HashAlg>,
    data: &[u8],
    signature: &[u8],
    options: &SignOptions<'_>,
) -> Result<bool> {
    check_context(key, options)?;
    let context = options.context.unwrap_or_default();
    match key {
        PublicKey::Cfrg(kind @ (cfrg::Kind::Ed25519 | cfrg::Kind::Ed448), k) => match alg {
            Some(_) => Err(INVALID_DIGEST.into()),
            None => Ok(kind.verify(k, data, context, signature)),
        },
        PublicKey::Pqc(kind, k) if !kind.is_kem() => match alg {
            Some(_) => Err(INVALID_DIGEST.into()),
            None => Ok(kind.verify(k, data, context, signature)),
        },
        PublicKey::Cfrg(..) | PublicKey::Pqc(..) | PublicKey::Dh(..) => Err(NOT_SUPPORTED.into()),
        _ => {
            let alg = effective_digest(key, alg, options, false)?;
            verify_digest(key, alg, &alg.hash(&[data]), signature, options)
        }
    }
}

/// `createVerify().verify()`
pub fn verify_digest(
    key: &PublicKey,
    alg: HashAlg,
    digest: &[u8],
    signature: &[u8],
    options: &SignOptions<'_>,
) -> Result<bool> {
    let parts = |n: usize| {
        if options.p1363 {
            (signature.len() == 2 * n).then(|| (signature[..n].to_vec(), signature[n..].to_vec()))
        } else {
            read_signature(signature).ok()
        }
    };
    match key {
        PublicKey::Rsa(k, usage) => {
            let (scheme, alg) = rsa_scheme(*usage, Some(alg), options, false)?;
            Ok(rsa::verify(k, scheme, alg, digest, signature))
        }
        PublicKey::Dsa(group, y) => {
            plain_digest(key, Some(alg))?;
            Ok(parts(group.q.len()).is_some_and(|(r, s)| group.verify(y, digest, &r, &s)))
        }
        PublicKey::Ec { point, .. } => {
            plain_digest(key, Some(alg))?;
            let parts = parts(point.curve.field_len());
            Ok(parts.is_some_and(|(r, s)| point.curve.verify(point, digest, &r, &s)))
        }
        _ if signs_whole_messages(key) => Err(unsupported_operation()),
        _ => Err(NOT_SUPPORTED.into()),
    }
}

// ---------------------------------------------------------------------------
// RSA encryption
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct Oaep<'a> {
    pub hash: Option<&'a str>,
    /// As `hash` if not given.
    pub mgf: Option<&'a str>,
    pub label: &'a [u8],
}

fn encryption<'a>(padding: i32, oaep: &Oaep<'a>) -> Result<Encryption<'a>> {
    let digest = |name: &str| {
        HashAlg::from_name(name).ok_or_else(|| {
            CryptoError::node(
                ErrorClass::Error,
                "ERR_OSSL_EVP_INVALID_DIGEST",
                "Invalid digest used",
            )
        })
    };
    let hash = oaep.hash.map_or(Ok(HashAlg::Sha1), digest)?;
    let mgf = oaep.mgf.map_or(Ok(hash), digest)?;
    match padding {
        RSA_PKCS1_PADDING => Ok(Encryption::Pkcs1),
        RSA_NO_PADDING => Ok(Encryption::None),
        RSA_PKCS1_OAEP_PADDING => Ok(Encryption::Oaep {
            hash,
            mgf,
            label: oaep.label,
        }),
        _ => Err(ILLEGAL_PADDING.into()),
    }
}

/// What is wrong is told in OpenSSL's order: names of hashes, that the key is
/// not one of RSA, the padding, and last that the key is for PSS alone.
fn checked_padding<'a>(key: &PublicKey, padding: i32, oaep: &Oaep<'a>) -> Result<Encryption<'a>> {
    let made = encryption(padding, oaep);
    let bad_name = made.as_ref().is_err_and(|e| e.openssl.is_none());
    if bad_name || matches!(key, PublicKey::Rsa(..)) {
        made
    } else {
        Err(NOT_SUPPORTED.into())
    }
}

fn encrypting_key(key: &PublicKey) -> Result<&rsa::RsaPublic> {
    match key {
        PublicKey::Rsa(key, RsaUse::Any) => Ok(key),
        PublicKey::Rsa(..) => Err(PROV_NOT_SUPPORTED.into()),
        _ => Err(NOT_SUPPORTED.into()),
    }
}

fn decrypting_key(key: &PrivateKey) -> Result<&rsa::RsaPrivate> {
    encrypting_key(&key.public)?;
    if let Secret::Rsa(key) = &key.secret {
        Ok(key)
    } else {
        Err(NOT_SUPPORTED.into())
    }
}

pub fn public_encrypt(
    key: &PublicKey,
    padding: i32,
    oaep: &Oaep<'_>,
    data: &[u8],
) -> Result<Vec<u8>> {
    let padding = checked_padding(key, padding, oaep)?;
    rsa::encrypt(encrypting_key(key)?, padding, data)
}

pub fn private_decrypt(
    key: &PrivateKey,
    padding: i32,
    oaep: &Oaep<'_>,
    data: &[u8],
) -> Result<Vec<u8>> {
    let padding = checked_padding(&key.public, padding, oaep)?;
    rsa::decrypt(decrypting_key(key)?, padding, data)
}

fn pads(padding: i32) -> Result<bool> {
    match padding {
        RSA_PKCS1_PADDING => Ok(true),
        RSA_NO_PADDING => Ok(false),
        _ => Err(ILLEGAL_PADDING.into()),
    }
}

pub fn private_encrypt(key: &PrivateKey, padding: i32, data: &[u8]) -> Result<Vec<u8>> {
    if !matches!(key.public, PublicKey::Rsa(..)) {
        // Node has no better words for it.
        return Err(CryptoError::plain("error:00000000:lib(0)::reason(0)"));
    }
    rsa::private_encrypt(decrypting_key(key)?, pads(padding)?, data)
}

pub fn public_decrypt(key: &PublicKey, padding: i32, data: &[u8]) -> Result<Vec<u8>> {
    if !matches!(key, PublicKey::Rsa(..)) {
        return Err(Ossl::new(Lib::Evp, 237, "provider signature not supported").into());
    }
    rsa::public_decrypt(encrypting_key(key)?, pads(padding)?, data)
}

// ---------------------------------------------------------------------------
// Key agreement
// ---------------------------------------------------------------------------

/// `crypto.diffieHellman()`
pub fn diffie_hellman(private: &PrivateKey, public: &PublicKey) -> Result<Vec<u8>> {
    let mismatch = || CryptoError::from(MISMATCHING_DOMAIN);
    let failed = || CryptoError::from(DERIVATION_FAILED);
    let Secret::Bytes(secret) = &private.secret else {
        return Err(incompatible(private, public));
    };
    match (&private.public, public) {
        (PublicKey::Ec { point: own, .. }, PublicKey::Ec { point, .. }) => {
            if own.curve != point.curve {
                return Err(mismatch());
            }
            own.curve.diffie_hellman(secret, point).ok_or_else(failed)
        }
        (PublicKey::Cfrg(a, _), PublicKey::Cfrg(b, peer))
            if a == b && matches!(a, cfrg::Kind::X25519 | cfrg::Kind::X448) =>
        {
            a.diffie_hellman(secret, peer).ok_or_else(failed)
        }
        (PublicKey::Dh(group, _), PublicKey::Dh(other, peer)) => {
            if group != other {
                return Err(mismatch());
            }
            group.compute(secret, peer)
        }
        _ => Err(incompatible(private, public)),
    }
}

fn incompatible(private: &PrivateKey, public: &PublicKey) -> CryptoError {
    let (a, b) = (private.public.type_name(), public.type_name());
    CryptoError::node(
        ErrorClass::Error,
        "ERR_CRYPTO_INCOMPATIBLE_KEY",
        format!("Incompatible key types for Diffie-Hellman: {a} and {b}"),
    )
}

/// The number, hash and secret length of a KEM of RFC 9180.
fn dhkem(key: &PublicKey) -> Option<(u16, HashAlg, usize)> {
    Some(match key {
        PublicKey::Ec { point, .. } => match point.curve {
            Curve::P256 => (0x10, HashAlg::Sha256, 32),
            Curve::P384 => (0x11, HashAlg::Sha384, 48),
            Curve::P521 => (0x12, HashAlg::Sha512, 64),
            _ => return None,
        },
        PublicKey::Cfrg(cfrg::Kind::X25519, _) => (0x20, HashAlg::Sha256, 32),
        PublicKey::Cfrg(cfrg::Kind::X448, _) => (0x21, HashAlg::Sha512, 64),
        _ => return None,
    })
}

/// `ExtractAndExpand` of RFC 9180.
fn dhkem_secret(suite: (u16, HashAlg, usize), dh: &[u8], context: &[u8]) -> Result<Vec<u8>> {
    let (id, alg, length) = suite;
    let label = [b"HPKE-v1KEM".as_slice(), &id.to_be_bytes()].concat();
    let ikm = [&label, b"eae_prk".as_slice(), dh].concat();
    let info = [
        &(length as u16).to_be_bytes(),
        &label[..],
        b"shared_secret",
        context,
    ]
    .concat();
    // The extraction with an empty salt and the expansion together are HKDF.
    kdf::hkdf(alg, &ikm, &[], &info, length)
}

fn agreement_bytes(key: &PublicKey) -> Result<Vec<u8>> {
    key.raw(super::PointFormat::Uncompressed)
}

/// `crypto.encapsulate()`: the shared key and its encapsulation.
pub fn encapsulate(key: &PublicKey) -> Result<(Vec<u8>, Vec<u8>)> {
    let failed = || CryptoError::failed("Failed to perform encapsulation");
    match key {
        PublicKey::Rsa(key, RsaUse::Any) => rsa::encapsulate(key).map_err(|_| failed()),
        PublicKey::Pqc(kind, key) => kind.encapsulate(key).ok_or_else(failed),
        _ => {
            let suite = dhkem(key).ok_or_else(failed)?;
            let own = match key {
                PublicKey::Ec { point, .. } => {
                    PrivateKey::from_ec(point.curve, &point.curve.generate()?, false)
                }
                PublicKey::Cfrg(kind, _) => PrivateKey::from_cfrg(*kind, &kind.generate()?),
                _ => None,
            }
            .ok_or_else(failed)?;
            let dh = diffie_hellman(&own, key).map_err(|_| failed())?;
            let sealed = agreement_bytes(&own.public)?;
            let context = [sealed.clone(), agreement_bytes(key)?].concat();
            Ok((dhkem_secret(suite, &dh, &context)?, sealed))
        }
    }
}

/// `crypto.decapsulate()`
pub fn decapsulate(key: &PrivateKey, sealed: &[u8]) -> Result<Vec<u8>> {
    let failed = || CryptoError::failed("Failed to perform decapsulation");
    match (&key.public, &key.secret) {
        (PublicKey::Rsa(_, RsaUse::Any), Secret::Rsa(k)) => {
            rsa::decapsulate(k, sealed).map_err(|_| failed())
        }
        (PublicKey::Pqc(kind, _), Secret::Pqc(k)) => {
            let private: &pqc::Private = k;
            kind.decapsulate(private, sealed).ok_or_else(failed)
        }
        (public, _) => {
            let suite = dhkem(public).ok_or_else(failed)?;
            let peer = match public {
                PublicKey::Ec { point, .. } if sealed.first() == Some(&4) => {
                    point.curve.decode(sealed).map(|point| PublicKey::Ec {
                        point,
                        explicit: false,
                    })
                }
                PublicKey::Cfrg(kind, _) if sealed.len() == kind.key_len() => {
                    Some(PublicKey::Cfrg(*kind, sealed.to_vec()))
                }
                _ => None,
            }
            .ok_or_else(failed)?;
            let dh = diffie_hellman(key, &peer).map_err(|_| failed())?;
            let context = [sealed, &agreement_bytes(public)?].concat();
            dhkem_secret(suite, &dh, &context)
        }
    }
}
