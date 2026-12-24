//! DNS messages (RFC 1035 and those after it): writing questions, reading
//! answers. What arrives comes from anybody who can send us a datagram, so
//! nothing in it is trusted: every access is checked, and names cannot loop.

use std::net::{Ipv4Addr, Ipv6Addr};

pub mod kind {
    pub const A: u16 = 1;
    pub const NS: u16 = 2;
    pub const CNAME: u16 = 5;
    pub const SOA: u16 = 6;
    pub const PTR: u16 = 12;
    pub const MX: u16 = 15;
    pub const TXT: u16 = 16;
    pub const AAAA: u16 = 28;
    pub const SRV: u16 = 33;
    pub const NAPTR: u16 = 35;
    pub const TLSA: u16 = 52;
    pub const ANY: u16 = 255;
    pub const CAA: u16 = 257;
}
const CLASS_IN: u16 = 1;

/// A name that cannot be asked for.
#[derive(Debug, PartialEq)]
pub struct BadName;

/// A name in the form messages have it. As in zone files, a backslash takes
/// the meaning from the next character, or begins a number of three digits.
pub fn encode_name(name: &str) -> Result<Vec<u8>, BadName> {
    let mut out = Vec::with_capacity(name.len() + 2);
    let mut label: Vec<u8> = Vec::new();
    let mut end = |label: &mut Vec<u8>| {
        if label.is_empty() || label.len() > 63 {
            return Err(BadName);
        }
        out.push(label.len() as u8);
        out.append(label);
        Ok(())
    };
    let mut bytes = name.bytes().peekable();
    if name == "." {
        return Ok(vec![0]);
    }
    let mut is_open = false;
    while let Some(byte) = bytes.next() {
        is_open = byte != b'.';
        match byte {
            b'.' => end(&mut label)?,
            b'\\' => match bytes.next().ok_or(BadName)? {
                digit if digit.is_ascii_digit() => {
                    let mut number = (digit - b'0') as u32;
                    for _ in 0..2 {
                        let digit = bytes.next().filter(u8::is_ascii_digit).ok_or(BadName)?;
                        number = number * 10 + (digit - b'0') as u32;
                    }
                    label.push(u8::try_from(number).map_err(|_| BadName)?);
                }
                other => label.push(other),
            },
            other => label.push(other),
        }
    }
    if is_open {
        end(&mut label)?;
    }
    out.push(0);
    if out.len() > 255 {
        Err(BadName)
    } else {
        Ok(out)
    }
}

/// A query for records of a kind, asking the server to resolve recursively.
pub fn query(id: u16, name: &[u8], kind: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + name.len());
    out.extend(id.to_be_bytes());
    out.extend([0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(name);
    out.extend(kind.to_be_bytes());
    out.extend(CLASS_IN.to_be_bytes());
    out
}

/// The name that is asked for to find the names of an address.
pub fn reverse_name(ip: std::net::IpAddr) -> String {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            format!("{d}.{c}.{b}.{a}.in-addr.arpa")
        }
        std::net::IpAddr::V6(v6) => {
            let mut name = String::with_capacity(72);
            for byte in v6.octets().iter().rev() {
                name.push_str(&format!("{:x}.{:x}.", byte & 15, byte >> 4));
            }
            name + "ip6.arpa"
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Data {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Ns(String),
    Cname(String),
    Ptr(String),
    Mx {
        priority: u16,
        exchange: String,
    },
    Txt(Vec<Vec<u8>>),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        name: String,
    },
    Soa {
        nsname: String,
        hostmaster: String,
        numbers: [u32; 5],
    },
    Naptr {
        order: u16,
        preference: u16,
        flags: Vec<u8>,
        service: Vec<u8>,
        regexp: Vec<u8>,
        replacement: String,
    },
    Caa {
        critical: u8,
        property: Vec<u8>,
        value: Vec<u8>,
    },
    Tlsa {
        usage: u8,
        selector: u8,
        matching: u8,
        data: Vec<u8>,
    },
}

#[derive(Debug, PartialEq)]
pub struct Record {
    pub ttl: u32,
    pub data: Data,
}

pub struct Answer {
    /// The response code of the header.
    pub code: u8,
    pub is_truncated: bool,
    pub records: Vec<Record>,
}

/// Why a message was not read.
#[derive(Debug, PartialEq)]
pub enum Unread {
    /// It is no answer to what was asked.
    Foreign,
    /// It is one, but not well formed.
    Malformed,
}

/// Reads the answer to the message that was sent.
pub fn read_answer(message: &[u8], sent: &[u8]) -> Result<Answer, Unread> {
    let mut reader = Reader { message, at: 0 };
    let header: [u16; 6] = {
        let mut header = [0; 6];
        for field in &mut header {
            *field = reader.u16().ok_or(Unread::Foreign)?;
        }
        header
    };
    let [id, flags, questions, answers, ..] = header;
    const RESPONSE: u16 = 0x8000;
    const TRUNCATED: u16 = 0x0200;
    if id.to_be_bytes() != sent[..2] || flags & RESPONSE == 0 {
        return Err(Unread::Foreign);
    }
    let answer = |records| Answer {
        code: (flags & 15) as u8,
        is_truncated: flags & TRUNCATED != 0,
        records,
    };
    // Servers that do not understand a question may leave it out of the
    // answer. Otherwise it must be ours, or somebody is guessing ids.
    let asked = &sent[12..];
    match questions {
        0 if flags & 15 != 0 => return Ok(answer(Vec::new())),
        1 => {
            let start = reader.at;
            reader.skip_name().ok_or(Unread::Foreign)?;
            reader.take(4).ok_or(Unread::Foreign)?;
            if !message[start..reader.at].eq_ignore_ascii_case(asked) {
                return Err(Unread::Foreign);
            }
        }
        _ => return Err(Unread::Foreign),
    }
    if flags & TRUNCATED != 0 {
        return Ok(answer(Vec::new()));
    }
    let mut records = Vec::new();
    for _ in 0..answers {
        if let Some(record) = reader.record().ok_or(Unread::Malformed)? {
            records.push(record);
        }
    }
    Ok(answer(records))
}

struct Reader<'a> {
    message: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let bytes = self.message.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(bytes)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    /// Bytes with their length before them.
    fn string(&mut self) -> Option<Vec<u8>> {
        let length = self.u8()?;
        Some(self.take(length as usize)?.to_vec())
    }

    fn skip_name(&mut self) -> Option<()> {
        loop {
            match self.u8()? {
                0 => return Some(()),
                length @ 1..=63 => drop(self.take(length as usize)?),
                192.. => return self.u8().map(drop),
                _ => return None,
            }
        }
    }
    /// A name, which may go on elsewhere in the message. Every jump must lead
    /// further back than the last, so that there is an end.
    fn name(&mut self) -> Option<String> {
        let mut name = String::new();
        let mut after = None;
        let mut limit = self.at;
        let mut length = 0;
        loop {
            match self.u8()? {
                0 => break,
                n @ 1..=63 => {
                    length += n as usize + 1;
                    if length > 254 {
                        return None;
                    }
                    if !name.is_empty() {
                        name.push('.');
                    }
                    self.take(n as usize)?
                        .iter()
                        .for_each(|&byte| push_escaped(&mut name, byte));
                }
                n @ 192.. => {
                    let to = ((n as usize & 63) << 8) | self.u8()? as usize;
                    after.get_or_insert(self.at);
                    if to >= limit {
                        return None;
                    }
                    limit = to;
                    self.at = to;
                }
                _ => return None,
            }
        }
        if let Some(after) = after {
            self.at = after;
        }
        Some(name)
    }

    /// `Some(None)` for a record of a kind or class we do not know.
    fn record(&mut self) -> Option<Option<Record>> {
        self.skip_name()?;
        let (kind, class, ttl) = (self.u16()?, self.u16()?, self.u32()?);
        let length = self.u16()? as usize;
        let end = self
            .at
            .checked_add(length)
            .filter(|end| *end <= self.message.len())?;
        if class != CLASS_IN {
            self.at = end;
            return Some(None);
        }
        let data = match kind {
            kind::A => Data::A(<[u8; 4]>::try_from(self.take(4)?).ok()?.into()),
            kind::AAAA => Data::Aaaa(<[u8; 16]>::try_from(self.take(16)?).ok()?.into()),
            kind::NS => Data::Ns(self.name()?),
            kind::CNAME => Data::Cname(self.name()?),
            kind::PTR => Data::Ptr(self.name()?),
            kind::MX => Data::Mx {
                priority: self.u16()?,
                exchange: self.name()?,
            },
            kind::TXT => {
                let mut parts = Vec::new();
                while self.at < end {
                    parts.push(self.string()?);
                }
                Data::Txt(parts)
            }
            kind::SRV => Data::Srv {
                priority: self.u16()?,
                weight: self.u16()?,
                port: self.u16()?,
                name: self.name()?,
            },
            kind::SOA => {
                let (nsname, hostmaster) = (self.name()?, self.name()?);
                let mut numbers = [0; 5];
                for number in &mut numbers {
                    *number = self.u32()?;
                }
                Data::Soa {
                    nsname,
                    hostmaster,
                    numbers,
                }
            }
            kind::NAPTR => Data::Naptr {
                order: self.u16()?,
                preference: self.u16()?,
                flags: self.string()?,
                service: self.string()?,
                regexp: self.string()?,
                replacement: self.name()?,
            },
            kind::CAA => {
                let (critical, property) = (self.u8()?, self.string()?);
                if property.is_empty() {
                    return None;
                }
                Data::Caa {
                    critical,
                    property,
                    value: self.take(end.checked_sub(self.at)?)?.to_vec(),
                }
            }
            kind::TLSA => {
                let (usage, selector, matching) = (self.u8()?, self.u8()?, self.u8()?);
                Data::Tlsa {
                    usage,
                    selector,
                    matching,
                    data: self.take(end.checked_sub(self.at)?)?.to_vec(),
                }
            }
            _ => {
                self.at = end;
                return Some(None);
            }
        };
        // A record that says one length and has another is no record. As a
        // number a lifetime has 31 bits; with more it is over at once.
        let ttl = if ttl > i32::MAX as u32 { 0 } else { ttl };
        (self.at == end).then_some(Some(Record { ttl, data }))
    }
}

/// Adds a byte of a label as zone files write it, so that a dot inside of one
/// cannot be taken for the end of it.
fn push_escaped(name: &mut String, byte: u8) {
    match byte {
        b'"' | b'.' | b';' | b'\\' | b'(' | b')' | b'@' | b'$' => {
            name.push('\\');
            name.push(byte as char);
        }
        0x21..=0x7e => name.push(byte as char),
        _ => name.push_str(&format!("\\{byte:03}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(sent: &[u8], flags: u16, count: u16, records: &[u8]) -> Vec<u8> {
        let mut out = sent[..2].to_vec();
        out.extend(flags.to_be_bytes());
        out.extend([0, 1]);
        out.extend(count.to_be_bytes());
        out.extend([0; 4]);
        out.extend(&sent[12..]);
        out.extend(records);
        out
    }

    #[test]
    fn names() {
        assert_eq!(encode_name("a.bc").unwrap(), b"\x01a\x02bc\0");
        assert_eq!(encode_name("a.bc.").unwrap(), b"\x01a\x02bc\0");
        assert_eq!(encode_name("a\\.b\\046c").unwrap(), b"\x05a.b.c\0");
        assert_eq!(encode_name("a..b"), Err(BadName));
        assert_eq!(encode_name(".a"), Err(BadName));
        assert_eq!(encode_name(&"x".repeat(64)), Err(BadName));
        assert_eq!(encode_name(&"abcdefg.".repeat(32)), Err(BadName));
        assert_eq!(
            reverse_name("1.2.3.4".parse().unwrap()),
            "4.3.2.1.in-addr.arpa"
        );
    }

    #[test]
    fn answers_with_compressed_names() {
        let sent = query(7, &encode_name("example.org").unwrap(), kind::MX);
        // Priority 10, "mail" and then the name at offset 12.
        let record = b"\xc0\x0c\0\x0f\0\x01\0\0\0\x3c\0\x09\0\x0a\x04mail\xc0\x0c";
        let answer = read_answer(&message(&sent, 0x8180, 1, record), &sent).unwrap();
        let data = Data::Mx {
            priority: 10,
            exchange: "mail.example.org".into(),
        };
        assert_eq!(answer.records, [Record { ttl: 60, data }]);
    }

    #[test]
    fn hostile_messages() {
        let sent = query(7, &encode_name("a.b").unwrap(), kind::CNAME);
        // A name that points at itself.
        let start = (12 + sent.len() - 12 + 12) as u8;
        let looping = [&b"\xc0\x0c\0\x05\0\x01\0\0\0\0\0\x02\xc0"[..], &[start]].concat();
        let read = |count, records: &[u8]| {
            read_answer(&message(&sent, 0x8180, count, records), &sent).err()
        };
        assert_eq!(read(1, &looping), Some(Unread::Malformed));
        // Fewer records than it says, and a length past the end.
        assert_eq!(read(2, b""), Some(Unread::Malformed));
        assert_eq!(
            read(1, b"\xc0\x0c\0\x01\0\x01\0\0\0\0\xff\xff\x01"),
            Some(Unread::Malformed)
        );
        // Another id, and another question.
        let mut other = message(&sent, 0x8180, 0, b"");
        other[1] ^= 1;
        assert_eq!(read_answer(&other, &sent).err(), Some(Unread::Foreign));
        let asked = query(7, &encode_name("a.c").unwrap(), kind::CNAME);
        assert_eq!(
            read_answer(&message(&asked, 0x8180, 0, b""), &sent).err(),
            Some(Unread::Foreign)
        );
    }
}
