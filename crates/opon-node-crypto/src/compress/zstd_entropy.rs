//! Encoding a Zstandard block: literals with Huffman codes, sequences with FSE.
//! RFC 8878, sections 3.1.1.3 and 4. All of it runs on the caller's own data,
//! and tests/zlib_diff.rs has every result read by libzstd.

/// `literals` bytes to copy, then `length` bytes from `offset` back.
#[derive(Clone, Copy, Debug)]
pub struct Sequence {
    pub literals: u32,
    pub length: u32,
    pub offset: u32,
}

/// Bits, the first one lowest. The decoder reads them from the end.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    held: u64,
    count: u32,
}

impl Bits {
    /// Adds the lowest `n` bits of `value`, at most 32.
    fn add(&mut self, value: u32, n: u32) {
        self.held |= (u64::from(value) & ((1 << n) - 1)) << self.count;
        self.count += n;
        if self.count >= 32 {
            self.out
                .extend_from_slice(&(self.held as u32).to_le_bytes());
            self.held >>= 32;
            self.count -= 32;
        }
    }

    fn bytes(mut self) -> Vec<u8> {
        let n = self.count.div_ceil(8) as usize;
        self.out.extend_from_slice(&self.held.to_le_bytes()[..n]);
        self.out
    }

    /// Ends a stream that is read backwards: a one bit marks its end.
    fn close(mut self) -> Vec<u8> {
        self.add(1, 1);
        self.bytes()
    }
}

// ---------------------------------------------------------------------------
// FSE
// ---------------------------------------------------------------------------

/// An encoding table for one distribution.
struct Fse {
    log: u32,
    /// The state that follows, grouped by symbol.
    next: Vec<u16>,
    /// For every symbol: `(bits << 16) - lowest state`, and its place in `next`.
    symbols: Vec<(u32, i32)>,
    normal: Vec<i16>,
}

impl Fse {
    /// `normal` holds the shares of a table of `1 << log` states; -1 stands for
    /// less than one.
    fn new(normal: &[i16], log: u32) -> Self {
        let size = 1usize << log;
        let mut symbol_at = vec![0u8; size];
        let mut high = size;
        for (s, &n) in normal.iter().enumerate() {
            if n == -1 {
                high -= 1;
                symbol_at[high] = s as u8;
            }
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mut at = 0;
        for (s, &n) in normal.iter().enumerate() {
            for _ in 0..n.max(0) {
                symbol_at[at] = s as u8;
                loop {
                    at = (at + step) & (size - 1);
                    if at < high {
                        break;
                    }
                }
            }
        }
        let mut starts = Vec::with_capacity(normal.len());
        let mut symbols = Vec::with_capacity(normal.len());
        let mut total = 0i32;
        for &n in normal {
            starts.push(total as usize);
            let count = i32::from(n.unsigned_abs());
            symbols.push(match count {
                0 => (((log + 1) << 16) - (1 << log), 0),
                1 => ((log << 16) - (1 << log), total - 1),
                _ => {
                    let bits = log - (count - 1).ilog2();
                    ((bits << 16) - ((count as u32) << bits), total - count)
                }
            });
            total += count;
        }
        let mut next = vec![0u16; size];
        for (state, &s) in symbol_at.iter().enumerate() {
            next[starts[usize::from(s)]] = (size + state) as u16;
            starts[usize::from(s)] += 1;
        }
        Fse {
            log,
            next,
            symbols,
            normal: normal.to_vec(),
        }
    }

    /// The state that ends with `symbol`.
    fn first(&self, symbol: u8) -> u32 {
        let (delta, place) = self.symbols[usize::from(symbol)];
        let bits = (delta + (1 << 15)) >> 16;
        let value = (bits << 16).wrapping_sub(delta);
        u32::from(self.next[((value >> bits) as i32 + place) as usize])
    }

    fn encode(&self, state: &mut u32, symbol: u8, out: &mut Bits) {
        let (delta, place) = self.symbols[usize::from(symbol)];
        let bits = (*state + delta) >> 16;
        out.add(*state, bits);
        *state = u32::from(self.next[((*state >> bits) as i32 + place) as usize]);
    }

    /// Bits for `counts` symbols, in 1/256; `None` if some have no code.
    fn cost(&self, counts: &[u32]) -> Option<u64> {
        let mut total = 0;
        for (s, &count) in counts.iter().enumerate().filter(|&(_, &c)| c != 0) {
            let share = self
                .normal
                .get(s)
                .copied()
                .filter(|&n| n != 0)?
                .unsigned_abs();
            let bits = f64::from(self.log) - f64::from(share).log2();
            total += (bits * 256.0) as u64 * u64::from(count);
        }
        Some(total)
    }

    /// The description of the table that goes before its data.
    fn describe(&self) -> Vec<u8> {
        let size = 1i32 << self.log;
        let mut out = Bits::default();
        out.add(self.log - 5, 4);
        let (mut remaining, mut threshold, mut bits) = (size + 1, size, self.log + 1);
        let mut s = 0;
        let mut after_zero = false;
        while s < self.normal.len() && remaining > 1 {
            if after_zero {
                let mut run = self.normal[s..].iter().take_while(|&&n| n == 0).count();
                s += run;
                while run >= 3 {
                    out.add(3, 2);
                    run -= 3;
                }
                out.add(run as u32, 2);
            }
            let n = i32::from(self.normal[s]);
            s += 1;
            let max = 2 * threshold - 1 - remaining;
            remaining -= n.abs();
            let mut value = n + 1;
            if value >= threshold {
                value += max;
            }
            out.add(value as u32, bits - u32::from(value < max));
            after_zero = n == 0;
            while remaining < threshold {
                bits -= 1;
                threshold >>= 1;
            }
        }
        out.bytes()
    }
}

/// Shares of a table of `1 << log` states in proportion to `counts`, at least
/// two of which are not 0.
fn normalize(counts: &[u32], log: u32) -> Vec<i16> {
    let total: u64 = counts.iter().map(|&c| u64::from(c)).sum();
    let size = 1i64 << log;
    let mut normal: Vec<i64> = counts
        .iter()
        .map(|&c| {
            let share = (u64::from(c) * size as u64 + total / 2) / total;
            if c == 0 { 0 } else { share.max(1) as i64 }
        })
        .collect();
    let mut rest = size - normal.iter().sum::<i64>();
    while rest != 0 {
        // The largest one feels a change the least.
        let largest = normal.iter_mut().max().expect("there are symbols");
        let change = if rest > 0 {
            rest
        } else {
            rest.max(-(*largest / 2).max(1))
        };
        *largest += change;
        rest -= change;
    }
    normal.into_iter().map(|n| n as i16).collect()
}

/// The table size for so many symbols of an alphabet, within `max`.
fn table_log(count: usize, highest: usize, max: u32) -> u32 {
    let by_count = (count.max(2) as u32 - 1).ilog2().saturating_sub(1);
    let by_alphabet = (highest as u32 + 1).ilog2() + 2;
    by_count
        .max((highest as u32 + 1).next_power_of_two().ilog2())
        .min(max)
        .max(5)
        .max(by_alphabet.min(5))
}

// ---------------------------------------------------------------------------
// Literals
// ---------------------------------------------------------------------------

const HUFFMAN_LOG_MAX: u32 = 11;

/// Code lengths of at most [`HUFFMAN_LOG_MAX`] for the bytes that occur, of
/// which there are at least two.
fn code_lengths(counts: &[u32; 256]) -> [u8; 256] {
    let mut counts = *counts;
    loop {
        // Leaves and then inner nodes, both sorted by weight: two queues.
        let mut leaves: Vec<(u32, usize)> = counts
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c != 0)
            .map(|(s, &c)| (c, s))
            .collect();
        leaves.sort_unstable();
        let n = leaves.len();
        let mut weight: Vec<u64> = leaves.iter().map(|&(c, _)| u64::from(c)).collect();
        let mut parent = vec![0usize; 2 * n - 1];
        let (mut leaf, mut inner) = (0, n);
        for node in n..2 * n - 1 {
            let mut sum = 0;
            for _ in 0..2 {
                let take_leaf = leaf < n && (inner >= node || weight[leaf] <= weight[inner]);
                let child = if take_leaf { &mut leaf } else { &mut inner };
                sum += weight[*child];
                parent[*child] = node;
                *child += 1;
            }
            weight.push(sum);
        }
        let mut depth = vec![0u8; 2 * n - 1];
        for node in (0..2 * n - 2).rev() {
            depth[node] = depth[parent[node]] + 1;
        }
        let mut lengths = [0u8; 256];
        for (i, &(_, s)) in leaves.iter().enumerate() {
            lengths[s] = depth[i];
        }
        if depth[..n].iter().all(|&d| u32::from(d) <= HUFFMAN_LOG_MAX) {
            return lengths;
        }
        // Flatten the distribution until the tree is low enough.
        for c in counts.iter_mut().filter(|c| **c != 0) {
            *c = *c / 2 + 1;
        }
    }
}

struct Huffman {
    /// Code and length of every byte.
    codes: [(u16, u8); 256],
    description: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u32; 256]) -> Option<Self> {
        let lengths = code_lengths(counts);
        let longest = lengths.iter().copied().max()?;
        let highest = lengths.iter().rposition(|&l| l != 0)?;
        // Codes of the longest length start at 0; within a length they go up
        // with the byte.
        let mut start = [0u16; HUFFMAN_LOG_MAX as usize + 2];
        let mut min = 0u16;
        for length in (1..=longest).rev() {
            start[usize::from(length)] = min;
            min += lengths.iter().filter(|&&l| l == length).count() as u16;
            min >>= 1;
        }
        let mut codes = [(0, 0); 256];
        for (code, &length) in codes.iter_mut().zip(&lengths).filter(|(_, l)| **l != 0) {
            *code = (start[usize::from(length)], length);
            start[usize::from(length)] += 1;
        }
        // The weight of the last byte follows from the others.
        let weights: Vec<u8> = lengths[..highest]
            .iter()
            .map(|&l| if l == 0 { 0 } else { longest + 1 - l })
            .collect();
        Some(Huffman {
            codes,
            description: describe_weights(&weights)?,
        })
    }

    fn stream(&self, data: &[u8]) -> Vec<u8> {
        let mut out = Bits::default();
        for &byte in data.iter().rev() {
            let (code, length) = self.codes[usize::from(byte)];
            out.add(u32::from(code), u32::from(length));
        }
        out.close()
    }
}

/// The weights in the shorter of their two forms; `None` if neither will do.
fn describe_weights(weights: &[u8]) -> Option<Vec<u8>> {
    let direct = (weights.len() <= 128).then(|| {
        let mut out = vec![127 + weights.len() as u8];
        out.extend(
            weights
                .chunks(2)
                .map(|p| p[0] << 4 | p.get(1).copied().unwrap_or(0)),
        );
        out
    });
    let packed = pack_weights(weights)
        .filter(|p| p.len() < 128)
        .map(|mut packed| {
            packed.insert(0, packed.len() as u8);
            packed
        });
    match (direct, packed) {
        (Some(d), Some(p)) => Some(if p.len() < d.len() { p } else { d }),
        (d, p) => d.or(p),
    }
}

/// The weights through FSE, with two states that take turns.
fn pack_weights(weights: &[u8]) -> Option<Vec<u8>> {
    let mut counts = [0u32; HUFFMAN_LOG_MAX as usize + 2];
    for &w in weights {
        counts[usize::from(w)] += 1;
    }
    let highest = counts.iter().rposition(|&c| c != 0)?;
    if weights.len() < 3 || counts.iter().filter(|&&c| c != 0).count() < 2 {
        return None;
    }
    let log = table_log(weights.len(), highest, 6);
    let fse = Fse::new(&normalize(&counts[..=highest], log), log);
    let mut out = Bits::default();
    let mut states = [0u32; 2];
    for (i, &w) in weights.iter().enumerate().rev() {
        let state = &mut states[i % 2];
        if i + 2 >= weights.len() {
            *state = fse.first(w);
        } else {
            fse.encode(state, w, &mut out);
        }
    }
    out.add(states[1], log);
    out.add(states[0], log);
    let mut packed = fse.describe();
    packed.extend(out.close());
    Some(packed)
}

/// The literals section of a block.
fn literals_section(data: &[u8], out: &mut Vec<u8>) {
    let plain = |kind: u32, out: &mut Vec<u8>| {
        let n = data.len() as u32;
        match n {
            0..32 => out.push((n << 3 | kind) as u8),
            32..4096 => out.extend_from_slice(&((n << 4 | 1 << 2 | kind) as u16).to_le_bytes()),
            _ => out.extend_from_slice(&(n << 4 | 3 << 2 | kind).to_le_bytes()[..3]),
        }
    };
    if data.len() > 1 && data.iter().all(|b| *b == data[0]) {
        plain(1, out);
        out.push(data[0]);
        return;
    }
    if let Some((header, body)) = huffman_literals(data)
        && header.len() + body.len() + data.len() / 64 < data.len()
    {
        out.extend(header);
        out.extend(body);
        return;
    }
    plain(0, out);
    out.extend_from_slice(data);
}

fn huffman_literals(data: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    if data.len() < 64 {
        return None;
    }
    let mut counts = [0u32; 256];
    for &b in data {
        counts[usize::from(b)] += 1;
    }
    let huffman = Huffman::new(&counts)?;
    let mut body = huffman.description.clone();
    let one = data.len() < 256;
    if one {
        body.extend(huffman.stream(data));
    } else {
        // Four streams of equal length, but for the last, with three sizes.
        let streams: Vec<_> = data
            .chunks(data.len().div_ceil(4))
            .map(|part| huffman.stream(part))
            .collect();
        for stream in &streams[..3] {
            body.extend_from_slice(&u16::try_from(stream.len()).ok()?.to_le_bytes());
        }
        body.extend(streams.concat());
    }
    let (n, size) = (data.len() as u64, body.len() as u64);
    let (format, bits, bytes) = match n.max(size) {
        0..1024 => (u64::from(!one), 10, 3),
        1024..16384 => (2, 14, 4),
        _ => (3, 18, 5),
    };
    let header = 2 | format << 2 | n << 4 | size << (4 + bits);
    Some((header.to_le_bytes()[..bytes].to_vec(), body))
}

// ---------------------------------------------------------------------------
// Sequences
// ---------------------------------------------------------------------------

const LITERAL_DEFAULT: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
const MATCH_DEFAULT: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
const OFFSET_DEFAULT: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

/// Code, extra bits and their number.
type Code = (u8, u32, u32);

fn literal_code(n: u32) -> Code {
    const BASE: [(u32, u32); 9] = [
        (16, 1),
        (18, 1),
        (20, 1),
        (22, 1),
        (24, 2),
        (28, 2),
        (32, 3),
        (40, 3),
        (48, 4),
    ];
    match n {
        0..16 => (n as u8, 0, 0),
        16..64 => {
            let i = BASE.iter().rposition(|&(base, _)| base <= n).unwrap_or(0);
            (16 + i as u8, n - BASE[i].0, BASE[i].1)
        }
        _ => (n.ilog2() as u8 + 19, n - (1 << n.ilog2()), n.ilog2()),
    }
}

fn match_code(length: u32) -> Code {
    const BASE: [(u32, u32); 11] = [
        (32, 1),
        (34, 1),
        (36, 1),
        (38, 1),
        (40, 2),
        (44, 2),
        (48, 3),
        (56, 3),
        (64, 4),
        (80, 4),
        (96, 5),
    ];
    let n = length - 3;
    match n {
        0..32 => (n as u8, 0, 0),
        32..128 => {
            let i = BASE.iter().rposition(|&(base, _)| base <= n).unwrap_or(0);
            (32 + i as u8, n - BASE[i].0, BASE[i].1)
        }
        _ => (n.ilog2() as u8 + 36, n - (1 << n.ilog2()), n.ilog2()),
    }
}

/// The last three offsets, which have short codes.
pub type Recent = [u32; 3];

/// Says `offset` with one of the recent ones if possible, and updates them.
fn offset_value(offset: u32, literals: u32, recent: &mut Recent) -> u32 {
    // Without literals before it the last offset would only prolong the match,
    // so the codes mean others then.
    let choices = if literals != 0 {
        *recent
    } else {
        [recent[1], recent[2], recent[0] - 1]
    };
    match choices.iter().position(|&r| r == offset && r != 0) {
        Some(i) => {
            let place = if literals != 0 { i } else { i + 1 };
            match place {
                0 => {}
                1 => recent.swap(0, 1),
                _ => *recent = [offset, recent[0], recent[1]],
            }
            i as u32 + 1
        }
        None => {
            *recent = [offset, recent[0], recent[1]];
            offset + 3
        }
    }
}

enum Table {
    /// Every symbol is this one.
    Same(u8),
    Default(Fse),
    Own(Fse),
}

impl Table {
    fn choose(
        codes: impl Iterator<Item = u8>,
        default: &[i16],
        default_log: u32,
        max: u32,
    ) -> Self {
        let mut counts = [0u32; 64];
        let mut total = 0;
        for c in codes {
            counts[usize::from(c)] += 1;
            total += 1;
        }
        let highest = counts.iter().rposition(|&c| c != 0).unwrap_or(0);
        let counts = &counts[..=highest];
        let default = Fse::new(default, default_log);
        let default_cost = default.cost(counts);
        if counts.iter().filter(|&&c| c != 0).count() == 1 {
            // One byte against a few bits.
            return match default_cost {
                Some(cost) if cost <= 8 * 256 => Table::Default(default),
                _ => Table::Same(highest as u8),
            };
        }
        let log = table_log(total, highest, max);
        let own = Fse::new(&normalize(counts, log), log);
        let own_cost =
            own.cost(counts).unwrap_or(u64::MAX / 2) + own.describe().len() as u64 * 8 * 256;
        match default_cost {
            Some(cost) if cost <= own_cost => Table::Default(default),
            _ => Table::Own(own),
        }
    }

    fn mode(&self) -> u8 {
        match self {
            Table::Default(_) => 0,
            Table::Same(_) => 1,
            Table::Own(_) => 2,
        }
    }

    fn describe(&self, out: &mut Vec<u8>) {
        match self {
            Table::Default(_) => {}
            Table::Same(code) => out.push(*code),
            Table::Own(fse) => out.extend(fse.describe()),
        }
    }

    fn fse(&self) -> Option<&Fse> {
        match self {
            Table::Same(_) => None,
            Table::Default(fse) | Table::Own(fse) => Some(fse),
        }
    }
}

/// One of the three states of the sequence stream.
struct State<'a> {
    fse: Option<&'a Fse>,
    state: u32,
}

impl<'a> State<'a> {
    fn new(table: &'a Table, last: u8) -> Self {
        let fse = table.fse();
        State {
            fse,
            state: fse.map_or(0, |f| f.first(last)),
        }
    }

    fn encode(&mut self, code: u8, out: &mut Bits) {
        if let Some(fse) = self.fse {
            fse.encode(&mut self.state, code, out);
        }
    }

    fn end(self, out: &mut Bits) {
        if let Some(fse) = self.fse {
            out.add(self.state, fse.log);
        }
    }
}

fn sequences_section(sequences: &[Sequence], recent: &mut Recent, out: &mut Vec<u8>) {
    match sequences.len() {
        n @ 0..128 => out.push(n as u8),
        n @ 128..0x7f00 => out.extend_from_slice(&[(n >> 8) as u8 | 0x80, n as u8]),
        n => {
            out.push(0xff);
            out.extend_from_slice(&((n - 0x7f00) as u16).to_le_bytes());
        }
    }
    let codes: Vec<[Code; 3]> = sequences
        .iter()
        .map(|s| {
            let value = offset_value(s.offset, s.literals, recent);
            let log = value.ilog2();
            [
                literal_code(s.literals),
                (log as u8, value - (1 << log), log),
                match_code(s.length),
            ]
        })
        .collect();
    let Some((last, others)) = codes.split_last() else {
        return;
    };
    let column = |i: usize| codes.iter().map(move |c| c[i].0);
    let literals = Table::choose(column(0), &LITERAL_DEFAULT, 6, 9);
    let offsets = Table::choose(column(1), &OFFSET_DEFAULT, 5, 8);
    let matches = Table::choose(column(2), &MATCH_DEFAULT, 6, 9);
    out.push(literals.mode() << 6 | offsets.mode() << 4 | matches.mode() << 2);
    for table in [&literals, &offsets, &matches] {
        table.describe(out);
    }
    let mut bits = Bits::default();
    let mut m = State::new(&matches, last[2].0);
    let mut o = State::new(&offsets, last[1].0);
    let mut l = State::new(&literals, last[0].0);
    let extra = |c: &[Code; 3], bits: &mut Bits| {
        for i in [0, 2, 1] {
            bits.add(c[i].1, c[i].2);
        }
    };
    extra(last, &mut bits);
    for c in others.iter().rev() {
        o.encode(c[1].0, &mut bits);
        m.encode(c[2].0, &mut bits);
        l.encode(c[0].0, &mut bits);
        extra(c, &mut bits);
    }
    m.end(&mut bits);
    o.end(&mut bits);
    l.end(&mut bits);
    out.extend(bits.close());
}

/// The content of a compressed block. `literals` are those of all sequences and
/// what comes after the last one.
pub fn encode_block(literals: &[u8], sequences: &[Sequence], recent: &mut Recent) -> Vec<u8> {
    let mut out = Vec::with_capacity(literals.len() / 2 + sequences.len() * 4 + 16);
    literals_section(literals, &mut out);
    sequences_section(sequences, recent, &mut out);
    out
}
