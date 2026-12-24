//! Elliptic curves in short Weierstrass form: points, ECDH and ECDSA. The
//! arithmetic is that of the RustCrypto curve crates, in constant time where
//! secrets are concerned.

use ecdsa::hazmat::{sign_prehashed_rfc6979, verify_prehashed};
use elliptic_curve::sec1::{FromSec1Point as _, ToSec1Point as _};
use elliptic_curve::{FieldBytes, Group as _, NonZeroScalar, ProjectivePoint};

use crate::random;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Curve {
    P192,
    P224,
    P256,
    P384,
    P521,
    K256,
    Bp256r1,
    Bp256t1,
    Bp384r1,
    Bp384t1,
}

/// The names `crypto.getCurves()` gives.
pub const CURVE_NAMES: &[&str] = &[
    "brainpoolP256r1",
    "brainpoolP256t1",
    "brainpoolP384r1",
    "brainpoolP384t1",
    "prime192v1",
    "prime256v1",
    "secp224r1",
    "secp256k1",
    "secp384r1",
    "secp521r1",
];

/// Runs `$body` with `$C` standing for the curve's type.
macro_rules! with_curve {
    ($curve:expr, $C:ident => $body:expr) => {{
        macro_rules! go {
            ($t:ty) => {{
                type $C = $t;
                $body
            }};
        }
        match $curve {
            Curve::P192 => go!(p192::NistP192),
            Curve::P224 => go!(p224::NistP224),
            Curve::P256 => go!(p256::NistP256),
            Curve::P384 => go!(p384::NistP384),
            Curve::P521 => go!(p521::NistP521),
            Curve::K256 => go!(k256::Secp256k1),
            Curve::Bp256r1 => go!(bp256::BrainpoolP256r1),
            Curve::Bp256t1 => go!(bp256::BrainpoolP256t1),
            Curve::Bp384r1 => go!(bp384::BrainpoolP384r1),
            Curve::Bp384t1 => go!(bp384::BrainpoolP384t1),
        }
    }};
}

/// A point of a curve crate as coordinates; `None` for the one at infinity.
macro_rules! coordinates {
    ($C:ty, $curve:expr, $point:expr) => {{
        let point: ProjectivePoint<$C> = $point;
        if bool::from(point.is_identity()) {
            None
        } else {
            let encoded = elliptic_curve::group::Curve::to_affine(&point).to_sec1_point(false);
            let (x, y) = encoded.as_bytes()[1..].split_at($curve.field_len());
            Some(Point {
                curve: $curve,
                x: x.to_vec(),
                y: y.to_vec(),
            })
        }
    }};
}

/// The other way; the point is known to be on the curve.
macro_rules! projective {
    ($C:ty, $point:expr) => {{
        let bytes = $point.encode(PointFormat::Uncompressed);
        let encoded = elliptic_curve::sec1::Sec1Point::<$C>::from_bytes(&bytes).ok()?;
        let point: Option<elliptic_curve::AffinePoint<$C>> =
            Option::from(elliptic_curve::AffinePoint::<$C>::from_sec1_point(&encoded));
        ProjectivePoint::<$C>::from(point?)
    }};
}

/// How to write a point; the numbers are OpenSSL's `point_conversion_form_t`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointFormat {
    Compressed = 2,
    Uncompressed = 4,
    Hybrid = 6,
}

impl PointFormat {
    pub fn from_number(n: u32) -> Option<Self> {
        match n {
            2 => Some(Self::Compressed),
            4 => Some(Self::Uncompressed),
            6 => Some(Self::Hybrid),
            _ => None,
        }
    }
}

/// A point other than the one at infinity, known to be on its curve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Point {
    pub curve: Curve,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
}

impl Curve {
    /// Any name OpenSSL or Node knows it by, in the case they have it.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "prime192v1" | "P-192" | "secp192r1" => Self::P192,
            "secp224r1" | "P-224" => Self::P224,
            "prime256v1" | "P-256" | "secp256r1" => Self::P256,
            "secp384r1" | "P-384" => Self::P384,
            "secp521r1" | "P-521" => Self::P521,
            "secp256k1" => Self::K256,
            "brainpoolP256r1" => Self::Bp256r1,
            "brainpoolP256t1" => Self::Bp256t1,
            "brainpoolP384r1" => Self::Bp384r1,
            "brainpoolP384t1" => Self::Bp384t1,
            _ => return Self::from_oid(name),
        })
    }

    pub fn from_oid(oid: &str) -> Option<Self> {
        ALL.into_iter().find(|c| c.oid() == oid)
    }

    /// OpenSSL's name.
    pub fn name(self) -> &'static str {
        match self {
            Self::P192 => "prime192v1",
            Self::P224 => "secp224r1",
            Self::P256 => "prime256v1",
            Self::P384 => "secp384r1",
            Self::P521 => "secp521r1",
            Self::K256 => "secp256k1",
            Self::Bp256r1 => "brainpoolP256r1",
            Self::Bp256t1 => "brainpoolP256t1",
            Self::Bp384r1 => "brainpoolP384r1",
            Self::Bp384t1 => "brainpoolP384t1",
        }
    }

    /// The name NIST gave it, which certificates are printed with.
    pub fn nist_name(self) -> Option<&'static str> {
        Some(match self {
            Self::P192 => "P-192",
            Self::P224 => "P-224",
            Self::P256 => "P-256",
            Self::P384 => "P-384",
            Self::P521 => "P-521",
            _ => return None,
        })
    }

    /// The `crv` of a JWK.
    pub fn jwk_name(self) -> Option<&'static str> {
        match self {
            Self::P256 | Self::P384 | Self::P521 => self.nist_name(),
            Self::K256 => Some("secp256k1"),
            _ => None,
        }
    }

    pub fn oid(self) -> &'static str {
        match self {
            Self::P192 => "1.2.840.10045.3.1.1",
            Self::P224 => "1.3.132.0.33",
            Self::P256 => "1.2.840.10045.3.1.7",
            Self::P384 => "1.3.132.0.34",
            Self::P521 => "1.3.132.0.35",
            Self::K256 => "1.3.132.0.10",
            Self::Bp256r1 => "1.3.36.3.3.2.8.1.1.7",
            Self::Bp256t1 => "1.3.36.3.3.2.8.1.1.8",
            Self::Bp384r1 => "1.3.36.3.3.2.8.1.1.11",
            Self::Bp384t1 => "1.3.36.3.3.2.8.1.1.12",
        }
    }

    /// Bytes of a coordinate, and of a number below the order.
    pub fn field_len(self) -> usize {
        match self {
            Self::P192 => 24,
            Self::P224 => 28,
            Self::P256 | Self::K256 | Self::Bp256r1 | Self::Bp256t1 => 32,
            Self::P384 | Self::Bp384r1 | Self::Bp384t1 => 48,
            Self::P521 => 66,
        }
    }

    /// Bits of the order.
    pub fn bits(self) -> usize {
        if self == Self::P521 {
            521
        } else {
            self.field_len() * 8
        }
    }

    /// `key` with the length of the order, if it is one: not 0 and below the
    /// order.
    pub fn private_key(self, key: &[u8]) -> Option<Vec<u8>> {
        let key = pad(key, self.field_len())?;
        with_curve!(self, C => scalar::<C>(&key).map(|_| ()))?;
        Some(key)
    }

    pub fn generate(self) -> crate::error::Result<Vec<u8>> {
        loop {
            let mut key = random::bytes(self.field_len())?;
            if self == Self::P521 {
                key[0] &= 1;
            }
            if let Some(key) = self.private_key(&key) {
                return Ok(key);
            }
        }
    }

    /// The point that belongs to a private key.
    pub fn public_key(self, key: &[u8]) -> Option<Point> {
        with_curve!(self, C => {
            let scalar = scalar::<C>(key)?;
            coordinates!(C, self, ProjectivePoint::<C>::mul_by_generator(&scalar))
        })
    }

    /// Reads a point in any of its formats and checks that it is on the curve.
    pub fn decode(self, data: &[u8]) -> Option<Point> {
        let n = self.field_len();
        let mut plain;
        let data = match data {
            // A hybrid point has the parity of y, which must be right.
            [form @ (6 | 7), rest @ ..] if rest.len() == 2 * n => {
                if rest[2 * n - 1] & 1 != form & 1 {
                    return None;
                }
                plain = data.to_vec();
                plain[0] = 4;
                &plain[..]
            }
            [2..=4, ..] => data,
            _ => return None,
        };
        with_curve!(self, C => {
            let encoded = elliptic_curve::sec1::Sec1Point::<C>::from_bytes(data).ok()?;
            let point: Option<elliptic_curve::AffinePoint<C>> =
                Option::from(elliptic_curve::AffinePoint::<C>::from_sec1_point(&encoded));
            coordinates!(C, self, ProjectivePoint::<C>::from(point?))
        })
    }

    /// The x coordinate of the product of a private key and a point.
    pub fn diffie_hellman(self, key: &[u8], point: &Point) -> Option<Vec<u8>> {
        if point.curve != self {
            return None;
        }
        with_curve!(self, C => {
            let scalar = scalar::<C>(key)?;
            coordinates!(C, self, projective!(C, point) * *scalar).map(|p| p.x)
        })
    }

    /// Signs a digest. The nonce comes from RFC 6979 with fresh random bytes
    /// mixed in, so neither a weak generator nor a fault alone gives the key
    /// away. Returns r and s.
    pub fn sign(self, key: &[u8], digest: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        let extra = random::bytes(32).ok()?;
        with_curve!(self, C => {
            let scalar = scalar::<C>(key)?;
            let (signature, _) = sign_prehashed_rfc6979::<C, sha2::Sha256>(&scalar, digest, &extra);
            let (r, s) = signature.split_bytes();
            Some((r.to_vec(), s.to_vec()))
        })
    }

    pub fn verify(self, point: &Point, digest: &[u8], r: &[u8], s: &[u8]) -> bool {
        let n = self.field_len();
        let (Some(r), Some(s)) = (pad(r, n), pad(s, n)) else {
            return false;
        };
        let check = || {
            with_curve!(self, C => {
                let r = FieldBytes::<C>::try_from(&r[..]).ok()?;
                let s = FieldBytes::<C>::try_from(&s[..]).ok()?;
                // Both s and its negative are right; for secp256k1 the crate takes
                // only the lower one.
                let signature = ecdsa::Signature::<C>::from_scalars(r, s).ok()?.normalize_s();
                verify_prehashed(&projective!(C, point), digest, &signature).ok()
            })
        };
        point.curve == self && check().is_some()
    }
}

const ALL: [Curve; 10] = [
    Curve::P192,
    Curve::P224,
    Curve::P256,
    Curve::P384,
    Curve::P521,
    Curve::K256,
    Curve::Bp256r1,
    Curve::Bp256t1,
    Curve::Bp384r1,
    Curve::Bp384t1,
];

/// `bytes` with zeros in front to `length`, or without some that it has.
pub fn pad(bytes: &[u8], length: usize) -> Option<Vec<u8>> {
    let bytes = crate::asn1::trim(bytes);
    let mut out = vec![0; length.checked_sub(bytes.len())?];
    out.extend_from_slice(bytes);
    Some(out)
}

fn scalar<C: elliptic_curve::CurveArithmetic>(key: &[u8]) -> Option<NonZeroScalar<C>> {
    let bytes = FieldBytes::<C>::try_from(key).ok()?;
    Option::from(NonZeroScalar::<C>::from_repr(bytes))
}

impl Point {
    pub fn encode(&self, format: PointFormat) -> Vec<u8> {
        let odd = self.y.last().is_some_and(|b| b & 1 != 0);
        match format {
            PointFormat::Compressed => [&[2 | u8::from(odd)], &self.x[..]].concat(),
            PointFormat::Uncompressed => [&[4], &self.x[..], &self.y[..]].concat(),
            PointFormat::Hybrid => [&[6 | u8::from(odd)], &self.x[..], &self.y[..]].concat(),
        }
    }
}
