//! `crypto.createCipheriv()` and the like: the ciphers of OpenSSL by name, with
//! the state that Node keeps around them.

use subtle::ConstantTimeEq as _;

use crate::block::BlockAlg;
use crate::error::{CryptoError, ErrorClass, Result};
use crate::modes::{self, Engine, Setup};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Ecb,
    Cbc,
    CbcCts,
    Cfb,
    Cfb1,
    Cfb8,
    Ofb,
    Ctr,
    Gcm,
    Ccm,
    Ocb,
    GcmSiv,
    Siv,
    Xts,
    Wrap,
    WrapPad,
    Des3Wrap,
    ChaCha,
    ChaChaPoly,
}

impl Mode {
    /// The name `crypto.getCipherInfo()` gives.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Ecb => "ecb",
            Mode::Cbc | Mode::CbcCts => "cbc",
            Mode::Cfb | Mode::Cfb1 | Mode::Cfb8 => "cfb",
            Mode::Ofb => "ofb",
            Mode::Ctr => "ctr",
            Mode::Gcm => "gcm",
            Mode::Ccm => "ccm",
            Mode::Ocb => "ocb",
            Mode::GcmSiv => "gcm-siv",
            Mode::Siv => "siv",
            Mode::Xts => "xts",
            Mode::Wrap | Mode::WrapPad | Mode::Des3Wrap => "wrap",
            Mode::ChaCha | Mode::ChaChaPoly => "stream",
        }
    }

    pub fn is_aead(self) -> bool {
        matches!(
            self,
            Mode::Gcm | Mode::Ccm | Mode::Ocb | Mode::GcmSiv | Mode::Siv | Mode::ChaChaPoly
        )
    }

    /// Whether all data must come in one call.
    fn is_one_shot(self) -> bool {
        matches!(
            self,
            Mode::Ccm
                | Mode::GcmSiv
                | Mode::Siv
                | Mode::Xts
                | Mode::CbcCts
                | Mode::Wrap
                | Mode::WrapPad
                | Mode::Des3Wrap
        )
    }

    /// Whether an IV of `n` bytes will do where the usual one has `usual`.
    fn takes_iv(self, n: usize, usual: usize) -> bool {
        match self {
            Mode::Gcm => (1..=128).contains(&n),
            Mode::Ccm => (7..=13).contains(&n),
            Mode::Ocb => (1..=15).contains(&n),
            _ => n == usual,
        }
    }

    fn takes_tag(self, n: usize) -> bool {
        match self {
            Mode::Gcm => matches!(n, 4 | 8 | 12..=16),
            Mode::Ccm => matches!(n, 4 | 6 | 8 | 10 | 12 | 14 | 16),
            Mode::GcmSiv | Mode::Siv => n == 16,
            _ => (1..=16).contains(&n),
        }
    }
}

#[derive(Debug)]
pub struct CipherInfo {
    /// One of `crypto.getCiphers()`.
    pub alias: &'static str,
    /// OpenSSL's own name for it.
    pub name: &'static str,
    /// 0 if there is none.
    pub nid: u32,
    /// 0 if Node reports none.
    pub block_size: usize,
    pub iv_len: usize,
    pub key_len: usize,
    pub mode: Mode,
    pub block: Option<BlockAlg>,
    /// Key wrapping with the two directions of the cipher swapped.
    pub inverse: bool,
}

#[expect(clippy::too_many_arguments, reason = "one row of a table")]
const fn row(
    alias: &'static str,
    name: &'static str,
    nid: u32,
    block_size: usize,
    iv_len: usize,
    key_len: usize,
    mode: Mode,
    block: Option<BlockAlg>,
    inverse: bool,
) -> CipherInfo {
    CipherInfo {
        alias,
        name,
        nid,
        block_size,
        iv_len,
        key_len,
        mode,
        block,
        inverse,
    }
}

/// Sorted by alias, as `crypto.getCiphers()` is. Left out is `aes-192-gcm-siv`:
/// RFC 8452 has no such cipher, and OpenSSL's idea of it has no counterpart in
/// the crate used, so data would not be interchangeable.
pub static CIPHERS: &[CipherInfo] = include!("cipher_table.in");

impl CipherInfo {
    pub fn from_name(name: &str) -> Option<&'static Self> {
        let name = name.to_ascii_lowercase();
        if let Ok(i) = CIPHERS.binary_search_by(|c| c.alias.cmp(&name)) {
            return Some(&CIPHERS[i]);
        }
        // By object identifier.
        let wanted = match name.as_str() {
            "2.16.840.1.101.3.4.1.1" => "aes-128-ecb",
            "2.16.840.1.101.3.4.1.2" => "aes-128-cbc",
            "2.16.840.1.101.3.4.1.6" => "aes-128-gcm",
            "2.16.840.1.101.3.4.1.21" => "aes-192-ecb",
            "2.16.840.1.101.3.4.1.22" => "aes-192-cbc",
            "2.16.840.1.101.3.4.1.26" => "aes-192-gcm",
            "2.16.840.1.101.3.4.1.41" => "aes-256-ecb",
            "2.16.840.1.101.3.4.1.42" => "aes-256-cbc",
            "2.16.840.1.101.3.4.1.46" => "aes-256-gcm",
            "1.2.840.113549.3.7" => "des-ede3-cbc",
            _ => return None,
        };
        CIPHERS.iter().find(|c| c.alias == wanted)
    }

    pub fn from_nid(nid: u32) -> Option<&'static Self> {
        CIPHERS.iter().find(|c| c.nid == nid && nid != 0)
    }

    /// `crypto.getCipherInfo()`: the IV length to report, or `None` if the
    /// cipher cannot take the lengths asked about.
    pub fn check_lengths(&self, key: Option<usize>, iv: Option<usize>) -> Option<usize> {
        if key.is_some_and(|n| n != self.key_len) {
            return None;
        }
        match iv {
            // Node does not check these here.
            Some(n) if self.mode == Mode::Gcm => Some(n),
            Some(n) if !self.mode.takes_iv(n, self.iv_len) => None,
            Some(n) => Some(n),
            None => Some(self.iv_len),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtsMode {
    Cs1,
    Cs2,
    Cs3,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CipherOptions {
    pub auth_tag_length: Option<usize>,
    pub cts_mode: Option<CtsMode>,
    /// Whether SM4-XTS follows IEEE 1619 instead of GB/T 17964.
    pub xts_ieee: Option<bool>,
}

fn invalid_state(operation: &str) -> CryptoError {
    CryptoError::node(
        ErrorClass::Error,
        "ERR_CRYPTO_INVALID_STATE",
        format!("Invalid state for operation {operation}"),
    )
}

fn invalid_tag(message: String) -> CryptoError {
    CryptoError::node(
        ErrorClass::TypeError,
        "ERR_CRYPTO_INVALID_AUTH_TAG",
        message,
    )
}

fn invalid_tag_length(n: usize) -> CryptoError {
    invalid_tag(format!("Invalid authentication tag length: {n}"))
}

fn invalid_message_length() -> CryptoError {
    CryptoError::node(
        ErrorClass::RangeError,
        "ERR_CRYPTO_INVALID_MESSAGELEN",
        "Invalid message length",
    )
}

fn unauthentic() -> CryptoError {
    CryptoError::plain("Unsupported state or unable to authenticate data")
}

fn no_more_data() -> CryptoError {
    CryptoError::plain("Trying to add data in unsupported state")
}

/// What `binding.CipherBase` holds.
pub struct Cipher {
    info: &'static CipherInfo,
    encrypting: bool,
    /// Gone once `finish` ran.
    engine: Option<Box<dyn Engine>>,
    /// The tag computed when encrypting, or expected when decrypting.
    tag: Option<Vec<u8>>,
    tag_len: Option<usize>,
    iv_len: usize,
    /// Whether data has been given.
    started: bool,
    /// Whether that data was refused. What was wrong is only told at the end.
    failed: bool,
}

impl Cipher {
    /// `iv` is `None` for `null`.
    pub fn new(
        encrypting: bool,
        name: &str,
        key: &[u8],
        iv: Option<&[u8]>,
        options: &CipherOptions,
    ) -> Result<Self> {
        let info = CipherInfo::from_name(name).ok_or_else(|| {
            CryptoError::node(
                ErrorClass::Error,
                "ERR_CRYPTO_UNKNOWN_CIPHER",
                "Unknown cipher",
            )
        })?;
        for (given, taken, option) in [
            (
                options.cts_mode.is_some(),
                info.mode == Mode::CbcCts,
                "ctsMode",
            ),
            (
                options.xts_ieee.is_some(),
                info.mode == Mode::Xts && info.block == Some(BlockAlg::Sm4),
                "xtsStandard",
            ),
        ] {
            if given && !taken {
                return Err(CryptoError::node(
                    ErrorClass::Error,
                    "ERR_CRYPTO_UNSUPPORTED_OPERATION",
                    format!("{name} does not support the {option} option"),
                ));
            }
        }
        if key.len() != info.key_len {
            return Err(CryptoError::invalid_key_length());
        }
        let usual = if info.mode == Mode::Des3Wrap {
            0
        } else {
            info.iv_len
        };
        let iv_ok = match iv {
            None => usual == 0,
            Some(iv) => iv.len() == usual || info.mode.takes_iv(iv.len(), usual),
        };
        if !iv_ok {
            return Err(CryptoError::node(
                ErrorClass::TypeError,
                "ERR_CRYPTO_INVALID_IV",
                "Invalid initialization vector",
            ));
        }
        let tag_len = Self::tag_length(info, name, options.auth_tag_length)?;
        let engine = modes::start(&Setup {
            info,
            encrypting,
            key,
            iv: iv.unwrap_or_default(),
            tag_len: tag_len.unwrap_or(16),
            cts: options.cts_mode.unwrap_or(CtsMode::Cs1),
            xts_ieee: options.xts_ieee.unwrap_or(false),
        })?;
        Ok(Cipher {
            info,
            encrypting,
            engine: Some(engine),
            tag: None,
            tag_len,
            iv_len: iv.map_or(0, <[u8]>::len),
            started: false,
            failed: false,
        })
    }

    fn tag_length(info: &CipherInfo, name: &str, given: Option<usize>) -> Result<Option<usize>> {
        if !info.mode.is_aead() {
            return Ok(None);
        }
        match given {
            Some(n) if info.mode.takes_tag(n) => Ok(Some(n)),
            Some(n) => Err(invalid_tag_length(n)),
            None => match info.mode {
                // Decryption then takes a tag of any fitting length.
                Mode::Gcm => Ok(None),
                Mode::Ccm | Mode::Ocb => {
                    Err(invalid_tag(format!("authTagLength required for {name}")))
                }
                _ => Ok(Some(16)),
            },
        }
    }

    pub fn info(&self) -> &'static CipherInfo {
        self.info
    }

    /// The most data CCM can take with the length of the IV.
    fn max_message(&self) -> usize {
        match self.info.mode {
            Mode::Ccm if self.iv_len == 13 => 65_535,
            Mode::Ccm if self.iv_len == 12 => 16_777_215,
            _ => i32::MAX as usize,
        }
    }

    pub fn set_auto_padding(&mut self, on: bool) -> Result<()> {
        let engine = self
            .engine
            .as_mut()
            .ok_or_else(|| invalid_state("setAutoPadding"))?;
        engine.set_padding(on);
        Ok(())
    }

    pub fn auth_tag(&self) -> Result<&[u8]> {
        match &self.tag {
            Some(tag) if self.engine.is_none() && self.encrypting => Ok(tag),
            _ => Err(invalid_state("getAuthTag")),
        }
    }

    pub fn set_auth_tag(&mut self, tag: &[u8]) -> Result<()> {
        // A tag that is known only later is no use to these.
        let late = self.started && matches!(self.info.mode, Mode::GcmSiv | Mode::Siv);
        if !self.info.mode.is_aead()
            || self.encrypting
            || self.engine.is_none()
            || self.tag.is_some()
            || late
        {
            return Err(invalid_state("setAuthTag"));
        }
        let ok = match self.tag_len {
            Some(n) => tag.len() == n,
            None => self.info.mode.takes_tag(tag.len()),
        };
        if !ok {
            return Err(invalid_tag_length(tag.len()));
        }
        self.tag = Some(tag.to_vec());
        Ok(())
    }

    /// `plaintext_len` is the option of that name.
    pub fn set_aad(&mut self, aad: &[u8], plaintext_len: Option<usize>) -> Result<()> {
        if !self.info.mode.is_aead() || self.started {
            return Err(invalid_state("setAAD"));
        }
        let max = self.max_message();
        let engine = self
            .engine
            .as_mut()
            .ok_or_else(|| invalid_state("setAAD"))?;
        if self.info.mode == Mode::Ccm {
            match plaintext_len {
                None => {
                    return Err(CryptoError::node(
                        ErrorClass::TypeError,
                        "ERR_MISSING_ARGS",
                        "options.plaintextLength required for CCM mode with AAD",
                    ));
                }
                Some(n) if n > max => return Err(invalid_message_length()),
                Some(_) => {}
            }
        }
        engine.aad(aad, plaintext_len);
        Ok(())
    }

    pub fn update(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        let max = self.max_message();
        let Some(engine) = self.engine.as_mut() else {
            return Err(no_more_data());
        };
        if data.len() > max {
            return Err(invalid_message_length());
        }
        if self.started && self.info.mode.is_one_shot() {
            // CCM takes the attempt as the end of it.
            self.failed |= self.info.mode == Mode::Ccm;
            return Err(no_more_data());
        }
        let mut out = Vec::new();
        match engine.update(data, self.tag.as_deref(), &mut out) {
            Ok(()) => {
                self.started = true;
                Ok(out)
            }
            Err(_) if self.info.mode.is_aead() && !self.encrypting => {
                // The tag is wrong; `finish` says so. No plaintext gets out.
                self.started = true;
                self.failed = true;
                Ok(Vec::new())
            }
            Err(_) => {
                self.failed = true;
                Err(no_more_data())
            }
        }
    }

    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let Some(engine) = self.engine.take() else {
            return Err(CryptoError::node(
                ErrorClass::Error,
                "ERR_CRYPTO_INVALID_STATE",
                "Invalid state",
            ));
        };
        let aead = self.info.mode.is_aead();
        if self.failed {
            return Err(if aead {
                unauthentic()
            } else {
                CryptoError::plain("Unsupported state")
            });
        }
        if !aead {
            return engine.finish(&mut None);
        }
        let mut computed = None;
        let out = engine.finish(&mut computed).map_err(|_| unauthentic())?;
        if self.encrypting {
            let mut tag = computed.ok_or_else(unauthentic)?;
            tag.truncate(self.tag_len.unwrap_or(16));
            self.tag = Some(tag);
            return Ok(out);
        }
        // Without a tag nothing was authenticated: that is an error for every
        // mode, also for those where Node lets it pass (ChaCha20-Poly1305).
        let expected = self.tag.as_ref().ok_or_else(unauthentic)?;
        let ok = match computed {
            Some(tag) => bool::from(tag[..expected.len()].ct_eq(expected)),
            // Checked before the plaintext was given out.
            None => self.started,
        };
        if ok { Ok(out) } else { Err(unauthentic()) }
    }
}

/// An AEAD in one step, as WebCrypto uses it. Encryption appends the tag, which
/// decryption expects at the end.
pub fn seal(
    name: &str,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_len: usize,
) -> Result<Vec<u8>> {
    let options = CipherOptions {
        auth_tag_length: Some(tag_len),
        ..Default::default()
    };
    let mut cipher = Cipher::new(true, name, key, Some(iv), &options)?;
    if !aad.is_empty() {
        cipher.set_aad(aad, Some(data.len()))?;
    }
    let mut out = cipher.update(data)?;
    out.extend(cipher.finish()?);
    out.extend_from_slice(cipher.auth_tag()?);
    Ok(out)
}

pub fn open(
    name: &str,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_len: usize,
) -> Result<Vec<u8>> {
    let split = data.len().checked_sub(tag_len).ok_or_else(unauthentic)?;
    let (data, tag) = data.split_at(split);
    let options = CipherOptions {
        auth_tag_length: Some(tag_len),
        ..Default::default()
    };
    let mut cipher = Cipher::new(false, name, key, Some(iv), &options)?;
    cipher.set_auth_tag(tag)?;
    if !aad.is_empty() {
        cipher.set_aad(aad, Some(data.len()))?;
    }
    let mut out = cipher.update(data)?;
    out.extend(cipher.finish()?);
    Ok(out)
}
