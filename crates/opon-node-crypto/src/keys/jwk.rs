//! JSON Web Keys.

use super::ec::pad;
use super::rsa::{RsaPrivate, RsaPublic};
use super::{Curve, Key, PrivateKey, PublicKey, RsaUse, Secret, cfrg, invalid_curve, pqc};
use crate::error::{CryptoError, ErrorClass, Result};
use crate::pem;

use std::sync::Arc;
use zeroize::Zeroizing;

pub fn encode_base64url(data: &[u8]) -> String {
    let text = pem::encode_base64(data).replace('+', "-").replace('/', "_");
    text.trim_end_matches('=').to_owned()
}

/// Takes both alphabets, with or without padding.
pub fn decode_base64url(text: &str) -> Option<Vec<u8>> {
    let text = text
        .trim_end_matches('=')
        .replace('-', "+")
        .replace('_', "/");
    let padding = ["", "", "==", "="]
        .get(text.len() % 4)
        .filter(|_| text.len() % 4 != 1)?;
    pem::decode_base64(&(text + padding))
}

/// The members in the order Node writes them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Jwk {
    pub members: Vec<(&'static str, String)>,
    /// `oth`: `r`, `d` and `t` of every prime of an RSA key after the second.
    pub others: Vec<[String; 3]>,
}

fn unsupported(message: &str) -> CryptoError {
    CryptoError::node(
        ErrorClass::Error,
        "ERR_CRYPTO_JWK_UNSUPPORTED_KEY_TYPE",
        message,
    )
}

/// `export({ format: 'jwk' })`. With `pss` a key for RSASSA-PSS is written like
/// any other RSA key, as WebCrypto has it.
pub fn export(key: &Key, pss: bool) -> Result<Jwk> {
    let member = |name: &'static str, data: &[u8]| (name, encode_base64url(data));
    let Some(public) = key.public() else {
        let Key::Secret(bytes) = key else {
            return Err(unsupported("Unsupported JWK Key Type."));
        };
        let members = vec![("kty", "oct".into()), member("k", bytes)];
        return Ok(Jwk {
            members,
            ..Jwk::default()
        });
    };
    let secret = key.private().map(|k| &k.secret);
    let mut jwk = Vec::new();
    let mut others = Vec::new();
    match public {
        PublicKey::Rsa(rsa, usage) if pss || *usage == RsaUse::Any => {
            jwk.extend([
                ("kty", "RSA".into()),
                member("n", &rsa.n),
                member("e", &rsa.e),
            ]);
            if let Some(Secret::Rsa(k)) = secret {
                let parts = [
                    ("d", &k.d),
                    ("p", &k.p),
                    ("q", &k.q),
                    ("dp", &k.dp),
                    ("dq", &k.dq),
                ];
                jwk.extend(parts.map(|(name, n)| member(name, n)));
                jwk.push(member("qi", &k.qi));
                let text = |n: &Zeroizing<Vec<u8>>| encode_base64url(n);
                others = k
                    .others
                    .iter()
                    .map(|o| [text(&o[0]), text(&o[1]), text(&o[2])])
                    .collect();
            }
        }
        PublicKey::Ec { point, .. } => {
            let Some(name) = point.curve.jwk_name() else {
                return Err(CryptoError::node(
                    ErrorClass::Error,
                    "ERR_CRYPTO_JWK_UNSUPPORTED_CURVE",
                    format!("Unsupported JWK EC curve: {}.", point.curve.name()),
                ));
            };
            jwk.extend([
                ("kty", "EC".into()),
                member("x", &point.x),
                member("y", &point.y),
            ]);
            jwk.push(("crv", name.into()));
            if let Some(Secret::Bytes(d)) = secret {
                jwk.push(member("d", d));
            }
        }
        PublicKey::Cfrg(kind, x) => {
            let crv = ("crv", kind.jwk_name().into());
            jwk.extend([("kty", "OKP".into()), crv, member("x", x)]);
            if let Some(Secret::Bytes(d)) = secret {
                jwk.push(member("d", d));
            }
        }
        PublicKey::Pqc(kind, public) => {
            let alg = ("alg", kind.jwk_name());
            jwk.extend([("kty", "AKP".into()), alg, member("pub", public)]);
            match secret {
                Some(Secret::Pqc(pqc::Private::Seed(seed))) => jwk.push(member("priv", seed)),
                Some(Secret::Pqc(pqc::Private::Expanded(k))) if kind.seed_len().is_none() => {
                    jwk.push(member("priv", k));
                }
                Some(_) => {
                    return Err(CryptoError::failed("key does not have an available seed"));
                }
                None => {}
            }
        }
        _ => return Err(unsupported("Unsupported JWK Key Type.")),
    }
    Ok(Jwk {
        members: jwk,
        others,
    })
}

fn invalid(message: impl Into<String>) -> CryptoError {
    CryptoError::node(ErrorClass::TypeError, "ERR_CRYPTO_INVALID_JWK", message)
}

/// Makes a key from the members that `get` looks up. It is private if the JWK
/// has a private part. `others` are the entries of `oth`, with `None` for a
/// member that is missing.
pub fn import(get: &dyn Fn(&str) -> Option<String>, others: &[[Option<String>; 3]]) -> Result<Key> {
    let bytes = |name: &str| get(name).and_then(|v| decode_base64url(&v));
    let kty = get("kty").ok_or_else(|| invalid("Invalid JWK format"))?;
    let bad = || invalid(format!("Invalid JWK {kty} key"));
    let need = |name: &str| bytes(name).ok_or_else(bad);
    let private = |key: Option<PrivateKey>, public: &PublicKey| {
        // The two parts must be of one key.
        key.filter(|k| k.public == *public)
            .map(|k| Key::Private(Arc::new(k)))
            .ok_or_else(bad)
    };
    match kty.as_str() {
        "oct" => Ok(Key::secret(&bytes("k").ok_or_else(bad)?)),
        "RSA" => {
            let public = RsaPublic::new(&need("n")?, &need("e")?);
            if get("d").is_none() {
                return Ok(Key::Public(Arc::new(PublicKey::Rsa(public, RsaUse::Any))));
            }
            let parts = ["d", "p", "q", "dp", "dq", "qi"].map(|n| need(n).map(Zeroizing::new));
            let mut values = Vec::new();
            for part in parts {
                values.push(part?);
            }
            let [d, p, q, dp, dq, qi] = &values[..] else {
                return Err(bad());
            };
            let mut key = RsaPrivate::new(public, [d, p, q, dp, dq, qi]);
            for other in others {
                let mut parts = Vec::new();
                for part in other {
                    let part = part.as_deref().and_then(decode_base64url).ok_or_else(bad)?;
                    parts.push(Zeroizing::new(part));
                }
                key.others.push(parts.try_into().map_err(|_| bad())?);
            }
            Ok(Key::Private(Arc::new(PrivateKey::from_rsa(
                key,
                RsaUse::Any,
            ))))
        }
        "EC" => {
            let crv = get("crv").ok_or_else(bad)?;
            let curve = Curve::from_name(&crv).filter(|c| c.jwk_name().is_some());
            let curve = curve.ok_or_else(invalid_curve)?;
            let n = curve.field_len();
            let (x, y) = (pad(&need("x")?, n), pad(&need("y")?, n));
            let (Some(x), Some(y)) = (x, y) else {
                return Err(bad());
            };
            let point = curve
                .decode(&[&[4], &x[..], &y[..]].concat())
                .ok_or_else(bad)?;
            let public = PublicKey::Ec {
                point,
                explicit: false,
            };
            if get("d").is_none() {
                return Ok(Key::Public(Arc::new(public)));
            }
            private(
                PrivateKey::from_ec(curve, &Zeroizing::new(need("d")?), false),
                &public,
            )
        }
        "OKP" => {
            let crv = get("crv").ok_or_else(bad)?;
            let kind = cfrg::Kind::ALL
                .into_iter()
                .find(|k| k.jwk_name() == crv)
                .ok_or_else(bad)?;
            let x = Some(need("x")?)
                .filter(|x| x.len() == kind.key_len())
                .ok_or_else(bad)?;
            let public = PublicKey::Cfrg(kind, x);
            if get("d").is_none() {
                return Ok(Key::Public(Arc::new(public)));
            }
            // OpenSSL makes the public key anew and does not look at `x`.
            let d = Zeroizing::new(need("d")?);
            let key = Some(&d).filter(|d| d.len() == kind.key_len());
            let key = key
                .and_then(|d| PrivateKey::from_cfrg(kind, d))
                .ok_or_else(bad)?;
            Ok(Key::Private(Arc::new(key)))
        }
        "AKP" => {
            let alg = get("alg").ok_or_else(bad)?;
            let kind = pqc::Kind::all()
                .find(|k| k.jwk_name() == alg)
                .ok_or_else(|| invalid("Unsupported JWK AKP \"alg\""))?;
            let given = need("pub")?;
            if !kind.is_public_key(&given) {
                return Err(bad());
            }
            let public = PublicKey::Pqc(kind, given);
            if get("priv").is_none() {
                return Ok(Key::Public(Arc::new(public)));
            }
            let secret = Zeroizing::new(need("priv")?);
            let secret = match kind.seed_len() {
                Some(n) if n != secret.len() => return Err(bad()),
                Some(_) => pqc::Private::Seed(secret),
                None => pqc::Private::Expanded(secret),
            };
            private(PrivateKey::from_pqc(kind, secret), &public)
        }
        other => Err(invalid(format!("{other} is not a supported JWK key type"))),
    }
}
