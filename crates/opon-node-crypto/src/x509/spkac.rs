//! `crypto.Certificate`: signed public keys and challenges, from the days of
//! `<keygen>`.

use super::verify_signature;
use crate::asn1::{Der, Reader, tag};
use crate::keys::PublicKey;
use crate::keys::format::{read_spki, write_spki};
use crate::pem;

struct Spkac {
    signed: Vec<u8>,
    key: PublicKey,
    challenge: Vec<u8>,
    algorithm: Vec<u8>,
    signature: Vec<u8>,
}

fn read(text: &[u8]) -> Option<Spkac> {
    let text = std::str::from_utf8(text).ok()?;
    let der = pem::decode_base64(text.trim_end_matches('\0'))?;
    let parse = || -> Der<Spkac> {
        let mut outer = Reader::new(&der).sequence()?;
        let signed = outer.expect(tag::SEQUENCE)?;
        let mut inner = signed.reader();
        Ok(Spkac {
            signed: signed.raw.to_vec(),
            key: read_spki(inner.expect(tag::SEQUENCE)?.raw)?,
            challenge: inner.expect(tag::IA5)?.body.to_vec(),
            algorithm: outer.expect(tag::SEQUENCE)?.raw.to_vec(),
            signature: outer.expect(tag::BIT_STRING)?.bits()?.to_vec(),
        })
    };
    parse().ok()
}

pub fn verify(spkac: &[u8]) -> bool {
    read(spkac).is_some_and(|s| verify_signature(&s.algorithm, &s.key, &s.signed, &s.signature))
}

/// The key as PEM.
pub fn export_public_key(spkac: &[u8]) -> Option<String> {
    read(spkac).map(|s| pem::encode("PUBLIC KEY", &write_spki(&s.key)))
}

pub fn export_challenge(spkac: &[u8]) -> Option<Vec<u8>> {
    read(spkac).map(|s| s.challenge)
}
