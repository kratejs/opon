//! Arithmetic modulo a prime: Diffie-Hellman, DSA and primes themselves. Powers
//! with secret exponents take the same time whatever the exponent is.

use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, NonZero, Odd};
use crypto_primes::Flavor;
use rand_core::UnwrapErr;
use zeroize::Zeroizing;

use super::rsa::bit_len;
use crate::asn1::trim;
use crate::error::{CryptoError, ErrorClass, Lib, Ossl, Result};
use crate::random::{self, SystemRng};

/// The largest modulus worth the time, as in OpenSSL.
const MAX_BITS: usize = 32_768;

/// Name, bits and prime of the groups of RFC 2409 and RFC 3526. The generator is
/// always 2.
pub const GROUPS: &[(&str, usize, &str)] = include!("dh_groups.in");

/// A number with at least `bits` of room.
fn number(bytes: &[u8], bits: usize) -> BoxedUint {
    let bytes = trim(bytes);
    let bits = bits.max(bytes.len() * 8).max(64) as u32;
    BoxedUint::from_be_slice(bytes, bits).expect("there is room for it")
}

/// The bytes of a number, with zeros in front to `length`.
fn bytes(n: &BoxedUint, length: usize) -> Vec<u8> {
    let all = n.to_be_bytes();
    let bytes = trim(&all);
    let mut out = vec![0; length.saturating_sub(bytes.len())];
    out.extend_from_slice(bytes);
    out
}

fn is_odd(n: &[u8]) -> bool {
    n.last().is_some_and(|b| b & 1 != 0)
}

/// `base ^ exponent mod modulus` for an odd modulus above 1, as long as that.
fn power(base: &[u8], exponent: &[u8], modulus: &[u8]) -> Option<Vec<u8>> {
    let modulus = trim(modulus);
    let bits = bit_len(modulus);
    if !is_odd(modulus) || !(2..=MAX_BITS).contains(&bits) {
        return None;
    }
    let p = number(modulus, bits);
    let odd: Odd<BoxedUint> = Option::from(Odd::new(p.clone()))?;
    let room = p.bits_precision() as usize;
    let base = number(base, room).rem_vartime(odd.as_nz_ref());
    let base = number(&base.to_be_bytes(), room);
    let form = BoxedMontyForm::new(base, &BoxedMontyParams::new(odd));
    Some(bytes(
        &form.pow(&number(exponent, 64)).retrieve(),
        modulus.len(),
    ))
}

// ---------------------------------------------------------------------------
// Primes
// ---------------------------------------------------------------------------

const BITS_TOO_SMALL: Ossl = Ossl::new(Lib::Bn, 118, "bits too small");

/// More than this is refused for want of memory and time.
const MAX_PRIME_BITS: usize = 1 << 17;

pub fn is_prime(candidate: &[u8]) -> bool {
    let candidate = trim(candidate);
    match candidate {
        [] | [1] => false,
        _ => crypto_primes::is_prime(Flavor::Any, &number(candidate, 0)),
    }
}

fn is_safe_prime(candidate: &[u8]) -> bool {
    crypto_primes::is_prime(Flavor::Safe, &number(candidate, 0))
}

/// `crypto.generatePrime()`. The prime has exactly `bits` bits. With `add` it is
/// `rem` more than a multiple of that; `rem` is 1 if not given, or 3 for a safe
/// prime.
pub fn generate_prime(
    bits: usize,
    safe: bool,
    add: Option<&[u8]>,
    rem: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let range =
        |message: &str| CryptoError::node(ErrorClass::RangeError, "ERR_OUT_OF_RANGE", message);
    let small = || CryptoError::plain(BITS_TOO_SMALL.message());
    if let Some(add) = add {
        // Else there might be no such prime at all.
        if bit_len(add) > bits {
            return Err(range("invalid options.add"));
        }
        if rem.is_some_and(|rem| number(rem, 0) >= number(add, 0)) {
            return Err(range("invalid options.rem"));
        }
    }
    if bits > MAX_PRIME_BITS {
        const NO_MEMORY: Ossl = Ossl::new(Lib::Crypto, 0xC0100, "malloc failure");
        return Err(CryptoError::plain(NO_MEMORY.message()));
    }
    if bits < 2 || safe && bits < 6 && bits != 3 {
        return Err(small());
    }
    let length = bits.div_ceil(8);
    if let Some(add) = add.filter(|add| !trim(add).is_empty()) {
        return prime_in_class(bits, safe, add, rem);
    }
    if bits <= 16 {
        loop {
            let mut n = random::bytes(length)?;
            shape(&mut n, bits);
            if is_prime(&n) && (!safe || is_safe_prime(&n)) {
                return Ok(n);
            }
        }
    }
    let flavor = if safe { Flavor::Safe } else { Flavor::Any };
    let prime: BoxedUint =
        crypto_primes::random_prime(&mut UnwrapErr(SystemRng), flavor, bits as u32);
    Ok(bytes(&prime, length))
}

/// Cuts random bytes to exactly `bits` bits.
fn shape(n: &mut [u8], bits: usize) {
    let top = (bits - 1) % 8;
    n[0] &= 0xff >> (7 - top);
    n[0] |= 1 << top;
}

fn prime_in_class(bits: usize, safe: bool, add: &[u8], rem: Option<&[u8]>) -> Result<Vec<u8>> {
    let room = bits + 64;
    let step = number(add, room);
    let nonzero: NonZero<BoxedUint> =
        Option::from(NonZero::new(step.clone())).expect("it is not zero");
    let rest = match rem {
        Some(rem) => number(rem, room),
        None => number(&[if safe { 3 } else { 1 }], room),
    };
    // A common factor makes every member of the class a multiple of it.
    let mut factor = (step.clone(), rest.clone());
    while !bool::from(factor.1.is_zero()) {
        let divisor: NonZero<BoxedUint> =
            Option::from(NonZero::new(factor.1.clone())).expect("it is not zero");
        factor = (
            factor.1,
            number(&factor.0.rem_vartime(&divisor).to_be_bytes(), room),
        );
    }
    let hopeless = || CryptoError::plain("Prime generation job failed");
    let coprime = bool::from(factor.0.is_one());
    // Few candidates are in reach of a class with a large step: try each once,
    // from a random one on.
    for _ in 0..if coprime { 1000 } else { 1 } {
        let mut n = random::bytes(bits.div_ceil(8))?;
        shape(&mut n, bits);
        let n = number(&n, room);
        let mut n = n.wrapping_sub(number(&n.rem_vartime(&nonzero).to_be_bytes(), room));
        n = n.wrapping_add(&rest);
        for _ in 0..(bits * 40).max(200) {
            let candidate = bytes(&n, 0);
            if bit_len(&candidate) > bits {
                break;
            }
            let fits = bit_len(&candidate) == bits;
            if fits && is_prime(&candidate) && (!safe || is_safe_prime(&candidate)) {
                return Ok(bytes(&n, bits.div_ceil(8)));
            }
            n = n.wrapping_add(&step);
        }
    }
    Err(hopeless())
}

// ---------------------------------------------------------------------------
// Diffie-Hellman
// ---------------------------------------------------------------------------

/// A group: numbers as big-endian bytes without leading zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DhGroup {
    pub p: Vec<u8>,
    pub g: Vec<u8>,
}

const BAD_GENERATOR: Ossl = Ossl::new(Lib::Dh, 101, "bad generator");
const MODULUS_TOO_SMALL: Ossl = Ossl::new(Lib::Dh, 126, "modulus too small");

impl DhGroup {
    /// By name, in any case.
    pub fn named(name: &str) -> Option<Self> {
        let (_, _, p) = GROUPS.iter().find(|(n, ..)| n.eq_ignore_ascii_case(name))?;
        let p = (0..p.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&p[i..i + 2], 16));
        Some(DhGroup {
            p: p.collect::<Result<_, _>>().ok()?,
            g: vec![2],
        })
    }

    /// A prime and generator that the caller made. Whether they are any good is
    /// for [`check`](Self::check) to say.
    pub fn new(p: &[u8], g: &[u8]) -> Result<Self> {
        if bit_len(g) < 2 {
            return Err(BAD_GENERATOR.into());
        }
        Ok(DhGroup {
            p: trim(p).to_vec(),
            g: trim(g).to_vec(),
        })
    }

    /// `crypto.createDiffieHellman(bits)`: a new safe prime for which `g`
    /// generates the subgroup that OpenSSL would have it generate.
    pub fn generate(bits: usize, g: u32) -> Result<Self> {
        if g < 2 {
            return Err(BAD_GENERATOR.into());
        }
        if bits < 512 {
            return Err(MODULUS_TOO_SMALL.into());
        }
        let class: Option<(&[u8], &[u8])> = match g {
            2 => Some((&[24], &[23])),
            5 => Some((&[60], &[59])),
            _ => Some((&[12], &[11])),
        };
        // A plain search for safe primes sieves much better than one in a class,
        // and many of them are in the right one.
        loop {
            let p = generate_prime(bits, true, None, None)?;
            let ok = class.is_none_or(|(add, rem)| {
                let step: NonZero<BoxedUint> =
                    Option::from(NonZero::new(number(add, 64))).expect("it is not zero");
                bytes(&number(&p, 0).rem_vartime(&step), 1) == rem
            });
            if ok {
                return Ok(DhGroup {
                    p,
                    g: trim(&g.to_be_bytes()).to_vec(),
                });
            }
        }
    }

    fn is_known(&self) -> bool {
        GROUPS.iter().any(|&(name, bits, _)| {
            bits == self.p.len() * 8 && Self::named(name).is_some_and(|known| known.p == self.p)
        })
    }

    /// `verifyError`: the flags of OpenSSL's `DH_check`.
    pub fn check(&self) -> u32 {
        const NOT_PRIME: u32 = 1;
        const NOT_SAFE: u32 = 2;
        const BAD_GENERATOR: u32 = 8;
        const TOO_SMALL: u32 = 0x80;
        const TOO_LARGE: u32 = 0x100;
        if self.is_known() {
            return 0;
        }
        let bits = bit_len(&self.p);
        if bits > MAX_BITS {
            return TOO_LARGE | NOT_PRIME;
        }
        let mut flags = if bits < 512 { TOO_SMALL } else { 0 };
        if !is_odd(&self.p) || !is_prime(&self.p) {
            flags |= NOT_PRIME;
        } else if !is_safe_prime(&self.p) {
            flags |= NOT_SAFE;
        }
        let (p, g) = (number(&self.p, 64), number(&self.g, 64));
        if number(&g.to_be_bytes(), p.bits_precision() as usize) >= p {
            flags |= BAD_GENERATOR;
        }
        flags
    }

    /// Makes a private key: for the known groups as short as their strength
    /// allows, else as long as the prime.
    pub fn generate_private(&self) -> Result<Zeroizing<Vec<u8>>> {
        let failed = || CryptoError::failed("Key generation failed");
        let bits = bit_len(&self.p);
        if !(512..=MAX_BITS).contains(&bits) || !is_odd(&self.p) {
            return Err(failed());
        }
        let length = match bits {
            1536 if self.is_known() => 200,
            2048 if self.is_known() => 225,
            3072 if self.is_known() => 275,
            4096 if self.is_known() => 325,
            6144 if self.is_known() => 375,
            8192 if self.is_known() => 400,
            _ => bits - 1,
        };
        let mut key = Zeroizing::new(random::bytes(length.div_ceil(8))?);
        shape(&mut key, length);
        Ok(key)
    }

    pub fn public_key(&self, private: &[u8]) -> Option<Vec<u8>> {
        power(&self.g, private, &self.p)
    }

    /// The shared secret with the length of the prime. The peer's key must be
    /// from 2 to p - 2; anything else would give away or fix the secret.
    pub fn compute(&self, private: &[u8], peer: &[u8]) -> Result<Vec<u8>> {
        let bad = |what: &str| {
            let message = format!("Supplied key is too {what}");
            CryptoError::node(ErrorClass::RangeError, "ERR_CRYPTO_INVALID_KEYLEN", message)
        };
        if bit_len(peer) < 2 {
            return Err(bad("small"));
        }
        let mut limit = self.p.clone();
        // p is odd, so this is p - 1.
        if let Some(last) = limit.last_mut() {
            *last &= !1;
        }
        let peer = trim(peer);
        if peer.len() > limit.len() || peer.len() == limit.len() && *peer >= *limit {
            return Err(bad("large"));
        }
        power(peer, private, &self.p)
            .ok_or_else(|| CryptoError::failed("Failed to compute shared secret"))
    }
}

// ---------------------------------------------------------------------------
// DSA
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsaGroup {
    pub p: Vec<u8>,
    pub q: Vec<u8>,
    pub g: Vec<u8>,
}

impl DsaGroup {
    /// Makes parameters with `bits` for p and `divisor` for q; the default for
    /// that goes with `bits`.
    pub fn generate(bits: usize, divisor: Option<usize>) -> Result<Self> {
        let refused =
            |lib, reason, text| Err(CryptoError::plain(Ossl::new(lib, reason, text).message()));
        let divisor = divisor.unwrap_or(if bits >= 2048 { 224 } else { 160 });
        if bits < 512 || !matches!(divisor, 160 | 224 | 256) {
            return refused(Lib::Evp, 233, "provider keymgmt failure");
        }
        if !(1024..=10_000).contains(&bits) {
            return refused(Lib::Dsa, 114, "bad ffc parameters");
        }
        let q = generate_prime(divisor, false, None, None)?;
        // p = 1 mod 2q
        let step = bytes(&number(&q, divisor + 64).shl(1), 0);
        let p = generate_prime(bits, false, Some(&step), Some(&[1]))?;
        let one_less = number(&p, 0).wrapping_sub(BoxedUint::one_with_precision(bits as u32));
        let q_nonzero: NonZero<BoxedUint> =
            Option::from(NonZero::new(number(&q, 0))).expect("a prime is not zero");
        let cofactor = bytes(&one_less.wrapping_div_vartime(&q_nonzero), 0);
        for h in 2u8.. {
            let g = power(&[h], &cofactor, &p).unwrap_or_default();
            if bit_len(&g) > 1 {
                return Ok(DsaGroup {
                    p,
                    q,
                    g: trim(&g).to_vec(),
                });
            }
        }
        refused(Lib::Dsa, 114, "bad ffc parameters")
    }

    pub fn generate_private(&self) -> Result<Zeroizing<Vec<u8>>> {
        let q = number(&self.q, 0);
        loop {
            let x = Zeroizing::new(random::below(&q)?.to_be_bytes().to_vec());
            if bit_len(&x) > 0 {
                return Ok(Zeroizing::new(trim(&x).to_vec()));
            }
        }
    }

    pub fn public_key(&self, x: &[u8]) -> Option<Vec<u8>> {
        power(&self.g, x, &self.p).map(|y| trim(&y).to_vec())
    }

    fn verifying_key(&self, y: &[u8]) -> Option<dsa::VerifyingKey> {
        let bits = bit_len(&self.p);
        // Sizes no real key has cost time without end.
        if !(512..=10_000).contains(&bits) || !(128..=512).contains(&bit_len(&self.q)) {
            return None;
        }
        let [p, g, y] = [&self.p[..], &self.g, y].map(|n| number(n, bits));
        let group = dsa::Components::from_components_unchecked(p, number(&self.q, 0), g).ok()?;
        dsa::VerifyingKey::from_components(group, y).ok()
    }

    /// Signs a digest; returns r and s, each as long as q.
    pub fn sign(&self, x: &[u8], digest: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        use dsa::signature::hazmat::RandomizedPrehashSigner as _;
        let key = self.verifying_key(&self.public_key(x)?)?;
        let key = dsa::SigningKey::from_components(key, number(x, bit_len(&self.q))).ok()?;
        let signature = key.sign_prehash_with_rng(&mut SystemRng, digest).ok()?;
        let n = self.q.len();
        Some((bytes(signature.r(), n), bytes(signature.s(), n)))
    }

    pub fn verify(&self, y: &[u8], digest: &[u8], r: &[u8], s: &[u8]) -> bool {
        use dsa::signature::hazmat::PrehashVerifier as _;
        let check = || {
            let bits = bit_len(&self.q);
            if bit_len(r) > bits || bit_len(s) > bits {
                return None;
            }
            let signature = dsa::Signature::from_components(number(r, bits), number(s, bits))?;
            self.verifying_key(y)?
                .verify_prehash(digest, &signature)
                .ok()
        };
        check().is_some()
    }
}
