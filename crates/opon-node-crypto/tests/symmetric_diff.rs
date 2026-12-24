//! Compares hashes, MACs, key derivation and ciphers with the `node` on PATH,
//! error messages included. Without a `node` the tests pass.

use std::process::Command;

use opon_node_crypto::cipher::{Cipher, CipherInfo, CipherOptions, CtsMode};
use opon_node_crypto::error::{CryptoError, ErrorClass};
use opon_node_crypto::hash::{HashAlg, Hasher, one_shot};
use opon_node_crypto::kdf;
use opon_node_crypto::mac::{Hmac, Mac, MacOptions};

fn hex(b: &[u8]) -> String {
    if b.is_empty() {
        "-".into()
    } else {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn opt(s: &str) -> Option<&str> {
    (s != "~").then_some(s)
}

fn num(s: &str) -> Option<usize> {
    opt(s).map(|s| s.parse().unwrap())
}

fn error(e: &CryptoError) -> String {
    let class = match e.class {
        ErrorClass::Error => "Error",
        ErrorClass::TypeError => "TypeError",
        ErrorClass::RangeError => "RangeError",
    };
    format!(
        "!{class}|{}|{}",
        e.code.as_deref().unwrap_or("undefined"),
        e.message
    )
}

fn show(r: Result<Vec<u8>, CryptoError>) -> String {
    r.map_or_else(|e| error(&e), |v| hex(&v))
}

fn cipher(f: &[&str]) -> String {
    let options = CipherOptions {
        auth_tag_length: num(f[5]),
        cts_mode: opt(f[6]).map(|m| match m {
            "CS1" => CtsMode::Cs1,
            "CS2" => CtsMode::Cs2,
            _ => CtsMode::Cs3,
        }),
        xts_ieee: opt(f[7]).map(|m| m == "IEEE"),
    };
    let iv = (f[4] != "null").then(|| unhex(f[4]));
    let mut c = match Cipher::new(f[1] == "1", f[2], &unhex(f[3]), iv.as_deref(), &options) {
        Ok(c) => c,
        Err(e) => return format!("new{}", error(&e)),
    };
    let ok = |r: Result<(), CryptoError>| r.map_or_else(|e| error(&e), |()| "ok".into());
    let steps = f[8].split(';').filter(|s| !s.is_empty()).map(|step| {
        let p: Vec<&str> = step.split(':').collect();
        match p[0] {
            "u" => show(c.update(&unhex(p[1]))),
            "f" => show(c.finish()),
            "t" => show(c.auth_tag().map(<[u8]>::to_vec)),
            "T" => ok(c.set_auth_tag(&unhex(p[1]))),
            "p" => ok(c.set_auto_padding(p[1] == "true")),
            _ => ok(c.set_aad(&unhex(p[1]), num(p[2]))),
        }
    });
    steps.collect::<Vec<_>>().join(";")
}

fn answer(f: &[&str]) -> String {
    match f[0] {
        "hash" => show(
            HashAlg::from_name(f[1])
                .ok_or_else(|| HashAlg::unknown(f[1]))
                .and_then(|alg| {
                    let data = unhex(f[3]);
                    let mut h = Hasher::new(alg, num(f[2]))?;
                    let (a, b) = data.split_at(data.len() / 3);
                    h.update(a);
                    let mut copy = h.copy(None)?.unwrap();
                    copy.update(b);
                    assert_eq!(copy.digest(), one_shot(alg, &data, num(f[2]))?);
                    Ok(copy.digest().to_vec())
                }),
        ),
        "hmac" => show(
            HashAlg::from_name(f[1])
                .ok_or_else(|| HashAlg::invalid(f[1]))
                .and_then(|alg| {
                    Hmac::compute(alg, &unhex(f[2]), &[&unhex(f[3])])
                        .ok_or_else(|| CryptoError::plain("error:00000000:lib(0)::reason(0)"))
                }),
        ),
        "mac" => {
            let bytes = |i: usize| opt(f[i]).map(unhex);
            let (iv, custom, salt) = (bytes(5), bytes(6), bytes(7));
            let options = MacOptions {
                digest: opt(f[3]),
                cipher: opt(f[4]),
                iv: iv.as_deref(),
                customization: custom.as_deref(),
                salt: salt.as_deref(),
                output_length: num(f[8]),
            };
            show(Mac::new(f[1], &unhex(f[2]), &options).map(|mut mac| {
                let data = unhex(f[9]);
                let (a, b) = data.split_at(data.len() / 2);
                mac.update(a);
                mac.update(b);
                mac.finish().unwrap()
            }))
        }
        "pbkdf2" => show(kdf::pbkdf2_digest(f[1]).and_then(|alg| {
            kdf::pbkdf2(
                alg,
                &unhex(f[2]),
                &unhex(f[3]),
                f[4].parse().unwrap(),
                num(f[5]).unwrap(),
            )
        })),
        "hkdf" => {
            let n = num(f[5]).unwrap();
            show(
                kdf::hkdf_digest(f[1], n)
                    .and_then(|alg| kdf::hkdf(alg, &unhex(f[2]), &unhex(f[3]), &unhex(f[4]), n)),
            )
        }
        "scrypt" => {
            let n = |i: usize| f[i].parse::<u64>().unwrap();
            show(
                kdf::ScryptParams::new(n(3), n(4) as u32, n(5) as u32, n(6))
                    .and_then(|p| kdf::scrypt(p, &unhex(f[1]), &unhex(f[2]), n(7) as usize)),
            )
        }
        "argon2" => {
            let n = |i: usize| f[i].parse::<u32>().unwrap();
            show(kdf::argon2(&kdf::Argon2 {
                kind: match f[1] {
                    "argon2d" => kdf::Argon2Type::D,
                    "argon2i" => kdf::Argon2Type::I,
                    _ => kdf::Argon2Type::Id,
                },
                message: &unhex(f[2]),
                nonce: &unhex(f[3]),
                parallelism: n(4),
                tag_length: n(5) as usize,
                memory: n(6),
                passes: n(7),
                secret: &unhex(f[8]),
                associated_data: &unhex(f[9]),
            }))
        }
        "cipher" => cipher(f),
        "info" => {
            let i = CipherInfo::from_name(f[1]).unwrap();
            match i.check_lengths(num(f[2]), num(f[3])) {
                None => "none".into(),
                Some(iv) => {
                    format!(
                        "{},{},{},{iv},{},{}",
                        i.name,
                        i.nid,
                        i.block_size,
                        i.key_len,
                        i.mode.name()
                    )
                }
            }
        }
        _ => unreachable!(),
    }
}

fn replay(part: &str, seed: &str) {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js/symmetric.cjs");
    let Ok(out) = Command::new("node")
        .args(["--no-warnings", script, part, seed])
        .output()
    else {
        return;
    };
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let (mut total, mut bad) = (0, Vec::new());
    for line in text.lines() {
        total += 1;
        let f: Vec<&str> = line.split('\t').collect();
        let (expected, f) = f.split_last().unwrap();
        let got = answer(f);
        // Node gives out the plaintext of GCM-SIV before it knows whether it is
        // authentic; here it stays inside.
        let withheld = f[2].contains("gcm-siv") && {
            let (a, b): (Vec<_>, Vec<_>) =
                (expected.split(';').collect(), got.split(';').collect());
            let end = "Unsupported state or unable to authenticate data";
            a.len() == b.len()
                && b[b.len() - 1].ends_with(end)
                && a.iter().zip(&b).all(|(a, b)| a == b || *b == "-")
        };
        if got != *expected && !withheld {
            let cut = |s: &str| s.chars().take(260).collect::<String>();
            bad.push(format!(
                "{}\n   node: {}\n   here: {}",
                cut(&f.join(" ")),
                cut(expected),
                cut(&got)
            ));
        }
    }
    println!("{part} {seed}: {total} cases, {} differ", bad.len());
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

macro_rules! parts {
    ($($name:ident: $part:literal $seed:literal;)*) => {
        $(#[test] fn $name() { replay($part, $seed); })*
    };
}

parts! {
    hashes: "hashes" "1";
    macs: "macs" "2";
    kdfs: "kdfs" "3";
    ciphers_1: "ciphers" "4";
    ciphers_2: "ciphers" "99";
    cases: "cases" "0";
}
