//! What `rustls` needs from cryptography, from this crate's primitives.
//!
//! The suites are those with authenticated encryption and forward secrecy. The
//! others that OpenSSL still offers (CBC, plain RSA, finite-field groups) are
//! left out: most past attacks on TLS were on them.

use std::fmt;
use std::sync::Arc;

use aead::{AeadInOut, KeyInit};
use cipher::consts::{U12, U16};
use rustls::crypto::cipher::{
    AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, KeyBlockShape, MessageDecrypter,
    MessageEncrypter, Nonce, OutboundOpaqueMessage, OutboundPlainMessage, PrefixedPayload,
    Tls12AeadAlgorithm, Tls13AeadAlgorithm, UnsupportedOperationError, make_tls12_aad,
    make_tls13_aad,
};
use rustls::crypto::tls12::PrfUsingHmac;
use rustls::crypto::tls13::HkdfUsingHmac;
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, GetRandomFailed, KeyExchangeAlgorithm,
    KeyProvider, SecureRandom, SharedSecret, SupportedKxGroup, WebPkiSupportedAlgorithms, hash,
    hmac,
};
use rustls::pki_types::{
    AlgorithmIdentifier, InvalidSignature, PrivateKeyDer, SignatureVerificationAlgorithm, alg_id,
};
use rustls::sign::{Signer, SigningKey};
use rustls::{
    CipherSuite, CipherSuiteCommon, ConnectionTrafficSecrets, ContentType, Error, NamedGroup,
    PeerMisbehaved, ProtocolVersion, SignatureAlgorithm, SignatureScheme, SupportedCipherSuite,
    Tls12CipherSuite, Tls13CipherSuite,
};
use zeroize::Zeroizing;

use crate::hash::HashAlg;
use crate::keys::ops::{self, SignOptions};
use crate::keys::{Curve, PointFormat, PrivateKey, PublicKey, RsaUse, cfrg, pqc};
use crate::mac::Hmac;
use crate::random;

// ---------------------------------------------------------------------------
// Hashes
// ---------------------------------------------------------------------------

struct Hash(HashAlg);

struct HashState(crate::hash::Hasher);

impl hash::Hash for Hash {
    fn start(&self) -> Box<dyn hash::Context> {
        let hasher = crate::hash::Hasher::new(self.0, None).expect("a length was not asked for");
        Box::new(HashState(hasher))
    }
    fn hash(&self, data: &[u8]) -> hash::Output {
        hash::Output::new(&self.0.hash(&[data]))
    }
    fn output_len(&self) -> usize {
        self.0.size()
    }
    fn algorithm(&self) -> hash::HashAlgorithm {
        if self.0 == HashAlg::Sha256 {
            hash::HashAlgorithm::SHA256
        } else {
            hash::HashAlgorithm::SHA384
        }
    }
}

impl HashState {
    fn copy(&self) -> Self {
        let copy = self.0.copy(None).ok().flatten();
        HashState(copy.expect("the digest was not taken"))
    }
}

impl hash::Context for HashState {
    fn fork_finish(&self) -> hash::Output {
        Box::new(self.copy()).finish()
    }
    fn fork(&self) -> Box<dyn hash::Context> {
        Box::new(self.copy())
    }
    fn finish(mut self: Box<Self>) -> hash::Output {
        hash::Output::new(self.0.digest())
    }
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
}

struct TlsHmac(HashAlg);

struct HmacKey(HashAlg, Hmac);

impl hmac::Hmac for TlsHmac {
    fn with_key(&self, key: &[u8]) -> Box<dyn hmac::Key> {
        Box::new(HmacKey(
            self.0,
            Hmac::new(self.0, key).expect("a hash of fixed length"),
        ))
    }
    fn hash_output_len(&self) -> usize {
        self.0.size()
    }
}

impl hmac::Key for HmacKey {
    fn sign_concat(&self, first: &[u8], middle: &[&[u8]], last: &[u8]) -> hmac::Tag {
        let mut mac = self.1.clone();
        mac.update(first);
        for part in middle {
            mac.update(part);
        }
        mac.update(last);
        hmac::Tag::new(&Zeroizing::new(mac.digest()))
    }
    fn tag_len(&self) -> usize {
        self.0.size()
    }
}

static SHA256: Hash = Hash(HashAlg::Sha256);
static SHA384: Hash = Hash(HashAlg::Sha384);
static HMAC256: TlsHmac = TlsHmac(HashAlg::Sha256);
static HMAC384: TlsHmac = TlsHmac(HashAlg::Sha384);

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

const TAG: usize = 16;

/// An AEAD as TLS uses it.
trait Aead: AeadInOut<NonceSize = U12, TagSize = U16> + KeyInit + Send + Sync + 'static {
    const KEY_LEN: usize;
    /// In TLS 1.2 a part of the nonce of AES-GCM is sent along.
    const EXPLICIT: usize;
    fn secrets(key: AeadKey, iv: Iv) -> ConnectionTrafficSecrets;
}

impl Aead for aes_gcm::Aes128Gcm {
    const KEY_LEN: usize = 16;
    const EXPLICIT: usize = 8;
    fn secrets(key: AeadKey, iv: Iv) -> ConnectionTrafficSecrets {
        ConnectionTrafficSecrets::Aes128Gcm { key, iv }
    }
}

impl Aead for aes_gcm::Aes256Gcm {
    const KEY_LEN: usize = 32;
    const EXPLICIT: usize = 8;
    fn secrets(key: AeadKey, iv: Iv) -> ConnectionTrafficSecrets {
        ConnectionTrafficSecrets::Aes256Gcm { key, iv }
    }
}

impl Aead for chacha20poly1305::ChaCha20Poly1305 {
    const KEY_LEN: usize = 32;
    const EXPLICIT: usize = 0;
    fn secrets(key: AeadKey, iv: Iv) -> ConnectionTrafficSecrets {
        ConnectionTrafficSecrets::Chacha20Poly1305 { key, iv }
    }
}

struct Records<A>(std::marker::PhantomData<fn() -> A>);

/// One direction of a connection.
struct Direction<A> {
    aead: A,
    iv: Iv,
}

impl<A: Aead> Direction<A> {
    fn new(key: &AeadKey, iv: Iv) -> Self {
        Direction {
            aead: A::new_from_slice(key.as_ref()).expect("rustls asks for the length"),
            iv,
        }
    }

    fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> Result<[u8; TAG], Error> {
        let tag = self
            .aead
            .encrypt_inout_detached(nonce.into(), aad, data.into());
        tag.map(Into::into).map_err(|_| Error::EncryptError)
    }

    fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> Result<usize, Error> {
        let length = data.len().checked_sub(TAG).ok_or(Error::DecryptError)?;
        let (text, tag) = data.split_at_mut(length);
        let tag: [u8; TAG] = (&*tag).try_into().map_err(|_| Error::DecryptError)?;
        self.aead
            .decrypt_inout_detached(nonce.into(), aad, text.into(), &tag.into())
            .map_err(|_| Error::DecryptError)?;
        Ok(length)
    }
}

struct Tls13<A>(Direction<A>);

impl<A: Aead> MessageEncrypter for Tls13<A> {
    fn encrypt(
        &mut self,
        msg: OutboundPlainMessage<'_>,
        seq: u64,
    ) -> Result<OutboundOpaqueMessage, Error> {
        let total = self.encrypted_payload_len(msg.payload.len());
        let mut payload = PrefixedPayload::with_capacity(total);
        payload.extend_from_chunks(&msg.payload);
        payload.extend_from_slice(&msg.typ.to_array());
        let nonce = Nonce::new(&self.0.iv, seq).0;
        let tag = self
            .0
            .seal(&nonce, &make_tls13_aad(total), payload.as_mut())?;
        payload.extend_from_slice(&tag);
        let (typ, version) = (ContentType::ApplicationData, ProtocolVersion::TLSv1_2);
        Ok(OutboundOpaqueMessage::new(typ, version, payload))
    }
    fn encrypted_payload_len(&self, length: usize) -> usize {
        length + 1 + TAG
    }
}

impl<A: Aead> MessageDecrypter for Tls13<A> {
    fn decrypt<'a>(
        &mut self,
        mut msg: InboundOpaqueMessage<'a>,
        seq: u64,
    ) -> Result<InboundPlainMessage<'a>, Error> {
        let payload = &mut msg.payload;
        let nonce = Nonce::new(&self.0.iv, seq).0;
        let length = self
            .0
            .open(&nonce, &make_tls13_aad(payload.len()), payload)?;
        payload.truncate(length);
        msg.into_tls13_unpadded_message()
    }
}

impl<A: Aead> Tls13AeadAlgorithm for Records<A> {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        Box::new(Tls13(Direction::<A>::new(&key, iv)))
    }
    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        Box::new(Tls13(Direction::<A>::new(&key, iv)))
    }
    fn key_len(&self) -> usize {
        A::KEY_LEN
    }
    fn extract_keys(
        &self,
        key: AeadKey,
        iv: Iv,
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Ok(A::secrets(key, iv))
    }
}

struct Tls12<A>(Direction<A>);

impl<A: Aead> MessageEncrypter for Tls12<A> {
    fn encrypt(
        &mut self,
        msg: OutboundPlainMessage<'_>,
        seq: u64,
    ) -> Result<OutboundOpaqueMessage, Error> {
        let mut payload =
            PrefixedPayload::with_capacity(self.encrypted_payload_len(msg.payload.len()));
        let nonce = Nonce::new(&self.0.iv, seq).0;
        payload.extend_from_slice(&nonce[12 - A::EXPLICIT..]);
        payload.extend_from_chunks(&msg.payload);
        let aad = make_tls12_aad(seq, msg.typ, msg.version, msg.payload.len());
        let tag = self
            .0
            .seal(&nonce, &aad, &mut payload.as_mut()[A::EXPLICIT..])?;
        payload.extend_from_slice(&tag);
        Ok(OutboundOpaqueMessage::new(msg.typ, msg.version, payload))
    }
    fn encrypted_payload_len(&self, length: usize) -> usize {
        A::EXPLICIT + length + TAG
    }
}

impl<A: Aead> MessageDecrypter for Tls12<A> {
    fn decrypt<'a>(
        &mut self,
        mut msg: InboundOpaqueMessage<'a>,
        seq: u64,
    ) -> Result<InboundPlainMessage<'a>, Error> {
        let (typ, version) = (msg.typ, msg.version);
        let payload = &mut msg.payload;
        let length = payload
            .len()
            .checked_sub(A::EXPLICIT + TAG)
            .ok_or(Error::DecryptError)?;
        let nonce = if A::EXPLICIT == 0 {
            Nonce::new(&self.0.iv, seq).0
        } else {
            let mut nonce = [0; 12];
            nonce[..4].copy_from_slice(&self.0.iv.as_ref()[..4]);
            nonce[4..].copy_from_slice(&payload[..8]);
            nonce
        };
        let aad = make_tls12_aad(seq, typ, version, length);
        self.0.open(&nonce, &aad, &mut payload[A::EXPLICIT..])?;
        payload.copy_within(A::EXPLICIT..A::EXPLICIT + length, 0);
        payload.truncate(length);
        Ok(msg.into_plain_message())
    }
}

fn tls12_iv(fixed: &[u8], explicit: &[u8]) -> Iv {
    let mut iv = [0; 12];
    iv[..fixed.len()].copy_from_slice(fixed);
    iv[fixed.len()..fixed.len() + explicit.len()].copy_from_slice(explicit);
    Iv::new(iv)
}

impl<A: Aead> Tls12AeadAlgorithm for Records<A> {
    fn encrypter(&self, key: AeadKey, iv: &[u8], extra: &[u8]) -> Box<dyn MessageEncrypter> {
        Box::new(Tls12(Direction::<A>::new(&key, tls12_iv(iv, extra))))
    }
    fn decrypter(&self, key: AeadKey, iv: &[u8]) -> Box<dyn MessageDecrypter> {
        Box::new(Tls12(Direction::<A>::new(&key, tls12_iv(iv, &[]))))
    }
    fn key_block_shape(&self) -> KeyBlockShape {
        KeyBlockShape {
            enc_key_len: A::KEY_LEN,
            fixed_iv_len: 12 - A::EXPLICIT,
            explicit_nonce_len: A::EXPLICIT,
        }
    }
    fn extract_keys(
        &self,
        key: AeadKey,
        iv: &[u8],
        explicit: &[u8],
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Ok(A::secrets(key, tls12_iv(iv, explicit)))
    }
}

static AES128: Records<aes_gcm::Aes128Gcm> = Records(std::marker::PhantomData);
static AES256: Records<aes_gcm::Aes256Gcm> = Records(std::marker::PhantomData);
static CHACHA: Records<chacha20poly1305::ChaCha20Poly1305> = Records(std::marker::PhantomData);

// ---------------------------------------------------------------------------
// Suites
// ---------------------------------------------------------------------------

const fn common(suite: CipherSuite, hash: &'static Hash, limit: u64) -> CipherSuiteCommon {
    CipherSuiteCommon {
        suite,
        hash_provider: hash,
        confidentiality_limit: limit,
    }
}

/// Records before AES-GCM needs a new key (RFC 8446, section 5.5).
const GCM_LIMIT: u64 = 1 << 24;

macro_rules! tls13 {
    ($name:ident, $suite:ident, $hash:ident, $hmac:ident, $aead:ident, $limit:expr) => {
        static $name: Tls13CipherSuite = Tls13CipherSuite {
            common: common(CipherSuite::$suite, &$hash, $limit),
            hkdf_provider: &HkdfUsingHmac(&$hmac),
            aead_alg: &$aead,
            quic: None,
        };
    };
}

tls13!(
    T13_AES256,
    TLS13_AES_256_GCM_SHA384,
    SHA384,
    HMAC384,
    AES256,
    GCM_LIMIT
);
tls13!(
    T13_CHACHA,
    TLS13_CHACHA20_POLY1305_SHA256,
    SHA256,
    HMAC256,
    CHACHA,
    u64::MAX
);
tls13!(
    T13_AES128,
    TLS13_AES_128_GCM_SHA256,
    SHA256,
    HMAC256,
    AES128,
    GCM_LIMIT
);

static ECDSA: &[SignatureScheme] = &[
    SignatureScheme::ECDSA_NISTP256_SHA256,
    SignatureScheme::ECDSA_NISTP384_SHA384,
    SignatureScheme::ECDSA_NISTP521_SHA512,
    SignatureScheme::ED25519,
    SignatureScheme::ED448,
];
static RSA: &[SignatureScheme] = &[
    SignatureScheme::RSA_PSS_SHA256,
    SignatureScheme::RSA_PSS_SHA384,
    SignatureScheme::RSA_PSS_SHA512,
    SignatureScheme::RSA_PKCS1_SHA256,
    SignatureScheme::RSA_PKCS1_SHA384,
    SignatureScheme::RSA_PKCS1_SHA512,
];

macro_rules! tls12 {
    ($name:ident, $suite:ident, $sign:ident, $hash:ident, $hmac:ident, $aead:ident, $limit:expr) => {
        static $name: Tls12CipherSuite = Tls12CipherSuite {
            common: common(CipherSuite::$suite, &$hash, $limit),
            kx: KeyExchangeAlgorithm::ECDHE,
            sign: $sign,
            prf_provider: &PrfUsingHmac(&$hmac),
            aead_alg: &$aead,
        };
    };
}

tls12!(
    T12_E128,
    TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
    ECDSA,
    SHA256,
    HMAC256,
    AES128,
    GCM_LIMIT
);
tls12!(
    T12_E256,
    TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
    ECDSA,
    SHA384,
    HMAC384,
    AES256,
    GCM_LIMIT
);
tls12!(
    T12_ECHA,
    TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
    ECDSA,
    SHA256,
    HMAC256,
    CHACHA,
    u64::MAX
);
tls12!(
    T12_R128,
    TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
    RSA,
    SHA256,
    HMAC256,
    AES128,
    GCM_LIMIT
);
tls12!(
    T12_R256,
    TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
    RSA,
    SHA384,
    HMAC384,
    AES256,
    GCM_LIMIT
);
tls12!(
    T12_RCHA,
    TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
    RSA,
    SHA256,
    HMAC256,
    CHACHA,
    u64::MAX
);

/// A suite with the names it goes by.
pub struct SuiteName {
    /// OpenSSL's, which `getCipher().name` has.
    pub name: &'static str,
    pub standard: &'static str,
    pub suite: SupportedCipherSuite,
}

impl fmt::Debug for SuiteName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

/// All suites, best first.
pub static SUITES: [SuiteName; 9] = {
    const fn t13(name: &'static str, suite: &'static Tls13CipherSuite) -> SuiteName {
        SuiteName {
            name,
            standard: name,
            suite: SupportedCipherSuite::Tls13(suite),
        }
    }
    const fn t12(
        name: &'static str,
        standard: &'static str,
        suite: &'static Tls12CipherSuite,
    ) -> SuiteName {
        SuiteName {
            name,
            standard,
            suite: SupportedCipherSuite::Tls12(suite),
        }
    }
    [
        t13("TLS_AES_256_GCM_SHA384", &T13_AES256),
        t13("TLS_CHACHA20_POLY1305_SHA256", &T13_CHACHA),
        t13("TLS_AES_128_GCM_SHA256", &T13_AES128),
        t12(
            "ECDHE-ECDSA-AES256-GCM-SHA384",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            &T12_E256,
        ),
        t12(
            "ECDHE-RSA-AES256-GCM-SHA384",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            &T12_R256,
        ),
        t12(
            "ECDHE-ECDSA-CHACHA20-POLY1305",
            "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
            &T12_ECHA,
        ),
        t12(
            "ECDHE-RSA-CHACHA20-POLY1305",
            "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
            &T12_RCHA,
        ),
        t12(
            "ECDHE-ECDSA-AES128-GCM-SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            &T12_E128,
        ),
        t12(
            "ECDHE-RSA-AES128-GCM-SHA256",
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            &T12_R128,
        ),
    ]
};

// ---------------------------------------------------------------------------
// Key exchange
// ---------------------------------------------------------------------------

/// A group by the names of `ecdhCurve`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    X25519,
    P256,
    P384,
    P521,
    /// ML-KEM-768 beside X25519, against those who record now and compute later.
    X25519MlKem768,
}

pub static GROUPS: [Group; 5] = [
    Group::X25519MlKem768,
    Group::X25519,
    Group::P256,
    Group::P384,
    Group::P521,
];

const MLKEM: pqc::Kind = pqc::Kind::MlKem768;

impl Group {
    pub fn from_name(name: &str) -> Option<&'static Self> {
        let group = match name.to_ascii_lowercase().as_str() {
            "x25519" => Group::X25519,
            "p-256" | "prime256v1" | "secp256r1" => Group::P256,
            "p-384" | "secp384r1" => Group::P384,
            "p-521" | "secp521r1" => Group::P521,
            "x25519mlkem768" => Group::X25519MlKem768,
            _ => return None,
        };
        GROUPS.iter().find(|g| **g == group)
    }

    /// `getEphemeralKeyInfo()`: type, name and bits.
    pub fn info(self) -> (&'static str, &'static str, u32) {
        match self {
            Group::X25519 => ("ECDH", "X25519", 253),
            Group::P256 => ("ECDH", "prime256v1", 256),
            Group::P384 => ("ECDH", "secp384r1", 384),
            Group::P521 => ("ECDH", "secp521r1", 521),
            Group::X25519MlKem768 => ("KEM", "X25519MLKEM768", 768),
        }
    }

    pub fn of(group: NamedGroup) -> Option<Self> {
        GROUPS
            .iter()
            .copied()
            .find(|g| SupportedKxGroup::name(g) == group)
    }

    fn curve(self) -> Option<Curve> {
        Some(match self {
            Group::P256 => Curve::P256,
            Group::P384 => Curve::P384,
            Group::P521 => Curve::P521,
            _ => return None,
        })
    }
}

fn failed(what: &str) -> Error {
    Error::General(format!("key exchange: {what}"))
}

fn bad_share() -> Error {
    PeerMisbehaved::InvalidKeyShare.into()
}

struct Exchange {
    group: Group,
    /// Of the curve, and for the hybrid one also of ML-KEM.
    secret: Zeroizing<Vec<u8>>,
    kem: Option<pqc::Private>,
    public: Vec<u8>,
}

impl SupportedKxGroup for Group {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let make = || {
            if let Some(curve) = self.curve() {
                let secret = curve.generate().ok()?;
                let public = curve.public_key(&secret)?.encode(PointFormat::Uncompressed);
                return Some((secret, None, public));
            }
            let secret = cfrg::Kind::X25519.generate().ok()?;
            let public = cfrg::Kind::X25519.public_key(&secret)?;
            if *self == Group::X25519 {
                return Some((secret, None, public));
            }
            let kem = MLKEM.generate().ok()?;
            let public = [MLKEM.public_key(&kem)?, public].concat();
            Some((secret, Some(kem), public))
        };
        let (secret, kem, public) = make().ok_or_else(|| failed("no key"))?;
        let secret = Zeroizing::new(secret);
        Ok(Box::new(Exchange {
            group: *self,
            secret,
            kem,
            public,
        }))
    }

    fn start_and_complete(&self, peer: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if *self != Group::X25519MlKem768 {
            let own = self.start()?;
            let public = own.pub_key().to_vec();
            let secret = own.complete(peer)?;
            return Ok(CompletedKeyExchange {
                group: self.name(),
                pub_key: public,
                secret,
            });
        }
        // The server encapsulates instead of making a key of its own.
        if peer.len() != MLKEM.public_len() + 32 {
            return Err(bad_share());
        }
        let (kem, curve) = peer.split_at(MLKEM.public_len());
        let (mut secret, mut public) = MLKEM.encapsulate(kem).ok_or_else(bad_share)?;
        let done = Group::X25519.start_and_complete(curve)?;
        secret.extend_from_slice(done.secret.secret_bytes());
        public.extend_from_slice(&done.pub_key);
        let secret = SharedSecret::from(secret);
        Ok(CompletedKeyExchange {
            group: self.name(),
            pub_key: public,
            secret,
        })
    }

    fn name(&self) -> NamedGroup {
        match self {
            Group::X25519 => NamedGroup::X25519,
            Group::P256 => NamedGroup::secp256r1,
            Group::P384 => NamedGroup::secp384r1,
            Group::P521 => NamedGroup::secp521r1,
            Group::X25519MlKem768 => NamedGroup::X25519MLKEM768,
        }
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        *self != Group::X25519MlKem768 || version == ProtocolVersion::TLSv1_3
    }
}

impl ActiveKeyExchange for Exchange {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        if let Some(curve) = self.group.curve() {
            // Only the uncompressed form is allowed.
            let point = Some(peer)
                .filter(|p| p.first() == Some(&4))
                .and_then(|p| curve.decode(p));
            let point = point.ok_or_else(bad_share)?;
            let secret = curve
                .diffie_hellman(&self.secret, &point)
                .ok_or_else(bad_share)?;
            return Ok(SharedSecret::from(secret));
        }
        let (kem, curve) = peer
            .split_at_checked(peer.len().wrapping_sub(32))
            .ok_or_else(bad_share)?;
        let mut secret = match &self.kem {
            Some(key) => MLKEM.decapsulate(key, kem).ok_or_else(bad_share)?,
            None if kem.is_empty() => Vec::new(),
            None => return Err(bad_share()),
        };
        let shared = cfrg::Kind::X25519.diffie_hellman(&self.secret, curve);
        secret.extend(shared.ok_or_else(bad_share)?);
        Ok(SharedSecret::from(secret))
    }
    fn pub_key(&self) -> &[u8] {
        &self.public
    }
    fn group(&self) -> NamedGroup {
        self.group.name()
    }
}

// ---------------------------------------------------------------------------
// Signatures
// ---------------------------------------------------------------------------

/// The hash of a scheme, and whether it is PSS.
fn scheme_parts(scheme: SignatureScheme) -> Option<(Option<HashAlg>, bool)> {
    Some(match scheme {
        SignatureScheme::RSA_PKCS1_SHA256 | SignatureScheme::ECDSA_NISTP256_SHA256 => {
            (Some(HashAlg::Sha256), false)
        }
        SignatureScheme::RSA_PKCS1_SHA384 | SignatureScheme::ECDSA_NISTP384_SHA384 => {
            (Some(HashAlg::Sha384), false)
        }
        SignatureScheme::RSA_PKCS1_SHA512 | SignatureScheme::ECDSA_NISTP521_SHA512 => {
            (Some(HashAlg::Sha512), false)
        }
        SignatureScheme::RSA_PSS_SHA256 | SignatureScheme::Unknown(0x0809) => {
            (Some(HashAlg::Sha256), true)
        }
        SignatureScheme::RSA_PSS_SHA384 | SignatureScheme::Unknown(0x080a) => {
            (Some(HashAlg::Sha384), true)
        }
        SignatureScheme::RSA_PSS_SHA512 | SignatureScheme::Unknown(0x080b) => {
            (Some(HashAlg::Sha512), true)
        }
        SignatureScheme::ED25519 | SignatureScheme::ED448 => (None, false),
        _ => return None,
    })
}

/// The schemes a key can sign with, best first.
pub fn schemes_of(key: &PublicKey) -> Vec<SignatureScheme> {
    use SignatureScheme as S;
    match key {
        PublicKey::Rsa(_, RsaUse::Any) => RSA.to_vec(),
        PublicKey::Rsa(_, RsaUse::Pss(limits)) => {
            let all = [
                (HashAlg::Sha256, S::Unknown(0x0809)),
                (HashAlg::Sha384, S::Unknown(0x080a)),
                (HashAlg::Sha512, S::Unknown(0x080b)),
            ];
            let fits = |alg| limits.is_none_or(|l| l.hash == alg && l.mgf == alg);
            all.into_iter()
                .filter(|(alg, _)| fits(*alg))
                .map(|(_, s)| s)
                .collect()
        }
        PublicKey::Ec { point, .. } => match point.curve {
            Curve::P256 => vec![S::ECDSA_NISTP256_SHA256],
            Curve::P384 => vec![S::ECDSA_NISTP384_SHA384],
            Curve::P521 => vec![S::ECDSA_NISTP521_SHA512],
            _ => Vec::new(),
        },
        PublicKey::Cfrg(cfrg::Kind::Ed25519, _) => vec![S::ED25519],
        PublicKey::Cfrg(cfrg::Kind::Ed448, _) => vec![S::ED448],
        _ => Vec::new(),
    }
}

/// All schemes for peers to sign with. Node's names for them are in
/// `context.rs`.
pub static SCHEMES: [SignatureScheme; 14] = [
    SignatureScheme::ECDSA_NISTP256_SHA256,
    SignatureScheme::ECDSA_NISTP384_SHA384,
    SignatureScheme::ECDSA_NISTP521_SHA512,
    SignatureScheme::ED25519,
    SignatureScheme::ED448,
    SignatureScheme::Unknown(0x0809),
    SignatureScheme::Unknown(0x080a),
    SignatureScheme::Unknown(0x080b),
    SignatureScheme::RSA_PSS_SHA256,
    SignatureScheme::RSA_PSS_SHA384,
    SignatureScheme::RSA_PSS_SHA512,
    SignatureScheme::RSA_PKCS1_SHA256,
    SignatureScheme::RSA_PKCS1_SHA384,
    SignatureScheme::RSA_PKCS1_SHA512,
];

fn sign_options(pss: bool) -> SignOptions<'static> {
    SignOptions {
        padding: pss.then_some(ops::RSA_PKCS1_PSS_PADDING),
        // As long as the digest.
        salt_length: pss.then_some(-1),
        ..SignOptions::default()
    }
}

/// Checks a signature of the handshake. In TLS 1.3 an ECDSA scheme names its
/// curve; before that any curve goes with any hash.
pub fn verify_scheme(
    key: &PublicKey,
    scheme: SignatureScheme,
    message: &[u8],
    signature: &[u8],
    tls13: bool,
) -> bool {
    let kind_fits = match (key, scheme) {
        (PublicKey::Ec { .. }, s) if !tls13 => ECDSA[..3].contains(&s),
        (_, s) => schemes_of(key).contains(&s) && !(tls13 && RSA[3..].contains(&s)),
    };
    let Some((alg, pss)) = scheme_parts(scheme).filter(|_| kind_fits) else {
        return false;
    };
    ops::verify(key, alg, message, signature, &sign_options(pss)).unwrap_or(false)
}

/// A private key that signs handshakes.
#[derive(Clone)]
pub struct HandshakeKey {
    pub key: Arc<PrivateKey>,
    /// The `sigalgs` option; empty for any.
    pub allowed: Vec<SignatureScheme>,
}

impl fmt::Debug for HandshakeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.key.fmt(f)
    }
}

#[derive(Debug)]
struct HandshakeSigner(HandshakeKey, SignatureScheme);

impl SigningKey for HandshakeKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        schemes_of(&self.key.public)
            .into_iter()
            .filter(|s| self.allowed.is_empty() || self.allowed.contains(s))
            .find(|s| offered.contains(s))
            .map(|s| Box::new(HandshakeSigner(self.clone(), s)) as Box<dyn Signer>)
    }
    fn algorithm(&self) -> SignatureAlgorithm {
        match &self.key.public {
            PublicKey::Ec { .. } => SignatureAlgorithm::ECDSA,
            PublicKey::Cfrg(cfrg::Kind::Ed25519, _) => SignatureAlgorithm::ED25519,
            PublicKey::Cfrg(..) => SignatureAlgorithm::ED448,
            _ => SignatureAlgorithm::RSA,
        }
    }
}

impl Signer for HandshakeSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let (alg, pss) = scheme_parts(self.1).ok_or_else(|| failed("no such scheme"))?;
        ops::sign(&self.0.key, alg, message, &sign_options(pss))
            .map_err(|e| Error::General(e.message))
    }
    fn scheme(&self) -> SignatureScheme {
        self.1
    }
}

// ---------------------------------------------------------------------------
// For webpki
// ---------------------------------------------------------------------------

/// A signature algorithm of certificates with one kind of key.
#[derive(Debug)]
struct CertAlgorithm {
    key: AlgorithmIdentifier,
    signature: AlgorithmIdentifier,
}

impl SignatureVerificationAlgorithm for CertAlgorithm {
    fn verify_signature(
        &self,
        key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        use crate::asn1::write::{bits, sequence};
        // The identifiers come without their outer header.
        let spki = sequence(&[&sequence(&[self.key.as_ref()]), &bits(key)]);
        let key = crate::keys::format::read_spki(&spki).map_err(|_| InvalidSignature)?;
        let algorithm = sequence(&[self.signature.as_ref()]);
        if crate::x509::verify_signature(&algorithm, &key, message, signature) {
            Ok(())
        } else {
            Err(InvalidSignature)
        }
    }
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        self.key
    }
    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        self.signature
    }
}

macro_rules! cert_algorithms {
    ($($key:ident $signature:ident,)*) => {
        /// What certificates of the public web are signed with.
        pub static CERT_ALGORITHMS: &[&dyn SignatureVerificationAlgorithm] = &[
            $(&CertAlgorithm { key: alg_id::$key, signature: alg_id::$signature },)*
        ];
    };
}

cert_algorithms! {
    ECDSA_P256 ECDSA_SHA256,
    ECDSA_P256 ECDSA_SHA384,
    ECDSA_P256 ECDSA_SHA512,
    ECDSA_P384 ECDSA_SHA256,
    ECDSA_P384 ECDSA_SHA384,
    ECDSA_P384 ECDSA_SHA512,
    ECDSA_P521 ECDSA_SHA256,
    ECDSA_P521 ECDSA_SHA384,
    ECDSA_P521 ECDSA_SHA512,
    ED25519 ED25519,
    RSA_ENCRYPTION RSA_PKCS1_SHA256,
    RSA_ENCRYPTION RSA_PKCS1_SHA384,
    RSA_ENCRYPTION RSA_PKCS1_SHA512,
    RSA_ENCRYPTION RSA_PSS_SHA256,
    RSA_ENCRYPTION RSA_PSS_SHA384,
    RSA_ENCRYPTION RSA_PSS_SHA512,
}

// ---------------------------------------------------------------------------
// The provider
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Random;

impl SecureRandom for Random {
    fn fill(&self, out: &mut [u8]) -> Result<(), GetRandomFailed> {
        random::fill(out).map_err(|_| GetRandomFailed)
    }
}

#[derive(Debug)]
struct NoKeys;

impl KeyProvider for NoKeys {
    fn load_private_key(&self, _: PrivateKeyDer<'static>) -> Result<Arc<dyn SigningKey>, Error> {
        Err(Error::General("keys are loaded by SecureContext".into()))
    }
}

/// A provider with these suites and groups.
pub fn provider(
    cipher_suites: Vec<SupportedCipherSuite>,
    groups: &[&'static Group],
) -> CryptoProvider {
    CryptoProvider {
        cipher_suites,
        kx_groups: groups
            .iter()
            .map(|g| *g as &'static dyn SupportedKxGroup)
            .collect(),
        // The verifiers of this crate do not ask rustls.
        signature_verification_algorithms: WebPkiSupportedAlgorithms {
            all: &[],
            mapping: &[],
        },
        secure_random: &Random,
        key_provider: &NoKeys,
    }
}
