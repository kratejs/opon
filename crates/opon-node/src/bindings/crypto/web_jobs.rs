//! Jobs that only WebCrypto uses: ciphers, MACs and hashes in one step.

use super::errors::{invalid_arg_type, invalid_arg_value};
use super::hash::digest_arg;
use super::job::{self, Output};
use super::keys::{self, optional_bytes, private_arg, public_arg, secret_arg};
use super::{length_arg, optional_length, text_arg};
use opon_node_crypto::cipher::{self, Cipher, CipherOptions};
use opon_node_crypto::error::CryptoError;
use opon_node_crypto::hash::{self, HashAlg, Hasher};
use opon_node_crypto::keys::Key;
use opon_node_crypto::keys::ops::{self, Oaep, RSA_PKCS1_OAEP_PADDING};
use opon_node_crypto::{mac, sponge};
use opon_vm::{Args, Object, Result, Runtime, Value};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub fn init(rt: &mut Runtime, target: Object) {
    job::define(
        rt,
        target,
        &[
            ("AESCipherJob", aes),
            ("ChaCha20Poly1305CipherJob", chacha),
            ("RSACipherJob", rsa),
            ("HashJob", hash_job),
            ("CShakeJob", cshake),
            ("TurboShakeJob", turbo_shake),
            ("KangarooTwelveJob", kangaroo_twelve),
            ("HmacJob", hmac),
            ("KmacJob", kmac),
        ],
    );
}

type Bytes = Zeroizing<Vec<u8>>;
type Crypto<T> = std::result::Result<T, CryptoError>;

fn data_of(rt: &mut Runtime, value: Value) -> Result<Bytes> {
    match optional_bytes(value) {
        Some(bytes) => Ok(bytes),
        None => invalid_arg_type(rt, "The data must be a buffer"),
    }
}

/// One error for all that can go wrong with a cipher, as in Node: what it was
/// could help somebody who guesses.
fn cipher_result(result: Crypto<Vec<u8>>) -> job::Answer {
    result
        .map(Output::bytes)
        .map_err(|_| CryptoError::plain("Cipher job failed"))
}

/// (mode, encrypt or decrypt, key, data, variant, iv, length of the tag or of
/// the counter, additional data)
fn aes(rt: &mut Runtime, args: &Args) -> Result {
    let encrypts = args.get(1) == Value::int(0);
    let key = secret_arg(rt, args.get(2))?;
    let data = data_of(rt, args.get(3))?;
    let variant = optional_length(args.get(4)).filter(|&v| v < 15);
    let Some(variant) = variant else {
        return invalid_arg_value(rt, "Invalid key variant");
    };
    let bits = [128, 192, 256][variant % 3];
    if key.len() * 8 != bits {
        return super::errors::throw(rt, &CryptoError::invalid_key_length());
    }
    let iv = optional_bytes(args.get(5)).unwrap_or_default();
    let length = optional_length(args.get(6)).unwrap_or(16);
    let aad = optional_bytes(args.get(7)).unwrap_or_default();
    job::construct(rt, args, "CIPHERREQUEST", Value::UNDEFINED, move || {
        let one_step = |name: String, iv: &[u8]| -> Crypto<Vec<u8>> {
            let mut cipher =
                Cipher::new(encrypts, &name, &key, Some(iv), &CipherOptions::default())?;
            let mut out = cipher.update(&data)?;
            out.extend_from_slice(&Zeroizing::new(cipher.finish()?));
            Ok(out)
        };
        let aead = |name: String| {
            let run = if encrypts { cipher::seal } else { cipher::open };
            run(&name, &key, &iv, &aad, &data, length)
        };
        cipher_result(match variant / 3 {
            0 => counter_mode(bits, &key, &iv, length, &data),
            1 => one_step(format!("aes-{bits}-cbc"), &iv),
            2 => aead(format!("aes-{bits}-gcm")),
            3 => one_step(format!("aes{bits}-wrap"), &[0xa6; 8]),
            _ => aead(format!("aes-{bits}-ocb")),
        })
    })
}

/// AES-CTR where only the last `length` bits of the block count. OpenSSL counts
/// with all of them, so data that goes past the end is done in two parts.
fn counter_mode(bits: usize, key: &[u8], iv: &[u8], length: usize, data: &[u8]) -> Crypto<Vec<u8>> {
    let failed = || CryptoError::plain("Cipher job failed");
    let block: [u8; 16] = iv.try_into().map_err(|_| failed())?;
    if !(1..=128).contains(&length) {
        return Err(failed());
    }
    let run = |block: u128, data: &[u8]| -> Crypto<Vec<u8>> {
        let name = format!("aes-{bits}-ctr");
        let iv = block.to_be_bytes();
        let mut cipher = Cipher::new(true, &name, key, Some(&iv), &CipherOptions::default())?;
        cipher.update(data)
    };
    let block = u128::from_be_bytes(block);
    let mask = if length == 128 {
        u128::MAX
    } else {
        (1 << length) - 1
    };
    let blocks = data.len().div_ceil(16) as u128;
    // More blocks than there are counters would use some twice.
    if blocks > 0 && blocks - 1 > mask {
        return Err(failed());
    }
    let before_end = mask - (block & mask);
    if blocks == 0 || blocks - 1 <= before_end {
        return run(block, data);
    }
    // `before_end` is less than the number of blocks here, so it fits.
    let (first, second) = data.split_at((before_end as usize + 1) * 16);
    let mut out = run(block, first)?;
    out.extend_from_slice(&run(block & !mask, second)?);
    Ok(out)
}

/// (mode, encrypt or decrypt, key, data, iv, additional data)
fn chacha(rt: &mut Runtime, args: &Args) -> Result {
    let encrypts = args.get(1) == Value::int(0);
    let key = secret_arg(rt, args.get(2))?;
    let data = data_of(rt, args.get(3))?;
    let iv = data_of(rt, args.get(4))?;
    let aad = optional_bytes(args.get(5)).unwrap_or_default();
    job::construct(rt, args, "CIPHERREQUEST", Value::UNDEFINED, move || {
        let run = if encrypts { cipher::seal } else { cipher::open };
        cipher_result(run("chacha20-poly1305", &key, &iv, &aad, &data, 16))
    })
}

/// (mode, encrypt or decrypt, key, data, variant, digest, label)
fn rsa(rt: &mut Runtime, args: &Args) -> Result {
    let encrypts = args.get(1) == Value::int(0);
    let key = if encrypts {
        public_arg(rt, args, 2)?
    } else {
        Key::Private(private_arg(rt, args, 2)?)
    };
    let data = data_of(rt, args.get(3))?;
    if args.get(4) != Value::int(2) {
        return invalid_arg_value(rt, "Invalid key variant");
    }
    let digest = text_arg(rt, args.get(5))?;
    digest_arg(rt, &digest)?;
    let label = optional_bytes(args.get(6)).unwrap_or_default();
    job::construct(rt, args, "CIPHERREQUEST", Value::UNDEFINED, move || {
        let oaep = Oaep {
            hash: Some(&digest),
            mgf: Some(&digest),
            label: &label,
        };
        let padding = RSA_PKCS1_OAEP_PADDING;
        cipher_result(if encrypts {
            ops::public_encrypt(key.public().expect("no secret key"), padding, &oaep, &data)
        } else {
            ops::private_decrypt(key.private().expect("a private key"), padding, &oaep, &data)
        })
    })
}

/// (mode, algorithm, data, bits)
fn hash_job(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(1))?;
    let alg = digest_arg(rt, &name)?;
    let data = data_of(rt, args.get(2))?;
    let length = optional_length(args.get(3)).map(|bits| bits / 8);
    job::construct(rt, args, "HASHREQUEST", Value::UNDEFINED, move || {
        Ok(Output::bytes(hash::one_shot(alg, &data, length)?))
    })
}

/// (mode, algorithm, data, function name, customization, bits)
fn cshake(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(1))?;
    let alg = match security(rt, &name)? {
        128 => HashAlg::Shake128,
        _ => HashAlg::Shake256,
    };
    let data = data_of(rt, args.get(2))?;
    let function = optional_bytes(args.get(3)).unwrap_or_default();
    let customization = optional_bytes(args.get(4)).unwrap_or_default();
    let bits = length_arg(rt, args.get(5))?;
    job::construct(rt, args, "HASHREQUEST", Value::UNDEFINED, move || {
        let mut hasher = Hasher::cshake(alg, bits.div_ceil(8), &function, &customization)?;
        hasher.update(&data);
        let mut out = hasher.digest().to_vec();
        if bits % 8 != 0
            && let Some(last) = out.last_mut()
        {
            *last &= 0xff << (8 - bits % 8);
        }
        Ok(Output::bytes(out))
    })
}

/// 128 or 256, whichever the name of the algorithm ends with.
fn security(rt: &mut Runtime, name: &str) -> Result<usize> {
    match () {
        _ if name.ends_with("128") => Ok(128),
        _ if name.ends_with("256") => Ok(256),
        _ => invalid_arg_value(rt, "Invalid algorithm"),
    }
}

/// (mode, algorithm, domain, length, data)
fn turbo_shake(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(1))?;
    let security = security(rt, &name)?;
    let domain = optional_length(args.get(2)).filter(|d| (1..=0x7f).contains(d));
    let Some(domain) = domain else {
        return invalid_arg_value(rt, "Invalid domain separation");
    };
    let length = length_arg(rt, args.get(3))?;
    let data = data_of(rt, args.get(4))?;
    job::construct(rt, args, "HASHREQUEST", Value::UNDEFINED, move || {
        Ok(Output::bytes(sponge::turbo_shake(
            security,
            domain as u8,
            &data,
            length,
        )))
    })
}

/// (mode, algorithm, customization, length, data)
fn kangaroo_twelve(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(1))?;
    let security = security(rt, &name)?;
    let customization = optional_bytes(args.get(2)).unwrap_or_default();
    let length = length_arg(rt, args.get(3))?;
    let data = data_of(rt, args.get(4))?;
    job::construct(rt, args, "HASHREQUEST", Value::UNDEFINED, move || {
        Ok(Output::bytes(hash::kangaroo_twelve(
            security,
            &customization,
            &data,
            length,
        )))
    })
}

/// The MAC, or whether it is the one given.
fn mac_answer(mac: Vec<u8>, given: Option<Bytes>) -> Output {
    match given {
        Some(given) => Output::Bool(mac.ct_eq(&given).into()),
        None => Output::bytes(mac),
    }
}
fn given_mac(rt: &mut Runtime, args: &Args, at: usize) -> Result<Option<Bytes>> {
    if args.get(1) != Value::int(1) {
        return Ok(None);
    }
    data_of(rt, args.get(at)).map(Some)
}

/// (mode, sign or verify, digest, key, data, signature)
fn hmac(rt: &mut Runtime, args: &Args) -> Result {
    let name = text_arg(rt, args.get(2))?;
    let alg = digest_arg(rt, &name)?;
    let key = secret_arg(rt, args.get(3))?;
    let data = data_of(rt, args.get(4))?;
    let given = given_mac(rt, args, 5)?;
    job::construct(rt, args, "SIGNREQUEST", Value::UNDEFINED, move || {
        let mac = mac::Hmac::compute(alg, &key, &[&data]);
        Ok(mac_answer(
            mac.ok_or_else(|| CryptoError::invalid_digest(&name))?,
            given,
        ))
    })
}

/// (mode, sign or verify, key, algorithm, customization, bits of the key, bits
/// of the result, data, signature)
fn kmac(rt: &mut Runtime, args: &Args) -> Result {
    let key = secret_arg(rt, args.get(2))?;
    let name = text_arg(rt, args.get(3))?;
    let security = security(rt, &name)?;
    let customization = keys::optional_bytes(args.get(4)).unwrap_or_default();
    let bits = length_arg(rt, args.get(6))?;
    let data = data_of(rt, args.get(7))?;
    let given = given_mac(rt, args, 8)?;
    job::construct(rt, args, "SIGNREQUEST", Value::UNDEFINED, move || {
        Ok(mac_answer(
            mac::kmac(security, &key, &customization, &data, bits),
            given,
        ))
    })
}
