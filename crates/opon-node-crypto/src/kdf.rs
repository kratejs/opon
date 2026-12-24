//! Key derivation. The checks that `lib/` has made already are not repeated;
//! those left to the binding are here.

use hmac::SimpleHmac;

use crate::error::{CryptoError, ErrorClass, Result, ossl};
use crate::hash::HashAlg;
use crate::with_digest;

fn deriving_failed() -> CryptoError {
    CryptoError::plain("Deriving bits failed")
}

fn digest(name: &str) -> Result<HashAlg> {
    HashAlg::from_name(name).ok_or_else(|| HashAlg::invalid(name))
}

/// What the constructor of `PBKDF2Job` checks.
pub fn pbkdf2_digest(name: &str) -> Result<HashAlg> {
    digest(name)
}

pub fn pbkdf2(
    alg: HashAlg,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    length: usize,
) -> Result<Vec<u8>> {
    if alg.is_xof() {
        return Err(CryptoError::plain(ossl::XOF_NOT_ALLOWED.message()));
    }
    if length == 0 || iterations == 0 {
        return Err(deriving_failed());
    }
    let mut out = vec![0; length];
    // The hashes that matter keep their precomputed key blocks.
    match alg {
        HashAlg::Sha1 => pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, salt, iterations, &mut out),
        HashAlg::Sha256 => {
            pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, salt, iterations, &mut out)
        }
        HashAlg::Sha512 => {
            pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password, salt, iterations, &mut out)
        }
        _ => with_digest!(alg, D => {
            pbkdf2::pbkdf2::<SimpleHmac<D>>(password, salt, iterations, &mut out)
                .map_err(|_| deriving_failed())?;
        }, xof => return Err(deriving_failed())),
    }
    Ok(out)
}

/// What the constructor of `HKDFJob` checks.
pub fn hkdf_digest(name: &str, length: usize) -> Result<HashAlg> {
    let alg = digest(name)?;
    if length > 255 * alg.size() {
        return Err(CryptoError::invalid_key_length());
    }
    Ok(alg)
}

pub fn hkdf(alg: HashAlg, key: &[u8], salt: &[u8], info: &[u8], length: usize) -> Result<Vec<u8>> {
    if length == 0 {
        return Err(deriving_failed());
    }
    let mut out = vec![0; length];
    with_digest!(alg, D => {
        hkdf::SimpleHkdf::<D>::new(Some(salt), key)
            .expand(info, &mut out)
            .map_err(|_| deriving_failed())?;
    }, xof => return Err(deriving_failed()));
    Ok(out)
}

/// The parameters of scrypt, checked as the constructor of `ScryptJob` does.
#[derive(Clone, Copy, Debug)]
pub struct ScryptParams {
    log_n: u8,
    r: u32,
    p: u32,
}

impl ScryptParams {
    pub fn new(n: u64, r: u32, p: u32, max_memory: u64) -> Result<Self> {
        Self::check(n, r, p, max_memory).ok_or_else(|| {
            CryptoError::node(
                ErrorClass::RangeError,
                "ERR_CRYPTO_INVALID_SCRYPT_PARAMS",
                format!("Invalid scrypt params: {}", ossl::SCRYPT_MEMORY.message()),
            )
        })
    }

    fn check(n: u64, r: u32, p: u32, max_memory: u64) -> Option<Self> {
        if n < 2 || !n.is_power_of_two() || r == 0 || p == 0 {
            return None;
        }
        let block = 128 * u64::from(r);
        // p * r is limited to 2^30 - 1, and N to 2^(16 * r).
        if u64::from(p) > ((1 << 30) - 1) / u64::from(r) {
            return None;
        }
        let log_n = n.trailing_zeros();
        if 16 * u64::from(r) <= u64::from(log_n) {
            return None;
        }
        // One block per lane, and the table with two blocks to work in.
        let table = n.checked_add(2)?.checked_mul(block)?;
        let total = table.checked_add(block * u64::from(p))?;
        (total <= max_memory).then_some(ScryptParams {
            log_n: log_n as u8,
            r,
            p,
        })
    }
}

pub fn scrypt(
    params: ScryptParams,
    password: &[u8],
    salt: &[u8],
    length: usize,
) -> Result<Vec<u8>> {
    if length == 0 {
        return Ok(Vec::new());
    }
    let params =
        scrypt::Params::new(params.log_n, params.r, params.p).map_err(|_| deriving_failed())?;
    let mut out = vec![0; length];
    scrypt::scrypt(password, salt, &params, &mut out).map_err(|_| deriving_failed())?;
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Argon2Type {
    D = 0,
    I = 1,
    Id = 2,
}

#[derive(Clone, Copy, Debug)]
pub struct Argon2<'a> {
    pub kind: Argon2Type,
    pub message: &'a [u8],
    pub nonce: &'a [u8],
    pub parallelism: u32,
    pub tag_length: usize,
    /// In KiB.
    pub memory: u32,
    pub passes: u32,
    pub secret: &'a [u8],
    pub associated_data: &'a [u8],
}

pub fn argon2(a: &Argon2<'_>) -> Result<Vec<u8>> {
    let config = argon2::Config {
        ad: a.associated_data,
        hash_length: u32::try_from(a.tag_length).map_err(|_| deriving_failed())?,
        lanes: a.parallelism,
        mem_cost: a.memory,
        secret: a.secret,
        thread_mode: argon2::ThreadMode::Parallel,
        time_cost: a.passes,
        variant: match a.kind {
            Argon2Type::D => argon2::Variant::Argon2d,
            Argon2Type::I => argon2::Variant::Argon2i,
            Argon2Type::Id => argon2::Variant::Argon2id,
        },
        version: argon2::Version::Version13,
    };
    argon2::hash_raw(a.message, a.nonce, &config).map_err(|_| deriving_failed())
}
