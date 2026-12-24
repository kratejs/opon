//! DER, read leniently where OpenSSL is lenient, and written strictly.
//!
//! A reader never copies and never recurses on its own; every length is checked
//! against what is there.

use crate::error::{CryptoError, Lib, Ossl};

pub mod tag {
    pub const BOOLEAN: u8 = 0x01;
    pub const INTEGER: u8 = 0x02;
    pub const BIT_STRING: u8 = 0x03;
    pub const OCTET_STRING: u8 = 0x04;
    pub const NULL: u8 = 0x05;
    pub const OID: u8 = 0x06;
    pub const UTF8: u8 = 0x0c;
    pub const PRINTABLE: u8 = 0x13;
    pub const T61: u8 = 0x14;
    pub const IA5: u8 = 0x16;
    pub const UTC_TIME: u8 = 0x17;
    pub const GENERALIZED_TIME: u8 = 0x18;
    pub const UNIVERSAL: u8 = 0x1c;
    pub const BMP: u8 = 0x1e;
    pub const SEQUENCE: u8 = 0x30;
    pub const SET: u8 = 0x31;
}

/// What is wrong with an encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerError {
    /// Nothing where something must be.
    TooSmall,
    /// A length beyond the end.
    TooLong,
    NotEnoughData,
    BadHeader,
    WrongTag,
    Missing,
    Illegal,
}

pub type Der<T> = Result<T, DerError>;

impl DerError {
    pub fn ossl(self) -> Ossl {
        let (reason, text) = match self {
            DerError::TooSmall => (224, "too small"),
            DerError::TooLong => (155, "too long"),
            DerError::NotEnoughData => (142, "not enough data"),
            DerError::BadHeader => (102, "bad object header"),
            DerError::WrongTag => (168, "wrong tag"),
            DerError::Missing => (121, "field missing"),
            DerError::Illegal => (0x8010C, "unsupported"),
        };
        Ossl::new(Lib::Asn1, reason, text)
    }
}

impl From<DerError> for CryptoError {
    fn from(error: DerError) -> Self {
        error.ossl().into()
    }
}

/// One element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub body: &'a [u8],
    /// Header and body.
    pub raw: &'a [u8],
}

impl<'a> Tlv<'a> {
    pub fn reader(&self) -> Reader<'a> {
        Reader::new(self.body)
    }

    /// The bits of a BIT STRING that has whole bytes.
    pub fn bits(&self) -> Der<&'a [u8]> {
        match self.body {
            [0, bits @ ..] => Ok(bits),
            _ => Err(DerError::Illegal),
        }
    }

    /// An INTEGER that is not negative, without leading zeros.
    pub fn unsigned(&self) -> Der<&'a [u8]> {
        match self.body {
            [] => Err(DerError::TooSmall),
            [first, ..] if first & 0x80 != 0 => Err(DerError::Illegal),
            body => Ok(trim(body)),
        }
    }

    pub fn small(&self) -> Der<u32> {
        let bytes = self.unsigned()?;
        if bytes.len() > 4 {
            return Err(DerError::Illegal);
        }
        Ok(bytes.iter().fold(0, |n, &b| n << 8 | u32::from(b)))
    }

    pub fn oid(&self) -> Der<Oid<'a>> {
        if self.tag == tag::OID {
            Oid::new(self.body)
        } else {
            Err(DerError::WrongTag)
        }
    }
}

/// Drops leading zero bytes.
pub fn trim(bytes: &[u8]) -> &[u8] {
    let zeros = bytes.iter().take_while(|&&b| b == 0).count();
    &bytes[zeros..]
}

#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { rest: data }
    }

    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    pub fn rest(&self) -> &'a [u8] {
        self.rest
    }

    pub fn peek(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    /// The next element, whatever it is.
    pub fn any(&mut self) -> Der<Tlv<'a>> {
        let data = self.rest;
        let (&tag, after) = data.split_first().ok_or(DerError::TooSmall)?;
        // No structure read here has tags beyond 30.
        if tag & 0x1f == 0x1f {
            return Err(DerError::BadHeader);
        }
        let (&first, mut after) = after.split_first().ok_or(DerError::TooSmall)?;
        let length = if first < 0x80 {
            usize::from(first)
        } else {
            let count = usize::from(first & 0x7f);
            // An indefinite length is not DER.
            if count == 0 || count > 8 {
                return Err(DerError::BadHeader);
            }
            let digits = after.get(..count).ok_or(DerError::NotEnoughData)?;
            after = &after[count..];
            let length = digits.iter().fold(0u64, |n, &b| n << 8 | u64::from(b));
            usize::try_from(length).map_err(|_| DerError::TooLong)?
        };
        let body = after.get(..length).ok_or(DerError::NotEnoughData)?;
        let used = data.len() - after.len() + length;
        self.rest = &data[used..];
        Ok(Tlv {
            tag,
            body,
            raw: &data[..used],
        })
    }

    pub fn expect(&mut self, tag: u8) -> Der<Tlv<'a>> {
        match self.peek() {
            None => Err(DerError::Missing),
            Some(t) if t != tag => Err(DerError::WrongTag),
            Some(_) => self.any(),
        }
    }

    /// The next element if it has this tag.
    pub fn optional(&mut self, tag: u8) -> Der<Option<Tlv<'a>>> {
        if self.peek() == Some(tag) {
            self.any().map(Some)
        } else {
            Ok(None)
        }
    }

    pub fn sequence(&mut self) -> Der<Reader<'a>> {
        self.expect(tag::SEQUENCE).map(|t| t.reader())
    }

    pub fn unsigned(&mut self) -> Der<&'a [u8]> {
        self.expect(tag::INTEGER)?.unsigned()
    }

    pub fn small(&mut self) -> Der<u32> {
        self.expect(tag::INTEGER)?.small()
    }

    pub fn oid(&mut self) -> Der<Oid<'a>> {
        self.expect(tag::OID)?.oid()
    }

    pub fn octets(&mut self) -> Der<&'a [u8]> {
        self.expect(tag::OCTET_STRING).map(|t| t.body)
    }

    pub fn end(&self) -> Der<()> {
        if self.is_empty() {
            Ok(())
        } else {
            Err(DerError::TooLong)
        }
    }
}

/// An object identifier by its encoding.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Oid<'a>(&'a [u8]);

impl<'a> Oid<'a> {
    pub fn new(body: &'a [u8]) -> Der<Self> {
        match body {
            // The last byte of a number has its top bit clear.
            [.., last] if last & 0x80 == 0 => Ok(Oid(body)),
            _ => Err(DerError::Illegal),
        }
    }

    pub fn is(&self, dotted: &str) -> bool {
        self.0 == encode_oid(dotted)
    }

    pub fn body(&self) -> &'a [u8] {
        self.0
    }
}

impl std::fmt::Display for Oid<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        let mut n = 0u128;
        for &byte in self.0 {
            n = n.wrapping_shl(7) | u128::from(byte & 0x7f);
            if byte & 0x80 != 0 {
                continue;
            }
            if first {
                let top = (n / 40).min(2);
                write!(f, "{top}.{}", n - top * 40)?;
                first = false;
            } else {
                write!(f, ".{n}")?;
            }
            n = 0;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Oid<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Oid({self})")
    }
}

/// The encoded body of an identifier written with dots.
pub fn encode_oid(dotted: &str) -> Vec<u8> {
    let mut numbers = dotted.split('.').map(|n| n.parse::<u64>().unwrap_or(0));
    let first = numbers.next().unwrap_or(0) * 40 + numbers.next().unwrap_or(0);
    let mut out = Vec::new();
    for n in std::iter::once(first).chain(numbers) {
        let digits = (64 - n.leading_zeros()).div_ceil(7).max(1);
        for i in (0..digits).rev() {
            out.push((n >> (7 * i) & 0x7f) as u8 | if i == 0 { 0 } else { 0x80 });
        }
    }
    out
}

/// Building blocks for writing.
pub mod write {
    use super::{encode_oid, tag, trim};

    pub fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(body.len() + 6);
        out.push(tag);
        if body.len() < 0x80 {
            out.push(body.len() as u8);
        } else {
            let length = (body.len() as u64).to_be_bytes();
            let digits = trim(&length);
            out.push(0x80 | digits.len() as u8);
            out.extend_from_slice(digits);
        }
        out.extend_from_slice(body);
        out
    }

    pub fn sequence(parts: &[&[u8]]) -> Vec<u8> {
        tlv(tag::SEQUENCE, &parts.concat())
    }

    /// An INTEGER from the big-endian bytes of a number that is not negative.
    pub fn unsigned(bytes: &[u8]) -> Vec<u8> {
        let bytes = trim(bytes);
        if bytes.first().is_none_or(|b| b & 0x80 != 0) {
            tlv(tag::INTEGER, &[&[0], bytes].concat())
        } else {
            tlv(tag::INTEGER, bytes)
        }
    }

    pub fn small(n: u32) -> Vec<u8> {
        unsigned(&n.to_be_bytes())
    }

    pub fn oid(dotted: &str) -> Vec<u8> {
        tlv(tag::OID, &encode_oid(dotted))
    }

    pub fn octets(bytes: &[u8]) -> Vec<u8> {
        tlv(tag::OCTET_STRING, bytes)
    }

    pub fn bits(bytes: &[u8]) -> Vec<u8> {
        tlv(tag::BIT_STRING, &[&[0], bytes].concat())
    }

    pub fn null() -> Vec<u8> {
        vec![tag::NULL, 0]
    }

    /// `[n]` around whole elements.
    pub fn explicit(n: u8, body: &[u8]) -> Vec<u8> {
        tlv(0xa0 | n, body)
    }
}
