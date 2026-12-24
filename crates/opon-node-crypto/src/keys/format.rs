//! Keys in DER and PEM: SPKI, PKCS #1, PKCS #8 with and without encryption, and
//! SEC 1.

use zeroize::Zeroizing;

use super::modp::{DhGroup, DsaGroup};
use super::rsa::{RsaPrivate, RsaPublic, digest_oid};
use super::{Curve, PointFormat, PrivateKey, PssLimits, PublicKey, RsaUse, Secret};
use super::{cfrg, ec, pbe, pqc};
use crate::asn1::{Der, DerError, Reader, Tlv, tag, trim, write};
use crate::error::{CryptoError, ErrorClass, Lib, Ossl, Result};
use crate::hash::HashAlg;
use crate::pem;

const RSA: &str = "1.2.840.113549.1.1.1";
const RSA_PSS: &str = "1.2.840.113549.1.1.10";
const MGF1: &str = "1.2.840.113549.1.1.8";
const DSA: &str = "1.2.840.10040.4.1";
const EC: &str = "1.2.840.10045.2.1";
const DH: &str = "1.2.840.113549.1.3.1";
/// Diffie-Hellman with a third parameter, X9.42.
const DHX: &str = "1.2.840.10046.2.1";

/// The full parameters of the curves, as OpenSSL writes them.
const EXPLICIT: &[(Curve, &str)] = include!("explicit_params.in");

pub const UNSUPPORTED: Ossl = Ossl::new(Lib::Decoder, 0x8010C, "unsupported");
const NESTED: Ossl = Ossl::new(Lib::Asn1, 0x8010A, "nested asn1 error");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Pkcs1,
    Pkcs8,
    Spki,
    Sec1,
}

fn unhex(text: &str) -> Vec<u8> {
    let digit = |i: usize| char::from(text.as_bytes()[i]).to_digit(16).unwrap_or(0) as u8;
    (0..text.len())
        .step_by(2)
        .map(|i| digit(i) << 4 | digit(i + 1))
        .collect()
}

fn explicit_params(curve: Curve) -> Vec<u8> {
    EXPLICIT
        .iter()
        .find(|(c, _)| *c == curve)
        .map(|(_, hex)| unhex(hex))
        .unwrap_or_default()
}

/// The curve of an `ECParameters`, and whether it was written in full.
fn read_curve(params: Tlv<'_>) -> Der<(Curve, bool)> {
    if params.tag == tag::OID {
        let curve = Curve::from_oid(&params.oid()?.to_string()).ok_or(DerError::Illegal)?;
        return Ok((curve, false));
    }
    // Only curves that are known by name are taken: field, order and generator
    // must all be those of one.
    let essence = |params: Tlv<'_>| -> Der<[Vec<u8>; 4]> {
        let mut r = params.reader();
        r.small()?;
        let mut field = r.sequence()?;
        field.oid()?;
        let prime = field.unsigned()?.to_vec();
        let mut coefficients = r.sequence()?;
        let a = trim(coefficients.octets()?).to_vec();
        let b = trim(coefficients.octets()?);
        let generator = r.octets()?;
        // The form of the point does not matter, its x coordinate does.
        let x = generator
            .get(1..)
            .filter(|g| g.len() >= prime.len())
            .ok_or(DerError::Illegal)?;
        let point = [b, &x[..prime.len()]].concat();
        Ok([prime, a, point, r.unsigned()?.to_vec()])
    };
    let wanted = essence(params)?;
    for (curve, hex) in EXPLICIT {
        let known = unhex(hex);
        if essence(Reader::new(&known).any()?)? == wanted {
            return Ok((*curve, true));
        }
    }
    Err(DerError::Illegal)
}

fn algorithm(oid: &str, params: Option<&[u8]>) -> Vec<u8> {
    write::sequence(&[&write::oid(oid), params.unwrap_or_default()])
}

fn read_hash(mut alg: Reader<'_>) -> Der<HashAlg> {
    HashAlg::from_name(&alg.oid()?.to_string()).ok_or(DerError::Illegal)
}

/// `null` tells whether hashes have the NULL that OpenSSL mostly writes.
pub fn pss_params(limits: &PssLimits, null: bool) -> Vec<u8> {
    let hash = |alg: HashAlg| {
        let null = if null { write::null() } else { Vec::new() };
        algorithm(digest_oid(alg).unwrap_or("1.3.14.3.2.26"), Some(&null))
    };
    let mut out = Vec::new();
    if limits.hash != HashAlg::Sha1 {
        out.extend(write::explicit(0, &hash(limits.hash)));
    }
    if limits.mgf != HashAlg::Sha1 {
        out.extend(write::explicit(
            1,
            &algorithm(MGF1, Some(&hash(limits.mgf))),
        ));
    }
    if limits.salt != 20 {
        out.extend(write::explicit(2, &write::small(limits.salt as u32)));
    }
    write::tlv(tag::SEQUENCE, &out)
}

/// `RSASSA-PSS-params`; certificates are signed with the same.
pub fn read_pss_params(params: Tlv<'_>) -> Der<PssLimits> {
    let mut r = params.reader();
    let mut limits = PssLimits {
        hash: HashAlg::Sha1,
        mgf: HashAlg::Sha1,
        salt: 20,
    };
    if let Some(hash) = r.optional(0xa0)? {
        limits.hash = read_hash(hash.reader().sequence()?)?;
    }
    if let Some(mgf) = r.optional(0xa1)? {
        let mut mgf = mgf.reader().sequence()?;
        if !mgf.oid()?.is(MGF1) {
            return Err(DerError::Illegal);
        }
        limits.mgf = read_hash(mgf.sequence()?)?;
    }
    if let Some(salt) = r.optional(0xa2)? {
        limits.salt = salt.reader().small()? as usize;
    }
    if let Some(trailer) = r.optional(0xa3)?
        && trailer.reader().small()? != 1
    {
        return Err(DerError::Illegal);
    }
    r.end()?;
    Ok(limits)
}

// ---------------------------------------------------------------------------
// Public keys
// ---------------------------------------------------------------------------

/// The `AlgorithmIdentifier` of a key.
fn key_algorithm(key: &PublicKey) -> Vec<u8> {
    match key {
        PublicKey::Rsa(_, RsaUse::Any) => algorithm(RSA, Some(&write::null())),
        PublicKey::Rsa(_, RsaUse::Pss(limits)) => {
            let params = limits.as_ref().map(|l| pss_params(l, true));
            algorithm(RSA_PSS, params.as_deref())
        }
        PublicKey::Dsa(g, _) => {
            let params = [&g.p, &g.q, &g.g].map(|n| write::unsigned(n)).concat();
            algorithm(DSA, Some(&write::tlv(tag::SEQUENCE, &params)))
        }
        PublicKey::Ec { point, explicit } => {
            algorithm(EC, Some(&curve_params(point.curve, *explicit)))
        }
        PublicKey::Dh(g, _) => {
            let params = [&g.p, &g.g].map(|n| write::unsigned(n)).concat();
            algorithm(DH, Some(&write::tlv(tag::SEQUENCE, &params)))
        }
        PublicKey::Cfrg(kind, _) => algorithm(kind.oid(), None),
        PublicKey::Pqc(kind, _) => algorithm(&kind.oid(), None),
    }
}

fn curve_params(curve: Curve, explicit: bool) -> Vec<u8> {
    if explicit {
        explicit_params(curve)
    } else {
        write::oid(curve.oid())
    }
}

pub fn rsa_public_der(key: &RsaPublic) -> Vec<u8> {
    write::sequence(&[&write::unsigned(&key.n), &write::unsigned(&key.e)])
}

fn read_rsa_public(data: &[u8]) -> Der<RsaPublic> {
    let mut r = Reader::new(data).sequence()?;
    let (n, e) = (r.unsigned()?, r.unsigned()?);
    r.end()?;
    Ok(RsaPublic::new(n, e))
}

/// The content of the BIT STRING in an SPKI, over which key identifiers go.
pub fn public_bits(key: &PublicKey) -> Vec<u8> {
    match key {
        PublicKey::Rsa(key, _) => rsa_public_der(key),
        PublicKey::Dsa(_, y) | PublicKey::Dh(_, y) => write::unsigned(y),
        PublicKey::Ec { point, .. } => point.encode(PointFormat::Uncompressed),
        PublicKey::Cfrg(_, key) | PublicKey::Pqc(_, key) => key.clone(),
    }
}

pub fn write_spki(key: &PublicKey) -> Vec<u8> {
    write::sequence(&[&key_algorithm(key), &write::bits(&public_bits(key))])
}

pub fn read_spki(data: &[u8]) -> Der<PublicKey> {
    let mut r = Reader::new(data).sequence()?;
    let mut alg = r.sequence()?;
    let bits = r.expect(tag::BIT_STRING)?.bits()?;
    let oid = alg.oid()?.to_string();
    let integer = |data| Reader::new(data).unsigned().map(<[u8]>::to_vec);
    Ok(match oid.as_str() {
        RSA => PublicKey::Rsa(read_rsa_public(bits)?, RsaUse::Any),
        RSA_PSS => PublicKey::Rsa(read_rsa_public(bits)?, read_pss_use(&mut alg)?),
        DSA => PublicKey::Dsa(read_dsa_group(&mut alg)?, integer(bits)?),
        EC => {
            let (curve, explicit) = read_curve(alg.any()?)?;
            let point = curve.decode(bits).ok_or(DerError::Illegal)?;
            PublicKey::Ec { point, explicit }
        }
        DH | DHX => PublicKey::Dh(read_dh_group(&mut alg)?, integer(bits)?),
        other => read_named(other, bits).ok_or(DerError::Illegal)?,
    })
}

/// Keys that are nothing but bytes.
fn read_named(oid: &str, bits: &[u8]) -> Option<PublicKey> {
    if let Some(kind) = cfrg::Kind::ALL.into_iter().find(|k| k.oid() == oid) {
        return (bits.len() == kind.key_len()).then(|| PublicKey::Cfrg(kind, bits.to_vec()));
    }
    let kind = pqc::Kind::from_oid(oid)?;
    kind.is_public_key(bits)
        .then(|| PublicKey::Pqc(kind, bits.to_vec()))
}

fn read_pss_use(alg: &mut Reader<'_>) -> Der<RsaUse> {
    let params = if alg.is_empty() {
        None
    } else {
        Some(alg.any()?)
    };
    let params = params.filter(|p| p.tag != tag::NULL);
    Ok(RsaUse::Pss(params.map(read_pss_params).transpose()?))
}

fn read_dsa_group(alg: &mut Reader<'_>) -> Der<DsaGroup> {
    let mut r = alg.sequence()?;
    let mut next = || r.unsigned().map(<[u8]>::to_vec);
    Ok(DsaGroup {
        p: next()?,
        q: next()?,
        g: next()?,
    })
}

fn read_dh_group(alg: &mut Reader<'_>) -> Der<DhGroup> {
    let mut r = alg.sequence()?;
    Ok(DhGroup {
        p: r.unsigned()?.to_vec(),
        g: r.unsigned()?.to_vec(),
    })
}

// ---------------------------------------------------------------------------
// Private keys
// ---------------------------------------------------------------------------

type Bytes = Zeroizing<Vec<u8>>;

fn rsa_private_der(key: &RsaPrivate) -> Bytes {
    let others: Vec<u8> = key
        .others
        .iter()
        .flat_map(|o| {
            write::sequence(&[
                &write::unsigned(&o[0]),
                &write::unsigned(&o[1]),
                &write::unsigned(&o[2]),
            ])
        })
        .collect();
    let version = write::small(u32::from(!others.is_empty()));
    let mut body = version;
    for n in [
        &key.public.n[..],
        &key.public.e,
        &key.d,
        &key.p,
        &key.q,
        &key.dp,
        &key.dq,
        &key.qi,
    ] {
        body.extend(write::unsigned(n));
    }
    if !others.is_empty() {
        body.extend(write::tlv(tag::SEQUENCE, &others));
    }
    Zeroizing::new(write::tlv(tag::SEQUENCE, &Zeroizing::new(body)))
}

fn read_rsa_private(data: &[u8]) -> Der<RsaPrivate> {
    let mut r = Reader::new(data).sequence()?;
    if r.small()? > 1 {
        return Err(DerError::Illegal);
    }
    let public = RsaPublic::new(r.unsigned()?, r.unsigned()?);
    let mut parts: [&[u8]; 6] = [&[]; 6];
    for part in &mut parts {
        *part = r.unsigned()?;
    }
    let mut key = RsaPrivate::new(public, parts);
    if !r.is_empty() {
        let mut others = r.sequence()?;
        while !others.is_empty() && key.others.len() < 3 {
            let mut other = others.sequence()?;
            let mut next = || other.unsigned().map(|n| Zeroizing::new(n.to_vec()));
            key.others.push([next()?, next()?, next()?]);
        }
        others.end()?;
    }
    Ok(key)
}

/// `ECPrivateKey`. The curve is left out where PKCS #8 has it already.
fn sec1_der(point: &ec::Point, explicit: bool, d: &[u8], with_curve: bool) -> Bytes {
    let mut body = write::small(1);
    body.extend(write::octets(d));
    if with_curve {
        body.extend(write::explicit(0, &curve_params(point.curve, explicit)));
    }
    body.extend(write::explicit(
        1,
        &write::bits(&point.encode(PointFormat::Uncompressed)),
    ));
    Zeroizing::new(write::tlv(tag::SEQUENCE, &Zeroizing::new(body)))
}

fn read_sec1(data: &[u8], curve: Option<(Curve, bool)>) -> Der<PrivateKey> {
    let mut r = Reader::new(data).sequence()?;
    if r.small()? != 1 {
        return Err(DerError::Illegal);
    }
    let d = r.octets()?;
    let inner = r
        .optional(0xa0)?
        .map(|c| read_curve(c.reader().any()?))
        .transpose()?;
    let (curve, explicit) = curve.or(inner).ok_or(DerError::Missing)?;
    PrivateKey::from_ec(curve, d, explicit).ok_or(DerError::Illegal)
}

/// `DSAPrivateKey`, which has no standard but OpenSSL's.
fn read_dsa_private(data: &[u8]) -> Der<PrivateKey> {
    let mut r = Reader::new(data).sequence()?;
    if r.small()? != 0 {
        return Err(DerError::Illegal);
    }
    let mut next = || r.unsigned().map(<[u8]>::to_vec);
    let group = DsaGroup {
        p: next()?,
        q: next()?,
        g: next()?,
    };
    next()?;
    let x = Zeroizing::new(next()?);
    PrivateKey::from_dsa(group, &x).ok_or(DerError::Illegal)
}

pub fn write_pkcs8(key: &PrivateKey) -> Bytes {
    let inner: Bytes = match (&key.public, &key.secret) {
        (_, Secret::Rsa(rsa)) => rsa_private_der(rsa),
        (PublicKey::Ec { point, explicit }, Secret::Bytes(d)) => {
            sec1_der(point, *explicit, d, false)
        }
        (PublicKey::Cfrg(..), Secret::Bytes(key)) => Zeroizing::new(write::octets(key)),
        (_, Secret::Bytes(x)) => Zeroizing::new(write::unsigned(x)),
        (PublicKey::Pqc(pqc::Kind::SlhDsa(_), _), Secret::Pqc(pqc::Private::Expanded(key))) => {
            key.clone()
        }
        (_, Secret::Pqc(pqc::Private::Expanded(key))) => Zeroizing::new(write::octets(key)),
        (_, Secret::Pqc(pqc::Private::Seed(seed))) => Zeroizing::new(write::tlv(0x80, seed)),
    };
    let octets = Zeroizing::new(write::octets(&inner));
    let algorithm = key_algorithm(&key.public);
    Zeroizing::new(write::sequence(&[&write::small(0), &algorithm, &octets]))
}

pub fn read_pkcs8(data: &[u8]) -> Der<PrivateKey> {
    let mut r = Reader::new(data).sequence()?;
    if r.small()? > 1 {
        return Err(DerError::Illegal);
    }
    let mut alg = r.sequence()?;
    let key = r.octets()?;
    let oid = alg.oid()?.to_string();
    let integer = || Reader::new(key).unsigned();
    let made = match oid.as_str() {
        RSA => return Ok(PrivateKey::from_rsa(read_rsa_private(key)?, RsaUse::Any)),
        RSA_PSS => {
            let usage = read_pss_use(&mut alg)?;
            return Ok(PrivateKey::from_rsa(read_rsa_private(key)?, usage));
        }
        EC => return read_sec1(key, Some(read_curve(alg.any()?)?)),
        DSA => PrivateKey::from_dsa(read_dsa_group(&mut alg)?, integer()?),
        DH | DHX => PrivateKey::from_dh(read_dh_group(&mut alg)?, integer()?),
        other => match cfrg::Kind::ALL.into_iter().find(|k| k.oid() == other) {
            Some(kind) => PrivateKey::from_cfrg(kind, Reader::new(key).octets()?),
            None => {
                let kind = pqc::Kind::from_oid(other).ok_or(DerError::Illegal)?;
                PrivateKey::from_pqc(kind, read_pqc(kind, key)?)
            }
        },
    };
    made.ok_or(DerError::Illegal)
}

/// The three forms of RFC 9881 and RFC 9935: a seed, a key, or both; and bare
/// bytes for SLH-DSA.
fn read_pqc(kind: pqc::Kind, data: &[u8]) -> Der<pqc::Private> {
    let own = |bytes: &[u8]| Zeroizing::new(bytes.to_vec());
    let Some(seed_len) = kind.seed_len() else {
        return Ok(pqc::Private::Expanded(own(data)));
    };
    let element = Reader::new(data).any()?;
    let (seed, expanded) = match element.tag {
        0x80 => (Some(element.body), None),
        tag::OCTET_STRING => (None, Some(element.body)),
        tag::SEQUENCE => {
            let mut both = element.reader();
            (Some(both.octets()?), Some(both.octets()?))
        }
        _ => return Err(DerError::WrongTag),
    };
    if seed.is_some_and(|s| s.len() != seed_len)
        || expanded.is_some_and(|e| e.len() != kind.expanded_len())
    {
        return Err(DerError::Illegal);
    }
    match (seed, expanded) {
        (Some(seed), None) => Ok(pqc::Private::Seed(own(seed))),
        (None, Some(key)) => Ok(pqc::Private::Expanded(own(key))),
        (Some(seed), Some(key)) => {
            // Two forms of one key must agree, at least in the public part.
            let (seed, key) = (
                pqc::Private::Seed(own(seed)),
                pqc::Private::Expanded(own(key)),
            );
            let public = kind.public_key(&seed);
            if public.is_some() && public == kind.public_key(&key) {
                Ok(seed)
            } else {
                Err(DerError::Illegal)
            }
        }
        (None, None) => Err(DerError::Missing),
    }
}

/// Opens an `EncryptedPrivateKeyInfo`.
fn open_pkcs8(data: &[u8], passphrase: Option<&[u8]>) -> Result<Bytes> {
    let mut r = Reader::new(data).sequence()?;
    let algorithm = r.sequence()?;
    let sealed = r.octets()?;
    let passphrase = passphrase.ok_or_else(pem::need_passphrase)?;
    pbe::decrypt(algorithm, passphrase, sealed).map(Zeroizing::new)
}

/// Whether the DER is an `EncryptedPrivateKeyInfo` rather than a key: a sequence
/// that starts with a sequence instead of a version.
fn is_encrypted(data: &[u8]) -> bool {
    Reader::new(data)
        .sequence()
        .is_ok_and(|r| r.peek() == Some(tag::SEQUENCE))
}

fn unsupported() -> CryptoError {
    UNSUPPORTED.into()
}

/// `createPrivateKey()` for DER. `encoding` may be `None`, for any.
pub fn private_from_der(
    data: &[u8],
    encoding: Option<Encoding>,
    passphrase: Option<&[u8]>,
) -> Result<PrivateKey> {
    if data.is_empty() {
        return Err(CryptoError::plain("Failed to read private key"));
    }
    match encoding {
        Some(Encoding::Pkcs1) => {
            let key = read_rsa_private(data).map_err(|_| unsupported())?;
            Ok(PrivateKey::from_rsa(key, RsaUse::Any))
        }
        Some(Encoding::Sec1) => read_sec1(data, None).map_err(|_| unsupported()),
        Some(Encoding::Pkcs8) if is_encrypted(data) => {
            Ok(read_pkcs8(&open_pkcs8(data, passphrase)?)?)
        }
        Some(Encoding::Pkcs8) => match read_pkcs8(data) {
            // What is in there but not known is not an error of the encoding.
            Err(DerError::Illegal) => Err(unsupported()),
            other => Ok(other?),
        },
        _ => any_private(data).ok_or_else(unsupported),
    }
}

fn any_private(data: &[u8]) -> Option<PrivateKey> {
    read_pkcs8(data)
        .or_else(|_| read_rsa_private(data).map(|k| PrivateKey::from_rsa(k, RsaUse::Any)))
        .or_else(|_| read_sec1(data, None))
        .or_else(|_| read_dsa_private(data))
        .ok()
}

/// `createPrivateKey()` for PEM.
pub fn private_from_pem(text: &[u8], passphrase: Option<&[u8]>) -> Result<PrivateKey> {
    for block in pem::blocks(text) {
        let label = block.label.as_str();
        if label == "ENCRYPTED PRIVATE KEY" {
            let key = open_pkcs8(&block.data, passphrase)?;
            return any_private(&key).ok_or_else(unsupported);
        }
        if label == "PRIVATE KEY" || label.ends_with(" PRIVATE KEY") {
            let key = Zeroizing::new(block.open(passphrase)?);
            return any_private(&key).ok_or_else(unsupported);
        }
    }
    Err(unsupported())
}

/// `createPublicKey()` for DER.
pub fn public_from_der(data: &[u8], encoding: Encoding) -> Result<PublicKey> {
    let read = match encoding {
        Encoding::Pkcs1 => read_rsa_public(data).map(|k| PublicKey::Rsa(k, RsaUse::Any)),
        _ => read_spki(data),
    };
    read.map_err(|error| {
        CryptoError::plain("Failed to read asymmetric key").with_stack(&[NESTED, error.ossl()])
    })
}

/// `createPublicKey()` for PEM: a public key, a certificate, or a private key,
/// of which the public part is taken.
pub fn public_from_pem(text: &[u8], passphrase: Option<&[u8]>) -> Result<PublicKey> {
    for block in pem::blocks(text) {
        let read = match block.label.as_str() {
            "PUBLIC KEY" => read_spki(&block.data),
            "RSA PUBLIC KEY" => {
                read_rsa_public(&block.data).map(|k| PublicKey::Rsa(k, RsaUse::Any))
            }
            "CERTIFICATE" | "X509 CERTIFICATE" | "TRUSTED CERTIFICATE" => {
                certificate_key(&block.data)
            }
            _ => continue,
        };
        return read.map_err(|error| {
            CryptoError::from(error).with_stack(&[UNSUPPORTED, NESTED, error.ossl()])
        });
    }
    private_from_pem(text, passphrase).map(|key| key.public)
}

/// The key in a certificate: the seventh field, or the sixth without a version.
fn certificate_key(data: &[u8]) -> Der<PublicKey> {
    let mut tbs = Reader::new(data).sequence()?.sequence()?;
    tbs.optional(0xa0)?;
    for _ in 0..5 {
        tbs.any()?;
    }
    read_spki(tbs.expect(tag::SEQUENCE)?.raw)
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

fn only_for(encoding: &str, kind: &str) -> CryptoError {
    CryptoError::node(
        ErrorClass::Error,
        "ERR_CRYPTO_INCOMPATIBLE_KEY_OPTIONS",
        format!("The selected key encoding {encoding} can only be used for {kind} keys."),
    )
}

/// DER and the label for PEM.
pub fn export_public(key: &PublicKey, encoding: Encoding) -> Result<(Vec<u8>, &'static str)> {
    match (encoding, key) {
        (Encoding::Pkcs1, PublicKey::Rsa(rsa, RsaUse::Any)) => {
            Ok((rsa_public_der(rsa), "RSA PUBLIC KEY"))
        }
        (Encoding::Pkcs1, _) => Err(only_for("pkcs1", "RSA")),
        _ => Ok((write_spki(key), "PUBLIC KEY")),
    }
}

/// A private key ready to be handed out.
pub enum Exported {
    Der(Vec<u8>),
    Pem(String),
}

/// `cipher` and `passphrase` come together.
pub fn export_private(
    key: &PrivateKey,
    encoding: Encoding,
    as_pem: bool,
    protection: Option<(&str, &[u8])>,
) -> Result<Exported> {
    let (der, label) = match (encoding, &key.public, &key.secret) {
        (Encoding::Pkcs1, PublicKey::Rsa(_, RsaUse::Any), Secret::Rsa(rsa)) => {
            (rsa_private_der(rsa), "RSA PRIVATE KEY")
        }
        (Encoding::Pkcs1, ..) => return Err(only_for("pkcs1", "RSA")),
        (Encoding::Sec1, PublicKey::Ec { point, explicit }, Secret::Bytes(d)) => {
            (sec1_der(point, *explicit, d, true), "EC PRIVATE KEY")
        }
        (Encoding::Sec1, ..) => return Err(only_for("sec1", "EC")),
        _ => {
            let der = write_pkcs8(key);
            if let Some((cipher, passphrase)) = protection {
                let sealed = pbe::encrypt(cipher, passphrase, &der)?;
                return Ok(if as_pem {
                    Exported::Pem(pem::encode("ENCRYPTED PRIVATE KEY", &sealed))
                } else {
                    Exported::Der(sealed)
                });
            }
            (der, "PRIVATE KEY")
        }
    };
    Ok(match protection {
        // `lib/` refuses this for DER.
        Some((cipher, passphrase)) => {
            Exported::Pem(pem::encode_encrypted(label, &der, cipher, passphrase)?)
        }
        None if as_pem => Exported::Pem(pem::encode(label, &der)),
        None => Exported::Der(der.to_vec()),
    })
}
