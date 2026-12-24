//! What `rustls` says went wrong, in OpenSSL's words.

use rustls::{AlertDescription, Error, InvalidMessage, PeerIncompatible, PeerMisbehaved};

use crate::error::{CryptoError, Lib, Ossl};

/// Alert, OpenSSL's reason, and its text.
const ALERTS: &[(u8, u32, &str)] = include!("alerts.in");

const fn ssl(reason: u32, text: &'static str) -> Ossl {
    Ossl::new(Lib::Ssl, reason, text)
}

pub const WRONG_VERSION_NUMBER: Ossl = ssl(267, "wrong version number");
pub const HTTP_REQUEST: Ossl = ssl(156, "http request");
pub const UNEXPECTED_MESSAGE: Ossl = ssl(244, "unexpected message");
pub const UNSUPPORTED_PROTOCOL: Ossl = ssl(258, "unsupported protocol");
pub const NO_SHARED_CIPHER: Ossl = ssl(193, "no shared cipher");
pub const NO_SUITABLE_KEY_SHARE: Ossl = ssl(101, "no suitable key share");
pub const NO_APPLICATION_PROTOCOL: Ossl = ssl(235, "no application protocol");
pub const NO_PEER_CERTIFICATE: Ossl = ssl(199, "peer did not return a certificate");
pub const NO_SUITABLE_SIGNATURE_ALGORITHM: Ossl = ssl(118, "no suitable signature algorithm");
pub const NO_CIPHER_MATCH: Ossl = ssl(185, "no cipher match");
pub const NO_CIPHERS_AVAILABLE: Ossl = ssl(181, "no ciphers available");
pub const NO_PROTOCOLS_AVAILABLE: Ossl = ssl(191, "no protocols available");
pub const INVALID_COMMAND: Ossl = ssl(280, "invalid command");
pub const EE_KEY_TOO_SMALL: Ossl = ssl(399, "ee key too small");
pub const LENGTH_TOO_SHORT: Ossl = ssl(160, "length too short");
const BAD_SIGNATURE: Ossl = ssl(123, "bad signature");
const DECRYPTION_FAILED: Ossl = ssl(281, "decryption failed or bad record mac");
const ENCRYPTED_LENGTH_TOO_LONG: Ossl = ssl(150, "encrypted length too long");
const BAD_CERTIFICATE: Ossl = ssl(134, "certificate verify failed");
const DECODE_ERROR: Ossl = ssl(137, "decode error");
const INTERNAL: Ossl = ssl(0xC0103, "internal error");
const ILLEGAL_PARAMETER: Ossl = ssl(108, "bad extension");
const TOO_MUCH_DATA: Ossl = ssl(152, "excessive message size");

/// The error for an alert the peer sent; `None` for one that is no error.
fn alert(description: AlertDescription) -> Option<Ossl> {
    let number = u8::from(description);
    let known = ALERTS.iter().find(|(n, ..)| *n == number);
    known.map(|&(_, reason, text)| ssl(reason, text))
}

/// `server` tells on which side it happened.
pub fn translate(error: &Error, server: bool) -> CryptoError {
    let ossl = match error {
        Error::AlertReceived(description) => match alert(*description) {
            Some(e) => e,
            None => return CryptoError::plain(format!("TLS alert {}", u8::from(*description))),
        },
        Error::InappropriateMessage { .. } | Error::InappropriateHandshakeMessage { .. } => {
            UNEXPECTED_MESSAGE
        }
        Error::InvalidMessage(kind) => match kind {
            InvalidMessage::InvalidContentType
            | InvalidMessage::UnknownProtocolVersion
            | InvalidMessage::InvalidEmptyPayload => WRONG_VERSION_NUMBER,
            InvalidMessage::MessageTooLarge | InvalidMessage::HandshakePayloadTooLarge => {
                TOO_MUCH_DATA
            }
            InvalidMessage::MessageTooShort | InvalidMessage::MissingData(_) => LENGTH_TOO_SHORT,
            InvalidMessage::UnexpectedMessage(_) => UNEXPECTED_MESSAGE,
            _ => DECODE_ERROR,
        },
        Error::PeerIncompatible(kind) => match kind {
            PeerIncompatible::NoCipherSuitesInCommon => NO_SHARED_CIPHER,
            PeerIncompatible::NoKxGroupsInCommon | PeerIncompatible::KeyShareExtensionRequired => {
                if server {
                    NO_SUITABLE_KEY_SHARE
                } else {
                    ILLEGAL_PARAMETER
                }
            }
            PeerIncompatible::NoSignatureSchemesInCommon
            | PeerIncompatible::NoCertificateRequestSignatureSchemesInCommon
            | PeerIncompatible::SignatureAlgorithmsExtensionRequired => {
                NO_SUITABLE_SIGNATURE_ALGORITHM
            }
            PeerIncompatible::ServerDoesNotSupportTls12Or13
            | PeerIncompatible::ServerTlsVersionIsDisabledByOurConfig
            | PeerIncompatible::SupportedVersionsExtensionRequired
            | PeerIncompatible::Tls12NotOffered
            | PeerIncompatible::Tls12NotOfferedOrEnabled
            | PeerIncompatible::Tls13RequiredForQuic => UNSUPPORTED_PROTOCOL,
            _ => ILLEGAL_PARAMETER,
        },
        Error::PeerMisbehaved(PeerMisbehaved::TooMuchEarlyDataReceived) => TOO_MUCH_DATA,
        Error::PeerMisbehaved(_) => ILLEGAL_PARAMETER,
        Error::NoCertificatesPresented => NO_PEER_CERTIFICATE,
        Error::NoApplicationProtocol => NO_APPLICATION_PROTOCOL,
        Error::DecryptError => DECRYPTION_FAILED,
        Error::PeerSentOversizedRecord => ENCRYPTED_LENGTH_TOO_LONG,
        Error::InvalidCertificate(rustls::CertificateError::BadSignature) => BAD_SIGNATURE,
        Error::InvalidCertificate(_) => BAD_CERTIFICATE,
        // Among them that no certificate fits the client.
        Error::General(text) if text.contains("no server certificate chain resolved") => {
            NO_SUITABLE_SIGNATURE_ALGORITHM
        }
        _ => INTERNAL,
    };
    ossl.into()
}
