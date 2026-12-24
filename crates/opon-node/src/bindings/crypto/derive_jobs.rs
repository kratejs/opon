//! Jobs for random numbers, primes and keys derived from other secrets.

use super::errors::{OrThrow, invalid_arg_type, out_of_range};
use super::job::{self, Output};
use super::keys::{KEY_ARGS, private_arg, public_arg, secret_arg};
use super::{length_arg, optional_length, text_arg};
use crate::bindings::bytes;
use crate::support::bool_arg;
use opon_node_crypto::kdf::{self, Argon2, Argon2Type, ScryptParams};
use opon_node_crypto::keys::{modp, ops};
use opon_node_crypto::random;
use opon_vm::{Args, Object, Result, Runtime, Value};
use zeroize::Zeroizing;

pub fn init(rt: &mut Runtime, target: Object) {
    job::define(
        rt,
        target,
        &[
            ("RandomBytesJob", random_bytes),
            ("RandomPrimeJob", random_prime),
            ("CheckPrimeJob", check_prime),
            ("PBKDF2Job", pbkdf2),
            ("ScryptJob", scrypt),
            ("HKDFJob", hkdf),
            ("Argon2Job", argon2),
            ("DHBitsJob", dh_bits),
        ],
    );
}

fn u32_arg(rt: &mut Runtime, args: &Args, i: usize) -> Result<u32> {
    match optional_length(args.get(i)) {
        Some(n) => Ok(n as u32),
        None => out_of_range(rt, "A number is out of range"),
    }
}
fn data(rt: &mut Runtime, args: &Args, i: usize) -> Result<Zeroizing<Vec<u8>>> {
    secret_arg(rt, args.get(i))
}

/// (mode, buffer, offset, size)
fn random_bytes(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = args.get(1);
    let (Some(offset), Some(size)) = (optional_length(args.get(2)), optional_length(args.get(3)))
    else {
        return out_of_range(rt, "offset or size is out of range");
    };
    let length = match bytes::writable(buffer) {
        Some(bytes) => bytes.len(),
        None => return invalid_arg_type(rt, "The buffer cannot be written to"),
    };
    if bytes::range(offset, size, length).is_none() {
        return out_of_range(rt, "buffer is too small");
    }
    job::construct(rt, args, "RANDOMBYTESREQUEST", buffer, move || {
        let random = Zeroizing::new(random::bytes(size)?);
        Ok(Output::make(move |_, _, buffer| {
            // It may have been detached or resized since.
            if let Some(target) = bytes::writable(buffer)
                && let Some(range) = bytes::range(offset, size, target.len())
            {
                target[range].copy_from_slice(&random);
            }
            Ok(Value::UNDEFINED)
        }))
    })
}

/// (mode, bits, safe, add, rem)
fn random_prime(rt: &mut Runtime, args: &Args) -> Result {
    let bits = length_arg(rt, args.get(1))?;
    let safe = bool_arg(args, 2);
    let (add, rem) = (bytes::copy(args.get(3)), bytes::copy(args.get(4)));
    // What the constructor refuses in Node, before a thread is asked.
    if let Some(add) = &add {
        let number = |n: &[u8]| {
            let n = opon_node_crypto::asn1::trim(n);
            (n.len(), n.to_vec())
        };
        if opon_node_crypto::keys::rsa::bit_len(add) > bits {
            return out_of_range(rt, "invalid options.add");
        }
        if rem.as_ref().is_some_and(|rem| number(rem) >= number(add)) {
            return out_of_range(rt, "invalid options.rem");
        }
    }
    job::construct(
        rt,
        args,
        "RANDOMPRIMEREQUEST",
        Value::UNDEFINED,
        move || {
            Ok(Output::bytes(modp::generate_prime(
                bits,
                safe,
                add.as_deref(),
                rem.as_deref(),
            )?))
        },
    )
}

/// (mode, candidate, checks). The number of checks is chosen by the size of the
/// candidate, whatever is asked for.
fn check_prime(rt: &mut Runtime, args: &Args) -> Result {
    let candidate = data(rt, args, 1)?;
    job::construct(rt, args, "CHECKPRIMEREQUEST", Value::UNDEFINED, move || {
        Ok(Output::Bool(modp::is_prime(&candidate)))
    })
}

/// (mode, password, salt, iterations, length, digest)
fn pbkdf2(rt: &mut Runtime, args: &Args) -> Result {
    let (password, salt) = (data(rt, args, 1)?, data(rt, args, 2)?);
    let iterations = u32_arg(rt, args, 3)?;
    let length = length_arg(rt, args.get(4))?;
    let digest = text_arg(rt, args.get(5))?;
    let alg = kdf::pbkdf2_digest(&digest).or_throw(rt)?;
    job::construct(rt, args, "PBKDF2REQUEST", Value::UNDEFINED, move || {
        Ok(Output::bytes(kdf::pbkdf2(
            alg, &password, &salt, iterations, length,
        )?))
    })
}

/// (mode, password, salt, N, r, p, maxmem, length)
fn scrypt(rt: &mut Runtime, args: &Args) -> Result {
    let (password, salt) = (data(rt, args, 1)?, data(rt, args, 2)?);
    let (n, r, p) = (
        u32_arg(rt, args, 3)?,
        u32_arg(rt, args, 4)?,
        u32_arg(rt, args, 5)?,
    );
    let max_memory = crate::support::number_arg(args, 6).max(0.0) as u64;
    let length = length_arg(rt, args.get(7))?;
    let params = ScryptParams::new(n as u64, r, p, max_memory).or_throw(rt)?;
    job::construct(rt, args, "SCRYPTREQUEST", Value::UNDEFINED, move || {
        Ok(Output::bytes(kdf::scrypt(
            params, &password, &salt, length,
        )?))
    })
}

/// (mode, digest, key, salt, info, length)
fn hkdf(rt: &mut Runtime, args: &Args) -> Result {
    let digest = text_arg(rt, args.get(1))?;
    let key = data(rt, args, 2)?;
    let (salt, info) = (data(rt, args, 3)?, data(rt, args, 4)?);
    let length = length_arg(rt, args.get(5))?;
    let alg = kdf::hkdf_digest(&digest, length).or_throw(rt)?;
    job::construct(rt, args, "DERIVEBITSREQUEST", Value::UNDEFINED, move || {
        Ok(Output::bytes(kdf::hkdf(alg, &key, &salt, &info, length)?))
    })
}

/// (mode, message, nonce, parallelism, tag length, memory, passes, secret,
/// associated data, type)
fn argon2(rt: &mut Runtime, args: &Args) -> Result {
    let (message, nonce) = (data(rt, args, 1)?, data(rt, args, 2)?);
    let parallelism = u32_arg(rt, args, 3)?;
    let tag_length = length_arg(rt, args.get(4))?;
    let (memory, passes) = (u32_arg(rt, args, 5)?, u32_arg(rt, args, 6)?);
    let optional = |i: usize| super::keys::optional_bytes(args.get(i)).unwrap_or_default();
    let (secret, associated_data) = (optional(7), optional(8));
    let kind = match args
        .get(9)
        .is_number()
        .then(|| args.get(9).as_number() as i32)
    {
        Some(0) => Argon2Type::D,
        Some(1) => Argon2Type::I,
        Some(2) => Argon2Type::Id,
        _ => return invalid_arg_type(rt, "The type of Argon2 is not known"),
    };
    job::construct(rt, args, "ARGON2REQUEST", Value::UNDEFINED, move || {
        Ok(Output::bytes(kdf::argon2(&Argon2 {
            kind,
            message: &message,
            nonce: &nonce,
            parallelism,
            tag_length,
            memory,
            passes,
            secret: &secret,
            associated_data: &associated_data,
        })?))
    })
}

/// (mode, public key..., private key...)
fn dh_bits(rt: &mut Runtime, args: &Args) -> Result {
    let public = public_arg(rt, args, 1)?;
    let private = private_arg(rt, args, 1 + KEY_ARGS)?;
    job::construct(rt, args, "DERIVEBITSREQUEST", Value::UNDEFINED, move || {
        let public = public.public().expect("no secret key");
        Ok(Output::bytes(ops::diffie_hellman(&private, public)?))
    })
}
