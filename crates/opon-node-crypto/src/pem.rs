//! PEM, including the old encryption of RFC 1421 that `openssl rsa -aes256` and
//! `export({ type: 'pkcs1', cipher })` make.

use digest::Digest as _;

use crate::cipher::{Cipher, CipherInfo, CipherOptions, Mode};
use crate::error::{CryptoError, Lib, Ossl, Result};

const BAD_PASSWORD_READ: Ossl = Ossl::new(Lib::Pem, 104, "bad password read");
const INTERRUPTED: Ossl = Ossl::new(Lib::Crypto, 0x80109, "interrupted or cancelled");
const PEM_BAD_DECRYPT: Ossl = Ossl::new(Lib::Pem, 101, "bad decrypt");
const UNSUPPORTED_ENCRYPTION: Ossl = Ossl::new(Lib::Pem, 114, "unsupported encryption");
const NOT_DEK_INFO: Ossl = Ossl::new(Lib::Pem, 105, "not dek info");

/// `DEK-Info`: a cipher and its IV.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encryption {
    pub cipher: String,
    pub iv: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub label: String,
    pub encryption: Option<Encryption>,
    pub data: Vec<u8>,
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = text
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect();
    let digits = digits.filter(|d| d.len() % 2 == 0)?;
    Some(
        digits
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| p[0] << 4 | p[1])
            .collect(),
    )
}

/// Base64 with white space anywhere. `None` for anything else that is not
/// base64.
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count, mut padding) = (0u32, 0, 0);
    for c in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            _ => return None,
        };
        if padding != 0 {
            return None;
        }
        bits = bits << 6 | u32::from(value);
        count += 1;
        if count == 4 {
            out.extend_from_slice(&bits.to_be_bytes()[1..]);
            (bits, count) = (0, 0);
        }
    }
    match (count, padding) {
        (0, 0) => {}
        (2, 2) => out.push((bits >> 4) as u8),
        (3, 1) => out.extend_from_slice(&((bits >> 2) as u16).to_be_bytes()),
        _ => return None,
    }
    Some(out)
}

pub fn encode_base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

/// The blocks of a text, in order. Whatever is between them, and blocks that are
/// broken, are passed over.
pub fn blocks(text: &[u8]) -> impl Iterator<Item = Block> {
    let text = String::from_utf8_lossy(text).into_owned();
    let mut at = 0;
    std::iter::from_fn(move || {
        while let Some(found) = text[at..].find("-----BEGIN ") {
            let start = at + found;
            // Only at the start of a line.
            let inside = start + "-----BEGIN ".len();
            at = inside;
            if start != 0 && !matches!(text.as_bytes()[start - 1], b'\n' | b'\r') {
                continue;
            }
            let line_end = text[inside..].find('\n').map_or(text.len(), |n| inside + n);
            let Some(label) = text[inside..line_end].trim_end().strip_suffix("-----") else {
                continue;
            };
            let end = format!("-----END {label}-----");
            let Some(length) = text[line_end..].find(&end) else {
                continue;
            };
            let body = &text[line_end..line_end + length];
            if let Some(block) = parse_body(label, body) {
                at = line_end + length + end.len();
                return Some(block);
            }
        }
        None
    })
}

/// Whether a block begins anywhere, readable or not.
pub fn has_block(text: &[u8]) -> bool {
    text.windows(11).any(|w| w == b"-----BEGIN ")
}

fn parse_body(label: &str, body: &str) -> Option<Block> {
    let mut encryption = None;
    let mut base64 = body;
    if body.contains(':') {
        // Headers end with an empty line.
        let body = body.trim_start_matches(['\r', '\n']);
        let gap = body.find("\n\n").or_else(|| body.find("\n\r\n"))?;
        for line in body[..gap].lines() {
            if let Some(info) = line.strip_prefix("DEK-Info:") {
                let (cipher, iv) = info.trim().split_once(',')?;
                encryption = Some(Encryption {
                    cipher: cipher.to_owned(),
                    iv: unhex(iv.trim())?,
                });
            }
        }
        base64 = &body[gap..];
    }
    Some(Block {
        label: label.to_owned(),
        encryption,
        data: decode_base64(base64)?,
    })
}

pub fn encode(label: &str, data: &[u8]) -> String {
    encode_with(label, "", data)
}

fn encode_with(label: &str, headers: &str, data: &[u8]) -> String {
    let base64 = encode_base64(data);
    let mut out = format!("-----BEGIN {label}-----\n{headers}");
    for line in base64.as_bytes().chunks(64) {
        out.extend(line.iter().map(|&b| char::from(b)));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// OpenSSL's `EVP_BytesToKey` with MD5 and one round.
fn legacy_key(passphrase: &[u8], salt: &[u8], length: usize) -> Vec<u8> {
    let mut key = Vec::new();
    let mut last = Vec::new();
    while key.len() < length {
        let mut md5 = md5::Md5::new();
        md5.update(&last);
        md5.update(passphrase);
        md5.update(salt);
        last = md5.finalize().to_vec();
        key.extend_from_slice(&last);
    }
    key.truncate(length);
    key
}

impl Block {
    /// The content, decrypted if it is encrypted.
    pub fn open(&self, passphrase: Option<&[u8]>) -> Result<Vec<u8>> {
        let Some(e) = &self.encryption else {
            return Ok(self.data.clone());
        };
        let info = CipherInfo::from_name(&e.cipher)
            .filter(|i| i.mode == Mode::Cbc)
            .ok_or_else(|| CryptoError::from(UNSUPPORTED_ENCRYPTION))?;
        let passphrase = passphrase.ok_or_else(need_passphrase)?;
        let salt =
            e.iv.get(..8)
                .ok_or_else(|| CryptoError::from(NOT_DEK_INFO))?;
        let key = legacy_key(passphrase, salt, info.key_len);
        let options = CipherOptions::default();
        let open = || {
            let mut cipher = Cipher::new(false, info.name, &key, Some(&e.iv), &options)?;
            let mut out = cipher.update(&self.data)?;
            out.extend(cipher.finish()?);
            Ok(out)
        };
        open().map_err(|error: CryptoError| {
            let mut stack = vec![PEM_BAD_DECRYPT];
            stack.extend(error.openssl);
            error.with_stack(&stack)
        })
    }
}

/// The error for something encrypted when there is no passphrase. `lib/` turns
/// it into `ERR_MISSING_PASSPHRASE` where that is due.
pub fn need_passphrase() -> CryptoError {
    CryptoError::from(INTERRUPTED).with_stack(&[BAD_PASSWORD_READ, INTERRUPTED, INTERRUPTED])
}

/// Writes a block encrypted in the old way.
pub fn encode_encrypted(
    label: &str,
    data: &[u8],
    cipher: &str,
    passphrase: &[u8],
) -> Result<String> {
    let info = CipherInfo::from_name(cipher)
        .filter(|i| i.mode == Mode::Cbc)
        .ok_or_else(|| CryptoError::from(UNSUPPORTED_ENCRYPTION))?;
    let mut iv = vec![0; info.iv_len];
    crate::random::fill(&mut iv)?;
    let key = legacy_key(passphrase, &iv[..8], info.key_len);
    let mut c = Cipher::new(true, info.name, &key, Some(&iv), &CipherOptions::default())?;
    let mut sealed = c.update(data)?;
    sealed.extend(c.finish()?);
    let iv: String = iv.iter().map(|b| format!("{b:02X}")).collect();
    let name = info.name.to_ascii_uppercase();
    let headers = format!("Proc-Type: 4,ENCRYPTED\nDEK-Info: {name},{iv}\n\n");
    Ok(encode_with(label, &headers, &sealed))
}
