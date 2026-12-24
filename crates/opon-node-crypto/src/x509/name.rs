//! Distinguished names and general names as text.

use super::oids;
use crate::asn1::{Der, Oid, Reader, tag, write};

/// Whether a text can stand in a list as it is.
fn is_plain(text: &str, utf8: bool) -> bool {
    text.chars().all(|c| match c {
        '"' | '\\' | ',' | '\'' => false,
        ' '..='~' => true,
        _ => utf8 && c as u32 >= 0x80,
    })
}

/// Writes a value of a certificate so that it cannot be taken for several: in
/// quotes, as a JSON string, if it has anything unusual. `utf8` tells that
/// letters beyond ASCII may stay.
fn quote(text: &str, utf8: bool) -> String {
    if is_plain(text, utf8) {
        return text.to_owned();
    }
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            ' '..='~' if c != ',' => out.push(c),
            _ if utf8 && c as u32 >= 0x80 => out.push(c),
            _ => out.push_str(&format!("\\u{:04x}", c as u32)),
        }
    }
    out.push('"');
    out
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// The text of an ASN.1 string type.
pub fn string(tag: u8, body: &[u8]) -> String {
    match tag {
        tag::UTF8 => String::from_utf8_lossy(body).into_owned(),
        tag::BMP => {
            let units: Vec<u16> = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_be_bytes(*p))
                .collect();
            String::from_utf16_lossy(&units)
        }
        tag::UNIVERSAL => body
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| char::from_u32(u32::from_be_bytes(*p)).unwrap_or('\u{fffd}'))
            .collect(),
        // The first byte counts the bits that are not used.
        tag::BIT_STRING => latin1(body.get(1..).unwrap_or_default()),
        // Not a string at all: the whole element.
        tag::SEQUENCE | tag::SET => latin1(&write::tlv(tag, body)),
        _ => latin1(body),
    }
}

/// One attribute of a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub oid: String,
    pub value: String,
    tag: u8,
    raw: Vec<u8>,
    /// Belongs to the same set as the one before.
    joined: bool,
}

impl Attribute {
    /// The short name, or the identifier if it has none.
    pub fn name(&self) -> &str {
        oids::attribute(&self.oid).unwrap_or(&self.oid)
    }
}

/// The attributes of a `Name`, in order.
pub fn attributes(name: &[u8]) -> Der<Vec<Attribute>> {
    let mut out = Vec::new();
    let mut sets = Reader::new(name).sequence()?;
    while !sets.is_empty() {
        let mut set = sets.expect(tag::SET)?.reader();
        let mut joined = false;
        while !set.is_empty() {
            let mut pair = set.sequence()?;
            let oid = pair.oid()?.to_string();
            let value = pair.any()?;
            out.push(Attribute {
                oid,
                value: string(value.tag, value.body),
                tag: value.tag,
                raw: value.raw.to_vec(),
                joined,
            });
            joined = true;
        }
    }
    Ok(out)
}

/// Escapes as RFC 2253 does, and control characters if asked to.
fn escape_2253(text: &str, control: bool) -> String {
    let mut out = String::new();
    let last = text.chars().count().saturating_sub(1);
    for (i, c) in text.chars().enumerate() {
        let edge = i == 0 && matches!(c, ' ' | '#') || i == last && c == ' ';
        if edge || matches!(c, ',' | '+' | '"' | '\\' | '<' | '>' | ';') {
            out.push('\\');
            out.push(c);
        } else if control && (c < ' ' || c == '\x7f') {
            out.push_str(&format!("\\{:02X}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// `x509.subject`: one attribute to a line.
pub fn lines(attributes: &[Attribute]) -> String {
    let mut out = String::new();
    for (i, a) in attributes.iter().enumerate() {
        if i != 0 {
            out.push_str(if a.joined { " + " } else { "\n" });
        }
        out.push_str(&format!("{}={}", a.name(), escape_2253(&a.value, true)));
    }
    out
}

/// RFC 2253, which starts at the end; OpenSSL turns sets around too.
fn rfc2253(attributes: &[Attribute]) -> String {
    let mut out = String::new();
    let mut joined = None;
    for a in attributes.iter().rev() {
        let value = if oids::attribute(&a.oid).is_none() || a.tag == tag::OCTET_STRING {
            a.raw
                .iter()
                .fold(String::from("#"), |s, b| s + &format!("{b:02X}"))
        } else {
            escape_2253(&a.value, false)
        };
        if let Some(joined) = joined.replace(a.joined) {
            out.push(if joined { '+' } else { ',' });
        }
        out.push_str(&format!("{}={value}", a.name()));
    }
    out
}

/// What two names are compared by: letters without case, and white space as one
/// blank.
pub fn canonical(name: &[u8]) -> Vec<(String, String, bool)> {
    let fold = |a: Attribute| {
        let words: Vec<_> = a
            .value
            .split_ascii_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        (a.oid, words.join(" "), a.joined)
    };
    attributes(name)
        .unwrap_or_default()
        .into_iter()
        .map(fold)
        .collect()
}

/// The kinds of `GeneralName` that anything is done with.
pub mod kind {
    pub const OTHER: u8 = 0xa0;
    pub const EMAIL: u8 = 0x81;
    pub const DNS: u8 = 0x82;
    pub const X400: u8 = 0xa3;
    pub const DIRECTORY: u8 = 0xa4;
    pub const EDI: u8 = 0xa5;
    pub const URI: u8 = 0x86;
    pub const IP: u8 = 0x87;
    pub const REGISTERED: u8 = 0x88;
}

fn other_name(body: &[u8]) -> Option<String> {
    let mut r = Reader::new(body);
    let (name, wanted) = match r.oid().ok()?.to_string().as_str() {
        "1.3.6.1.5.5.7.8.5" => ("XmppAddr", tag::UTF8),
        "1.3.6.1.5.5.7.8.7" => ("SRVName", tag::IA5),
        "1.3.6.1.5.5.7.8.8" => ("NAIRealm", tag::UTF8),
        "1.3.6.1.5.5.7.8.9" => ("SmtpUTF8Mailbox", tag::UTF8),
        "1.3.6.1.4.1.311.20.2.3" => ("UPN", tag::UTF8),
        _ => return None,
    };
    let value = r.expect(kind::OTHER).ok()?.reader().any().ok()?;
    if value.tag != wanted {
        return None;
    }
    let text = string(value.tag, value.body);
    // Quoted together, so that the name cannot be told apart wrongly.
    let whole = quote(&text, value.tag == tag::UTF8);
    Some(match whole.strip_prefix('"') {
        Some(rest) => format!("\"{name}:{rest}"),
        None => format!("{name}:{whole}"),
    })
}

/// A `GeneralName` as OpenSSL prints it, but unambiguous.
pub fn general(tag: u8, body: &[u8]) -> String {
    match tag {
        kind::EMAIL => format!("email:{}", quote(&latin1(body), false)),
        kind::DNS => format!("DNS:{}", quote(&latin1(body), false)),
        kind::URI => format!("URI:{}", quote(&latin1(body), false)),
        kind::IP => format!("IP Address:{}", ip(body)),
        kind::DIRECTORY => {
            let name = attributes(body).unwrap_or_default();
            format!("DirName:{}", quote(&rfc2253(&name), true))
        }
        kind::REGISTERED => {
            let oid = Oid::new(body).map(|o| o.to_string()).unwrap_or_default();
            format!("Registered ID:{oid}")
        }
        kind::OTHER => {
            format!(
                "othername:{}",
                other_name(body).unwrap_or_else(|| "<unsupported>".into())
            )
        }
        kind::X400 => "X400Name:<unsupported>".into(),
        _ => "EdiPartyName:<unsupported>".into(),
    }
}

fn ip(body: &[u8]) -> String {
    match body.len() {
        4 => format!("{}.{}.{}.{}", body[0], body[1], body[2], body[3]),
        16 => {
            let groups = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_be_bytes(*p));
            groups
                .map(|g| format!("{g:X}"))
                .collect::<Vec<_>>()
                .join(":")
        }
        n => format!("<invalid length={n}>"),
    }
}
