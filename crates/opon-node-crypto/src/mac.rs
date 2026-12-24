//! `crypto.createHmac()` and `crypto.createMac()`.

use digest::KeyInit;
use hmac::SimpleHmac;
use siphasher::sip::SipHasher24;
use siphasher::sip128::{Hasher128 as _, SipHasher24 as SipHasher24Wide};
use std::hash::Hasher as _;

use crate::block::{BlockAlg, keyed};
use crate::cipher::{CipherInfo, Mode};
use crate::error::{CryptoError, ErrorClass, Result, ossl};
use crate::ghash::Gmac;
use crate::hash::HashAlg;
use crate::sponge::Kmac;
use crate::{with_block, with_digest};

/// A MAC in progress, whatever its type.
trait State: Send + Sync {
    fn update(&mut self, data: &[u8]);
    fn finish(self: Box<Self>) -> Vec<u8>;
    fn duplicate(&self) -> Box<dyn State>;
}

#[derive(Clone)]
struct Plain<M>(M);

impl<M: digest::Mac + Clone + Send + Sync + 'static> State for Plain<M> {
    fn update(&mut self, data: &[u8]) {
        digest::Mac::update(&mut self.0, data);
    }
    fn finish(self: Box<Self>) -> Vec<u8> {
        self.0.finalize().into_bytes().to_vec()
    }
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(self.clone())
    }
}

/// HMAC with any hash of fixed length.
pub struct Hmac(Option<Box<dyn State>>);

impl Hmac {
    /// `None` for a hash of variable length, which HMAC cannot use.
    pub fn new(alg: HashAlg, key: &[u8]) -> Option<Self> {
        with_digest!(alg, D => {
            let mac = <SimpleHmac<D> as KeyInit>::new_from_slice(key).ok()?;
            Some(Hmac(Some(Box::new(Plain(mac)))))
        }, xof => None)
    }

    /// Returns false once the result is taken.
    pub fn update(&mut self, data: &[u8]) -> bool {
        self.0.as_mut().map(|state| state.update(data)).is_some()
    }

    /// The result, once; empty after that, as in Node.
    pub fn digest(&mut self) -> Vec<u8> {
        self.0.take().map(State::finish).unwrap_or_default()
    }

    /// The MAC of the parts of a message.
    pub fn compute(alg: HashAlg, key: &[u8], parts: &[&[u8]]) -> Option<Vec<u8>> {
        let mut mac = Self::new(alg, key)?;
        for part in parts {
            mac.update(part);
        }
        Some(mac.digest())
    }
}

impl Clone for Hmac {
    fn clone(&self) -> Self {
        Hmac(self.0.as_ref().map(|state| state.duplicate()))
    }
}

/// `crypto.getMacs()`.
pub const MAC_NAMES: &[&str] = &[
    "blake2bmac",
    "blake2smac",
    "cmac",
    "gmac",
    "hmac",
    "kmac-128",
    "kmac-256",
    "kmac128",
    "kmac256",
    "poly1305",
    "siphash",
];

#[derive(Clone, Copy, Debug, Default)]
pub struct MacOptions<'a> {
    pub digest: Option<&'a str>,
    pub cipher: Option<&'a str>,
    pub iv: Option<&'a [u8]>,
    pub customization: Option<&'a [u8]>,
    pub salt: Option<&'a [u8]>,
    pub output_length: Option<usize>,
}

struct KmacState(Kmac, usize);

impl State for KmacState {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    fn finish(mut self: Box<Self>) -> Vec<u8> {
        let bits = self.1 * 8;
        self.0.finish(bits)
    }
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(KmacState(self.0.clone(), self.1))
    }
}

#[derive(Clone)]
struct Sip64(SipHasher24);

impl State for Sip64 {
    fn update(&mut self, data: &[u8]) {
        self.0.write(data);
    }
    fn finish(self: Box<Self>) -> Vec<u8> {
        self.0.finish().to_le_bytes().to_vec()
    }
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Sip128(SipHasher24Wide);

impl State for Sip128 {
    fn update(&mut self, data: &[u8]) {
        self.0.write(data);
    }
    fn finish(self: Box<Self>) -> Vec<u8> {
        self.0.finish128().as_bytes().to_vec()
    }
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(self.clone())
    }
}

/// A MAC with methods of its own instead of RustCrypto's traits.
struct Own<M>(M);

macro_rules! simple_state {
    ($t:ty, $finish:expr) => {
        impl State for Own<$t> {
            fn update(&mut self, data: &[u8]) {
                self.0.update(data);
            }
            fn finish(self: Box<Self>) -> Vec<u8> {
                let finish: fn($t) -> Vec<u8> = $finish;
                finish(self.0)
            }
            fn duplicate(&self) -> Box<dyn State> {
                Box::new(Own(self.0.clone()))
            }
        }
    };
}

/// Poly1305 over data that comes in pieces.
#[derive(Clone)]
pub struct Poly1305 {
    state: poly1305::Poly1305,
    held: Vec<u8>,
}

impl Poly1305 {
    pub fn new(key: &[u8; 32]) -> Self {
        Poly1305 {
            state: KeyInit::new(key.into()),
            held: Vec::with_capacity(16),
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        use poly1305::universal_hash::UniversalHash as _;
        if !self.held.is_empty() {
            let n = data.len().min(16 - self.held.len());
            self.held.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.held.len() < 16 {
                return;
            }
            self.state
                .update(poly1305::Block::slice_as_chunks(&self.held).0);
            self.held.clear();
        }
        let (blocks, rest) = poly1305::Block::slice_as_chunks(data);
        self.state.update(blocks);
        self.held.extend_from_slice(rest);
    }

    /// Fills up the current block with zeros, as the AEAD does.
    pub fn pad(&mut self) {
        if !self.held.is_empty() {
            self.update(&[0; 16][self.held.len()..]);
        }
    }

    pub fn finish(self) -> [u8; 16] {
        self.state.compute_unpadded(&self.held).into()
    }
}

simple_state!(Poly1305, |m| m.finish().to_vec());
simple_state!(Gmac, |m| m.finish().to_vec());
simple_state!(blake2b_simd::State, |m| m.finalize().as_bytes().to_vec());
simple_state!(blake2s_simd::State, |m| m.finalize().as_bytes().to_vec());

/// What `binding.Mac` holds.
pub struct Mac(Option<Box<dyn State>>);

fn argument(message: String) -> CryptoError {
    CryptoError::node(ErrorClass::TypeError, "ERR_INVALID_ARG_VALUE", message)
}

fn required(option: &str, mac: &str, verb: &str) -> CryptoError {
    argument(format!("The property 'options.{option}' {verb} for {mac}"))
}

fn cipher(options: &MacOptions<'_>, mac: &str) -> Result<&'static CipherInfo> {
    match options.cipher {
        None => Err(required("cipher", mac, "is required")),
        Some(name) => CipherInfo::from_name(name).ok_or_else(|| ossl::EVP_UNSUPPORTED.into()),
    }
}

impl Mac {
    pub fn new(name: &str, key: &[u8], options: &MacOptions<'_>) -> Result<Self> {
        let lower = name.to_ascii_lowercase();
        // Which options a MAC takes.
        let takes: &[&str] = match lower.as_str() {
            "hmac" => &["digest"],
            "cmac" => &["cipher"],
            "gmac" => &["cipher", "iv"],
            "kmac128" | "kmac-128" | "kmac256" | "kmac-256" => &["customization", "outputLength"],
            "poly1305" => &[],
            "siphash" => &["outputLength"],
            "blake2bmac" | "blake2smac" => &["customization", "salt", "outputLength"],
            _ => {
                return Err(CryptoError::node(
                    ErrorClass::TypeError,
                    "ERR_CRYPTO_INVALID_MAC",
                    format!("Invalid MAC: {name}"),
                ));
            }
        };
        for (option, given) in [
            ("digest", options.digest.is_some()),
            ("cipher", options.cipher.is_some()),
            ("iv", options.iv.is_some()),
            ("customization", options.customization.is_some()),
            ("salt", options.salt.is_some()),
            ("outputLength", options.output_length.is_some()),
        ] {
            if given && !takes.contains(&option) {
                return Err(argument(format!(
                    "The property 'options.{option}' is not supported by MAC {name}"
                )));
            }
        }
        let failed = || CryptoError::failed("Failed to initialize MAC");
        let custom = options.customization.unwrap_or_default();
        let salt = options.salt.unwrap_or_default();
        let state: Box<dyn State> = match lower.as_str() {
            "hmac" => {
                let digest = options
                    .digest
                    .ok_or_else(|| required("digest", "HMAC", "is required"))?;
                let alg = HashAlg::from_name(digest)
                    .ok_or_else(|| CryptoError::from(ossl::EVP_UNSUPPORTED))?;
                return Ok(Mac(Hmac::new(alg, key).ok_or_else(failed)?.0));
            }
            "cmac" => {
                let info = cipher(options, "CMAC")?;
                let alg = match (info.mode, info.block) {
                    (Mode::Cbc, Some(alg)) => alg,
                    _ => return Err(ossl::PROV_MODE.into()),
                };
                if key.len() != alg.key_len() {
                    return Err(ossl::EVP_KEY_LENGTH.into());
                }
                cmac_state(alg, key)
            }
            "gmac" => {
                let info = cipher(options, "GMAC")?;
                let iv = options.iv.filter(|iv| !iv.is_empty());
                let iv = iv.ok_or_else(|| required("iv", "GMAC", "must be non-empty"))?;
                let alg = match (info.mode, info.block) {
                    (Mode::Gcm, Some(alg)) => alg,
                    _ => return Err(ossl::PROV_MODE.into()),
                };
                if key.len() != alg.key_len() {
                    return Err(ossl::PROV_KEY_LENGTH.into());
                }
                Box::new(Own(Gmac::new(alg, key, iv)))
            }
            "poly1305" => {
                let key = key
                    .try_into()
                    .map_err(|_| CryptoError::from(ossl::PROV_KEY_LENGTH))?;
                Box::new(Own(Poly1305::new(key)))
            }
            "siphash" => {
                let key: &[u8; 16] = key.try_into().map_err(|_| failed())?;
                match options.output_length {
                    Some(0) => {
                        return Err(argument(format!(
                            "The property 'options.outputLength' was not honored by MAC {name}"
                        )));
                    }
                    None | Some(16) => Box::new(Sip128(SipHasher24Wide::new_with_key(key))),
                    Some(8) => Box::new(Sip64(SipHasher24::new_with_key(key))),
                    Some(_) => return Err(failed()),
                }
            }
            "blake2bmac" | "blake2smac" => {
                let b = lower == "blake2bmac";
                let (max, extra) = if b { (64, 16) } else { (32, 8) };
                let length = options.output_length.unwrap_or(max);
                if !(1..=max).contains(&length) {
                    return Err(ossl::PROV_NOT_XOF.into());
                }
                if !(1..=max).contains(&key.len()) {
                    return Err(ossl::PROV_KEY_LENGTH.into());
                }
                if salt.len() > extra {
                    return Err(ossl::PROV_SALT_LENGTH.into());
                }
                if custom.len() > extra {
                    return Err(ossl::PROV_CUSTOM_LENGTH.into());
                }
                let pad = |s: &[u8]| {
                    let mut out = [0u8; 16];
                    out[..s.len()].copy_from_slice(s);
                    out
                };
                let (salt, custom) = (pad(salt), pad(custom));
                if b {
                    let mut p = blake2b_simd::Params::new();
                    p.hash_length(length).key(key).salt(&salt).personal(&custom);
                    Box::new(Own(p.to_state()))
                } else {
                    let mut p = blake2s_simd::Params::new();
                    p.hash_length(length)
                        .key(key)
                        .salt(&salt[..8])
                        .personal(&custom[..8]);
                    Box::new(Own(p.to_state()))
                }
            }
            _ => {
                let security = if lower.ends_with("128") { 128 } else { 256 };
                if !(4..=512).contains(&key.len()) {
                    return Err(ossl::PROV_KEY_LENGTH.into());
                }
                let length = options.output_length.unwrap_or(security / 4);
                Box::new(KmacState(Kmac::new(security, key, custom), length))
            }
        };
        Ok(Mac(Some(state)))
    }

    /// Returns false once the result is taken.
    pub fn update(&mut self, data: &[u8]) -> bool {
        self.0.as_mut().map(|state| state.update(data)).is_some()
    }

    /// The result, once.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        self.0.take().map(State::finish)
    }
}

fn cmac_state(alg: BlockAlg, key: &[u8]) -> Box<dyn State> {
    use digest::common::InnerInit as _;
    with_block!(alg,
        C => Box::new(Plain(cmac::Cmac::<C>::inner_init(keyed::<C>(key)))),
        D => Box::new(Plain(cmac::Cmac::<D>::inner_init(keyed::<D>(key)))))
}

/// WebCrypto's KMAC, whose lengths count bits.
pub fn kmac(security: usize, key: &[u8], custom: &[u8], data: &[u8], bits: usize) -> Vec<u8> {
    let mut mac = Kmac::new(security, key, custom);
    mac.update(data);
    let mut out = mac.finish(bits);
    if let Some(last) = out.last_mut().filter(|_| !bits.is_multiple_of(8)) {
        *last &= !(0xff >> (bits % 8));
    }
    out
}
