//! `SecureContext`: keys, certificates and settings for connections.

use std::sync::{Arc, Mutex};

use rustls::SignatureScheme;
use zeroize::Zeroizing;

use super::errors::{EE_KEY_TOO_SMALL, INVALID_COMMAND, NO_CIPHER_MATCH};
use super::provider::{GROUPS, Group, HandshakeKey, SUITES, SuiteName, schemes_of};
use super::verify::{Crl, TrustStore, key_strength, level_bits};
use crate::error::{CryptoError, ErrorClass, Lib, Ossl, Result};
use crate::hash::HashAlg;
use crate::keys::PrivateKey;
use crate::keys::format::private_from_pem;
use crate::x509::{Certificate, is_certificate_label, pkcs12, time};
use crate::{pem, random};

pub const TLS1_2: u16 = 0x0303;
pub const TLS1_3: u16 = 0x0304;

/// OpenSSL's default level in Node's build.
pub const DEFAULT_LEVEL: u32 = 2;

const KEY_MISMATCH: Ossl = Ossl::new(Lib::X509, 116, "key values mismatch");

/// A certificate with those behind it and its key.
#[derive(Clone, Debug)]
pub struct Identity {
    pub chain: Vec<Arc<Certificate>>,
    pub key: Option<Arc<PrivateKey>>,
}

/// Which session tickets can be read, by all connections of a server.
#[derive(Debug)]
pub struct Tickets {
    pub keys: Mutex<Zeroizing<[u8; 48]>>,
    pub lifetime: Mutex<u32>,
}

#[derive(Clone, Debug)]
pub struct SecureContext {
    min: u16,
    max: u16,
    /// Of `minVersion` and so on, whatever this crate supports.
    pub suites: Vec<&'static SuiteName>,
    pub groups: Vec<&'static Group>,
    pub sigalgs: Vec<SignatureScheme>,
    pub identities: Vec<Identity>,
    /// The one set last, which `getCertificate()` is about.
    current: Option<usize>,
    pub store: TrustStore,
    pub partial_chain: bool,
    pub level: u32,
    pub tickets: Arc<Tickets>,
    /// `SSL_OP_NO_TICKET`
    pub no_tickets: bool,
    /// `honorCipherOrder`
    pub server_preference: bool,
}

const SSL_OP_NO_TICKET: u64 = 1 << 14;
const SSL_OP_CIPHER_SERVER_PREFERENCE: u64 = 1 << 22;
const SSL_OP_NO_TLS1_3: u64 = 1 << 29;
const SSL_OP_NO_TLS1_2: u64 = 1 << 27;

fn invalid_method(message: String) -> CryptoError {
    CryptoError::node(
        ErrorClass::TypeError,
        "ERR_TLS_INVALID_PROTOCOL_METHOD",
        message,
    )
}

fn is_tls13(suite: &SuiteName) -> bool {
    suite.suite.tls13().is_some()
}

impl SecureContext {
    /// `method` is the `secureProtocol` option; the versions are OpenSSL's
    /// numbers, 0 for any.
    pub fn new(method: Option<&str>, min: u16, max: u16) -> Result<Self> {
        let (mut min, mut max) = (min, max);
        if let Some(method) = method {
            let name = method
                .strip_suffix("_server_method")
                .or_else(|| method.strip_suffix("_client_method"))
                .or_else(|| method.strip_suffix("_method"));
            (min, max) = match name {
                Some("SSLv23" | "TLS") => (min, max),
                Some("TLSv1") => (0x301, 0x301),
                Some("TLSv1_1") => (0x302, 0x302),
                Some("TLSv1_2") => (TLS1_2, TLS1_2),
                Some(old @ ("SSLv2" | "SSLv3")) => {
                    return Err(invalid_method(format!("{old} methods disabled")));
                }
                _ => return Err(invalid_method(format!("Unknown method: {method}"))),
            };
        }
        let keys = Zeroizing::new(random::bytes(48)?);
        let keys = Zeroizing::new(<[u8; 48]>::try_from(&keys[..]).unwrap_or([0; 48]));
        Ok(SecureContext {
            min,
            max,
            suites: SUITES.iter().collect(),
            groups: GROUPS.iter().collect(),
            sigalgs: Vec::new(),
            identities: Vec::new(),
            current: None,
            store: TrustStore::default(),
            partial_chain: false,
            level: DEFAULT_LEVEL,
            tickets: Arc::new(Tickets {
                keys: Mutex::new(keys),
                lifetime: Mutex::new(300),
            }),
            no_tickets: false,
            server_preference: false,
        })
    }

    pub fn min_proto(&self) -> u16 {
        self.min
    }

    pub fn max_proto(&self) -> u16 {
        self.max
    }

    pub fn set_min_proto(&mut self, version: u16) {
        self.min = version;
    }

    pub fn set_max_proto(&mut self, version: u16) {
        self.max = version;
    }

    /// Whether this version is wanted; those before 1.2 cannot be had.
    pub fn allows(&self, version: u16) -> bool {
        version >= self.min && (self.max == 0 || version <= self.max)
    }

    /// `secureOptions`
    pub fn set_options(&mut self, options: u64) {
        self.no_tickets |= options & SSL_OP_NO_TICKET != 0;
        self.server_preference |= options & SSL_OP_CIPHER_SERVER_PREFERENCE != 0;
        if options & SSL_OP_NO_TLS1_3 != 0 && (self.max == 0 || self.max > TLS1_2) {
            self.max = TLS1_2;
        }
        if options & SSL_OP_NO_TLS1_2 != 0 && self.min < TLS1_3 {
            self.min = TLS1_3;
        }
    }

    // --- Ciphers ---

    /// The suites of TLS 1.3, by name.
    pub fn set_cipher_suites(&mut self, list: &str) -> Result<()> {
        let mut chosen = Vec::new();
        for name in list.split(':').filter(|n| !n.is_empty()) {
            // OpenSSL knows two more, with CCM, that are not here.
            if matches!(name, "TLS_AES_128_CCM_SHA256" | "TLS_AES_128_CCM_8_SHA256") {
                continue;
            }
            let suite = SUITES.iter().find(|s| is_tls13(s) && s.name == name);
            chosen.push(suite.ok_or_else(|| CryptoError::from(NO_CIPHER_MATCH))?);
        }
        chosen.extend(self.suites.iter().filter(|s| !is_tls13(s)));
        self.suites = chosen;
        Ok(())
    }

    /// The suites of TLS 1.2, in OpenSSL's cipher list language.
    pub fn set_ciphers(&mut self, list: &str) -> Result<()> {
        let mut chosen: Vec<&'static SuiteName> = Vec::new();
        let mut killed: Vec<&'static str> = Vec::new();
        for item in list.split([':', ',', ' ', ';']).filter(|i| !i.is_empty()) {
            if let Some(command) = item.strip_prefix('@') {
                match command.strip_prefix("SECLEVEL=").map(str::parse::<u32>) {
                    Some(Ok(level @ 0..=5)) => self.level = level,
                    _ if command == "STRENGTH" => {}
                    _ => return Err(INVALID_COMMAND.into()),
                }
                continue;
            }
            // A level may also be glued to a name.
            let (item, level) = item
                .split_once('@')
                .map_or((item, None), |(a, b)| (a, Some(b)));
            if let Some(level) = level {
                match level.strip_prefix("SECLEVEL=").map(str::parse::<u32>) {
                    Some(Ok(level @ 0..=5)) => self.level = level,
                    _ => return Err(INVALID_COMMAND.into()),
                }
            }
            let (action, name) = match item.as_bytes()[0] {
                c @ (b'!' | b'-' | b'+') => (c, &item[1..]),
                _ => (b' ', item),
            };
            let fits = |s: &SuiteName| !is_tls13(s) && name.split('+').all(|n| is_in(s, n));
            let found = SUITES.iter().filter(|s| fits(s));
            match action {
                b'!' => {
                    killed.extend(found.map(|s| s.name));
                    chosen.retain(|s| !killed.contains(&s.name));
                }
                b'-' => chosen.retain(|s| !fits(s)),
                b'+' => {
                    let moved: Vec<_> = chosen.iter().copied().filter(|s| fits(s)).collect();
                    chosen.retain(|s| !fits(s));
                    chosen.extend(moved);
                }
                _ => {
                    for s in found {
                        let there = chosen.iter().any(|c| c.name == s.name);
                        if !there && !killed.contains(&s.name) {
                            chosen.push(s);
                        }
                    }
                }
            }
        }
        if chosen.is_empty() && !list.is_empty() && !self.suites.iter().any(|s| is_tls13(s)) {
            return Err(NO_CIPHER_MATCH.into());
        }
        if chosen.is_empty() && !list.is_empty() && !list.contains('@') {
            return Err(NO_CIPHER_MATCH.into());
        }
        let tls13 = self.suites.iter().copied().filter(|s| is_tls13(s));
        self.suites = tls13.chain(chosen).collect();
        Ok(())
    }

    pub fn set_ecdh_curve(&mut self, list: &str) -> Result<()> {
        if list == "auto" {
            return Ok(());
        }
        let groups: Option<Vec<_>> = list.split(':').map(Group::from_name).collect();
        self.groups = groups.ok_or_else(|| CryptoError::failed("Failed to set ECDH curve"))?;
        Ok(())
    }

    pub fn set_sigalgs(&mut self, list: &str) -> Result<()> {
        let mut schemes = Vec::new();
        for name in list.split(':') {
            // Those that exist, but not here, are passed over.
            let found = scheme_from_name(name)
                .ok_or_else(|| CryptoError::plain("error:00000000:lib(0)::reason(0)"))?;
            schemes.extend(found);
        }
        self.sigalgs = schemes;
        Ok(())
    }

    // --- Keys and certificates ---

    pub fn set_key(&mut self, pem: &[u8], passphrase: Option<&[u8]>) -> Result<()> {
        let key = Arc::new(private_from_pem(pem, passphrase)?);
        self.use_key(key)
    }

    fn use_key(&mut self, key: Arc<PrivateKey>) -> Result<()> {
        // With several certificates it belongs to the one it fits.
        let kind = key.public.type_name();
        let same_kind = |i: &Identity| {
            i.chain
                .first()
                .and_then(|c| c.public_key().ok())
                .is_some_and(|k| k.type_name() == kind)
        };
        let fits = |i: &Identity| i.chain.first().is_some_and(|c| c.check_private_key(&key));
        if let Some(place) = self.identities.iter().position(fits) {
            self.identities[place].key = Some(key);
        } else if self.identities.iter().any(same_kind) {
            return Err(KEY_MISMATCH.into());
        } else {
            self.identities.push(Identity {
                chain: Vec::new(),
                key: Some(key),
            });
        }
        Ok(())
    }

    /// The first certificate of the text is the one, the others lead up to its
    /// authority.
    pub fn set_cert(&mut self, pem: &[u8]) -> Result<()> {
        let mut chain = Certificate::parse_all(pem)?;
        if chain.is_empty() {
            chain = vec![Certificate::parse(pem)?];
        }
        self.use_chain(chain.into_iter().map(Arc::new).collect())
    }

    fn use_chain(&mut self, mut chain: Vec<Arc<Certificate>>) -> Result<()> {
        let key = chain[0].public_key()?;
        if key_strength(&key) < level_bits(self.level) {
            return Err(EE_KEY_TOO_SMALL.into());
        }
        // As OpenSSL does, a chain that was not given is completed.
        if chain.len() == 1
            && let Some(issuer) = self.store.issuer_of(&chain[0], time::now())
            && issuer != chain[0]
        {
            chain.push(issuer);
        }
        let kind = key.type_name();
        let place = self.identities.iter().position(|i| match i.chain.first() {
            Some(c) => c.public_key().is_ok_and(|k| k.type_name() == kind),
            None => i.key.as_ref().is_some_and(|k| k.public.type_name() == kind),
        });
        match place {
            Some(place) => {
                let own = &mut self.identities[place];
                if own
                    .key
                    .as_ref()
                    .is_some_and(|k| !chain[0].check_private_key(k))
                {
                    own.key = None;
                }
                own.chain = chain;
                self.current = Some(place);
            }
            None => {
                self.identities.push(Identity { chain, key: None });
                self.current = Some(self.identities.len() - 1);
            }
        }
        Ok(())
    }

    /// Adds every certificate of a text. What is none is passed over, as in
    /// Node.
    pub fn add_ca_cert(&mut self, pem: &[u8]) -> Result<()> {
        for block in pem::blocks(pem).filter(|b| is_certificate_label(&b.label)) {
            self.store
                .add(Arc::new(Certificate::from_der(&block.data)?));
        }
        Ok(())
    }

    pub fn add_crl(&mut self, text: &[u8]) -> Result<()> {
        let failed = || CryptoError::failed("Failed to parse CRL");
        let block = pem::blocks(text)
            .find(|b| b.label == "X509 CRL")
            .ok_or_else(failed)?;
        self.store
            .add_crl(Crl::from_der(&block.data).map_err(|_| failed())?);
        Ok(())
    }

    pub fn load_pkcs12(&mut self, data: &[u8], passphrase: Option<&[u8]>) -> Result<()> {
        let missing =
            |what: &str| CryptoError::failed(&format!("Unable to load {what} from PFX data"));
        let found = pkcs12::parse(data, passphrase).map_err(|error| {
            // Node passes these on without a code.
            match error.openssl {
                Some(e) if e.lib == Lib::Asn1 => CryptoError::plain(e.text),
                _ => error,
            }
        })?;
        let key = found.key.ok_or_else(|| missing("private key"))?;
        let certificate = found.certificate.ok_or_else(|| missing("certificate"))?;
        let others: Vec<_> = found.others.into_iter().map(Arc::new).collect();
        let mut chain = vec![Arc::new(certificate)];
        for other in others {
            // Those that go on with the chain are sent, all are trusted.
            if chain
                .last()
                .is_some_and(|last| last.check_issued(&other) && *last != other)
            {
                chain.push(other.clone());
            }
            self.store.add(other);
        }
        self.use_chain(chain)?;
        self.use_key(Arc::new(key))
    }

    /// The certificate set last, and the one that issued it if that is known.
    pub fn certificate(&self) -> Option<&Arc<Certificate>> {
        self.identities.get(self.current?)?.chain.first()
    }

    pub fn issuer(&self) -> Option<Arc<Certificate>> {
        let chain = &self.identities.get(self.current?)?.chain;
        let leaf = chain.first()?;
        let next = chain.get(1).filter(|c| leaf.check_issued(c)).cloned();
        next.or_else(|| self.store.issuer_of(leaf, time::now()))
    }

    // --- Tickets ---

    pub fn ticket_keys(&self) -> [u8; 48] {
        self.tickets.keys.lock().map_or([0; 48], |k| **k)
    }

    pub fn set_ticket_keys(&self, keys: &[u8; 48]) {
        if let Ok(mut own) = self.tickets.keys.lock() {
            **own = *keys;
        }
    }

    pub fn set_session_timeout(&self, seconds: u32) {
        if let Ok(mut own) = self.tickets.lifetime.lock() {
            *own = seconds;
        }
    }

    /// What `rustls` needs of every identity that has all its parts.
    pub(super) fn certified(&self, ocsp: Option<&[u8]>) -> Vec<Arc<rustls::sign::CertifiedKey>> {
        let usable = self.identities.iter().filter(|i| !i.chain.is_empty());
        usable
            .filter_map(|i| {
                let key = i.key.clone()?;
                let cert = i.chain.iter().map(|c| c.raw().to_vec().into()).collect();
                let key = HandshakeKey {
                    key,
                    allowed: self.sigalgs.clone(),
                };
                let mut made = rustls::sign::CertifiedKey::new(cert, Arc::new(key));
                made.ocsp = ocsp.map(<[u8]>::to_vec);
                Some(Arc::new(made))
            })
            .collect()
    }
}

/// Whether a suite belongs to a group of OpenSSL's cipher lists, or has the name.
fn is_in(s: &SuiteName, group: &str) -> bool {
    let has = |part: &str| s.name.contains(part);
    match group {
        "ALL" | "HIGH" | "DEFAULT" | "COMPLEMENTOFALL" if group == "COMPLEMENTOFALL" => false,
        "ALL" | "HIGH" | "DEFAULT" | "TLSv1.2" | "ECDH" | "ECDHE" | "EECDH" | "kECDHE"
        | "kEECDH" | "FIPS" => true,
        "AES" => has("AES"),
        "AES128" => has("AES128"),
        "AES256" => has("AES256"),
        "AESGCM" => has("GCM"),
        "CHACHA20" => has("CHACHA20"),
        "RSA" | "aRSA" => has("-RSA-"),
        "ECDSA" | "aECDSA" => has("-ECDSA-"),
        "SHA256" => has("SHA256"),
        "SHA384" => has("SHA384"),
        _ => s.name == group || s.standard == group,
    }
}

/// `sigalgs` names one or more schemes; `Some` of nothing for those that exist
/// but are not offered, `None` for what is no name.
fn scheme_from_name(name: &str) -> Option<Vec<SignatureScheme>> {
    use SignatureScheme as S;
    let name = name.trim_start_matches('?');
    Some(match name.to_ascii_lowercase().as_str() {
        "ecdsa+sha256" | "ecdsa_secp256r1_sha256" => vec![S::ECDSA_NISTP256_SHA256],
        "ecdsa+sha384" | "ecdsa_secp384r1_sha384" => vec![S::ECDSA_NISTP384_SHA384],
        "ecdsa+sha512" | "ecdsa_secp521r1_sha512" => vec![S::ECDSA_NISTP521_SHA512],
        "ed25519" => vec![S::ED25519],
        "ed448" => vec![S::ED448],
        "rsa-pss+sha256" | "pss+sha256" => vec![S::RSA_PSS_SHA256, S::Unknown(0x0809)],
        "rsa-pss+sha384" | "pss+sha384" => vec![S::RSA_PSS_SHA384, S::Unknown(0x080a)],
        "rsa-pss+sha512" | "pss+sha512" => vec![S::RSA_PSS_SHA512, S::Unknown(0x080b)],
        "rsa_pss_rsae_sha256" => vec![S::RSA_PSS_SHA256],
        "rsa_pss_rsae_sha384" => vec![S::RSA_PSS_SHA384],
        "rsa_pss_rsae_sha512" => vec![S::RSA_PSS_SHA512],
        "rsa_pss_pss_sha256" => vec![S::Unknown(0x0809)],
        "rsa_pss_pss_sha384" => vec![S::Unknown(0x080a)],
        "rsa_pss_pss_sha512" => vec![S::Unknown(0x080b)],
        "rsa+sha256" | "rsa_pkcs1_sha256" => vec![S::RSA_PKCS1_SHA256],
        "rsa+sha384" | "rsa_pkcs1_sha384" => vec![S::RSA_PKCS1_SHA384],
        "rsa+sha512" | "rsa_pkcs1_sha512" => vec![S::RSA_PKCS1_SHA512],
        "rsa+sha1" | "rsa_pkcs1_sha1" | "ecdsa+sha1" | "ecdsa_sha1" | "rsa+sha224"
        | "ecdsa+sha224" | "dsa+sha1" | "dsa+sha224" | "dsa+sha256" | "dsa+sha384"
        | "dsa+sha512" => Vec::new(),
        _ => return None,
    })
}

/// OpenSSL's name for a scheme, as `getSharedSigalgs()` gives it.
pub fn scheme_name(scheme: SignatureScheme) -> &'static str {
    use SignatureScheme as S;
    match scheme {
        S::ECDSA_NISTP256_SHA256 => "ECDSA+SHA256",
        S::ECDSA_NISTP384_SHA384 => "ECDSA+SHA384",
        S::ECDSA_NISTP521_SHA512 => "ECDSA+SHA512",
        S::ED25519 => "Ed25519+UNDEF",
        S::ED448 => "Ed448+UNDEF",
        S::RSA_PSS_SHA256 | S::Unknown(0x0809) => "RSA-PSS+SHA256",
        S::RSA_PSS_SHA384 | S::Unknown(0x080a) => "RSA-PSS+SHA384",
        S::RSA_PSS_SHA512 | S::Unknown(0x080b) => "RSA-PSS+SHA512",
        S::RSA_PKCS1_SHA256 => "RSA+SHA256",
        S::RSA_PKCS1_SHA384 => "RSA+SHA384",
        S::RSA_PKCS1_SHA512 => "RSA+SHA512",
        _ => "UNDEF",
    }
}

/// The identity to show, for a peer that takes `offered`.
pub(super) fn choose(
    all: &[Arc<rustls::sign::CertifiedKey>],
    offered: &[SignatureScheme],
) -> Option<Arc<rustls::sign::CertifiedKey>> {
    all.iter()
        .find(|k| k.key.choose_scheme(offered).is_some())
        .cloned()
}

/// Whether two contexts would make the same sessions: what is in a ticket must
/// not get into another context.
pub(super) fn ticket_secret(keys: &[u8; 48]) -> (Vec<u8>, [u8; 16]) {
    let name = keys[..16].try_into().unwrap_or([0; 16]);
    (
        HashAlg::Sha256.hash(&[b"opon session ticket", &keys[16..]]),
        name,
    )
}

/// Whether any key of the context can sign for TLS at all.
pub fn can_sign(key: &PrivateKey) -> bool {
    !schemes_of(&key.public).is_empty()
}
