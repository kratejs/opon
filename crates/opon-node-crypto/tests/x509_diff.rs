//! Compares certificates, SPKAC, PKCS #12, Diffie-Hellman groups and primes
//! with the `node` on PATH. `NODE_TEST_FIXTURES` names Node's `test/fixtures`;
//! without it only the groups are compared.

use std::process::Command;

use opon_node_crypto::error::{CryptoError, ErrorClass};
use opon_node_crypto::hash::HashAlg;
use opon_node_crypto::keys::format::write_spki;
use opon_node_crypto::keys::modp::{self, DhGroup};
use opon_node_crypto::x509::{Certificate, LegacyKey, pkcs12, spkac};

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

fn string(s: &str) -> String {
    String::from_utf8(unhex(s)).unwrap()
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

fn or_tilde(s: Option<String>) -> String {
    s.unwrap_or_else(|| "~".into())
}

fn describe(x: &Certificate) -> String {
    let date = |t: Option<i64>| t.map_or("NaN".into(), |t| (t * 1000).to_string());
    let usage = x.extended_key_usage().map(|u| {
        format!(
            "[{}]",
            u.iter()
                .map(|o| format!("\"{o}\""))
                .collect::<Vec<_>>()
                .join(",")
        )
    });
    let legacy = match x.legacy_key() {
        LegacyKey::Rsa {
            modulus,
            bits,
            exponent,
            pubkey,
        } => {
            format!("{modulus},{bits},{exponent},{},~,~", hex(&pubkey))
        }
        LegacyKey::Ec {
            bits,
            pubkey,
            asn1_curve,
            nist_curve,
        } => {
            format!(
                "~,{bits},~,{},{asn1_curve},{}",
                hex(&pubkey),
                nist_curve.unwrap_or("~")
            )
        }
        LegacyKey::Other => "~,~,~,~,~,~".into(),
    };
    let fields = [
        x.subject(),
        x.issuer(),
        or_tilde(x.subject_alt_name()),
        or_tilde(x.info_access()),
        x.valid_from(),
        x.valid_to(),
        x.serial_number(),
        or_tilde(x.signature_algorithm().map(str::to_owned)),
        or_tilde(x.signature_algorithm_oid()),
        x.is_ca().to_string(),
        or_tilde(usage),
        x.fingerprint(HashAlg::Sha1),
        x.fingerprint(HashAlg::Sha256),
        x.fingerprint(HashAlg::Sha512),
        date(x.valid_from_unix()),
        date(x.valid_to_unix()),
        x.pem(),
        x.public_key()
            .map_or_else(|e| error(&e), |k| hex(&write_spki(&k))),
        legacy,
    ];
    fields.map(|f| hex(f.as_bytes())).join(",")
}

fn certificate(h: &str) -> Certificate {
    Certificate::from_der(&unhex(h)).unwrap()
}

/// How many of the last fields are answers.
fn answer(f: &[&str]) -> Vec<String> {
    let found = |r: Result<Option<String>, CryptoError>| r.map_or_else(|e| error(&e), or_tilde);
    match f[0] {
        "cert" => {
            vec![Certificate::parse(&unhex(f[1])).map_or_else(|e| error(&e), |x| describe(&x))]
        }
        "issued" => {
            let (a, b) = (certificate(f[1]), certificate(f[2]));
            vec![format!(
                "{},{}",
                a.check_issued(&b),
                a.verify(&b.public_key().unwrap())
            )]
        }
        "host" => {
            let (x, name, flags) = (certificate(f[1]), string(f[2]), f[3].parse().unwrap());
            vec![
                found(x.check_host(&name, flags)),
                found(x.check_email(&name, flags)),
            ]
        }
        "ip" => vec![found(certificate(f[1]).check_ip(&string(f[2])))],
        "p12" => {
            let phrase = (f[2] != "~").then(|| unhex(f[2]));
            let read = pkcs12::parse(&unhex(f[1]), phrase.as_deref());
            vec![read.map_or_else(
                |e| error(&e),
                |p| {
                    if p.key.is_some() && p.certificate.is_some() {
                        "ok".into()
                    } else {
                        format!("{p:?}")
                    }
                },
            )]
        }
        "spkac" => {
            let data = unhex(f[1]);
            vec![format!(
                "{},{},{}",
                spkac::verify(&data),
                hex(spkac::export_public_key(&data)
                    .unwrap_or_default()
                    .as_bytes()),
                hex(&spkac::export_challenge(&data).unwrap_or_default()),
            )]
        }
        "dhcheck" => {
            let g: u32 = f[2].parse().unwrap();
            let group = DhGroup::new(&unhex(f[1]), &g.to_be_bytes());
            vec![group.map_or_else(|e| error(&e), |g| g.check().to_string())]
        }
        "dhnamed" => {
            let (group, key) = (DhGroup::named(f[1]).unwrap(), unhex(f[2]));
            let secret = group.compute(&key, &unhex(f[3]));
            vec![
                hex(&group.public_key(&key).unwrap()),
                secret.map_or_else(|e| error(&e), |s| hex(&s)),
            ]
        }
        "prime" => vec![modp::is_prime(&unhex(f[1])).to_string()],
        other => panic!("{other}"),
    }
}

/// `a` from shortly before where it differs from `b`.
fn cut(a: &str, b: &str) -> String {
    let same = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    a.chars().skip(same.saturating_sub(30)).take(110).collect()
}

fn replay(part: &str) {
    let fixtures = std::env::var("NODE_TEST_FIXTURES").unwrap_or_default();
    if fixtures.is_empty() && part != "groups" {
        println!("NODE_TEST_FIXTURES is not set");
        return;
    }
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js/x509.cjs");
    let dir = if fixtures.is_empty() {
        "/nonexistent"
    } else {
        &fixtures
    };
    let Ok(out) = Command::new("node")
        .args(["--no-warnings", script, part, dir])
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
        let got = answer(&f);
        let expected = &f[f.len() - got.len()..];
        for (e, g) in expected.iter().zip(&got) {
            if e != g {
                // Of a certificate, the field that differs.
                let (a, b): (Vec<_>, Vec<_>) = (e.split(',').collect(), g.split(',').collect());
                let i = (0..a.len().min(b.len()))
                    .find(|&i| a[i] != b[i])
                    .unwrap_or(0);
                let readable = |s: &str| {
                    let plain = f[0] == "cert" && !s.starts_with('!');
                    if plain {
                        String::from_utf8_lossy(&unhex(s)).into_owned()
                    } else {
                        s.into()
                    }
                };
                let what: Vec<_> = f[1..f.len() - got.len()]
                    .iter()
                    .map(|s| {
                        s.chars()
                            .rev()
                            .take(20)
                            .collect::<Vec<_>>()
                            .iter()
                            .rev()
                            .collect::<String>()
                    })
                    .collect();
                bad.push(format!(
                    "{} {}\n   [{i}] node: {}\n   [{i}] here: {}",
                    f[0],
                    what.join(" "),
                    cut(&readable(a[i]), &readable(b[i])),
                    cut(&readable(b[i]), &readable(a[i]))
                ));
            }
        }
    }
    println!("{part}: {total} cases, {} differ", bad.len());
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

#[test]
fn certificates() {
    replay("certificates");
}

#[test]
fn hosts() {
    replay("hosts");
}

#[test]
fn odd() {
    replay("odd");
}

#[test]
fn groups() {
    replay("groups");
}
