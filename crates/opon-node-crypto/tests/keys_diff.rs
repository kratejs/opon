//! Compares keys and what is done with them with the `node` on PATH, in both
//! directions. Without a `node` the tests pass.
//!
//! `NODE_FIXTURES` may name Node's `test/fixtures/keys`, whose files are then
//! read as well.

use std::io::Write as _;
use std::process::{Command, Stdio};

use opon_node_crypto::error::{CryptoError, ErrorClass};
use opon_node_crypto::hash::HashAlg;
use opon_node_crypto::keys::format::{self, Encoding, Exported};
use opon_node_crypto::keys::ops::{self, Oaep, SignOptions};
use opon_node_crypto::keys::{
    self, Key, KeyDetails, PointFormat, PrivateKey, PublicKey, RsaUse, jwk,
};
use std::sync::Arc;

type Outcome<T> = Result<T, CryptoError>;

fn hex(b: &[u8]) -> String {
    if b.is_empty() {
        return "-".into();
    }
    let digit = |n: u8| char::from(b"0123456789abcdef"[n as usize]);
    b.iter()
        .flat_map(|x| [digit(x >> 4), digit(x & 15)])
        .collect()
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

fn show(r: Outcome<Vec<u8>>) -> String {
    r.map_or_else(|e| error(&e), |v| hex(&v))
}

fn node(args: &[&str], input: &str) -> Option<String> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js/keys.cjs");
    let mut child = Command::new("node")
        .args(["--no-warnings", script])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "node failed");
    Some(String::from_utf8(out.stdout).unwrap())
}

fn details(d: &KeyDetails) -> String {
    let mut parts = Vec::new();
    let mut add = |name: &str, value: Option<String>| {
        parts.extend(value.map(|v| format!("\"{name}\":{v}")));
    };
    let quoted = |s: String| format!("\"{s}\"");
    add("modulusLength", d.modulus_length.map(|n| n.to_string()));
    let exponent = d
        .public_exponent
        .as_ref()
        .map(|e| hex(e).trim_start_matches('0').to_owned());
    add("publicExponent", exponent.map(quoted));
    add("hashAlgorithm", d.hash_algorithm.map(|s| quoted(s.into())));
    add(
        "mgf1HashAlgorithm",
        d.mgf1_hash_algorithm.map(|s| quoted(s.into())),
    );
    add("saltLength", d.salt_length.map(|n| n.to_string()));
    add("divisorLength", d.divisor_length.map(|n| n.to_string()));
    add("namedCurve", d.named_curve.map(|s| quoted(s.into())));
    format!("{{{}}}", parts.join(","))
}

fn json(j: &jwk::Jwk) -> String {
    let mut parts: Vec<_> = j
        .members
        .iter()
        .map(|(n, v)| format!("\"{n}\":\"{v}\""))
        .collect();
    if !j.others.is_empty() {
        let others: Vec<_> = j
            .others
            .iter()
            .map(|[r, d, t]| format!("{{\"r\":\"{r}\",\"d\":\"{d}\",\"t\":\"{t}\"}}"))
            .collect();
        parts.push(format!("\"oth\":[{}]", others.join(",")));
    }
    format!("{{{}}}", parts.join(","))
}

fn exported(r: Outcome<Exported>) -> String {
    show(r.map(|e| match e {
        Exported::Der(d) => d,
        Exported::Pem(p) => p.into_bytes(),
    }))
}

fn describe_public(k: &PublicKey) -> String {
    let key = Key::Public(Arc::new(k.clone()));
    let compressed = if k.type_name() == "ec" {
        show(k.raw(PointFormat::Compressed))
    } else {
        "x".into()
    };
    [
        k.type_name().into(),
        details(&k.details()),
        hex(&format::write_spki(k)),
        jwk::export(&key, false).map_or_else(|e| error(&e), |j| json(&j)),
        show(format::export_public(k, Encoding::Pkcs1).map(|(der, _)| der)),
        show(k.raw(PointFormat::Uncompressed)),
        compressed,
    ]
    .join("\x01")
}

fn describe_private(k: PrivateKey) -> String {
    let k = Arc::new(k);
    let key = Key::Private(k.clone());
    [
        k.public.type_name().into(),
        details(&k.public.details()),
        hex(&format::write_pkcs8(&k)),
        jwk::export(&key, false).map_or_else(|e| error(&e), |j| json(&j)),
        exported(format::export_private(&k, Encoding::Pkcs1, false, None)),
        exported(format::export_private(&k, Encoding::Sec1, false, None)),
        show(k.raw()),
        show(k.raw_seed()),
    ]
    .join("\x01")
}

fn describe(r: Outcome<Key>) -> String {
    match r {
        Err(e) => error(&e),
        Ok(Key::Public(k)) => describe_public(&k),
        Ok(Key::Private(k)) => describe_private(Arc::into_inner(k).unwrap()),
        Ok(Key::Secret(_)) => "secret".into(),
    }
}

fn private(h: &str) -> PrivateKey {
    format::private_from_der(&unhex(h), Some(Encoding::Pkcs8), None).unwrap()
}

fn public(h: &str) -> PublicKey {
    format::public_from_der(&unhex(h), Encoding::Spki).unwrap()
}

/// Just enough JSON for a JWK: string members, and `oth`.
fn member(text: &str, name: &str) -> Option<String> {
    let start = text.find(&format!("\"{name}\":\""))? + name.len() + 4;
    Some(text[start..start + text[start..].find('"')?].to_owned())
}

fn import_jwk(text: &str) -> Outcome<Key> {
    let (main, oth) = text.split_once(",\"oth\":").unwrap_or((text, ""));
    let others: Vec<_> = oth
        .split('{')
        .skip(1)
        .map(|o| ["r", "d", "t"].map(|n| member(o, n)))
        .collect();
    jwk::import(&|name| member(main, name), &others)
}

/// Digest and options from fields 0 to 4 of `f`.
fn sign_options<'a>(
    f: &[&str],
    context: &'a Option<Vec<u8>>,
) -> (Option<HashAlg>, SignOptions<'a>) {
    let number = |s: &str| opt(s).map(|s| s.parse().unwrap());
    let options = SignOptions {
        padding: number(f[1]),
        salt_length: number(f[2]),
        p1363: f[3] == "1",
        context: context.as_deref(),
    };
    (opt(f[0]).map(|n| HashAlg::from_name(n).unwrap()), options)
}

fn oaep<'a>(f: &[&'a str], label: &'a [u8]) -> (i32, Oaep<'a>) {
    (
        f[0].parse().unwrap(),
        Oaep {
            hash: opt(f[1]),
            mgf: opt(f[2]),
            label,
        },
    )
}

/// The answer here, and a line for node to check if there is something to.
fn answer(f: &[&str]) -> (String, Option<String>) {
    let mut check = None;
    let label = |s: &str| opt(s).map(unhex).unwrap_or_default();
    let got = match f[0] {
        "pem" => {
            let (text, pass) = (unhex(f[2]), opt(f[3]).map(unhex));
            describe(if f[1] == "pub" {
                format::public_from_pem(&text, pass.as_deref()).map(|k| Key::Public(Arc::new(k)))
            } else {
                format::private_from_pem(&text, pass.as_deref()).map(|k| Key::Private(Arc::new(k)))
            })
        }
        "der" => {
            let (data, pass) = (unhex(f[3]), opt(f[4]).map(unhex));
            let encoding = match f[2] {
                "spki" => Encoding::Spki,
                "pkcs8" => Encoding::Pkcs8,
                "pkcs1" => Encoding::Pkcs1,
                _ => Encoding::Sec1,
            };
            describe(if f[1] == "pub" {
                format::public_from_der(&data, encoding).map(|k| Key::Public(Arc::new(k)))
            } else {
                format::private_from_der(&data, Some(encoding), pass.as_deref())
                    .map(|k| Key::Private(Arc::new(k)))
            })
        }
        "jwk" => describe(import_jwk(f[1])),
        "sign" => {
            let context = opt(f[7]).map(unhex);
            let (alg, options) = sign_options(&f[3..], &context);
            match ops::sign(&private(f[1]), alg, &unhex(f[8]), &options) {
                Err(e) => error(&e),
                Ok(signature) => {
                    let params = f[2..].join("\t");
                    check = Some(format!("signed\t{params}\t{}", hex(&signature)));
                    "ok".into()
                }
            }
        }
        "verify" => {
            let context = opt(f[6]).map(unhex);
            let (alg, options) = sign_options(&f[2..], &context);
            ops::verify(&public(f[1]), alg, &unhex(f[7]), &unhex(f[8]), &options)
                .map_or_else(|e| error(&e), |ok| ok.to_string())
        }
        "encrypt" => {
            let l = label(f[6]);
            let (padding, options) = oaep(&f[3..], &l);
            match ops::public_encrypt(&public(f[2]), padding, &options, &unhex(f[7])) {
                Err(e) => error(&e),
                Ok(sealed) => {
                    let params = [&[f[1]], &f[3..]].concat().join("\t");
                    check = Some(format!("encrypted\t{params}\t{}", hex(&sealed)));
                    "ok".into()
                }
            }
        }
        "decrypt" => {
            let l = label(f[5]);
            let (padding, options) = oaep(&f[2..], &l);
            show(ops::private_decrypt(
                &private(f[1]),
                padding,
                &options,
                &unhex(f[6]),
            ))
        }
        "privenc" => show(ops::private_encrypt(
            &private(f[1]),
            f[2].parse().unwrap(),
            &unhex(f[3]),
        )),
        "pubdec" => show(ops::public_decrypt(
            &public(f[1]),
            f[2].parse().unwrap(),
            &unhex(f[3]),
        )),
        "dh" => show(ops::diffie_hellman(&private(f[1]), &public(f[2]))),
        "encap" => match ops::encapsulate(&public(f[2])) {
            Err(e) => error(&e),
            Ok((secret, sealed)) => {
                check = Some(format!(
                    "encapsulated\t{}\t{}\t{}",
                    f[1],
                    hex(&secret),
                    hex(&sealed)
                ));
                "ok".into()
            }
        },
        "decap" => show(ops::decapsulate(&private(f[1]), &unhex(f[2]))),
        other => panic!("{other}"),
    };
    (got, check)
}

fn replay(part: &str) {
    let fixtures = std::env::var("NODE_FIXTURES").unwrap_or_default();
    if part == "fixtures" && fixtures.is_empty() {
        println!("NODE_FIXTURES is not set");
        return;
    }
    let Some(cases) = node(&["make", &fixtures, part], "") else {
        return;
    };
    let (mut total, mut bad, mut checks) = (0, Vec::new(), String::new());
    for line in cases.lines() {
        total += 1;
        let mut f: Vec<&str> = line.split('\t').collect();
        let note = if f[0] == "pem" { f.pop().unwrap() } else { "" };
        let expected = f.pop().unwrap();
        let (got, check) = answer(&f);
        if let Some(check) = check {
            checks += &check;
            checks.push('\n');
        }
        if got != expected {
            // Of a long answer, the first part that differs.
            let (a, b): (Vec<_>, Vec<_>) = (
                expected.split('\x01').collect(),
                got.split('\x01').collect(),
            );
            let i = (0..a.len().min(b.len()))
                .find(|&i| a[i] != b[i])
                .unwrap_or(0);
            let cut = |s: &str| s.chars().take(150).collect::<String>();
            let what: Vec<_> = f
                .iter()
                .map(|s| s.chars().take(24).collect::<String>())
                .collect();
            bad.push(format!(
                "{note} {}\n   [{i}] node: {}\n   [{i}] here: {}",
                what.join(" "),
                cut(a[i]),
                cut(b[i])
            ));
        }
    }
    println!("{part}: {total} cases, {} differ", bad.len());
    if !checks.is_empty() {
        let answer = node(&["check"], &checks).unwrap();
        println!("{part}: {}", answer.trim_end());
        if !answer.trim_end().ends_with("bad 0") {
            bad.push(answer);
        }
    }
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

#[test]
fn fixtures() {
    replay("fixtures");
}

#[test]
fn formats() {
    replay("formats");
}

#[test]
fn signing() {
    replay("signing");
}

#[test]
fn using() {
    replay("using");
}

/// Keys made here are keys to node, also when encrypted here.
#[test]
fn generated_keys() {
    let mut lines = String::new();
    let mut add = |key: Outcome<PrivateKey>| {
        let key = key.unwrap();
        let der = hex(&format::write_pkcs8(&key));
        lines += &format!("pair\t{der}\t{}\n", hex(&format::write_spki(&key.public)));
        for (encoding, cipher) in [
            (Encoding::Pkcs8, "aes-256-cbc"),
            (Encoding::Pkcs8, "des-ede3-cbc"),
            (Encoding::Pkcs1, "aes-128-cbc"),
        ] {
            if encoding == Encoding::Pkcs1 && key.public.type_name() != "rsa" {
                continue;
            }
            let locked = format::export_private(&key, encoding, true, Some((cipher, b"pw"))).ok();
            let Some(Exported::Pem(text)) = locked else {
                panic!("not encrypted")
            };
            lines += &format!("locked\t{}\t7077\t{der}\n", hex(text.as_bytes()));
        }
    };
    for bits in [512, 1024, 1025, 2048] {
        add(keys::generate_rsa(bits, 65537, RsaUse::Any));
    }
    add(keys::generate_rsa(1024, 3, RsaUse::Any));
    for curve in keys::ec::CURVE_NAMES {
        add(keys::generate_ec(curve, false));
        add(keys::generate_ec(curve, true));
    }
    add(keys::generate_dsa(1024, Some(160)));
    add(keys::generate_dh(
        keys::modp::DhGroup::named("modp14").unwrap(),
    ));
    for name in [
        "Ed25519",
        "ed448",
        "x25519",
        "x448",
        "ml-kem-512",
        "ml-kem-768",
        "ML-KEM-1024",
        "ml-dsa-44",
        "ml-dsa-65",
        "ml-dsa-87",
        "slh-dsa-sha2-128f",
        "slh-dsa-shake-192f",
    ] {
        add(keys::generate_named(name));
    }
    if let Some(answer) = node(&["check"], &lines) {
        println!("generated: {}", answer.trim_end());
        assert!(answer.trim_end().ends_with("bad 0"), "{answer}");
    }
}
