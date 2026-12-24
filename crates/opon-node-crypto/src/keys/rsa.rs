//! RSA. The number theory, with blinding and a check of every private result, is
//! that of the `rsa` crate, and so is PKCS #1 v1.5 decryption, which answers bad
//! padding with made-up plaintext as OpenSSL does. PSS and OAEP are encoded here,
//! because Node lets both of their hashes be chosen at run time.

use std::sync::OnceLock;

use crypto_bigint::BoxedUint;
use rsa::hazmat::{rsa_decrypt_and_check, rsa_encrypt};
use rsa::traits::{PrivateKeyParts as _, PublicKeyParts as _};
use subtle::{Choice, ConditionallySelectable as _, ConstantTimeEq as _};
use zeroize::{Zeroize as _, Zeroizing};

use crate::asn1::{trim, write};
use crate::error::{CryptoError, Lib, Ossl, Result};
use crate::hash::HashAlg;
use crate::random::{self, SystemRng};

/// The largest modulus OpenSSL takes, and from where on it wants small public
/// exponents, so that nobody can be kept busy with a made-up key.
const MAX_BITS: usize = 16_384;
const SMALL_BITS: usize = 3_072;

const DATA_TOO_LARGE: Ossl = Ossl::new(Lib::Rsa, 110, "data too large for key size");
const DATA_TOO_SMALL: Ossl = Ossl::new(Lib::Rsa, 122, "data too small for key size");
const TOO_LARGE_FOR_MODULUS: Ossl = Ossl::new(Lib::Rsa, 132, "data too large for modulus");
const GREATER_THAN_MODULUS: Ossl = Ossl::new(Lib::Rsa, 108, "data greater than mod len");
const FAILED_TO_DECRYPT: Ossl = Ossl::new(Lib::Provider, 162, "failed to decrypt");
const EMPTY: Ossl = Ossl::new(Lib::Rsa, 111, "data too small");
const OAEP_ERROR: Ossl = Ossl::new(Lib::Rsa, 121, "oaep decoding error");
const DIGEST_TOO_BIG: Ossl = Ossl::new(Lib::Rsa, 112, "digest too big for rsa key");
const INVALID_PADDING: Ossl = Ossl::new(Lib::Rsa, 138, "invalid padding");
const INTERNAL: Ossl = Ossl::new(Lib::Rsa, 0xC0103, "internal error");

/// Numbers are kept as big-endian bytes without leading zeros, whether or not
/// they make sense: any key can be exported again, but only sound ones used.
#[derive(Debug, Default)]
pub struct RsaPublic {
    pub n: Vec<u8>,
    pub e: Vec<u8>,
    key: OnceLock<Option<rsa::PublicKey>>,
}

impl Clone for RsaPublic {
    fn clone(&self) -> Self {
        Self::new(&self.n, &self.e)
    }
}

impl PartialEq for RsaPublic {
    fn eq(&self, other: &Self) -> bool {
        self.n == other.n && self.e == other.e
    }
}

/// Bits of a number.
pub fn bit_len(n: &[u8]) -> usize {
    let n = trim(n);
    n.first()
        .map_or(0, |b| n.len() * 8 - b.leading_zeros() as usize)
}

impl RsaPublic {
    pub fn new(n: &[u8], e: &[u8]) -> Self {
        RsaPublic {
            n: trim(n).to_vec(),
            e: trim(e).to_vec(),
            key: OnceLock::new(),
        }
    }

    pub fn bits(&self) -> usize {
        bit_len(&self.n)
    }

    /// Bytes of the modulus.
    pub fn size(&self) -> usize {
        self.n.len()
    }

    fn key(&self) -> Result<&rsa::PublicKey> {
        let key = self.key.get_or_init(|| {
            let odd = |n: &[u8]| n.last().is_some_and(|b| b & 1 != 0);
            let sound = odd(&self.n)
                && odd(&self.e)
                && (16..=MAX_BITS).contains(&self.bits())
                && bit_len(&self.e) >= 2
                && bit_len(&self.e)
                    <= if self.bits() > SMALL_BITS {
                        64
                    } else {
                        self.bits()
                    };
            sound.then(|| {
                let n = BoxedUint::from_be_slice_vartime(&self.n);
                rsa::PublicKey::new_unchecked(n, BoxedUint::from_be_slice_vartime(&self.e))
            })
        });
        key.as_ref().ok_or_else(|| INTERNAL.into())
    }

    /// The public operation. `data` has the length of the modulus.
    fn raw(&self, data: &[u8]) -> Result<Vec<u8>> {
        let key = self.key()?;
        let m = BoxedUint::from_be_slice(data, key.n_bits_precision())
            .map_err(|_| CryptoError::from(TOO_LARGE_FOR_MODULUS))?;
        if m >= *key.n().as_ref() {
            return Err(TOO_LARGE_FOR_MODULUS.into());
        }
        let c = rsa_encrypt(key, &m).map_err(|_| CryptoError::from(INTERNAL))?;
        Ok(fit(&c, self.size()))
    }
}

/// The lowest `size` bytes of a number that has no more.
fn fit(n: &BoxedUint, size: usize) -> Vec<u8> {
    let mut bytes = n.to_be_bytes().to_vec();
    let out = bytes[bytes.len() - size..].to_vec();
    bytes.zeroize();
    out
}

pub struct RsaPrivate {
    pub public: RsaPublic,
    pub d: Zeroizing<Vec<u8>>,
    pub p: Zeroizing<Vec<u8>>,
    pub q: Zeroizing<Vec<u8>>,
    pub dp: Zeroizing<Vec<u8>>,
    pub dq: Zeroizing<Vec<u8>>,
    pub qi: Zeroizing<Vec<u8>>,
    /// Of every further prime: itself, d modulo one less, and its coefficient.
    pub others: Vec<[Zeroizing<Vec<u8>>; 3]>,
    key: OnceLock<Option<rsa::PrivateKey>>,
}

impl RsaPrivate {
    /// `parts` are d, p, q, d mod p-1, d mod q-1 and the inverse of q mod p.
    pub fn new(public: RsaPublic, parts: [&[u8]; 6]) -> Self {
        let [d, p, q, dp, dq, qi] = parts.map(|n| Zeroizing::new(trim(n).to_vec()));
        RsaPrivate {
            public,
            d,
            p,
            q,
            dp,
            dq,
            qi,
            others: Vec::new(),
            key: OnceLock::new(),
        }
    }

    fn key(&self) -> Result<&rsa::PrivateKey> {
        let key = self.key.get_or_init(|| {
            self.public.key().ok()?;
            let [n, e, d, p, q] = [&self.public.n, &self.public.e, &self.d, &self.p, &self.q]
                .map(|n| BoxedUint::from_be_slice_vartime(n));
            let mut primes = vec![p, q];
            primes.extend(
                self.others
                    .iter()
                    .map(|o| BoxedUint::from_be_slice_vartime(&o[0])),
            );
            rsa::PrivateKey::from_components_with_large_exponent(n, e, d, primes).ok()
        });
        key.as_ref().ok_or_else(|| INTERNAL.into())
    }

    /// Whether the numbers belong together.
    pub fn is_sound(&self) -> bool {
        self.key().is_ok()
    }

    /// The private operation. `data` has the length of the modulus.
    fn raw(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let key = self.key()?;
        let c = BoxedUint::from_be_slice(data, key.n_bits_precision())
            .map_err(|_| CryptoError::from(TOO_LARGE_FOR_MODULUS))?;
        if c >= *key.n().as_ref() {
            return Err(TOO_LARGE_FOR_MODULUS.into());
        }
        let mut m = rsa_decrypt_and_check(key, Some(&mut SystemRng), &c)
            .map_err(|_| CryptoError::from(INTERNAL))?;
        let out = Zeroizing::new(fit(&m, self.public.size()));
        m.zeroize();
        Ok(out)
    }

    /// Makes a key. `exponent` is odd and at least 3, `bits` at least 512.
    pub fn generate(bits: usize, exponent: u64) -> Result<Self> {
        let failed = || CryptoError::plain("Key generation job failed");
        let e = BoxedUint::from(exponent);
        let mut key = rsa::PrivateKey::new_with_exp_unchecked(&mut SystemRng, bits, e)
            .map_err(|_| failed())?;
        // OpenSSL has the larger prime first.
        key.precompute().map_err(|_| failed())?;
        let [mut p, mut q] = [0, 1].map(|i| key.primes()[i].as_ref().clone());
        if p < q {
            std::mem::swap(&mut p, &mut q);
        }
        Self::from_primes(&key, &p, &q).ok_or_else(failed)
    }

    fn from_primes(key: &rsa::PrivateKey, p: &BoxedUint, q: &BoxedUint) -> Option<Self> {
        let one = BoxedUint::one_with_precision(p.bits_precision());
        let reduce = |m: &BoxedUint| {
            let m = Option::from(crypto_bigint::NonZero::new(m.wrapping_sub(&one)))?;
            Some(key.d().rem(&m))
        };
        let odd =
            Option::<crypto_bigint::Odd<BoxedUint>>::from(crypto_bigint::Odd::new(p.clone()))?;
        let precision = p.bits_precision().max(q.bits_precision());
        let q = &BoxedUint::from_be_slice(&q.to_be_bytes(), precision).ok()?;
        let q_mod_p = q.rem(odd.as_nz_ref());
        let qi: BoxedUint = Option::from(q_mod_p.invert_odd_mod(&odd))?;
        let (dp, dq) = (reduce(p)?, reduce(q)?);
        let bytes = |n: &BoxedUint| Zeroizing::new(n.to_be_bytes().to_vec());
        let public = RsaPublic::new(&key.n_bytes(), &key.e_bytes());
        let [d, p, q, dp, dq, qi] = [key.d(), p, q, &dp, &dq, &qi].map(bytes);
        Some(Self::new(public, [&d, &p, &q, &dp, &dq, &qi]))
    }
}

impl std::fmt::Debug for RsaPrivate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RsaPrivate({} bits)", self.public.bits())
    }
}

// ---------------------------------------------------------------------------
// Encryption
// ---------------------------------------------------------------------------

/// XORs `out` with MGF1 of `seed`.
fn mgf1(alg: HashAlg, seed: &[u8], out: &mut [u8]) {
    for (i, chunk) in out.chunks_mut(alg.size()).enumerate() {
        let mask = alg.hash(&[seed, &(i as u32).to_be_bytes()]);
        crate::ghash::xor(chunk, &mask);
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Encryption<'a> {
    Pkcs1,
    Oaep {
        hash: HashAlg,
        mgf: HashAlg,
        label: &'a [u8],
    },
    /// The data as it is, which must fill the modulus.
    None,
}

pub fn encrypt(key: &RsaPublic, padding: Encryption<'_>, data: &[u8]) -> Result<Vec<u8>> {
    let k = key.size();
    let block = match padding {
        Encryption::None if data.len() > k => return Err(DATA_TOO_LARGE.into()),
        Encryption::None if data.len() < k => return Err(DATA_TOO_SMALL.into()),
        Encryption::None => data.to_vec(),
        Encryption::Pkcs1 => {
            if data.len() + 11 > k {
                return Err(DATA_TOO_LARGE.into());
            }
            let mut block = vec![0; k];
            let zero = k - data.len() - 1;
            block[1] = 2;
            random::fill(&mut block[2..zero])?;
            for byte in &mut block[2..zero] {
                while *byte == 0 {
                    random::fill(std::slice::from_mut(byte))?;
                }
            }
            block[zero + 1..].copy_from_slice(data);
            block
        }
        Encryption::Oaep { hash, mgf, label } => {
            let h = hash.size();
            if data.len() + 2 * h + 2 > k {
                return Err(DATA_TOO_LARGE.into());
            }
            let mut block = vec![0; k];
            let (seed, db) = block[1..].split_at_mut(h);
            random::fill(seed)?;
            db[..h].copy_from_slice(&hash.hash(&[label]));
            let start = db.len() - data.len();
            db[start - 1] = 1;
            db[start..].copy_from_slice(data);
            mgf1(mgf, seed, db);
            mgf1(mgf, db, seed);
            block
        }
    };
    key.raw(&block)
}

pub fn decrypt(key: &RsaPrivate, padding: Encryption<'_>, data: &[u8]) -> Result<Vec<u8>> {
    let k = key.public.size();
    if data.len() > k {
        return Err(CryptoError::from(GREATER_THAN_MODULUS).with_stack(&[FAILED_TO_DECRYPT]));
    }
    if data.is_empty() {
        return Err(EMPTY.into());
    }
    let mut block = vec![0; k - data.len()];
    block.extend_from_slice(data);
    match padding {
        Encryption::None => key.raw(&block).map(|m| m.to_vec()),
        Encryption::Pkcs1 => key
            .key()?
            .decrypt_blinded(&mut SystemRng, rsa::Pkcs1v15Encrypt, &block)
            .map_err(|_| TOO_LARGE_FOR_MODULUS.into()),
        Encryption::Oaep { hash, mgf, label } => {
            let h = hash.size();
            if k < 2 * h + 2 {
                return Err(OAEP_ERROR.into());
            }
            let mut block = key.raw(&block)?;
            let (first, rest) = block.split_at_mut(1);
            let (seed, db) = rest.split_at_mut(h);
            mgf1(mgf, db, seed);
            mgf1(mgf, seed, db);
            // One answer for whatever is wrong, after the same work.
            let mut good = first[0].ct_eq(&0) & db[..h].ct_eq(&hash.hash(&[label]));
            let mut looking = Choice::from(1);
            let mut start = 0u32;
            for (i, byte) in db.iter().enumerate().skip(h) {
                let one = byte.ct_eq(&1);
                start.conditional_assign(&(i as u32 + 1), looking & one);
                good &= !looking | one | byte.ct_eq(&0);
                looking &= !one;
            }
            good &= !looking;
            if bool::from(good) {
                Ok(db[start as usize..].to_vec())
            } else {
                Err(OAEP_ERROR.into())
            }
        }
    }
}

/// `crypto.privateEncrypt()`: block type 1, as signatures have it, or none.
pub fn private_encrypt(key: &RsaPrivate, pad: bool, data: &[u8]) -> Result<Vec<u8>> {
    let k = key.public.size();
    if !pad {
        return match data.len() {
            n if n > k => Err(DATA_TOO_LARGE.into()),
            n if n < k => Err(DATA_TOO_SMALL.into()),
            _ => key.raw(data).map(|m| m.to_vec()),
        };
    }
    if data.len() + 11 > k {
        return Err(DATA_TOO_LARGE.into());
    }
    key.raw(&type_1(k, data)).map(|m| m.to_vec())
}

/// `00 01 ff ... ff 00 data`
fn type_1(k: usize, data: &[u8]) -> Vec<u8> {
    let mut block = vec![0xff; k];
    let zero = k - data.len() - 1;
    (block[0], block[1], block[zero]) = (0, 1, 0);
    block[zero + 1..].copy_from_slice(data);
    block
}

/// `crypto.publicDecrypt()`
pub fn public_decrypt(key: &RsaPublic, pad: bool, data: &[u8]) -> Result<Vec<u8>> {
    let k = key.size();
    if data.len() > k {
        return Err(GREATER_THAN_MODULUS.into());
    }
    let mut block = vec![0; k - data.len()];
    block.extend_from_slice(data);
    let block = key.raw(&block)?;
    if !pad {
        return Ok(block);
    }
    let ends = block.iter().skip(2).position(|&b| b != 0xff).map(|n| n + 2);
    match ends {
        // All of this is public. Eight bytes of padding are the least.
        Some(zero) if block.starts_with(&[0, 1]) && block[zero] == 0 && zero >= 10 => {
            Ok(block[zero + 1..].to_vec())
        }
        _ => {
            const FAILURE: Ossl = Ossl::new(Lib::Evp, 234, "provider signature failure");
            const RSA_LIB: Ossl = Ossl::new(Lib::Provider, 0x80004, "RSA lib");
            const CHECK_FAILED: Ossl = Ossl::new(Lib::Rsa, 114, "padding check failed");
            let stack = [FAILURE, RSA_LIB, CHECK_FAILED];
            Err(CryptoError::from(INVALID_PADDING).with_stack(&stack))
        }
    }
}

// ---------------------------------------------------------------------------
// Signatures
// ---------------------------------------------------------------------------

/// The object identifiers that go in front of a digest that is signed.
pub fn digest_oid(alg: HashAlg) -> Option<&'static str> {
    Some(match alg {
        HashAlg::Md5 => "1.2.840.113549.2.5",
        HashAlg::Sha1 => "1.3.14.3.2.26",
        HashAlg::Sha224 => "2.16.840.1.101.3.4.2.4",
        HashAlg::Sha256 => "2.16.840.1.101.3.4.2.1",
        HashAlg::Sha384 => "2.16.840.1.101.3.4.2.2",
        HashAlg::Sha512 => "2.16.840.1.101.3.4.2.3",
        HashAlg::Sha512_224 => "2.16.840.1.101.3.4.2.5",
        HashAlg::Sha512_256 => "2.16.840.1.101.3.4.2.6",
        HashAlg::Sha3_224 => "2.16.840.1.101.3.4.2.7",
        HashAlg::Sha3_256 => "2.16.840.1.101.3.4.2.8",
        HashAlg::Sha3_384 => "2.16.840.1.101.3.4.2.9",
        HashAlg::Sha3_512 => "2.16.840.1.101.3.4.2.10",
        HashAlg::Ripemd160 => "1.3.36.3.2.1",
        HashAlg::Sm3 => "1.2.156.10197.1.401",
        _ => return None,
    })
}

/// What PKCS #1 v1.5 signs for a digest; `None` if the hash cannot be used.
fn digest_info(alg: HashAlg, digest: &[u8]) -> Option<Vec<u8>> {
    // TLS before 1.2 signs both digests without a name.
    if alg == HashAlg::Md5Sha1 {
        return Some(digest.to_vec());
    }
    // For SM3, OpenSSL names the signature algorithm here.
    let oid = if alg == HashAlg::Sm3 {
        "1.2.156.10197.1.504"
    } else {
        digest_oid(alg)?
    };
    let algorithm = write::sequence(&[&write::oid(oid), &write::null()]);
    Some(write::sequence(&[&algorithm, &write::octets(digest)]))
}

/// How long the salt of a PSS signature is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Salt {
    Length(usize),
    /// As long as the digest.
    Digest,
    /// As long as fits when signing; whatever it is when verifying.
    Auto,
}

#[derive(Clone, Copy, Debug)]
pub enum Signature {
    Pkcs1,
    Pss { mgf: HashAlg, salt: Salt },
}

pub fn sign(key: &RsaPrivate, scheme: Signature, alg: HashAlg, digest: &[u8]) -> Result<Vec<u8>> {
    let k = key.public.size();
    let too_big = |error: Ossl| {
        const FAILURE: Ossl = Ossl::new(Lib::Evp, 234, "provider signature failure");
        const RSA_LIB: Ossl = Ossl::new(Lib::Provider, 0x80004, "RSA lib");
        CryptoError::from(error).with_stack(&[FAILURE, RSA_LIB, error])
    };
    let block = match scheme {
        Signature::Pkcs1 => {
            let info = digest_info(alg, digest).ok_or_else(|| CryptoError::from(NOT_ALLOWED))?;
            if info.len() + 11 > k {
                return Err(too_big(DIGEST_TOO_BIG));
            }
            type_1(k, &info)
        }
        Signature::Pss { mgf, salt } => pss_encode(key.public.bits(), alg, mgf, salt, digest)?
            .ok_or_else(|| too_big(DATA_TOO_LARGE))?,
    };
    key.raw(&block).map(|m| m.to_vec())
}

pub const NOT_ALLOWED: Ossl = Ossl::new(Lib::Provider, 174, "digest not allowed");

/// EMSA-PSS, as long as the modulus. `Ok(None)` if the key is too small.
fn pss_encode(
    bits: usize,
    alg: HashAlg,
    mgf: HashAlg,
    salt: Salt,
    digest: &[u8],
) -> Result<Option<Vec<u8>>> {
    let h = alg.size();
    let em = (bits - 1).div_ceil(8);
    let room = em.checked_sub(h + 2);
    let salt_len = match salt {
        Salt::Length(n) => n,
        Salt::Digest => h,
        Salt::Auto => room.unwrap_or(0),
    };
    if room.is_none_or(|room| salt_len > room) {
        return Ok(None);
    }
    let salt = random::bytes(salt_len)?;
    let hash = alg.hash(&[&[0; 8], digest, &salt]);
    let mut out = vec![0; bits.div_ceil(8)];
    let start = out.len() - em;
    let block = &mut out[start..];
    let (db, end) = block.split_at_mut(em - h - 1);
    let split = db.len() - salt_len;
    db[split - 1] = 1;
    db[split..].copy_from_slice(&salt);
    mgf1(mgf, &hash, db);
    db[0] &= 0xff >> (8 * em - (bits - 1));
    end[..h].copy_from_slice(&hash);
    end[h] = 0xbc;
    Ok(Some(out))
}

pub fn verify(
    key: &RsaPublic,
    scheme: Signature,
    alg: HashAlg,
    digest: &[u8],
    signature: &[u8],
) -> bool {
    // A signature has exactly the length of the modulus.
    if signature.len() != key.size() || digest.len() != alg.size() {
        return false;
    }
    let Ok(block) = key.raw(signature) else {
        return false;
    };
    match scheme {
        Signature::Pkcs1 => match digest_info(alg, digest) {
            // Comparing with the one right encoding leaves nothing to parse.
            Some(info) if info.len() + 11 <= key.size() => block == type_1(key.size(), &info),
            _ => false,
        },
        Signature::Pss { mgf, salt } => pss_verify(key.bits(), alg, mgf, salt, digest, &block),
    }
}

fn pss_verify(
    bits: usize,
    alg: HashAlg,
    mgf: HashAlg,
    salt: Salt,
    digest: &[u8],
    block: &[u8],
) -> bool {
    let h = alg.size();
    let em = (bits - 1).div_ceil(8);
    let (extra, block) = block.split_at(block.len() - em);
    let mask = 0xffu8 >> (8 * em - (bits - 1));
    if em < h + 2 || extra.iter().any(|&b| b != 0) || block[em - 1] != 0xbc || block[0] & !mask != 0
    {
        return false;
    }
    let (db, end) = block.split_at(em - h - 1);
    let hash = &end[..h];
    let mut db = db.to_vec();
    mgf1(mgf, hash, &mut db);
    db[0] &= mask;
    let Some(one) = db.iter().position(|&b| b != 0).filter(|&i| db[i] == 1) else {
        return false;
    };
    let found = &db[one + 1..];
    let length_ok = match salt {
        Salt::Length(n) => found.len() == n,
        Salt::Digest => found.len() == h,
        Salt::Auto => true,
    };
    length_ok && alg.hash(&[&[0; 8], digest, found]) == hash
}

/// RSASVE, the key encapsulation of OpenSSL: a random number and its encryption.
pub fn encapsulate(key: &RsaPublic) -> Result<(Vec<u8>, Vec<u8>)> {
    let n = BoxedUint::from_be_slice_vartime(&key.n);
    key.key()?;
    loop {
        let secret = random::below(&n)?;
        // Neither 0 nor 1, which encrypt to themselves.
        if secret > BoxedUint::one_with_precision(n.bits_precision()) {
            let secret = fit(&secret, key.size());
            let sealed = key.raw(&secret)?;
            return Ok((secret, sealed));
        }
    }
}

pub fn decapsulate(key: &RsaPrivate, sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() != key.public.size() {
        return Err(DATA_TOO_LARGE.into());
    }
    key.raw(sealed).map(|m| m.to_vec())
}
