//! Curve25519 and Curve448: EdDSA and X25519/X448. The first is
//! `curve25519-dalek`, audited and widely used; the second is RustCrypto's
//! `ed448-goldilocks`, whose authors say it has had no review.

use crate::random;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ed25519,
    Ed448,
    X25519,
    X448,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Ed25519, Kind::Ed448, Kind::X25519, Kind::X448];

    /// `asymmetricKeyType`
    pub fn name(self) -> &'static str {
        match self {
            Kind::Ed25519 => "ed25519",
            Kind::Ed448 => "ed448",
            Kind::X25519 => "x25519",
            Kind::X448 => "x448",
        }
    }

    /// The `crv` of a JWK, which is also what WebCrypto calls it.
    pub fn jwk_name(self) -> &'static str {
        match self {
            Kind::Ed25519 => "Ed25519",
            Kind::Ed448 => "Ed448",
            Kind::X25519 => "X25519",
            Kind::X448 => "X448",
        }
    }

    pub fn oid(self) -> &'static str {
        match self {
            Kind::X25519 => "1.3.101.110",
            Kind::X448 => "1.3.101.111",
            Kind::Ed25519 => "1.3.101.112",
            Kind::Ed448 => "1.3.101.113",
        }
    }

    /// Bytes of a public key and of a private one.
    pub fn key_len(self) -> usize {
        match self {
            Kind::Ed25519 | Kind::X25519 => 32,
            Kind::Ed448 => 57,
            Kind::X448 => 56,
        }
    }

    pub fn generate(self) -> crate::error::Result<Vec<u8>> {
        random::bytes(self.key_len())
    }

    /// The public key for a private key of the right length.
    pub fn public_key(self, key: &[u8]) -> Option<Vec<u8>> {
        Some(match self {
            Kind::Ed25519 => {
                let key = ed25519_dalek::SigningKey::from_bytes(key.try_into().ok()?);
                key.verifying_key().to_bytes().to_vec()
            }
            Kind::Ed448 => ed448_key(key)?.verifying_key().to_bytes().to_vec(),
            Kind::X25519 => {
                let secret = x25519_dalek::StaticSecret::from(<[u8; 32]>::try_from(key).ok()?);
                x25519_dalek::PublicKey::from(&secret).as_bytes().to_vec()
            }
            Kind::X448 => {
                let mut base = [0; 56];
                base[0] = 5;
                x448::x448_unchecked(key.try_into().ok()?, base).to_vec()
            }
        })
    }

    /// EdDSA over the message itself. Ed25519 with a context is another scheme,
    /// Ed25519ctx; Ed448 always has one.
    pub fn sign(self, key: &[u8], message: &[u8], context: &[u8]) -> Option<Vec<u8>> {
        match self {
            Kind::Ed25519 if !context.is_empty() => {
                ed25519ctx::sign(key.try_into().ok()?, message, context)
            }
            Kind::Ed25519 => {
                use ed25519_dalek::Signer as _;
                let key = ed25519_dalek::SigningKey::from_bytes(key.try_into().ok()?);
                Some(key.sign(message).to_bytes().to_vec())
            }
            Kind::Ed448 => {
                let signature = ed448_key(key)?.sign_ctx(context, message).ok()?;
                Some(signature.to_bytes().to_vec())
            }
            Kind::X25519 | Kind::X448 => None,
        }
    }

    pub fn verify(self, key: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
        let check = || match self {
            Kind::Ed25519 if !context.is_empty() => {
                ed25519ctx::verify(key.try_into().ok()?, message, context, signature)
            }
            Kind::Ed25519 => {
                use ed25519_dalek::Verifier as _;
                let key = ed25519_dalek::VerifyingKey::from_bytes(key.try_into().ok()?).ok()?;
                let signature = ed25519_dalek::Signature::from_slice(signature).ok()?;
                key.verify(message, &signature).ok()
            }
            Kind::Ed448 => {
                let key = ed448_goldilocks::VerifyingKey::from_bytes(key.try_into().ok()?).ok()?;
                let signature = ed448_goldilocks::Signature::from_slice(signature).ok()?;
                key.verify_ctx(&signature, context, message).ok()
            }
            Kind::X25519 | Kind::X448 => None,
        };
        check().is_some()
    }

    /// `None` if the result would be zero, which a peer can force and which is
    /// no secret.
    pub fn diffie_hellman(self, key: &[u8], peer: &[u8]) -> Option<Vec<u8>> {
        match self {
            Kind::X25519 => {
                let secret = x25519_dalek::StaticSecret::from(<[u8; 32]>::try_from(key).ok()?);
                let peer = x25519_dalek::PublicKey::from(<[u8; 32]>::try_from(peer).ok()?);
                let shared = secret.diffie_hellman(&peer);
                shared
                    .was_contributory()
                    .then(|| shared.as_bytes().to_vec())
            }
            Kind::X448 => {
                let shared = x448::x448_unchecked(key.try_into().ok()?, peer.try_into().ok()?);
                let zero = shared.iter().fold(0, |all, b| all | b) == 0;
                (!zero).then(|| shared.to_vec())
            }
            Kind::Ed25519 | Kind::Ed448 => None,
        }
    }
}

fn ed448_key(key: &[u8]) -> Option<ed448_goldilocks::SigningKey> {
    let key: &ed448_goldilocks::EdwardsScalarBytes = key.try_into().ok()?;
    Some(ed448_goldilocks::SigningKey::from(key))
}

/// Ed25519ctx of RFC 8032, which `ed25519-dalek` does not have: Ed25519 with a
/// prefix before everything that is hashed. The arithmetic is the same crate's.
mod ed25519ctx {
    use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
    use curve25519_dalek::scalar::{Scalar, clamp_integer};
    use sha2::{Digest as _, Sha512};
    use zeroize::Zeroizing;

    fn hash(context: &[u8], parts: [&[u8]; 3]) -> Scalar {
        let mut h = Sha512::new();
        h.update(b"SigEd25519 no Ed25519 collisions");
        // Not hashed before, and the length of the context.
        h.update([0, context.len() as u8]);
        h.update(context);
        for part in parts {
            h.update(part);
        }
        Scalar::from_bytes_mod_order_wide(&h.finalize().into())
    }

    pub fn sign(seed: &[u8; 32], message: &[u8], context: &[u8]) -> Option<Vec<u8>> {
        let expanded = Zeroizing::new(<[u8; 64]>::from(Sha512::digest(seed)));
        let (low, prefix) = expanded.split_at(32);
        let secret = Zeroizing::new(clamp_integer(low.try_into().ok()?));
        let secret = Zeroizing::new(Scalar::from_bytes_mod_order(*secret));
        let public = EdwardsPoint::mul_base(&secret).compress();
        let nonce = Zeroizing::new(hash(context, [prefix, message, &[]]));
        let r = EdwardsPoint::mul_base(&nonce).compress();
        let k = hash(context, [r.as_bytes(), public.as_bytes(), message]);
        let s = k * *secret + *nonce;
        Some([r.to_bytes(), s.to_bytes()].concat())
    }

    pub fn verify(key: &[u8; 32], message: &[u8], context: &[u8], signature: &[u8]) -> Option<()> {
        let (r, s) = signature.split_first_chunk::<32>()?;
        let s: Option<Scalar> = Scalar::from_canonical_bytes(s.try_into().ok()?).into();
        let public = CompressedEdwardsY(*key).decompress()?;
        let k = hash(context, [r, key, message]);
        let expected = EdwardsPoint::vartime_double_scalar_mul_basepoint(&k, &-public, &s?);
        (expected.compress().as_bytes() == r).then_some(())
    }
}
