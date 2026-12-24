//! Errors as Node reports them.
//!
//! Node either raises an error of its own (`ERR_CRYPTO_...`) or passes on
//! what OpenSSL put in its queue. Programs look at both, so an OpenSSL error is
//! built here from the same library and reason numbers.

use std::fmt;

/// Which JavaScript constructor makes the error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    Error,
    TypeError,
    RangeError,
}

/// The parts of OpenSSL that errors name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Lib {
    None = 0,
    Bn = 3,
    Rsa = 4,
    Dh = 5,
    Evp = 6,
    Pem = 9,
    Dsa = 10,
    X509 = 11,
    Asn1 = 13,
    Crypto = 15,
    Ec = 16,
    Ssl = 20,
    Pkcs12 = 35,
    Provider = 57,
    Decoder = 60,
}

impl Lib {
    /// The name in the message.
    pub fn name(self) -> &'static str {
        match self {
            Lib::None => "lib(0)",
            Lib::Bn => "bignum routines",
            Lib::Rsa => "rsa routines",
            Lib::Dh => "Diffie-Hellman routines",
            Lib::Evp => "digital envelope routines",
            Lib::Pem => "PEM routines",
            Lib::Dsa => "dsa routines",
            Lib::X509 => "x509 certificate routines",
            Lib::Asn1 => "asn1 encoding routines",
            Lib::Crypto => "common libcrypto routines",
            Lib::Ec => "elliptic curve routines",
            Lib::Ssl => "SSL routines",
            Lib::Pkcs12 => "PKCS12 routines",
            Lib::Provider => "Provider routines",
            Lib::Decoder => "DECODER routines",
        }
    }

    /// The part between `ERR_OSSL_` and the reason in Node's code.
    fn code(self) -> &'static str {
        match self {
            Lib::Bn => "BN_",
            Lib::Rsa => "RSA_",
            Lib::Dh => "DH_",
            Lib::Evp => "EVP_",
            Lib::Pem => "PEM_",
            Lib::Dsa => "DSA_",
            Lib::X509 => "X509_",
            Lib::Asn1 => "ASN1_",
            Lib::Crypto => "CRYPTO_",
            Lib::Ec => "EC_",
            Lib::Pkcs12 => "PKCS12_",
            Lib::None | Lib::Provider | Lib::Decoder | Lib::Ssl => "",
        }
    }
}

/// One entry of OpenSSL's error queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ossl {
    pub lib: Lib,
    pub reason: u32,
    pub text: &'static str,
}

impl Ossl {
    pub const fn new(lib: Lib, reason: u32, text: &'static str) -> Self {
        Ossl { lib, reason, text }
    }

    /// `error:030000B2:digital envelope routines::not XOF or invalid length`
    pub fn message(self) -> String {
        let number = (self.lib as u32) << 23 | self.reason;
        format!("error:{number:08X}:{}::{}", self.lib.name(), self.text)
    }

    /// `ERR_OSSL_EVP_NOT_XOF_OR_INVALID_LENGTH`
    pub fn code(self) -> String {
        let reason: String = self
            .text
            .chars()
            .map(|c| {
                if c == ' ' {
                    '_'
                } else {
                    c.to_ascii_uppercase()
                }
            })
            .collect();
        // Errors of TLS are the only ones that do not say OpenSSL.
        if self.lib == Lib::Ssl {
            return format!("ERR_SSL_{reason}");
        }
        format!("ERR_OSSL_{}{reason}", self.lib.code())
    }
}

/// What a binding throws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CryptoError {
    pub class: ErrorClass,
    pub message: String,
    pub code: Option<String>,
    /// Gives the error `library` and `reason`, and is the newest entry.
    pub openssl: Option<Ossl>,
    /// Older entries of the queue, for `opensslErrorStack`.
    pub stack: Vec<Ossl>,
}

pub type Result<T, E = CryptoError> = std::result::Result<T, E>;

impl CryptoError {
    /// An error of Node's own with a code.
    pub fn node(class: ErrorClass, code: &str, message: impl Into<String>) -> Self {
        CryptoError {
            class,
            message: message.into(),
            code: Some(code.to_owned()),
            openssl: None,
            stack: Vec::new(),
        }
    }

    /// A plain `Error` without a code.
    pub fn plain(message: impl Into<String>) -> Self {
        CryptoError {
            class: ErrorClass::Error,
            message: message.into(),
            code: None,
            openssl: None,
            stack: Vec::new(),
        }
    }

    pub fn openssl(error: Ossl) -> Self {
        CryptoError {
            class: ErrorClass::Error,
            message: error.message(),
            code: Some(error.code()),
            openssl: Some(error),
            stack: Vec::new(),
        }
    }

    pub fn with_stack(mut self, stack: &[Ossl]) -> Self {
        self.stack = stack.to_vec();
        self
    }

    /// `ERR_CRYPTO_OPERATION_FAILED`
    pub fn failed(message: &str) -> Self {
        Self::node(ErrorClass::Error, "ERR_CRYPTO_OPERATION_FAILED", message)
    }

    pub fn invalid_digest(name: &str) -> Self {
        Self::node(
            ErrorClass::TypeError,
            "ERR_CRYPTO_INVALID_DIGEST",
            format!("Invalid digest: {name}"),
        )
    }

    pub fn invalid_key_length() -> Self {
        Self::node(
            ErrorClass::RangeError,
            "ERR_CRYPTO_INVALID_KEYLEN",
            "Invalid key length",
        )
    }
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CryptoError {}

impl From<Ossl> for CryptoError {
    fn from(error: Ossl) -> Self {
        Self::openssl(error)
    }
}

/// The OpenSSL errors that come up in more than one place.
pub mod ossl {
    use super::{Lib, Ossl};

    pub const EVP_UNSUPPORTED: Ossl = Ossl::new(Lib::Evp, 0x8010C, "unsupported");
    pub const NOT_XOF: Ossl = Ossl::new(Lib::Evp, 178, "not XOF or invalid length");
    pub const EVP_KEY_LENGTH: Ossl = Ossl::new(Lib::Evp, 130, "invalid key length");
    pub const PROV_KEY_LENGTH: Ossl = Ossl::new(Lib::Provider, 105, "invalid key length");
    pub const PROV_SALT_LENGTH: Ossl = Ossl::new(Lib::Provider, 112, "invalid salt length");
    pub const PROV_CUSTOM_LENGTH: Ossl = Ossl::new(Lib::Provider, 111, "invalid custom length");
    pub const PROV_NOT_XOF: Ossl = Ossl::new(Lib::Provider, 113, "not xof or invalid length");
    pub const PROV_MODE: Ossl = Ossl::new(Lib::Provider, 125, "invalid mode");
    pub const XOF_NOT_ALLOWED: Ossl = Ossl::new(Lib::Provider, 183, "xof digests not allowed");
    pub const SCRYPT_MEMORY: Ossl = Ossl::new(Lib::Evp, 172, "memory limit exceeded");
}
