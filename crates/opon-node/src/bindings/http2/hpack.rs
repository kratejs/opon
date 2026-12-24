//! HPACK (RFC 7541): header compression of HTTP/2.
//!
//! What a peer sends is limited everywhere: strings by the block they are in,
//! the table by the size we allow, and lists by whoever takes the fields.

use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    /// Must never go into a table, here or further on.
    pub is_sensitive: bool,
}
impl Field {
    pub fn new(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Field {
        Field {
            name: name.into(),
            value: value.into(),
            is_sensitive: false,
        }
    }
    /// What it counts for in a table (4.1).
    pub fn size(&self) -> usize {
        self.name.len() + self.value.len() + 32
    }
}

/// A block that cannot be read. The connection is lost: the tables of both
/// sides are no longer the same.
#[derive(Debug, PartialEq, Eq)]
pub struct Broken;

static STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

// ---------------------------------------------------------------------------
// The table of recent fields

/// The latest first.
struct Table {
    fields: VecDeque<Field>,
    size: usize,
    limit: usize,
    /// Fields ever added, by which the encoder finds their places.
    added: u64,
}
impl Table {
    fn new(limit: usize) -> Table {
        Table {
            fields: VecDeque::new(),
            size: 0,
            limit,
            added: 0,
        }
    }
    fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.shrink(limit);
    }
    fn shrink(&mut self, to: usize) {
        while self.size > to {
            let field = self.fields.pop_back().expect("something has a size");
            self.size -= field.size();
        }
    }
    /// Says whether there was room. If not, the table is empty now (4.4).
    fn add(&mut self, field: Field) -> bool {
        let size = field.size();
        self.shrink(self.limit.saturating_sub(size));
        if size > self.limit {
            return false;
        }
        self.size += size;
        self.added += 1;
        self.fields.push_front(field);
        true
    }
}

// ---------------------------------------------------------------------------
// Numbers and strings

/// Writes a number whose first bits share a byte with `flags` (5.1).
fn write_number(out: &mut Vec<u8>, flags: u8, bits: u32, mut number: usize) {
    let most = (1usize << bits) - 1;
    if number < most {
        out.push(flags | number as u8);
        return;
    }
    out.push(flags | most as u8);
    number -= most;
    while number >= 128 {
        out.push(number as u8 | 128);
        number >>= 7;
    }
    out.push(number as u8);
}

fn write_string(out: &mut Vec<u8>, text: &[u8]) {
    let bits: usize = text.iter().map(|&b| LENGTHS[b as usize] as usize).sum();
    let length = bits.div_ceil(8);
    if length >= text.len() {
        write_number(out, 0, 7, text.len());
        out.extend_from_slice(text);
        return;
    }
    write_number(out, 0x80, 7, length);
    let (mut buffer, mut count) = (0u64, 0u32);
    for &byte in text {
        let (code, length) = (HUFFMAN.codes[byte as usize], LENGTHS[byte as usize] as u32);
        buffer = buffer << length | code as u64;
        count += length;
        while count >= 8 {
            count -= 8;
            out.push((buffer >> count) as u8);
        }
    }
    if count > 0 {
        // The rest is filled with ones.
        out.push((buffer << (8 - count)) as u8 | (0xff >> count));
    }
}

struct Reader<'a> {
    block: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn number(&mut self, bits: u32) -> Result<usize, Broken> {
        let most = (1usize << bits) - 1;
        let first = *self.block.get(self.at).ok_or(Broken)? as usize & most;
        self.at += 1;
        if first < most {
            return Ok(first);
        }
        let mut number = most;
        // Four bytes are more than any length or index there can be.
        for i in 0..4 {
            let byte = *self.block.get(self.at).ok_or(Broken)? as usize;
            self.at += 1;
            number += (byte & 127) << (7 * i);
            if byte & 128 == 0 {
                return Ok(number);
            }
        }
        Err(Broken)
    }
    fn string(&mut self) -> Result<Vec<u8>, Broken> {
        let is_compressed = self.block.get(self.at).ok_or(Broken)? & 0x80 != 0;
        let length = self.number(7)?;
        let end = self.at.checked_add(length).ok_or(Broken)?;
        let bytes = self.block.get(self.at..end).ok_or(Broken)?;
        self.at = end;
        if is_compressed {
            expand(bytes)
        } else {
            Ok(bytes.to_vec())
        }
    }
}

// ---------------------------------------------------------------------------
// Huffman codes (appendix B)

/// Bits of the code of each byte, and of the end of a string. The codes follow
/// from them: they count up, from the shortest and by byte.
static LENGTHS: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 6, 10, 10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, 5, 5,
    5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, 15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6,
    6, 5, 6, 7, 6, 5, 5, 6, 7, 7, 7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20, 22, 22, 22, 23, 22,
    23, 23, 23, 23, 23, 24, 23, 24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, 22,
    21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20,
    22, 22, 22, 23, 22, 22, 23, 26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19,
    21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27, 20, 24, 20, 21, 22, 21, 21, 23, 22,
    22, 25, 25, 24, 24, 26, 23, 26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26, 30,
];
const LONGEST: usize = 30;

struct Huffman {
    codes: [u32; 257],
    /// For each length: the first code, how many there are, and where their
    /// symbols begin in `symbols`.
    first: [(u32, u32, u32); LONGEST + 1],
    symbols: [u16; 257],
}
static HUFFMAN: Huffman = {
    let mut table = Huffman {
        codes: [0; 257],
        first: [(0, 0, 0); LONGEST + 1],
        symbols: [0; 257],
    };
    let (mut code, mut found, mut length) = (0u32, 0, 1);
    while length <= LONGEST {
        code <<= 1;
        let begin = found;
        table.first[length] = (code, 0, begin as u32);
        let mut symbol = 0;
        while symbol < 257 {
            if LENGTHS[symbol] as usize == length {
                table.codes[symbol] = code;
                table.symbols[found] = symbol as u16;
                code += 1;
                found += 1;
            }
            symbol += 1;
        }
        table.first[length].1 = (found - begin) as u32;
        length += 1;
    }
    table
};

fn expand(bytes: &[u8]) -> Result<Vec<u8>, Broken> {
    let mut out = Vec::with_capacity(bytes.len() * 8 / 5 + 1);
    let (mut code, mut length) = (0u32, 0usize);
    for &byte in bytes {
        for bit in (0..8).rev() {
            code = code << 1 | (byte >> bit & 1) as u32;
            length += 1;
            // The shortest code has five bits.
            if length < 5 {
                continue;
            }
            let (first, count, begin) = HUFFMAN.first[length];
            if code.wrapping_sub(first) < count {
                let symbol = HUFFMAN.symbols[(begin + code - first) as usize];
                // The end of a string must not be written out (5.2).
                out.push(u8::try_from(symbol).map_err(|_| Broken)?);
                (code, length) = (0, 0);
            } else if length == LONGEST {
                return Err(Broken);
            }
        }
    }
    // What is left fills up the last byte, with ones only.
    if length > 7 || code != (1 << length) - 1 {
        Err(Broken)
    } else {
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Decoding

pub struct Decoder {
    table: Table,
    /// The limit we told the peer, below which it may choose.
    most: usize,
}
impl Decoder {
    pub fn new(limit: usize) -> Decoder {
        Decoder {
            table: Table::new(limit),
            most: limit,
        }
    }
    /// The peer has acknowledged another limit.
    pub fn set_most(&mut self, most: usize) {
        self.most = most;
        if self.table.limit > most {
            self.table.set_limit(most);
        }
    }
    pub fn table_size(&self) -> usize {
        self.table.size
    }

    fn field(&self, index: usize) -> Result<Field, Broken> {
        let i = index.checked_sub(1).ok_or(Broken)?;
        match STATIC_TABLE.get(i) {
            Some(&(name, value)) => Ok(Field::new(name, value)),
            None => self
                .table
                .fields
                .get(i - STATIC_TABLE.len())
                .cloned()
                .ok_or(Broken),
        }
    }

    /// Reads a whole block. `take` gets the fields; those it does not want
    /// must be read all the same, for the sake of the table.
    pub fn decode(&mut self, block: &[u8], mut take: impl FnMut(Field)) -> Result<(), Broken> {
        let mut reader = Reader { block, at: 0 };
        let mut has_fields = false;
        while let Some(&byte) = block.get(reader.at) {
            if byte & 0xe0 == 0x20 {
                // Another size for the table, allowed only at the beginning.
                let limit = reader.number(5)?;
                if has_fields || limit > self.most {
                    return Err(Broken);
                }
                self.table.set_limit(limit);
                continue;
            }
            has_fields = true;
            if byte & 0x80 != 0 {
                let index = reader.number(7)?;
                take(self.field(index)?);
                continue;
            }
            let is_kept = byte & 0x40 != 0;
            let index = reader.number(if is_kept { 6 } else { 4 })?;
            let name = if index == 0 {
                reader.string()?
            } else {
                self.field(index)?.name
            };
            let value = reader.string()?;
            let field = Field {
                name,
                value,
                is_sensitive: byte & 0xf0 == 0x10,
            };
            if is_kept {
                self.table.add(field.clone());
            }
            take(field);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Encoding

pub struct Encoder {
    table: Table,
    /// Where fields and names were added last, counted by `Table::added`.
    places: HashMap<(Vec<u8>, Vec<u8>), u64>,
    names: HashMap<Vec<u8>, u64>,
    /// The most memory we give it, whatever the peer allows.
    own_limit: usize,
    /// A change that the next block has to begin with: the smallest limit
    /// there was meanwhile, and the last.
    change: Option<(usize, usize)>,
}
impl Encoder {
    pub fn new(own_limit: usize) -> Encoder {
        const INITIAL: usize = 4096;
        let limit = own_limit.min(INITIAL);
        Encoder {
            table: Table::new(limit),
            places: HashMap::new(),
            names: HashMap::new(),
            own_limit,
            change: (limit < INITIAL).then_some((limit, limit)),
        }
    }
    /// The peer allows a table of another size.
    pub fn set_limit(&mut self, limit: usize) {
        let limit = limit.min(self.own_limit);
        if limit == self.table.limit && self.change.is_none() {
            return;
        }
        let smallest = self.change.map_or(limit, |c| c.0.min(limit));
        self.change = Some((smallest, limit));
        self.table.set_limit(limit);
    }
    pub fn table_size(&self) -> usize {
        self.table.size
    }

    /// The index of what was the `n`-th to be added, if it is still there.
    fn index(&self, n: Option<&u64>) -> Option<usize> {
        let back = (self.table.added - n?) as usize;
        (back < self.table.fields.len()).then_some(STATIC_TABLE.len() + 1 + back)
    }

    pub fn encode(&mut self, fields: &[Field], out: &mut Vec<u8>) {
        if let Some((smallest, last)) = self.change.take() {
            if smallest < last {
                write_number(out, 0x20, 5, smallest);
            }
            write_number(out, 0x20, 5, last);
        }
        for field in fields {
            self.encode_one(field, out);
        }
        // Places of fields that are gone are of no use.
        let remaining = self.table.fields.len();
        if self.places.len() > 2 * remaining + 64 {
            let oldest = self.table.added - remaining as u64;
            self.places.retain(|_, n| *n > oldest);
            self.names.retain(|_, n| *n > oldest);
        }
    }
    fn encode_one(&mut self, field: &Field, out: &mut Vec<u8>) {
        let same_name = STATIC_TABLE
            .iter()
            .position(|e| e.0.as_bytes() == field.name);
        let key = (field.name.clone(), field.value.clone());
        if !field.is_sensitive {
            let same = same_name.and_then(|start| {
                let names = STATIC_TABLE[start..]
                    .iter()
                    .take_while(|e| e.0.as_bytes() == field.name);
                names
                    .enumerate()
                    .find(|(_, e)| e.1.as_bytes() == field.value)
                    .map(|(i, _)| start + i + 1)
            });
            if let Some(index) = same.or_else(|| self.index(self.places.get(&key))) {
                return write_number(out, 0x80, 7, index);
            }
        }
        let name = same_name
            .map(|i| i + 1)
            .or_else(|| self.index(self.names.get(&field.name)));
        // What changes each time would only push out what does not.
        let is_kept = !field.is_sensitive
            && field.size() <= self.table.limit * 3 / 4
            && !matches!(
                &*field.name,
                b":path" | b"content-length" | b"age" | b"etag" | b"if-none-match" | b"location"
            );
        let (flags, bits) = match (field.is_sensitive, is_kept) {
            (true, _) => (0x10, 4),
            (_, true) => (0x40, 6),
            _ => (0, 4),
        };
        write_number(out, flags, bits, name.unwrap_or(0));
        if name.is_none() {
            write_string(out, &field.name);
        }
        write_string(out, &field.value);
        if is_kept && self.table.add(field.clone()) {
            self.names.insert(field.name.clone(), self.table.added);
            self.places.insert(key, self.table.added);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(decoder: &mut Decoder, block: &[u8]) -> Result<Vec<Field>, Broken> {
        let mut fields = Vec::new();
        decoder.decode(block, |f| fields.push(f)).map(|()| fields)
    }

    /// RFC 7541, C.4: requests with Huffman codes.
    #[test]
    fn examples_of_the_rfc() {
        let mut decoder = Decoder::new(4096);
        let first = b"\x82\x86\x84\x41\x8c\xf1\xe3\xc2\xe5\xf2\x3a\x6b\xa0\xab\x90\xf4\xff";
        let fields = decode(&mut decoder, first).unwrap();
        let expected = [
            Field::new(":method", "GET"),
            Field::new(":scheme", "http"),
            Field::new(":path", "/"),
            Field::new(":authority", "www.example.com"),
        ];
        assert_eq!(fields, expected);
        let second = b"\x82\x86\x84\xbe\x58\x86\xa8\xeb\x10\x64\x9c\xbf";
        let fields = decode(&mut decoder, second).unwrap();
        assert_eq!(fields[3], expected[3]);
        assert_eq!(fields[4], Field::new("cache-control", "no-cache"));
        assert_eq!(decoder.table_size(), 110);
        let mut out = Vec::new();
        write_string(&mut out, b"www.example.com");
        assert_eq!(out, first[4..]);
    }

    #[test]
    fn round_trips_with_a_small_table() {
        let (mut encoder, mut decoder) = (Encoder::new(4096), Decoder::new(4096));
        for limit in [4096, 200, 0, 300] {
            encoder.set_limit(limit);
            decoder.set_most(limit);
            for i in 0..20 {
                let mut secret = Field::new("authorization", format!("x{i}"));
                secret.is_sensitive = true;
                let every: Vec<u8> = (0..=255).collect();
                let fields = vec![
                    Field::new("a", format!("{}", i % 3)),
                    secret,
                    Field::new("b", every),
                    Field::new("a", ""),
                ];
                let mut block = Vec::new();
                encoder.encode(&fields, &mut block);
                assert_eq!(decode(&mut decoder, &block).unwrap(), fields);
                assert_eq!(encoder.table_size(), decoder.table_size());
            }
        }
    }

    #[test]
    fn broken_blocks() {
        for block in [
            &b"\x80"[..],                    // index 0
            b"\xff\x80\x80\x80\x80\x01",     // a number without end
            b"\xbe",                         // nothing there
            b"\x40\x05ab",                   // too short
            b"\x82\x20",                     // a size after a field
            b"\x3f\xff\xff\x03",             // a size above the limit
            b"\x00\x81\x00\x00",             // filled up with zeros
            b"\x00\x84\xff\xff\xff\xff\x00", // the end of a string, written out
        ] {
            assert_eq!(
                decode(&mut Decoder::new(4096), block),
                Err(Broken),
                "{block:x?}"
            );
        }
    }
}
