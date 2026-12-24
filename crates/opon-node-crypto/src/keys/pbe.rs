//! Encryption with passphrases: PBES2, and the older schemes that PKCS #12 and
//! PKCS #8 files still use.

use zeroize::Zeroizing;

use crate::asn1::{Der, DerError, Reader, tag, write};
use crate::cipher::{Cipher, CipherInfo, CipherOptions, Mode};
use crate::error::{CryptoError, Lib, Ossl, Result};
use crate::hash::HashAlg;
use crate::{kdf, random};

const CIPHER_PARAMETER: Ossl = Ossl::new(Lib::Evp, 122, "cipher parameter error");
const CIPHER_FINAL: Ossl = Ossl::new(Lib::Pkcs12, 116, "pkcs12 cipherfinal error");
const UNKNOWN_PBE: Ossl = Ossl::new(Lib::Evp, 121, "unknown pbe algorithm");

/// More rounds than any real file has; each costs time before anything is known
/// about the file.
const MAX_ROUNDS: u32 = 50_000_000;

const PBES2: &str = "1.2.840.113549.1.5.13";
const PBKDF2: &str = "1.2.840.113549.1.5.12";
const SCRYPT: &str = "1.3.6.1.4.1.11591.4.11";

fn cipher_oid(name: &str) -> Option<&'static str> {
    Some(match name {
        "aes-128-cbc" => "2.16.840.1.101.3.4.1.2",
        "aes-192-cbc" => "2.16.840.1.101.3.4.1.22",
        "aes-256-cbc" => "2.16.840.1.101.3.4.1.42",
        "des-ede3-cbc" => "1.2.840.113549.3.7",
        "camellia-128-cbc" => "1.2.392.200011.61.1.1.1.2",
        "camellia-192-cbc" => "1.2.392.200011.61.1.1.1.3",
        "camellia-256-cbc" => "1.2.392.200011.61.1.1.1.4",
        "aria-128-cbc" => "1.2.410.200046.1.1.2",
        "aria-192-cbc" => "1.2.410.200046.1.1.7",
        "aria-256-cbc" => "1.2.410.200046.1.1.12",
        "sm4-cbc" => "1.2.156.10197.1.104.2",
        _ => return None,
    })
}

fn prf(oid: &str) -> Option<HashAlg> {
    Some(match oid {
        "1.2.840.113549.2.7" => HashAlg::Sha1,
        "1.2.840.113549.2.8" => HashAlg::Sha224,
        "1.2.840.113549.2.9" => HashAlg::Sha256,
        "1.2.840.113549.2.10" => HashAlg::Sha384,
        "1.2.840.113549.2.11" => HashAlg::Sha512,
        "1.2.840.113549.2.12" => HashAlg::Sha512_224,
        "1.2.840.113549.2.13" => HashAlg::Sha512_256,
        _ => return None,
    })
}

fn run(encrypt: bool, name: &str, key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let mut cipher = Cipher::new(encrypt, name, key, Some(iv), &CipherOptions::default())?;
    let mut out = cipher.update(data)?;
    out.extend(cipher.finish()?);
    Ok(out)
}

/// Encrypts to an `EncryptedPrivateKeyInfo` as OpenSSL does: PBES2 with 2048
/// rounds of PBKDF2 and HMAC-SHA-256.
pub fn encrypt(cipher: &str, passphrase: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    const ROUNDS: u32 = 2048;
    let info = CipherInfo::from_name(cipher).ok_or_else(|| {
        CryptoError::node(
            crate::error::ErrorClass::Error,
            "ERR_CRYPTO_UNKNOWN_CIPHER",
            "Unknown cipher",
        )
    })?;
    let oid = cipher_oid(info.name)
        .filter(|_| info.mode == Mode::Cbc)
        .ok_or_else(|| CryptoError::from(CIPHER_PARAMETER))?;
    let salt = random::bytes(16)?;
    let iv = random::bytes(info.iv_len)?;
    let key = kdf::pbkdf2(HashAlg::Sha256, passphrase, &salt, ROUNDS, info.key_len)?;
    let sealed = run(true, info.name, &Zeroizing::new(key), &iv, data)?;
    let prf = write::sequence(&[&write::oid("1.2.840.113549.2.9"), &write::null()]);
    let derivation = write::sequence(&[
        &write::oid(PBKDF2),
        &write::sequence(&[&write::octets(&salt), &write::small(ROUNDS), &prf]),
    ]);
    let scheme = write::sequence(&[&write::oid(oid), &write::octets(&iv)]);
    let algorithm = write::sequence(&[
        &write::oid(PBES2),
        &write::sequence(&[&derivation, &scheme]),
    ]);
    Ok(write::sequence(&[&algorithm, &write::octets(&sealed)]))
}

/// How the key for some data comes from the passphrase.
struct Scheme {
    cipher: &'static str,
    key: Zeroizing<Vec<u8>>,
    iv: Vec<u8>,
}

fn bad_scheme() -> CryptoError {
    UNKNOWN_PBE.into()
}

/// Decrypts what an `AlgorithmIdentifier` (its content is in `algorithm`) says
/// was encrypted with a passphrase.
pub fn decrypt(mut algorithm: Reader<'_>, passphrase: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let oid = algorithm.oid()?.to_string();
    let parameters = algorithm.sequence()?;
    let scheme = match oid.as_str() {
        PBES2 => pbes2(parameters, passphrase)?,
        "1.2.840.113549.1.12.1.3" => pkcs12_scheme(parameters, passphrase, "des-ede3-cbc")?,
        "1.2.840.113549.1.12.1.4" => pkcs12_scheme(parameters, passphrase, "des-ede-cbc")?,
        _ => return Err(bad_scheme()),
    };
    run(false, scheme.cipher, &scheme.key, &scheme.iv, data).map_err(|error| {
        let stack: Vec<Ossl> = [CIPHER_FINAL].into_iter().chain(error.openssl).collect();
        error.with_stack(&stack)
    })
}

fn rounds(n: u32) -> Der<u32> {
    if (1..=MAX_ROUNDS).contains(&n) {
        Ok(n)
    } else {
        Err(DerError::Illegal)
    }
}

fn pbes2(mut parameters: Reader<'_>, passphrase: &[u8]) -> Result<Scheme> {
    let mut derivation = parameters.sequence()?;
    let mut scheme = parameters.sequence()?;
    let cipher = scheme.oid()?.to_string();
    let iv = scheme.octets()?.to_vec();
    let info = crate::cipher::CIPHERS
        .iter()
        .find(|c| c.alias == c.name && cipher_oid(c.name) == Some(&cipher))
        .ok_or_else(bad_scheme)?;
    if iv.len() != info.iv_len {
        return Err(CIPHER_PARAMETER.into());
    }
    let function = derivation.oid()?.to_string();
    let mut p = derivation.sequence()?;
    let salt = p.octets()?;
    let key = match function.as_str() {
        PBKDF2 => {
            let count = rounds(p.small()?)?;
            if let Some(length) = p.optional(tag::INTEGER)?
                && length.small()? as usize != info.key_len
            {
                return Err(CryptoError::invalid_key_length());
            }
            let alg = match p.optional(tag::SEQUENCE)? {
                Some(alg) => prf(&alg.reader().oid()?.to_string()).ok_or_else(bad_scheme)?,
                None => HashAlg::Sha1,
            };
            kdf::pbkdf2(alg, passphrase, salt, count, info.key_len)?
        }
        SCRYPT => {
            let (n, r, parallel) = (p.small()?, p.small()?, p.small()?);
            let params = kdf::ScryptParams::new(n.into(), r, parallel, 64 << 20)?;
            kdf::scrypt(params, passphrase, salt, info.key_len)?
        }
        _ => return Err(bad_scheme()),
    };
    Ok(Scheme {
        cipher: info.name,
        key: Zeroizing::new(key),
        iv,
    })
}

fn pkcs12_scheme(mut p: Reader<'_>, passphrase: &[u8], cipher: &'static str) -> Result<Scheme> {
    let salt = p.octets()?.to_vec();
    let count = rounds(p.small()?)?;
    let password = bmp_string(passphrase);
    let info = CipherInfo::from_name(cipher).ok_or_else(bad_scheme)?;
    let derive = |id, n| pkcs12_derive(HashAlg::Sha1, &password, &salt, count, id, n);
    Ok(Scheme {
        cipher,
        key: derive(1, info.key_len),
        iv: derive(2, info.iv_len).to_vec(),
    })
}

/// A passphrase as PKCS #12 takes it: UTF-16 with a zero at the end.
pub fn bmp_string(passphrase: &[u8]) -> Zeroizing<Vec<u8>> {
    let text = Zeroizing::new(String::from_utf8_lossy(passphrase).into_owned());
    Zeroizing::new(
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_be_bytes)
            .collect(),
    )
}

/// The key derivation of RFC 7292, appendix B. `id` is 1 for a key, 2 for an IV
/// and 3 for a MAC key.
pub fn pkcs12_derive(
    alg: HashAlg,
    password: &[u8],
    salt: &[u8],
    rounds: u32,
    id: u8,
    length: usize,
) -> Zeroizing<Vec<u8>> {
    let v = alg.block_size();
    let fill = |data: &[u8]| -> Vec<u8> {
        data.iter()
            .copied()
            .cycle()
            .take(if data.is_empty() {
                0
            } else {
                data.len().next_multiple_of(v)
            })
            .collect()
    };
    let mut state = Zeroizing::new([fill(salt), fill(password)].concat());
    let diversifier = vec![id; v];
    let mut out = Zeroizing::new(Vec::with_capacity(length + alg.size()));
    while out.len() < length {
        let mut a = alg.hash(&[&diversifier, &state]);
        for _ in 1..rounds {
            a = alg.hash(&[&a]);
        }
        out.extend_from_slice(&a);
        // Every block of the state goes up by the last output plus one.
        for block in state.chunks_mut(v) {
            let mut carry = 1u16;
            for (i, byte) in block.iter_mut().enumerate().rev() {
                carry += u16::from(*byte) + u16::from(a[i % a.len()]);
                *byte = carry as u8;
                carry >>= 8;
            }
        }
    }
    out.truncate(length);
    out
}
