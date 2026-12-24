//! PKCS #12 files: a private key with its certificates.

use subtle::ConstantTimeEq as _;

use super::Certificate;
use crate::asn1::{Der, DerError, Reader, tag};
use crate::error::{CryptoError, Lib, Ossl, Result};
use crate::hash::HashAlg;
use crate::keys::PrivateKey;
use crate::keys::format::read_pkcs8;
use crate::keys::pbe::{bmp_string, decrypt, pkcs12_derive};
use crate::mac::Hmac;

const DATA: &str = "1.2.840.113549.1.7.1";
const ENCRYPTED_DATA: &str = "1.2.840.113549.1.7.6";
const KEY_BAG: &str = "1.2.840.113549.1.12.10.1.1";
const SHROUDED_KEY_BAG: &str = "1.2.840.113549.1.12.10.1.2";
const CERT_BAG: &str = "1.2.840.113549.1.12.10.1.3";
const SAFE_CONTENTS_BAG: &str = "1.2.840.113549.1.12.10.1.6";

const MAX_ROUNDS: u32 = 10_000_000;

#[derive(Debug, Default)]
pub struct Pkcs12 {
    pub key: Option<PrivateKey>,
    /// The certificate of the key.
    pub certificate: Option<Certificate>,
    pub others: Vec<Certificate>,
}

/// Makes DER of BER, which other programs write here: elements of indefinite
/// length, and strings in pieces.
fn to_der(data: &[u8], depth: usize) -> Der<(Vec<u8>, usize)> {
    use crate::asn1::write::tlv;
    let (Some(&t), Some(&length)) = (data.first(), data.get(1)) else {
        return Err(DerError::TooSmall);
    };
    if depth > 32 {
        return Err(DerError::Illegal);
    }
    if length != 0x80 {
        let element = Reader::new(data).any()?;
        if t & 0x20 == 0 {
            return Ok((element.raw.to_vec(), element.raw.len()));
        }
        let mut body = Vec::new();
        let mut at = 0;
        while at < element.body.len() {
            let (part, used) = to_der(&element.body[at..], depth + 1)?;
            body.extend(part);
            at += used;
        }
        return Ok((join(t, &body)?, element.raw.len()));
    }
    let mut body = Vec::new();
    let mut at = 2;
    while data.get(at..at + 2) != Some(&[0, 0]) {
        let (part, used) = to_der(data.get(at..).ok_or(DerError::NotEnoughData)?, depth + 1)?;
        body.extend(part);
        at += used;
    }
    if t & 0x20 == 0 {
        return Err(DerError::Illegal);
    }
    return Ok((join(t, &body)?, at + 2));

    /// An element from its parts, which for a string are pieces of it.
    fn join(t: u8, body: &[u8]) -> Der<Vec<u8>> {
        if t != tag::OCTET_STRING | 0x20 {
            return Ok(tlv(t, body));
        }
        let mut pieces = Reader::new(body);
        let mut all = Vec::new();
        while !pieces.is_empty() {
            all.extend_from_slice(pieces.octets()?);
        }
        Ok(tlv(tag::OCTET_STRING, &all))
    }
}

const PARSE_ERROR: Ossl = Ossl::new(Lib::Pkcs12, 114, "parse error");

/// Reads a file. A file without a passphrase may have been made with an empty
/// one or with none, which are not the same.
pub fn parse(data: &[u8], passphrase: Option<&[u8]>) -> Result<Pkcs12> {
    let not_enough = |_| CryptoError::from(DerError::NotEnoughData);
    let (der, _) = to_der(data, 0).map_err(not_enough)?;
    let mut outer = Reader::new(&der).sequence().map_err(not_enough)?;
    if outer.small()? != 3 {
        return Err(PARSE_ERROR.into());
    }
    let mut content = outer.sequence()?;
    if !content.oid()?.is(DATA) {
        return Err(PARSE_ERROR.into());
    }
    let safe = content.expect(0xa0)?.reader().octets()?;
    let phrase = passphrase.unwrap_or_default();
    if !outer.is_empty() {
        let mac = outer.sequence()?;
        let mut candidates = vec![bmp_string(phrase)];
        if phrase.is_empty() {
            candidates.push(zeroize::Zeroizing::new(Vec::new()));
        }
        let mut good = false;
        for candidate in &candidates {
            good = good || check_mac(mac, safe, candidate, phrase)?;
        }
        if !good {
            return Err(CryptoError::plain("mac verify failure"));
        }
    }
    let mut found = Found::default();
    let mut parts = Reader::new(safe).sequence()?;
    while !parts.is_empty() {
        let mut part = parts.sequence()?;
        let kind = part.oid()?.to_string();
        let body = part.expect(0xa0)?;
        match kind.as_str() {
            DATA => read_bags(body.reader().octets()?, phrase, &mut found, 0)?,
            ENCRYPTED_DATA => {
                let mut encrypted = body.reader().sequence()?;
                encrypted.small()?;
                let mut info = encrypted.sequence()?;
                info.oid()?;
                let algorithm = info.sequence()?;
                let sealed = info.any()?;
                // Tagged as a string, in one piece or in several.
                let sealed = match sealed.tag {
                    0x80 => sealed.body.to_vec(),
                    _ => {
                        let mut pieces = sealed.reader();
                        let mut all = Vec::new();
                        while !pieces.is_empty() {
                            all.extend_from_slice(pieces.octets()?);
                        }
                        all
                    }
                };
                read_bags(&decrypt(algorithm, phrase, &sealed)?, phrase, &mut found, 0)?;
            }
            _ => return Err(PARSE_ERROR.into()),
        }
    }
    Ok(found.sort())
}

#[derive(Default)]
struct Found {
    key: Option<PrivateKey>,
    certificates: Vec<Certificate>,
}

impl Found {
    fn sort(mut self) -> Pkcs12 {
        let own = self.key.as_ref().and_then(|k| {
            self.certificates
                .iter()
                .position(|c| c.check_private_key(k))
        });
        let certificate = own.map(|i| self.certificates.remove(i));
        Pkcs12 {
            key: self.key,
            certificate,
            others: self.certificates,
        }
    }
}

fn check_mac(mut mac: Reader<'_>, data: &[u8], password: &[u8], phrase: &[u8]) -> Result<bool> {
    let mut info = mac.sequence()?;
    let mut algorithm = info.sequence()?;
    let oid = algorithm.oid()?.to_string();
    let expected = info.octets()?;
    let salt = mac.octets()?;
    let rounds = if mac.is_empty() { 1 } else { mac.small()? };
    if !(1..=MAX_ROUNDS).contains(&rounds) {
        return Err(PARSE_ERROR.into());
    }
    let (alg, key) = if oid == "1.2.840.113549.1.5.14" {
        // PBMAC1, RFC 9579.
        let mut p = algorithm.sequence()?;
        let mut derivation = p.sequence()?;
        derivation.oid()?;
        let mut d = derivation.sequence()?;
        let (salt, rounds) = (d.octets()?, d.small()?);
        let length = d.optional(tag::INTEGER)?.map_or(Ok(32), |n| n.small())? as usize;
        let hmac = |oid: String| match oid.as_str() {
            "1.2.840.113549.2.9" => Ok(HashAlg::Sha256),
            "1.2.840.113549.2.10" => Ok(HashAlg::Sha384),
            "1.2.840.113549.2.11" => Ok(HashAlg::Sha512),
            _ => Err(CryptoError::from(PARSE_ERROR)),
        };
        let prf = hmac(d.sequence()?.oid()?.to_string())?;
        let alg = hmac(p.sequence()?.oid()?.to_string())?;
        if !(1..=MAX_ROUNDS).contains(&rounds) || length > 1024 {
            return Err(PARSE_ERROR.into());
        }
        (
            alg,
            zeroize::Zeroizing::new(crate::kdf::pbkdf2(prf, phrase, salt, rounds, length)?),
        )
    } else {
        let alg = HashAlg::from_name(&oid).ok_or_else(|| CryptoError::from(PARSE_ERROR))?;
        (
            alg,
            pkcs12_derive(alg, password, salt, rounds, 3, alg.size()),
        )
    };
    let made = Hmac::compute(alg, &key, &[data]).ok_or_else(|| CryptoError::from(PARSE_ERROR))?;
    Ok(made.ct_eq(expected).into())
}

fn read_bags(data: &[u8], phrase: &[u8], found: &mut Found, depth: usize) -> Result<()> {
    if depth > 8 {
        return Err(PARSE_ERROR.into());
    }
    let mut bags = Reader::new(data).sequence()?;
    while !bags.is_empty() {
        let mut bag = bags.sequence()?;
        let kind = bag.oid()?.to_string();
        let value = bag.expect(0xa0)?;
        match kind.as_str() {
            KEY_BAG if found.key.is_none() => found.key = Some(read_pkcs8(value.body)?),
            SHROUDED_KEY_BAG if found.key.is_none() => {
                let mut r = value.reader().sequence()?;
                let algorithm = r.sequence()?;
                let key = zeroize::Zeroizing::new(decrypt(algorithm, phrase, r.octets()?)?);
                found.key = Some(read_pkcs8(&key)?);
            }
            CERT_BAG => {
                let mut r = value.reader().sequence()?;
                // Only X.509, not SDSI.
                if r.oid()?.is("1.2.840.113549.1.9.22.1") {
                    let der = r.expect(0xa0)?.reader().octets()?;
                    found.certificates.push(Certificate::from_der(der)?);
                }
            }
            SAFE_CONTENTS_BAG => read_bags(value.body, phrase, found, depth + 1)?,
            _ => {}
        }
    }
    Ok(())
}
