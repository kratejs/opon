//! X.509 certificates: reading them, what Node shows of them, and the checks of
//! `X509Certificate`.

use crate::asn1::{Der, DerError, Reader, Tlv, tag, trim, write};
use crate::error::{CryptoError, ErrorClass, Lib, Ossl, Result};
use crate::hash::HashAlg;
use crate::keys::format::{pss_params, read_pss_params, read_spki, rsa_public_der};
use crate::keys::ops::{self, SignOptions};
use crate::keys::rsa::RsaPublic;
use crate::keys::{PrivateKey, PublicKey, RsaUse};
use crate::pem;

pub mod name;
mod oids;
pub mod pkcs12;
pub mod spkac;
pub mod time;

use self::name::{Attribute, kind};

pub mod oid {
    pub const SUBJECT_KEY_ID: &str = "2.5.29.14";
    pub const KEY_USAGE: &str = "2.5.29.15";
    pub const SUBJECT_ALT_NAME: &str = "2.5.29.17";
    pub const BASIC_CONSTRAINTS: &str = "2.5.29.19";
    pub const NAME_CONSTRAINTS: &str = "2.5.29.30";
    pub const AUTHORITY_KEY_ID: &str = "2.5.29.35";
    pub const EXTENDED_KEY_USAGE: &str = "2.5.29.37";
    pub const INFO_ACCESS: &str = "1.3.6.1.5.5.7.1.1";
}

/// `keyCertSign` and `cRLSign`, counted from the first bit.
const CERT_SIGN: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extension {
    pub oid: String,
    pub critical: bool,
    pub value: Vec<u8>,
}

/// A certificate that has been taken apart. Parts are kept as they are encoded.
#[derive(Clone, Debug)]
pub struct Certificate {
    der: Vec<u8>,
    /// What is signed.
    tbs: Vec<u8>,
    serial: Vec<u8>,
    issuer: Vec<u8>,
    subject: Vec<u8>,
    /// Two whole elements.
    validity: [Vec<u8>; 2],
    spki: Vec<u8>,
    pub extensions: Vec<Extension>,
    /// The `AlgorithmIdentifier` of the signature.
    algorithm: Vec<u8>,
    signature: Vec<u8>,
}

impl PartialEq for Certificate {
    fn eq(&self, other: &Self) -> bool {
        self.der == other.der
    }
}

const BAD_BASE64: Ossl = Ossl::new(Lib::Pem, 100, "bad base64 decode");
const NO_START_LINE: Ossl = Ossl::new(Lib::Pem, 108, "no start line");

/// How host names and the like are compared; the bits of OpenSSL.
pub mod check_flag {
    pub const ALWAYS_CHECK_SUBJECT: u32 = 0x1;
    pub const NO_WILDCARDS: u32 = 0x2;
    pub const NO_PARTIAL_WILDCARDS: u32 = 0x4;
    pub const MULTI_LABEL_WILDCARDS: u32 = 0x8;
    pub const SINGLE_LABEL_SUBDOMAINS: u32 = 0x10;
    pub const NEVER_CHECK_SUBJECT: u32 = 0x20;
}

/// What the key in a certificate adds to the legacy object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LegacyKey {
    Rsa {
        modulus: String,
        bits: usize,
        exponent: String,
        pubkey: Vec<u8>,
    },
    Ec {
        bits: usize,
        pubkey: Vec<u8>,
        asn1_curve: &'static str,
        nist_curve: Option<&'static str>,
    },
    Other,
}

fn colons(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

impl Certificate {
    /// Reads PEM, of which the first certificate counts, or DER.
    pub fn parse(data: &[u8]) -> Result<Self> {
        for block in pem::blocks(data) {
            if is_certificate_label(&block.label) {
                return Ok(Self::from_der(&block.data)?);
            }
        }
        if pem::blocks(data).next().is_none() && pem::has_block(data) {
            return Err(BAD_BASE64.into());
        }
        Self::from_der(data).map_err(|_| NO_START_LINE.into())
    }

    /// Every certificate in a PEM text.
    pub fn parse_all(data: &[u8]) -> Result<Vec<Self>> {
        pem::blocks(data)
            .filter(|b| is_certificate_label(&b.label))
            .map(|b| Ok(Self::from_der(&b.data)?))
            .collect()
    }

    pub fn from_der(data: &[u8]) -> Der<Self> {
        let whole = Reader::new(data).expect(tag::SEQUENCE)?;
        let mut outer = whole.reader();
        let tbs = outer.expect(tag::SEQUENCE)?;
        let algorithm = outer.expect(tag::SEQUENCE)?;
        let signature = outer.expect(tag::BIT_STRING)?.bits()?;
        outer.end()?;
        let mut r = tbs.reader();
        r.optional(0xa0)?;
        let serial = r.expect(tag::INTEGER)?.body.to_vec();
        // The algorithm stands here once more, and must be the same.
        if r.expect(tag::SEQUENCE)?.raw != algorithm.raw {
            return Err(DerError::Illegal);
        }
        let issuer = r.expect(tag::SEQUENCE)?.raw.to_vec();
        let mut dates = r.sequence()?;
        let validity = [dates.any()?.raw.to_vec(), dates.any()?.raw.to_vec()];
        let subject = r.expect(tag::SEQUENCE)?.raw.to_vec();
        let spki = r.expect(tag::SEQUENCE)?.raw.to_vec();
        // Two identifiers that nobody uses.
        r.optional(0x81)?;
        r.optional(0x82)?;
        let extensions = match r.optional(0xa3)? {
            Some(list) => read_extensions(list.reader().sequence()?)?,
            None => Vec::new(),
        };
        name::attributes(&issuer)?;
        name::attributes(&subject)?;
        Ok(Certificate {
            der: whole.raw.to_vec(),
            tbs: tbs.raw.to_vec(),
            serial,
            issuer,
            subject,
            validity,
            spki,
            extensions,
            algorithm: algorithm.raw.to_vec(),
            signature: signature.to_vec(),
        })
    }

    pub fn raw(&self) -> &[u8] {
        &self.der
    }

    pub fn pem(&self) -> String {
        pem::encode("CERTIFICATE", &self.der)
    }

    /// The whole `SubjectPublicKeyInfo`.
    pub fn spki(&self) -> &[u8] {
        &self.spki
    }

    pub fn extension(&self, oid: &str) -> Option<&[u8]> {
        self.extensions
            .iter()
            .find(|e| e.oid == oid)
            .map(|e| &e.value[..])
    }

    // --- Fields as Node shows them ---

    pub fn subject_attributes(&self) -> Vec<Attribute> {
        name::attributes(&self.subject).unwrap_or_default()
    }

    pub fn issuer_attributes(&self) -> Vec<Attribute> {
        name::attributes(&self.issuer).unwrap_or_default()
    }

    pub fn subject(&self) -> String {
        name::lines(&self.subject_attributes())
    }

    pub fn issuer(&self) -> String {
        name::lines(&self.issuer_attributes())
    }

    /// The general names of the subject: tag and body.
    pub fn alt_names(&self) -> Vec<(u8, Vec<u8>)> {
        let read = |value| -> Der<Vec<_>> {
            let mut names = Reader::new(value).sequence()?;
            let mut out = Vec::new();
            while !names.is_empty() {
                let n = names.any()?;
                out.push((n.tag, n.body.to_vec()));
            }
            Ok(out)
        };
        self.extension(oid::SUBJECT_ALT_NAME)
            .and_then(|v| read(v).ok())
            .unwrap_or_default()
    }

    pub fn subject_alt_name(&self) -> Option<String> {
        self.extension(oid::SUBJECT_ALT_NAME)?;
        let names = self.alt_names();
        Some(
            names
                .iter()
                .map(|(t, b)| name::general(*t, b))
                .collect::<Vec<_>>()
                .join(", "),
        )
    }

    pub fn info_access(&self) -> Option<String> {
        let mut entries = Reader::new(self.extension(oid::INFO_ACCESS)?)
            .sequence()
            .ok()?;
        let mut lines = Vec::new();
        while !entries.is_empty() {
            let mut entry = entries.sequence().ok()?;
            let method = entry.oid().ok()?.to_string();
            let place = entry.any().ok()?;
            let method = oids::access_method(&method).unwrap_or(&method);
            lines.push(format!(
                "{method} - {}",
                name::general(place.tag, place.body)
            ));
        }
        Some(lines.join("\n"))
    }

    fn date(&self, i: usize) -> Tlv<'_> {
        let missing = Tlv {
            tag: 0,
            body: &[],
            raw: &[],
        };
        Reader::new(&self.validity[i]).any().unwrap_or(missing)
    }

    pub fn valid_from(&self) -> String {
        time::text(self.date(0))
    }

    pub fn valid_to(&self) -> String {
        time::text(self.date(1))
    }

    /// In seconds since 1970; `None` if it is no date.
    pub fn valid_from_unix(&self) -> Option<time::Unix> {
        time::unix(self.date(0))
    }

    pub fn valid_to_unix(&self) -> Option<time::Unix> {
        time::unix(self.date(1))
    }

    pub fn fingerprint(&self, alg: HashAlg) -> String {
        colons(&alg.hash(&[&self.der]))
    }

    /// The serial number in hexadecimal.
    pub fn serial_number(&self) -> String {
        let negative = self.serial.first().is_some_and(|b| b & 0x80 != 0);
        let mut bytes = self.serial.clone();
        if negative {
            let mut carry = true;
            for b in bytes.iter_mut().rev() {
                (*b, carry) = (!*b).overflowing_add(u8::from(carry));
            }
        }
        let digits: String = trim(&bytes).iter().map(|b| format!("{b:02X}")).collect();
        match (digits.is_empty(), negative) {
            (true, _) => "0".into(),
            (_, true) => format!("-{digits}"),
            _ => digits,
        }
    }

    pub fn serial(&self) -> &[u8] {
        &self.serial
    }

    pub fn signature_algorithm_oid(&self) -> Option<String> {
        let mut r = Reader::new(&self.algorithm).sequence().ok()?;
        r.oid().ok().map(|o| o.to_string())
    }

    pub fn signature_algorithm(&self) -> Option<&'static str> {
        self.signature_algorithm_oid()
            .and_then(|o| oids::signature(&o))
    }

    /// `x509.keyUsage`, which is the extended one, as identifiers.
    pub fn extended_key_usage(&self) -> Option<Vec<String>> {
        let mut list = Reader::new(self.extension(oid::EXTENDED_KEY_USAGE)?)
            .sequence()
            .ok()?;
        let mut out = Vec::new();
        while !list.is_empty() {
            out.push(list.oid().ok()?.to_string());
        }
        Some(out)
    }

    /// Whether the key may be used so; yes if nothing is said.
    fn key_usage(&self, bit: usize) -> bool {
        let Some(value) = self.extension(oid::KEY_USAGE) else {
            return true;
        };
        let Ok(bits) = Reader::new(value).expect(tag::BIT_STRING) else {
            return false;
        };
        bits.body
            .get(1 + bit / 8)
            .is_some_and(|b| b >> (7 - bit % 8) & 1 != 0)
    }

    /// `cA` and the path length, from the basic constraints.
    pub fn basic_constraints(&self) -> Option<(bool, Option<u32>)> {
        let read = |value| -> Der<_> {
            let mut r = Reader::new(value).sequence()?;
            let ca = r
                .optional(tag::BOOLEAN)?
                .is_some_and(|b| b.body.iter().any(|&x| x != 0));
            Ok((
                ca,
                r.optional(tag::INTEGER)?.map(|n| n.small()).transpose()?,
            ))
        };
        // What cannot be read allows nothing.
        self.extension(oid::BASIC_CONSTRAINTS)
            .map(|v| read(v).unwrap_or((false, None)))
    }

    /// Whether it may sign certificates by its own word.
    pub fn is_ca(&self) -> bool {
        self.basic_constraints().is_some_and(|(ca, _)| ca) && self.key_usage(CERT_SIGN)
    }

    pub fn public_key(&self) -> Result<PublicKey> {
        Ok(read_spki(&self.spki)?)
    }

    pub fn legacy_key(&self) -> LegacyKey {
        match self.public_key() {
            Ok(PublicKey::Rsa(key, usage)) => {
                let hex = |n: &[u8]| n.iter().map(|b| format!("{b:02X}")).collect::<String>();
                let exponent = hex(&key.e).to_ascii_lowercase();
                LegacyKey::Rsa {
                    bits: key.bits(),
                    modulus: hex(&key.n),
                    exponent: format!("0x{}", exponent.trim_start_matches('0')),
                    pubkey: rsa_pubkey(&key, usage),
                }
            }
            Ok(key @ PublicKey::Ec { .. }) => {
                let PublicKey::Ec { point, .. } = &key else {
                    unreachable!()
                };
                LegacyKey::Ec {
                    bits: point.curve.bits(),
                    pubkey: point.encode(crate::keys::PointFormat::Uncompressed),
                    asn1_curve: point.curve.name(),
                    nist_curve: point.curve.nist_name(),
                }
            }
            _ => LegacyKey::Other,
        }
    }

    // --- Checks ---

    /// Whether `issuer` could have issued this one, by names, identifiers and
    /// what it is allowed to. Says nothing about the signature.
    pub fn check_issued(&self, issuer: &Certificate) -> bool {
        name::canonical(&self.issuer) == name::canonical(&issuer.subject)
            && self.names_key_of(issuer)
            && self.fits_key_of(issuer)
            && issuer.key_usage(CERT_SIGN)
    }

    /// Whether the authority key identifier, if there is one, fits.
    fn names_key_of(&self, issuer: &Certificate) -> bool {
        let Some(value) = self.extension(oid::AUTHORITY_KEY_ID) else {
            return true;
        };
        let read = || -> Der<bool> {
            let mut r = Reader::new(value).sequence()?;
            if let Some(id) = r.optional(0x80)?
                && let Some(own) = issuer.extension(oid::SUBJECT_KEY_ID)
                && Reader::new(own).octets()? != id.body
            {
                return Ok(false);
            }
            let names = r.optional(0xa1)?;
            if let Some(serial) = r.optional(0x82)?
                && trim(serial.body) != trim(&issuer.serial)
            {
                return Ok(false);
            }
            if let Some(names) = names {
                let mut names = names.reader();
                while !names.is_empty() {
                    let n = names.any()?;
                    if n.tag == kind::DIRECTORY {
                        return Ok(name::canonical(n.body) == name::canonical(&issuer.issuer));
                    }
                }
            }
            Ok(true)
        };
        read().unwrap_or(false)
    }

    /// Whether the signature is of the kind the issuer's key makes.
    fn fits_key_of(&self, issuer: &Certificate) -> bool {
        let made = self
            .signature_algorithm_oid()
            .and_then(|o| signature_scheme(&o));
        match (made, issuer.public_key()) {
            (Some((kind, _)), Ok(key)) => kind == key.type_name(),
            // `verify` has the last word on what is not known here.
            _ => true,
        }
    }

    /// The whole `Name` of the subject.
    pub fn subject_der(&self) -> &[u8] {
        &self.subject
    }

    /// What subjects and issuers are compared by.
    pub fn subject_key(&self) -> Vec<(String, String, bool)> {
        name::canonical(&self.subject)
    }

    pub fn issuer_key(&self) -> Vec<(String, String, bool)> {
        name::canonical(&self.issuer)
    }

    /// The hash that was signed, if there is one.
    pub fn signature_digest(&self) -> Option<HashAlg> {
        let oid = self.signature_algorithm_oid()?;
        if oid == "1.2.840.113549.1.1.10" {
            let mut r = Reader::new(&self.algorithm).sequence().ok()?;
            r.oid().ok()?;
            return read_pss_params(r.any().ok()?).ok().map(|l| l.hash);
        }
        signature_scheme(&oid).and_then(|(_, alg)| alg)
    }

    /// Whether it may stand above others in a chain. Besides authorities by
    /// their constraints these are, as in OpenSSL, those from before there were
    /// any: a root of version 1, or a key usage that says so.
    pub fn may_sign_certificates(&self) -> bool {
        if !self.key_usage(CERT_SIGN) {
            return false;
        }
        match self.basic_constraints() {
            Some((ca, _)) => ca,
            None if self.extensions.is_empty() => self.is_self_issued(),
            None => self.extension(oid::KEY_USAGE).is_some(),
        }
    }

    /// Whether names say that it was issued by itself.
    pub fn is_self_issued(&self) -> bool {
        name::canonical(&self.issuer) == name::canonical(&self.subject)
    }

    /// `x509.verify()`: whether `key` made the signature.
    pub fn verify(&self, key: &PublicKey) -> bool {
        verify_signature(&self.algorithm, key, &self.tbs, &self.signature)
    }

    pub fn check_private_key(&self, key: &PrivateKey) -> bool {
        self.public_key().is_ok_and(|public| public == key.public)
    }

    /// `x509.checkHost()`: the name in the certificate that covers `host`.
    pub fn check_host(&self, host: &str, flags: u32) -> Result<Option<String>> {
        if host.contains('\0') {
            return Err(invalid_name());
        }
        Ok(self.find_name(kind::DNS, "2.5.4.3", flags, |pattern| {
            matches_host(pattern, host, flags)
        }))
    }

    /// `x509.checkEmail()`: the address asked for, if it is there.
    pub fn check_email(&self, email: &str, flags: u32) -> Result<Option<String>> {
        if email.contains('\0') {
            return Err(invalid_name());
        }
        let found = self.find_name(kind::EMAIL, "1.2.840.113549.1.9.1", flags, |found| {
            matches_email(found, email)
        });
        Ok(found.map(|_| email.to_owned()))
    }

    /// Compares with the first name of this kind; the subject is asked only if
    /// there is none.
    fn find_name(
        &self,
        wanted: u8,
        attribute: &str,
        flags: u32,
        matches: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let mut any = false;
        for (_, body) in self.alt_names().iter().filter(|(t, _)| *t == wanted) {
            any = true;
            let found = name::string(tag::IA5, body);
            if matches(&found) {
                return Some(found);
            }
        }
        let ask = !any || flags & check_flag::ALWAYS_CHECK_SUBJECT != 0;
        if !ask || flags & check_flag::NEVER_CHECK_SUBJECT != 0 {
            return None;
        }
        self.subject_attributes()
            .into_iter()
            .filter(|a| a.oid == attribute)
            .map(|a| a.value)
            .find(|v| matches(v))
    }

    pub fn check_ip(&self, ip: &str) -> Result<Option<String>> {
        let address: std::net::IpAddr = ip.parse().map_err(|_| invalid_name())?;
        let bytes = match address {
            std::net::IpAddr::V4(a) => a.octets().to_vec(),
            std::net::IpAddr::V6(a) => a.octets().to_vec(),
        };
        let found = self
            .alt_names()
            .iter()
            .any(|(t, b)| *t == kind::IP && *b == bytes);
        Ok(found.then(|| ip.to_owned()))
    }
}

fn invalid_name() -> CryptoError {
    CryptoError::node(
        ErrorClass::TypeError,
        "ERR_INVALID_ARG_VALUE",
        "Invalid name",
    )
}

pub fn is_certificate_label(label: &str) -> bool {
    matches!(
        label,
        "CERTIFICATE" | "X509 CERTIFICATE" | "TRUSTED CERTIFICATE"
    )
}

fn read_extensions(mut list: Reader<'_>) -> Der<Vec<Extension>> {
    let mut out: Vec<Extension> = Vec::new();
    while !list.is_empty() {
        let mut e = list.sequence()?;
        let oid = e.oid()?.to_string();
        let critical = e
            .optional(tag::BOOLEAN)?
            .is_some_and(|b| b.body.iter().any(|&x| x != 0));
        let value = e.octets()?.to_vec();
        // Which of two would count is anybody's guess.
        if out.iter().any(|x| x.oid == oid) {
            return Err(DerError::Illegal);
        }
        out.push(Extension {
            oid,
            critical,
            value,
        });
    }
    Ok(out)
}

/// The kind of key and the hash of a signature algorithm that has both in its
/// identifier.
fn signature_scheme(oid: &str) -> Option<(&'static str, Option<HashAlg>)> {
    let (kind, alg) = match oid {
        "1.2.840.113549.1.1.4" => ("rsa", HashAlg::Md5),
        "1.2.840.113549.1.1.5" => ("rsa", HashAlg::Sha1),
        "1.2.840.113549.1.1.14" => ("rsa", HashAlg::Sha224),
        "1.2.840.113549.1.1.11" => ("rsa", HashAlg::Sha256),
        "1.2.840.113549.1.1.12" => ("rsa", HashAlg::Sha384),
        "1.2.840.113549.1.1.13" => ("rsa", HashAlg::Sha512),
        "2.16.840.1.101.3.4.3.14" => ("rsa", HashAlg::Sha3_256),
        "2.16.840.1.101.3.4.3.15" => ("rsa", HashAlg::Sha3_384),
        "2.16.840.1.101.3.4.3.16" => ("rsa", HashAlg::Sha3_512),
        "1.2.840.10040.4.3" => ("dsa", HashAlg::Sha1),
        "2.16.840.1.101.3.4.3.1" => ("dsa", HashAlg::Sha224),
        "2.16.840.1.101.3.4.3.2" => ("dsa", HashAlg::Sha256),
        "1.2.840.10045.4.1" => ("ec", HashAlg::Sha1),
        "1.2.840.10045.4.3.1" => ("ec", HashAlg::Sha224),
        "1.2.840.10045.4.3.2" => ("ec", HashAlg::Sha256),
        "1.2.840.10045.4.3.3" => ("ec", HashAlg::Sha384),
        "1.2.840.10045.4.3.4" => ("ec", HashAlg::Sha512),
        _ => return None,
    };
    Some((kind, Some(alg)))
}

/// The key as the legacy object has it: named as one for any use even if it is
/// for PSS alone, with whatever that one has for parameters.
fn rsa_pubkey(key: &RsaPublic, usage: RsaUse) -> Vec<u8> {
    let params = match usage {
        RsaUse::Any => write::null(),
        RsaUse::Pss(limits) => limits.map(|l| pss_params(&l, false)).unwrap_or_default(),
    };
    let algorithm = write::sequence(&[&write::oid("1.2.840.113549.1.1.1"), &params]);
    write::sequence(&[&algorithm, &write::bits(&rsa_public_der(key))])
}

/// Whether `key` signed `message`, as an `AlgorithmIdentifier` says.
pub fn verify_signature(
    algorithm: &[u8],
    key: &PublicKey,
    message: &[u8],
    signature: &[u8],
) -> bool {
    let check = || -> Option<bool> {
        let mut r = Reader::new(algorithm).sequence().ok()?;
        let oid = r.oid().ok()?.to_string();
        let kind = key.type_name();
        let (wanted, alg) = match oid.as_str() {
            oid if signature_scheme(oid).is_some() => signature_scheme(oid)?,
            "1.2.840.113549.1.1.10" => {
                let limits = read_pss_params(r.any().ok()?).ok()?;
                let PublicKey::Rsa(key, _) = key else {
                    return None;
                };
                let scheme = crate::keys::rsa::Signature::Pss {
                    mgf: limits.mgf,
                    salt: crate::keys::rsa::Salt::Length(limits.salt),
                };
                let digest = limits.hash.hash(&[message]);
                return Some(crate::keys::rsa::verify(
                    key,
                    scheme,
                    limits.hash,
                    &digest,
                    signature,
                ));
            }
            // The others have the identifier of their key.
            _ => match key {
                PublicKey::Cfrg(k, _) if k.oid() == oid => (kind, None),
                PublicKey::Pqc(k, _) if k.oid() == oid => (kind, None),
                _ => return None,
            },
        };
        if kind != wanted {
            return None;
        }
        ops::verify(key, alg, message, signature, &SignOptions::default()).ok()
    };
    check().unwrap_or(false)
}

fn matches_email(found: &str, wanted: &str) -> bool {
    // Only the domain is without case.
    match (found.rsplit_once('@'), wanted.rsplit_once('@')) {
        (Some((a, x)), Some((b, y))) => a == b && x.eq_ignore_ascii_case(y),
        _ => found == wanted,
    }
}

/// OpenSSL's comparison of a host name with one in a certificate.
fn matches_host(pattern: &str, host: &str, flags: u32) -> bool {
    // `.example.com` asks for any host below that domain.
    if host.len() > 1 && host.starts_with('.') {
        let Some(split) = pattern.len().checked_sub(host.len()) else {
            return false;
        };
        let Some(front) = pattern.get(..split) else {
            return false;
        };
        let single = flags & check_flag::SINGLE_LABEL_SUBDOMAINS != 0;
        return pattern[split..].eq_ignore_ascii_case(host) && !(single && front.contains('.'));
    }
    if flags & check_flag::NO_WILDCARDS == 0
        && let Some(star) = usable_star(pattern, flags)
    {
        return matches_wildcard(&pattern[..star], &pattern[star + 1..], host, flags);
    }
    pattern.eq_ignore_ascii_case(host)
}

/// Where the star of a pattern is, if it is one that may be used: alone in the
/// first label, or at an end of it, with two labels behind.
fn usable_star(pattern: &str, flags: u32) -> Option<usize> {
    let star = pattern.find('*')?;
    let (label, rest) = pattern.split_once('.')?;
    let well_formed = |l: &str| {
        !l.is_empty()
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let whole = label == "*";
    let partial = flags & check_flag::NO_PARTIAL_WILDCARDS == 0
        && star < label.len()
        && (star == 0 || star + 1 == label.len())
        && !label
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("xn--"))
        && label
            .bytes()
            .filter(|&b| b != b'*')
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let labels: Vec<&str> = rest.split('.').collect();
    let ok = (whole || partial)
        && pattern.matches('*').count() == 1
        && labels.len() >= 2
        && labels.iter().all(|l| well_formed(l));
    ok.then_some(star)
}

fn matches_wildcard(prefix: &str, suffix: &str, host: &str, flags: u32) -> bool {
    let (Some(front), Some(rest)) = (host.get(..prefix.len()), host.get(prefix.len()..)) else {
        return false;
    };
    let Some(end) = rest.len().checked_sub(suffix.len()) else {
        return false;
    };
    let (Some(middle), Some(back)) = (rest.get(..end), rest.get(end..)) else {
        return false;
    };
    if !front.eq_ignore_ascii_case(prefix) || !back.eq_ignore_ascii_case(suffix) {
        return false;
    }
    let whole = prefix.is_empty() && suffix.starts_with('.');
    let multi = whole && flags & check_flag::MULTI_LABEL_WILDCARDS != 0;
    if whole && middle.is_empty() {
        return false;
    }
    // A part of an internationalised label means nothing.
    if !whole
        && host
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("xn--"))
    {
        return false;
    }
    middle == "*"
        || middle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || multi && b == b'.')
}
