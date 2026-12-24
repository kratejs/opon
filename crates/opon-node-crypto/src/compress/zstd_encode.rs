//! The Zstandard compressor: levels, matches, frames, flushing and checksums.
//! What a block looks like inside is in `zstd_entropy.rs`.
//!
//! It is written here because no crate would do. The encoder of `ruzstd` has one
//! level and panics on sequences that all have the same code; the others found
//! (`structured-zstd`, `oxiarc-zstd`, `zstd-pure-rs`) are less than a year old,
//! have few users and, where tried, had faults.

use std::hash::Hasher as _;

use twox_hash::XxHash64;

use super::zstd::{END, FLUSH, FORMATTED_DICTIONARY, FRAME_MAGIC, Fault, UNSET, in_bounds};
use super::zstd_entropy::{Recent, Sequence, encode_block};
use super::{Codec, CodecError, InitError, PARAMETER_FAILED, Progress};

const BLOCK_MAX: usize = 128 * 1024;

/// How hard to look for matches.
#[derive(Clone, Copy, Debug)]
struct Effort {
    window_log: u32,
    hash_log: u32,
    /// How many earlier places with the same hash to look at.
    depth: u32,
    min_match: usize,
    /// How many positions further on to look for something better.
    lazy: u32,
    /// A match this long is taken without looking further.
    nice: usize,
}

impl Effort {
    fn of_level(level: i32) -> Self {
        let (window_log, hash_log, depth, min_match, lazy, nice) = match level {
            ..=0 => (19, 13, 1, 6, 0, 16),
            1 => (19, 14, 1, 5, 0, 24),
            2 => (20, 15, 2, 5, 0, 32),
            3 => (21, 16, 4, 5, 0, 48),
            4 => (21, 17, 6, 5, 0, 64),
            5 => (21, 17, 8, 5, 1, 64),
            6 => (21, 17, 12, 5, 1, 96),
            7 => (21, 17, 16, 5, 1, 128),
            8 => (21, 17, 24, 5, 2, 192),
            9 => (22, 18, 32, 5, 2, 192),
            10 | 11 => (22, 18, 48, 5, 2, 256),
            12 | 13 => (22, 18, 48, 5, 2, 256),
            14 | 15 => (22, 18, 64, 5, 2, 384),
            16 | 17 => (22, 18, 96, 5, 2, 512),
            18 | 19 => (23, 19, 128, 5, 2, 1024),
            20 => (25, 19, 160, 5, 2, 1024),
            21 => (26, 20, 224, 5, 2, 2048),
            _ => (27, 20, 384, 5, 2, 4096),
        };
        Effort {
            window_log,
            hash_log,
            depth,
            min_match,
            lazy,
            nice,
        }
    }
}

/// Finds matches with hash chains. Keeps the dictionary and the last window of
/// data in one buffer.
struct Finder {
    effort: Effort,
    data: Vec<u8>,
    /// Where the last block starts.
    block: usize,
    /// Up to where positions are in the tables.
    indexed: usize,
    /// For every hash the last position with it plus one, or 0.
    head: Vec<u32>,
    /// For every position in the window the one before it with its hash.
    chain: Vec<u32>,
    /// Bytes of the dictionary at the front, while they can be referred to.
    dictionary: usize,
}

impl Finder {
    /// `size` is the length of the data if that is known.
    fn new(mut effort: Effort, dictionary: &[u8], size: Option<u64>) -> Self {
        // Small data needs no large tables.
        if let Some(size) = size {
            let bits = 64 - (size + dictionary.len() as u64).leading_zeros();
            effort.hash_log = effort.hash_log.min(bits.max(8));
        }
        let window = 1usize << effort.window_log;
        let span = size.map_or(usize::MAX, |s| {
            (s as usize).saturating_add(dictionary.len())
        });
        let chain = window.min(span.max(256)).next_power_of_two();
        // What is further back than a window cannot be reached.
        let dictionary = &dictionary[dictionary.len().saturating_sub(window)..];
        Finder {
            effort,
            data: dictionary.to_vec(),
            block: 0,
            indexed: 0,
            head: vec![0; 1 << effort.hash_log],
            chain: vec![0; if effort.depth > 1 { chain } else { 0 }],
            dictionary: dictionary.len(),
        }
    }

    fn window(&self) -> usize {
        1 << self.effort.window_log
    }

    /// The first position that data from `at` on may refer to.
    fn lowest(&self, at: usize) -> usize {
        let frame_start = self.dictionary;
        if self.dictionary != 0 && at + BLOCK_MAX - frame_start.min(at) <= self.window() {
            0
        } else {
            at.saturating_sub(self.window()).max(frame_start)
        }
    }

    /// Drops what is out of reach, once it is worth the move.
    fn slide(&mut self) {
        let window = self.window();
        if self.data.len() < 2 * window + 4 * BLOCK_MAX {
            return;
        }
        // A multiple of the chain's length leaves the slots where they are.
        let step = self.chain.len().max(1);
        let drop = (self.data.len() - window) / step * step;
        if drop == 0 {
            return;
        }
        self.data.drain(..drop);
        self.indexed = self.indexed.saturating_sub(drop);
        self.dictionary = self.dictionary.saturating_sub(drop);
        let gone = drop as u32;
        for slot in self.head.iter_mut().chain(&mut self.chain) {
            *slot = slot.saturating_sub(gone);
        }
    }

    fn hash(&self, at: usize) -> usize {
        let bytes = u64::from_le_bytes(self.data[at..at + 8].try_into().unwrap_or_default());
        let bytes = bytes << (64 - 8 * self.effort.min_match.min(8));
        (bytes.wrapping_mul(0x9e37_79b1_85eb_ca87) >> (64 - self.effort.hash_log)) as usize
    }

    /// Enters the positions before `end` that are not in the tables yet.
    fn index(&mut self, end: usize) {
        let end = end.min(self.data.len().saturating_sub(7));
        // Long stretches without matches are entered sparsely at low levels.
        let step = if self.effort.depth == 1 && end > self.indexed + 64 {
            3
        } else {
            1
        };
        let mask = self.chain.len().wrapping_sub(1);
        let mut at = self.indexed;
        while at < end {
            let h = self.hash(at);
            if !self.chain.is_empty() {
                self.chain[at & mask] = self.head[h];
            }
            self.head[h] = at as u32 + 1;
            at += step;
        }
        self.indexed = self.indexed.max(end);
    }

    fn common(&self, a: usize, b: usize, end: usize) -> usize {
        let (x, y) = (&self.data[a..], &self.data[b..end]);
        let mut n = 0;
        for (p, q) in x.as_chunks::<8>().0.iter().zip(y.as_chunks::<8>().0) {
            let diff = u64::from_le_bytes(*p) ^ u64::from_le_bytes(*q);
            if diff != 0 {
                return n + diff.trailing_zeros() as usize / 8;
            }
            n += 8;
        }
        n + x[n..]
            .iter()
            .zip(&y[n..])
            .take_while(|(p, q)| p == q)
            .count()
    }

    /// The best match for `at`: its length and offset. Everything before `at`
    /// must be in the tables.
    fn find(&self, at: usize, end: usize, lowest: usize) -> Option<(usize, usize)> {
        if at + 8 > end {
            return None;
        }
        let mask = self.chain.len().wrapping_sub(1);
        let mut next = self.head[self.hash(at)] as usize;
        let mut best: Option<(usize, usize)> = None;
        for _ in 0..self.effort.depth {
            let Some(from) = next.checked_sub(1).filter(|&p| p >= lowest && p < at) else {
                break;
            };
            let length = self.common(from, at, end);
            let offset = at - from;
            let gain = |(length, offset): (usize, usize)| {
                4 * length as i64 - i64::from(usize::BITS - offset.leading_zeros())
            };
            if length >= self.effort.min_match
                && best.is_none_or(|b| gain((length, offset)) > gain(b))
            {
                best = Some((length, offset));
                if length >= self.effort.nice {
                    break;
                }
            }
            if self.chain.is_empty() {
                break;
            }
            // A slot that was reused points forward: the chain ends there.
            let previous = self.chain[from & mask] as usize;
            if previous >= next {
                break;
            }
            next = previous;
        }
        // Far matches must be longer to be worth their offset.
        best.filter(|&(length, offset)| length > 4 || offset < 1 << 16)
    }
}

impl Finder {
    /// Appends a block.
    fn add(&mut self, block: &[u8]) {
        self.slide();
        self.block = self.data.len();
        self.data.extend_from_slice(block);
    }

    /// The last block as literals and matches.
    fn parse(&mut self) -> (Vec<u8>, Vec<Sequence>) {
        let (mut literals, mut sequences) = (Vec::new(), Vec::new());
        let end = self.data.len();
        let lowest = self.lowest(self.block);
        let mut start = self.block;
        let mut at = self.block;
        while at + 8 <= end {
            self.index(at);
            let Some(mut found) = self.find(at, end, lowest) else {
                // Go faster where nothing is found.
                let shift = if self.effort.depth == 1 { 6 } else { 9 };
                at += 1 + ((at - start) >> shift);
                continue;
            };
            for _ in 0..self.effort.lazy {
                if found.0 >= self.effort.nice {
                    break;
                }
                self.index(at + 1);
                match self.find(at + 1, end, lowest) {
                    Some(better) if better.0 > found.0 + 1 => {
                        found = better;
                        at += 1;
                    }
                    _ => break,
                }
            }
            let (mut length, offset) = found;
            // The match may have begun earlier.
            while at > start
                && at - offset > lowest
                && self.data[at - 1] == self.data[at - offset - 1]
            {
                at -= 1;
                length += 1;
            }
            literals.extend_from_slice(&self.data[start..at]);
            sequences.push(Sequence {
                literals: (at - start) as u32,
                length: length as u32,
                offset: offset as u32,
            });
            at += length;
            start = at;
        }
        literals.extend_from_slice(&self.data[start..end]);
        (literals, sequences)
    }
}

#[derive(Clone, Debug)]
struct Settings {
    effort: Effort,
    content_size: bool,
    checksum: bool,
    dictionary_id: bool,
}

impl Settings {
    /// `params` is indexed by `ZSTD_c_*`; `u32::MAX` means unset.
    fn read(params: &[u32]) -> Result<Self, InitError> {
        let get = |name: usize| params.get(name).copied().filter(|&v| v != UNSET);
        for (index, &value) in params.iter().enumerate().filter(|&(_, &v)| v != UNSET) {
            let ok = match index {
                // Out of range levels are clamped. Threads are not used, and
                // the output does not depend on them. 10 is experimental.
                10 | 100 | 200..=202 | 400..=402 => true,
                101 => in_bounds(value, 10, 31),
                102 | 103 => in_bounds(value, 6, 30),
                104 => in_bounds(value, 1, 30),
                105 => in_bounds(value, 3, 7),
                106 => value <= 131_072,
                107 => value <= 9,
                160 => value <= 2,
                161 => in_bounds(value, 6, 30),
                162 => in_bounds(value, 4, 4096),
                163 => value <= 8,
                164 => value <= 25,
                _ => false,
            };
            if !ok {
                return Err(PARAMETER_FAILED);
            }
        }
        let level = match get(100).map_or(3, |v| v as i32) {
            0 => 3,
            level => level,
        };
        let mut effort = Effort::of_level(level);
        let set = |name: usize| get(name).filter(|&v| v != 0);
        if let Some(strategy) = set(107) {
            effort.lazy = [0, 0, 0, 1, 2, 2, 2, 2, 2][strategy as usize - 1];
            effort.depth = if strategy == 1 {
                1
            } else {
                effort.depth.max(2)
            };
        }
        if let Some(v) = set(101) {
            effort.window_log = v;
        } else if get(160) == Some(1) {
            effort.window_log = effort.window_log.max(27);
        }
        if let Some(v) = set(102) {
            effort.hash_log = v.min(24);
        }
        if let Some(v) = set(104) {
            effort.depth = 1 << v.min(12);
        }
        if let Some(v) = set(105) {
            effort.min_match = v as usize;
        }
        if let Some(v) = set(106) {
            effort.nice = v as usize;
        }
        Ok(Settings {
            effort,
            content_size: get(200) != Some(0),
            checksum: get(201).is_some_and(|v| v != 0),
            dictionary_id: get(202) != Some(0),
        })
    }
}

/// A frame being written.
struct Open {
    finder: Finder,
    recent: Recent,
    hasher: XxHash64,
}

pub struct ZstdCompress {
    settings: Settings,
    /// What matches may refer to, and the number of the dictionary.
    dictionary: Vec<u8>,
    dictionary_id: u32,
    recent: Recent,
    first_pledge: Option<u64>,
    /// The length promised for the next or current frame.
    pledged: Option<u64>,
    open: Option<Box<Open>>,
    consumed: u64,
    /// Input that is not yet a whole block.
    waiting: Vec<u8>,
    /// Output that the caller has yet to take, from `taken` on.
    ready: Vec<u8>,
    taken: usize,
    /// The operation asked for is carried out; only its output is left to hand
    /// over in further calls that repeat it.
    delivering: bool,
}

/// The number, the content and the recent offsets that a dictionary gives. Its
/// tables are for the decoder; blocks written here bring their own.
fn dictionary_content(data: &[u8]) -> Result<(u32, Vec<u8>, Recent), InitError> {
    if !data.starts_with(&FORMATTED_DICTIONARY) || data.len() < 8 {
        return Ok((0, data.to_vec(), [1, 4, 8]));
    }
    let dictionary = super::ruzstd::decoding::dictionary::Dictionary::decode_dict(data)
        .map_err(|_| InitError("Failed to load zstd dictionary"))?;
    Ok((
        dictionary.id,
        dictionary.dict_content,
        dictionary.offset_hist,
    ))
}

impl ZstdCompress {
    /// `params` is indexed by `ZSTD_c_*`; `u32::MAX` means unset.
    pub fn new(params: &[u32], pledged: Option<u64>, dictionary: &[u8]) -> Result<Self, InitError> {
        let settings = Settings::read(params)?;
        let (dictionary_id, dictionary, recent) = dictionary_content(dictionary)?;
        Ok(ZstdCompress {
            settings,
            dictionary,
            dictionary_id,
            recent,
            first_pledge: pledged,
            pledged,
            open: None,
            consumed: 0,
            waiting: Vec::new(),
            ready: Vec::new(),
            taken: 0,
            delivering: false,
        })
    }

    /// Hands over what is ready; returns how much.
    fn deliver(&mut self, output: &mut [u8]) -> usize {
        let n = output.len().min(self.ready.len() - self.taken);
        output[..n].copy_from_slice(&self.ready[self.taken..self.taken + n]);
        self.taken += n;
        if self.taken == self.ready.len() {
            self.ready.clear();
            self.taken = 0;
        }
        n
    }

    /// Writes the frame header, now that something is to be written.
    fn start(&mut self, size: Option<u64>) -> Box<Open> {
        let s = &self.settings;
        let mut effort = s.effort;
        if let Some(size) = size {
            // A window larger than the data would only cost the decoder memory.
            let bits = (64 - size.saturating_sub(1).leading_zeros()).max(10);
            effort.window_log = effort.window_log.min(bits);
        }
        let declared = size.filter(|_| s.content_size);
        // The data is its own window if it fits in one.
        let single = declared.filter(|&n| n <= 1 << effort.window_log);
        let id = if s.dictionary_id {
            self.dictionary_id
        } else {
            0
        };
        let (size_flag, size_bytes) = match declared {
            None => (0, Vec::new()),
            Some(n) if n < 256 && single.is_some() => (0, vec![n as u8]),
            Some(n @ 256..=65_791) => (1, ((n - 256) as u16).to_le_bytes().to_vec()),
            Some(n) if n <= u64::from(u32::MAX) => (2, (n as u32).to_le_bytes().to_vec()),
            Some(n) => (3, n.to_le_bytes().to_vec()),
        };
        self.ready.extend_from_slice(&FRAME_MAGIC);
        self.ready.push(
            size_flag << 6
                | u8::from(single.is_some()) << 5
                | u8::from(s.checksum) << 2
                | if id == 0 { 0 } else { 3 },
        );
        if single.is_none() {
            self.ready.push((effort.window_log as u8 - 10) << 3);
        }
        if id != 0 {
            self.ready.extend_from_slice(&id.to_le_bytes());
        }
        self.ready.extend_from_slice(&size_bytes);
        let finder = Finder::new(effort, &self.dictionary, size);
        Box::new(Open {
            finder,
            recent: self.recent,
            hasher: XxHash64::with_seed(0),
        })
    }

    /// Encodes one block of at most [`BLOCK_MAX`] bytes in the shortest way.
    fn block(&mut self, open: &mut Open, data: &[u8], last: bool) {
        open.hasher.write(data);
        open.finder.add(data);
        let mut put = |kind: u32, size: usize, content: &[u8]| {
            let header = u32::from(last) | kind << 1 | (size as u32) << 3;
            self.ready.extend_from_slice(&header.to_le_bytes()[..3]);
            self.ready.extend_from_slice(content);
        };
        if data.len() > 2 && data.iter().all(|b| *b == data[0]) {
            return put(1, data.len(), &data[..1]);
        }
        let (literals, sequences) = open.finder.parse();
        // A block that is stored leaves the decoder's recent offsets alone.
        let mut recent = open.recent;
        let content = encode_block(&literals, &sequences, &mut recent);
        if content.len() < data.len() {
            open.recent = recent;
            put(2, content.len(), &content);
        } else {
            put(0, data.len(), data);
        }
    }

    fn compress(&mut self, flush: u32, input: &[u8]) {
        self.waiting.extend_from_slice(input);
        let idle = self.waiting.is_empty() && self.open.is_none();
        if flush != END && (idle || flush != FLUSH && self.waiting.len() < BLOCK_MAX) {
            return;
        }
        let mut open = match self.open.take() {
            Some(open) => open,
            None => {
                let all = (flush == END).then_some(self.waiting.len() as u64);
                self.start(self.pledged.or(all))
            }
        };
        let waiting = std::mem::take(&mut self.waiting);
        let whole = if flush == 0 {
            waiting.len() / BLOCK_MAX * BLOCK_MAX
        } else {
            waiting.len()
        };
        let (now, later) = waiting.split_at(whole);
        self.waiting = later.to_vec();
        let count = now.len().div_ceil(BLOCK_MAX);
        for (i, piece) in now.chunks(BLOCK_MAX).enumerate() {
            self.block(&mut open, piece, flush == END && i + 1 == count);
        }
        if flush != END {
            self.open = Some(open);
            return;
        }
        if count == 0 {
            self.block(&mut open, &[], true);
        }
        if self.settings.checksum {
            let sum = open.hasher.finish() as u32;
            self.ready.extend_from_slice(&sum.to_le_bytes());
        }
    }
}

impl Codec for ZstdCompress {
    fn write(
        &mut self,
        flush: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<Progress, CodecError> {
        let mut written = self.deliver(output);
        if !self.ready.is_empty() {
            return Ok(Progress {
                avail_out: 0,
                avail_in: input.len(),
            });
        }
        if !(self.delivering && input.is_empty()) {
            self.consumed += input.len() as u64;
            let wrong = match self.pledged {
                Some(size) if flush == END => self.consumed != size,
                Some(size) => self.consumed > size,
                None => false,
            };
            if wrong {
                return Err(Fault::SourceSizeWrong.into());
            }
            self.compress(flush, input);
            if flush == END {
                self.consumed = 0;
                self.pledged = None;
            }
            written += self.deliver(&mut output[written..]);
        }
        // A full buffer makes the caller come back with the same operation.
        self.delivering = written == output.len() && flush != 0;
        Ok(Progress {
            avail_out: output.len() - written,
            avail_in: 0,
        })
    }

    fn reset(&mut self) -> Result<(), CodecError> {
        self.open = None;
        self.waiting.clear();
        self.ready.clear();
        self.taken = 0;
        self.consumed = 0;
        self.delivering = false;
        self.pledged = self.first_pledge;
        Ok(())
    }
}
