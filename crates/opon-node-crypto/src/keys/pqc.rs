//! ML-KEM (FIPS 203), ML-DSA (FIPS 204) and SLH-DSA (FIPS 205), on RustCrypto's
//! crates. None of the three has had an independent audit.

use rand_core::{TryRng as _, UnwrapErr};
use zeroize::Zeroizing;

use crate::random::{self, SystemRng};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    MlKem512,
    MlKem768,
    MlKem1024,
    MlDsa44,
    MlDsa65,
    MlDsa87,
    /// By the last number of the object identifier, 20 to 31.
    SlhDsa(u8),
}

/// A private key in one of the two forms that are in use.
#[derive(Clone, PartialEq, Eq)]
pub enum Private {
    Seed(Zeroizing<Vec<u8>>),
    /// The key itself; the seed is not known, or does not exist.
    Expanded(Zeroizing<Vec<u8>>),
}

impl Private {
    pub fn seed(&self) -> Option<&[u8]> {
        if let Private::Seed(seed) = self {
            Some(seed)
        } else {
            None
        }
    }

    pub fn expanded(&self) -> Option<&[u8]> {
        if let Private::Expanded(key) = self {
            Some(key)
        } else {
            None
        }
    }
}

impl std::fmt::Debug for Private {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.seed().is_some() {
            "Seed(..)"
        } else {
            "Expanded(..)"
        })
    }
}

#[expect(
    deprecated,
    reason = "keys without their seed exist, and node takes them"
)]
fn ml_dsa_key<P: ml_dsa::MlDsaParams>(private: &Private) -> Option<ml_dsa::ExpandedSigningKey<P>> {
    Some(match private {
        Private::Seed(seed) => {
            ml_dsa::ExpandedSigningKey::<P>::from_seed(seed.as_slice().try_into().ok()?)
        }
        Private::Expanded(key) => {
            ml_dsa::ExpandedSigningKey::<P>::from_expanded(key.as_slice().try_into().ok()?)
        }
    })
}

macro_rules! ml_kem_key {
    ($P:ty, $private:expr) => {
        match $private {
            Private::Seed(seed) => seed
                .as_slice()
                .try_into()
                .ok()
                .map(|seed| ml_kem::DecapsulationKey::<$P>::from_seed(seed)),
            #[expect(deprecated, reason = "as for ML-DSA")]
            Private::Expanded(key) => key
                .as_slice()
                .try_into()
                .ok()
                .and_then(|key| ml_kem::DecapsulationKey::<$P>::from_expanded(key).ok()),
        }
    };
}

const SLH_NAMES: [&str; 12] = [
    "slh-dsa-sha2-128s",
    "slh-dsa-sha2-128f",
    "slh-dsa-sha2-192s",
    "slh-dsa-sha2-192f",
    "slh-dsa-sha2-256s",
    "slh-dsa-sha2-256f",
    "slh-dsa-shake-128s",
    "slh-dsa-shake-128f",
    "slh-dsa-shake-192s",
    "slh-dsa-shake-192f",
    "slh-dsa-shake-256s",
    "slh-dsa-shake-256f",
];

macro_rules! slh {
    ($n:expr, $P:ident => $body:expr) => {{
        macro_rules! go {
            ($t:ident) => {{
                type $P = slh_dsa::$t;
                $body
            }};
        }
        match $n {
            20 => go!(Sha2_128s),
            21 => go!(Sha2_128f),
            22 => go!(Sha2_192s),
            23 => go!(Sha2_192f),
            24 => go!(Sha2_256s),
            25 => go!(Sha2_256f),
            26 => go!(Shake128s),
            27 => go!(Shake128f),
            28 => go!(Shake192s),
            29 => go!(Shake192f),
            30 => go!(Shake256s),
            _ => go!(Shake256f),
        }
    }};
}

macro_rules! ml_dsa {
    ($kind:expr, $P:ident => $body:expr) => {{
        macro_rules! go {
            ($t:ident) => {{
                type $P = ml_dsa::$t;
                $body
            }};
        }
        match $kind {
            Kind::MlDsa44 => go!(MlDsa44),
            Kind::MlDsa65 => go!(MlDsa65),
            _ => go!(MlDsa87),
        }
    }};
}

macro_rules! ml_kem {
    ($kind:expr, $P:ident => $body:expr) => {{
        macro_rules! go {
            ($t:ident) => {{
                type $P = ml_kem::$t;
                $body
            }};
        }
        match $kind {
            Kind::MlKem512 => go!(MlKem512),
            Kind::MlKem768 => go!(MlKem768),
            _ => go!(MlKem1024),
        }
    }};
}

impl Kind {
    pub fn all() -> impl Iterator<Item = Kind> {
        use Kind::*;
        [MlKem512, MlKem768, MlKem1024, MlDsa44, MlDsa65, MlDsa87]
            .into_iter()
            .chain((20..32).map(SlhDsa))
    }

    /// By `asymmetricKeyType`, in any case.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::all().find(|k| k.name().eq_ignore_ascii_case(name))
    }

    pub fn from_oid(oid: &str) -> Option<Self> {
        Self::all().find(|k| k.oid() == oid)
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::MlKem512 => "ml-kem-512",
            Kind::MlKem768 => "ml-kem-768",
            Kind::MlKem1024 => "ml-kem-1024",
            Kind::MlDsa44 => "ml-dsa-44",
            Kind::MlDsa65 => "ml-dsa-65",
            Kind::MlDsa87 => "ml-dsa-87",
            Kind::SlhDsa(n) => SLH_NAMES[usize::from(n) - 20],
        }
    }

    /// The `alg` of a JWK.
    pub fn jwk_name(self) -> String {
        match self {
            // The size letters stay small: SLH-DSA-SHA2-128f.
            Kind::SlhDsa(_) => {
                let (head, size) = self.name().split_at(self.name().len() - 1);
                head.to_ascii_uppercase() + size
            }
            _ => self.name().to_ascii_uppercase(),
        }
    }

    pub fn oid(self) -> String {
        match self {
            Kind::MlKem512 => "2.16.840.1.101.3.4.4.1".into(),
            Kind::MlKem768 => "2.16.840.1.101.3.4.4.2".into(),
            Kind::MlKem1024 => "2.16.840.1.101.3.4.4.3".into(),
            Kind::MlDsa44 => "2.16.840.1.101.3.4.3.17".into(),
            Kind::MlDsa65 => "2.16.840.1.101.3.4.3.18".into(),
            Kind::MlDsa87 => "2.16.840.1.101.3.4.3.19".into(),
            Kind::SlhDsa(n) => format!("2.16.840.1.101.3.4.3.{n}"),
        }
    }

    pub fn is_kem(self) -> bool {
        matches!(self, Kind::MlKem512 | Kind::MlKem768 | Kind::MlKem1024)
    }

    /// Bytes of the seed a private key can be made from; SLH-DSA has none.
    pub fn seed_len(self) -> Option<usize> {
        match self {
            Kind::MlKem512 | Kind::MlKem768 | Kind::MlKem1024 => Some(64),
            Kind::MlDsa44 | Kind::MlDsa65 | Kind::MlDsa87 => Some(32),
            Kind::SlhDsa(_) => None,
        }
    }

    /// Bytes of the private key itself.
    pub fn expanded_len(self) -> usize {
        match self {
            Kind::MlKem512 => 1632,
            Kind::MlKem768 => 2400,
            Kind::MlKem1024 => 3168,
            Kind::MlDsa44 => 2560,
            Kind::MlDsa65 => 4032,
            Kind::MlDsa87 => 4896,
            Kind::SlhDsa(_) => 2 * self.public_len(),
        }
    }

    pub fn public_len(self) -> usize {
        match self {
            Kind::MlKem512 => 800,
            Kind::MlKem768 => 1184,
            Kind::MlKem1024 => 1568,
            Kind::MlDsa44 => 1312,
            Kind::MlDsa65 => 1952,
            Kind::MlDsa87 => 2592,
            Kind::SlhDsa(20 | 21 | 26 | 27) => 32,
            Kind::SlhDsa(22 | 23 | 28 | 29) => 48,
            Kind::SlhDsa(_) => 64,
        }
    }

    pub fn generate(self) -> crate::error::Result<Private> {
        if let Some(length) = self.seed_len() {
            return Ok(Private::Seed(Zeroizing::new(random::bytes(length)?)));
        }
        let Kind::SlhDsa(n) = self else {
            unreachable!("all others have seeds")
        };
        let secret = Zeroizing::new(random::bytes(3 * self.public_len() / 2)?);
        let third = secret.len() / 3;
        let key = slh!(n, P => {
            slh_dsa::SigningKey::<P>::slh_keygen_internal(
                &secret[..third],
                &secret[third..2 * third],
                &secret[2 * third..],
            )
            .to_vec()
        });
        Ok(Private::Expanded(Zeroizing::new(key)))
    }

    /// The public key; `None` if the private one is not sound.
    pub fn public_key(self, private: &Private) -> Option<Vec<u8>> {
        match self {
            // The second half of the private key is the public one.
            Kind::SlhDsa(_) => {
                let key = private
                    .expanded()
                    .filter(|k| k.len() == self.expanded_len())?;
                Some(key[key.len() / 2..].to_vec())
            }
            Kind::MlDsa44 | Kind::MlDsa65 | Kind::MlDsa87 => ml_dsa!(self, P => {
                Some(ml_dsa_key::<P>(private)?.verifying_key().encode().to_vec())
            }),
            _ => ml_kem!(self, P => {
                use ml_kem::KeyExport as _;
                Some(ml_kem_key!(P, private)?.encapsulation_key().to_bytes().to_vec())
            }),
        }
    }

    /// Whether `public` can be a key: ML-KEM checks more than the length.
    pub fn is_public_key(self, public: &[u8]) -> bool {
        public.len() == self.public_len()
            && (!self.is_kem()
                || ml_kem!(self, P => {
                    public.try_into().is_ok_and(|k| ml_kem::EncapsulationKey::<P>::new(k).is_ok())
                }))
    }

    /// Signs with fresh randomness mixed in. `context` has at most 255 bytes.
    pub fn sign(self, private: &Private, message: &[u8], context: &[u8]) -> Option<Vec<u8>> {
        let mut extra = Zeroizing::new([0u8; 32]);
        SystemRng.try_fill_bytes(&mut extra[..]).ok()?;
        match self {
            Kind::SlhDsa(n) => slh!(n, P => {
                let key = slh_dsa::SigningKey::<P>::try_from(private.expanded()?).ok()?;
                let extra = &extra[..self.public_len() / 2];
                Some(key.try_sign_with_context(message, context, Some(extra)).ok()?.to_vec())
            }),
            Kind::MlDsa44 | Kind::MlDsa65 | Kind::MlDsa87 => ml_dsa!(self, P => {
                let key = ml_dsa_key::<P>(private)?;
                let signature = key.sign_randomized(message, context, &mut SystemRng).ok()?;
                Some(signature.encode().to_vec())
            }),
            _ => None,
        }
    }

    pub fn verify(self, public: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
        let check = || match self {
            Kind::SlhDsa(n) => slh!(n, P => {
                let key = slh_dsa::VerifyingKey::<P>::try_from(public).ok()?;
                let signature = slh_dsa::Signature::<P>::try_from(signature).ok()?;
                key.try_verify_with_context(message, context, &signature).ok()
            }),
            Kind::MlDsa44 | Kind::MlDsa65 | Kind::MlDsa87 => ml_dsa!(self, P => {
                let key = ml_dsa::VerifyingKey::<P>::decode(public.try_into().ok()?);
                let signature = ml_dsa::Signature::<P>::decode(signature.try_into().ok()?)?;
                key.verify_with_context(message, context, &signature).then_some(())
            }),
            _ => None,
        };
        check().is_some()
    }

    /// A shared secret and its encryption.
    pub fn encapsulate(self, public: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        use ml_kem::kem::Encapsulate as _;
        if !self.is_kem() {
            return None;
        }
        ml_kem!(self, P => {
            let key = ml_kem::EncapsulationKey::<P>::new(public.try_into().ok()?).ok()?;
            let (sealed, secret) = key.encapsulate_with_rng(&mut UnwrapErr(SystemRng));
            Some((secret.to_vec(), sealed.to_vec()))
        })
    }

    /// `None` if the length is wrong. Anything else that is wrong gives another
    /// secret, as the standard has it.
    pub fn decapsulate(self, private: &Private, sealed: &[u8]) -> Option<Vec<u8>> {
        use ml_kem::kem::Decapsulate as _;
        if !self.is_kem() {
            return None;
        }
        ml_kem!(self, P => {
            let key = ml_kem_key!(P, private)?;
            Some(key.decapsulate(sealed.try_into().ok()?).to_vec())
        })
    }
}
