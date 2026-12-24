//! Hash functions, by OpenSSL's names.

use digest::array::Array;
use digest::typenum::{U24, U36, U64};
use digest::{Digest, ExtendableOutput, FixedOutput, HashMarker, Update, XofReader};
use digest::{Output, OutputSizeUser, common::BlockSizeUser};

use crate::error::{CryptoError, Result, ossl};
use crate::sponge::{self, Sponge};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HashAlg {
    Md5,
    Md5Sha1,
    Sha1,
    Sha224,
    Sha256,
    Sha256_192,
    Sha384,
    Sha512,
    Sha512_224,
    Sha512_256,
    Sha3_224,
    Sha3_256,
    Sha3_384,
    Sha3_512,
    Keccak224,
    Keccak256,
    Keccak384,
    Keccak512,
    Shake128,
    Shake256,
    KeccakKmac128,
    KeccakKmac256,
    Blake2b512,
    Blake2s256,
    Ripemd160,
    Sm3,
}

/// `crypto.getHashes()`.
pub const HASH_NAMES: &[&str] = include!("hash_names.in");

/// MD5 and SHA-1 side by side, as TLS before 1.2 signs.
#[derive(Clone, Default)]
pub struct Md5Sha1(md5::Md5, sha1::Sha1);

impl HashMarker for Md5Sha1 {}
impl OutputSizeUser for Md5Sha1 {
    type OutputSize = U36;
}
impl BlockSizeUser for Md5Sha1 {
    type BlockSize = U64;
}
impl Update for Md5Sha1 {
    fn update(&mut self, data: &[u8]) {
        Update::update(&mut self.0, data);
        Update::update(&mut self.1, data);
    }
}
impl FixedOutput for Md5Sha1 {
    fn finalize_into(self, out: &mut Output<Self>) {
        out[..16].copy_from_slice(&self.0.finalize());
        out[16..].copy_from_slice(&self.1.finalize());
    }
}

/// SHA-256 cut to 192 bits.
#[derive(Clone, Default)]
pub struct Sha256_192(sha2::Sha256);

impl HashMarker for Sha256_192 {}
impl OutputSizeUser for Sha256_192 {
    type OutputSize = U24;
}
impl BlockSizeUser for Sha256_192 {
    type BlockSize = U64;
}
impl Update for Sha256_192 {
    fn update(&mut self, data: &[u8]) {
        Update::update(&mut self.0, data);
    }
}
impl FixedOutput for Sha256_192 {
    fn finalize_into(self, out: &mut Output<Self>) {
        let full = self.0.finalize();
        *out = Array::try_from(&full[..24]).unwrap_or_default();
    }
}

/// Runs `$body` with `$D` standing for the RustCrypto type of a hash of fixed
/// length, or `$xof` for the others.
#[macro_export]
#[doc(hidden)]
macro_rules! with_digest {
    ($alg:expr, $D:ident => $body:expr, xof => $xof:expr) => {{
        use $crate::hash::HashAlg as A;
        macro_rules! go {
            ($t:ty) => {{
                type $D = $t;
                $body
            }};
        }
        match $alg {
            A::Md5 => go!(md5::Md5),
            A::Md5Sha1 => go!($crate::hash::Md5Sha1),
            A::Sha1 => go!(sha1::Sha1),
            A::Sha224 => go!(sha2::Sha224),
            A::Sha256 => go!(sha2::Sha256),
            A::Sha256_192 => go!($crate::hash::Sha256_192),
            A::Sha384 => go!(sha2::Sha384),
            A::Sha512 => go!(sha2::Sha512),
            A::Sha512_224 => go!(sha2::Sha512_224),
            A::Sha512_256 => go!(sha2::Sha512_256),
            A::Sha3_224 => go!(sha3::Sha3_224),
            A::Sha3_256 => go!(sha3::Sha3_256),
            A::Sha3_384 => go!(sha3::Sha3_384),
            A::Sha3_512 => go!(sha3::Sha3_512),
            A::Keccak224 => go!(sha3::Keccak224),
            A::Keccak256 => go!(sha3::Keccak256),
            A::Keccak384 => go!(sha3::Keccak384),
            A::Keccak512 => go!(sha3::Keccak512),
            A::Blake2b512 => go!(blake2::Blake2b512),
            A::Blake2s256 => go!(blake2::Blake2s256),
            A::Ripemd160 => go!(ripemd::Ripemd160),
            A::Sm3 => go!(sm3::Sm3),
            A::Shake128 | A::Shake256 | A::KeccakKmac128 | A::KeccakKmac256 => $xof,
        }
    }};
}

impl HashAlg {
    /// Looks a name up as OpenSSL does: aliases, object identifiers, any case.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        // Signature algorithms stand for their hash.
        let base = match name.strip_prefix("rsa-") {
            Some("sha1-2") => "sha1",
            Some(rest) => rest,
            None => name.strip_suffix("withrsaencryption").unwrap_or(&name),
        };
        Some(match base {
            "md5" | "ssl3-md5" | "1.2.840.113549.2.5" => Self::Md5,
            "md5-sha1" => Self::Md5Sha1,
            "sha1" | "sha-1" | "ssl3-sha1" | "1.3.14.3.2.26" => Self::Sha1,
            "sha224" | "sha-224" | "sha2-224" | "2.16.840.1.101.3.4.2.4" => Self::Sha224,
            "sha256" | "sha-256" | "sha2-256" | "2.16.840.1.101.3.4.2.1" => Self::Sha256,
            "sha256-192" | "sha-256/192" | "sha2-256/192" => Self::Sha256_192,
            "sha384" | "sha-384" | "sha2-384" | "2.16.840.1.101.3.4.2.2" => Self::Sha384,
            "sha512" | "sha-512" | "sha2-512" | "2.16.840.1.101.3.4.2.3" => Self::Sha512,
            "sha512-224"
            | "sha512/224"
            | "sha-512/224"
            | "sha2-512/224"
            | "2.16.840.1.101.3.4.2.5" => Self::Sha512_224,
            "sha512-256"
            | "sha512/256"
            | "sha-512/256"
            | "sha2-512/256"
            | "2.16.840.1.101.3.4.2.6" => Self::Sha512_256,
            "sha3-224" | "2.16.840.1.101.3.4.2.7" | "id-rsassa-pkcs1-v1_5-with-sha3-224" => {
                Self::Sha3_224
            }
            "sha3-256" | "2.16.840.1.101.3.4.2.8" | "id-rsassa-pkcs1-v1_5-with-sha3-256" => {
                Self::Sha3_256
            }
            "sha3-384" | "2.16.840.1.101.3.4.2.9" | "id-rsassa-pkcs1-v1_5-with-sha3-384" => {
                Self::Sha3_384
            }
            "sha3-512" | "2.16.840.1.101.3.4.2.10" | "id-rsassa-pkcs1-v1_5-with-sha3-512" => {
                Self::Sha3_512
            }
            "keccak-224" => Self::Keccak224,
            "keccak-256" => Self::Keccak256,
            "keccak-384" => Self::Keccak384,
            "keccak-512" => Self::Keccak512,
            "shake128" | "shake-128" | "2.16.840.1.101.3.4.2.11" => Self::Shake128,
            "shake256" | "shake-256" | "2.16.840.1.101.3.4.2.12" => Self::Shake256,
            "keccak-kmac-128" | "keccak-kmac128" => Self::KeccakKmac128,
            "keccak-kmac-256" | "keccak-kmac256" => Self::KeccakKmac256,
            "blake2b512" | "blake2b-512" | "1.3.6.1.4.1.1722.12.2.1.16" => Self::Blake2b512,
            "blake2s256" | "blake2s-256" | "1.3.6.1.4.1.1722.12.2.2.8" => Self::Blake2s256,
            "ripemd160" | "ripemd-160" | "ripemd" | "rmd160" | "ripemd160withrsa"
            | "1.3.36.3.2.1" => Self::Ripemd160,
            "sm3" | "1.2.156.10197.1.401" => Self::Sm3,
            _ => return None,
        })
    }

    /// The error for a name that [`from_name`](Self::from_name) does not know.
    /// OpenSSL has heard of some hashes that it no longer offers.
    pub fn unknown(name: &str) -> CryptoError {
        match name.to_ascii_lowercase().as_str() {
            "md4" | "mdc2" | "whirlpool" | "md2" | "rsa-md4" | "rsa-mdc2" => {
                ossl::EVP_UNSUPPORTED.into()
            }
            _ => CryptoError::plain("Digest method not supported"),
        }
    }

    /// As [`unknown`](Self::unknown), where a digest is an argument of
    /// something else.
    pub fn invalid(name: &str) -> CryptoError {
        let error = Self::unknown(name);
        if error.openssl.is_some() {
            error
        } else {
            CryptoError::invalid_digest(name)
        }
    }

    /// The short name, such as `hashAlgorithm` in `asymmetricKeyDetails` has it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Md5 => "md5",
            Self::Md5Sha1 => "md5-sha1",
            Self::Sha1 => "sha1",
            Self::Sha224 => "sha224",
            Self::Sha256 => "sha256",
            Self::Sha256_192 => "sha256-192",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
            Self::Sha512_224 => "sha512-224",
            Self::Sha512_256 => "sha512-256",
            Self::Sha3_224 => "sha3-224",
            Self::Sha3_256 => "sha3-256",
            Self::Sha3_384 => "sha3-384",
            Self::Sha3_512 => "sha3-512",
            Self::Keccak224 => "keccak-224",
            Self::Keccak256 => "keccak-256",
            Self::Keccak384 => "keccak-384",
            Self::Keccak512 => "keccak-512",
            Self::Shake128 => "shake128",
            Self::Shake256 => "shake256",
            Self::KeccakKmac128 => "keccak-kmac-128",
            Self::KeccakKmac256 => "keccak-kmac-256",
            Self::Blake2b512 => "blake2b512",
            Self::Blake2s256 => "blake2s256",
            Self::Ripemd160 => "ripemd160",
            Self::Sm3 => "sm3",
        }
    }

    /// Whether the output can have any length.
    pub fn is_xof(self) -> bool {
        matches!(
            self,
            Self::Shake128 | Self::Shake256 | Self::KeccakKmac128 | Self::KeccakKmac256
        )
    }

    /// The output length in bytes; for the others, the length used if none is
    /// asked for.
    pub fn size(self) -> usize {
        with_digest!(self, D => <D as Digest>::output_size(), xof => match self {
            Self::Shake128 => 16,
            Self::KeccakKmac256 => 64,
            _ => 32,
        })
    }

    pub fn block_size(self) -> usize {
        with_digest!(self, D => <D as BlockSizeUser>::block_size(), xof => match self {
            Self::Shake128 | Self::KeccakKmac128 => 168,
            _ => 136,
        })
    }

    /// The hash of the parts of a message, at its usual length.
    pub fn hash(self, parts: &[&[u8]]) -> Vec<u8> {
        with_digest!(self, D => {
            let mut h = <D as Digest>::new();
            for part in parts {
                Digest::update(&mut h, part);
            }
            h.finalize().to_vec()
        }, xof => {
            let mut state = self.start();
            for part in parts {
                state.update(part);
            }
            let mut out = vec![0; self.size()];
            state.finish(&mut out);
            out
        })
    }

    fn start(self) -> Box<dyn State> {
        with_digest!(self, D => Box::new(Fixed(<D as Digest>::new())), xof => match self {
            Self::Shake128 => Box::new(Extendable(shake::Shake128::default())),
            Self::Shake256 => Box::new(Extendable(shake::Shake256::default())),
            Self::KeccakKmac128 => Box::new(Sponge::new(128, 0x04, false)),
            _ => Box::new(Sponge::new(256, 0x04, false)),
        })
    }
}

/// A hash in progress, whatever its type.
trait State: Send + Sync {
    fn update(&mut self, data: &[u8]);
    /// Writes the result, which for a fixed length is all of `out`.
    fn finish(self: Box<Self>, out: &mut [u8]);
    fn duplicate(&self) -> Box<dyn State>;
}

#[derive(Clone)]
struct Fixed<D>(D);

impl<D: Digest + Clone + Send + Sync + 'static> State for Fixed<D> {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    fn finish(self: Box<Self>, out: &mut [u8]) {
        out.copy_from_slice(&self.0.finalize());
    }
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Extendable<D>(D);

impl<D: ExtendableOutput + Update + Clone + Send + Sync + 'static> State for Extendable<D> {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    fn finish(self: Box<Self>, out: &mut [u8]) {
        self.0.finalize_xof().read(out);
    }
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(self.clone())
    }
}

impl State for Sponge {
    fn update(&mut self, data: &[u8]) {
        self.absorb(data);
    }
    fn finish(mut self: Box<Self>, out: &mut [u8]) {
        self.squeeze(out);
    }
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(self.clone())
    }
}

/// What `binding.Hash` holds.
pub struct Hasher {
    alg: HashAlg,
    length: usize,
    /// Gone once the digest is taken.
    state: Option<Box<dyn State>>,
    digest: Vec<u8>,
}

impl Hasher {
    /// `length` is the `outputLength` option.
    pub fn new(alg: HashAlg, length: Option<usize>) -> Result<Self> {
        Self::check_length(alg, length)?;
        Ok(Hasher {
            alg,
            length: length.unwrap_or_else(|| alg.size()),
            state: Some(alg.start()),
            digest: Vec::new(),
        })
    }

    fn check_length(alg: HashAlg, length: Option<usize>) -> Result<()> {
        match length {
            Some(n) if n != alg.size() && !alg.is_xof() => Err(ossl::NOT_XOF.into()),
            _ => Ok(()),
        }
    }

    /// cSHAKE, for SHAKE with a function name or customization.
    pub fn cshake(alg: HashAlg, length: usize, function: &[u8], custom: &[u8]) -> Result<Self> {
        let security = match alg {
            HashAlg::Shake128 => 128,
            HashAlg::Shake256 => 256,
            _ => return Err(CryptoError::plain("Digest method not supported")),
        };
        let state: Box<dyn State> = Box::new(sponge::cshake(security, function, custom));
        Ok(Hasher {
            alg,
            length,
            state: Some(state),
            digest: Vec::new(),
        })
    }

    pub fn alg(&self) -> HashAlg {
        self.alg
    }

    /// `hash.copy()`, which may ask for another length. `None` if the digest is
    /// already taken.
    pub fn copy(&self, length: Option<usize>) -> Result<Option<Self>> {
        Self::check_length(self.alg, length)?;
        Ok(self.state.as_ref().map(|state| Hasher {
            alg: self.alg,
            length: length.unwrap_or(self.length),
            state: Some(state.duplicate()),
            digest: Vec::new(),
        }))
    }

    /// Returns false if the digest is already taken.
    pub fn update(&mut self, data: &[u8]) -> bool {
        match &mut self.state {
            Some(state) => {
                state.update(data);
                true
            }
            None => false,
        }
    }

    /// The digest, which stays the same when asked for again.
    pub fn digest(&mut self) -> &[u8] {
        if let Some(state) = self.state.take() {
            self.digest = vec![0; self.length];
            state.finish(&mut self.digest);
        }
        &self.digest
    }
}

/// `crypto.hash()`.
pub fn one_shot(alg: HashAlg, data: &[u8], length: Option<usize>) -> Result<Vec<u8>> {
    Hasher::check_length(alg, length)?;
    match length {
        Some(n) if n != alg.size() => {
            let mut state = alg.start();
            state.update(data);
            let mut out = vec![0; n];
            state.finish(&mut out);
            Ok(out)
        }
        _ => Ok(alg.hash(&[data])),
    }
}

/// KT128 and KT256.
pub fn kangaroo_twelve(security: usize, custom: &[u8], data: &[u8], length: usize) -> Vec<u8> {
    /// The length of the customization goes behind it, in as few bytes as it
    /// needs, followed by their number.
    fn run<D: ExtendableOutput + Update + Default>(data: &[u8], custom: &[u8], out: &mut [u8]) {
        let n = (custom.len() as u64).to_be_bytes();
        let skip = n.iter().take_while(|&&b| b == 0).count();
        let mut h = D::default();
        h.update(data);
        h.update(custom);
        h.update(&n[skip..]);
        h.update(&[(8 - skip) as u8]);
        h.finalize_xof().read(out);
    }
    let mut out = vec![0; length];
    if security == 128 {
        run::<k12::Kt128>(data, custom, &mut out);
    } else {
        run::<k12::Kt256>(data, custom, &mut out);
    }
    out
}
