//! Zstandard: frames, and the decompressor.
//!
//! Blocks are decoded by the code of `ruzstd` (see `ruzstd/mod.rs`) and encoded
//! by that crate (see `zstd_encode.rs`).

use std::hash::Hasher as _;

use twox_hash::XxHash64;

use super::ruzstd::decoding::block_decoder;
use super::ruzstd::decoding::dictionary::Dictionary;
use super::ruzstd::decoding::scratch::DecoderScratch;
use super::{Codec, CodecError, InitError, PARAMETER_FAILED, Progress};

/// A parameter left alone, in the array that `lib/zlib.js` fills.
pub(super) const UNSET: u32 = u32::MAX;

/// `ZSTD_e_flush` and `ZSTD_e_end`.
pub(super) const FLUSH: u32 = 1;
pub(super) const END: u32 = 2;

/// `ZSTD_WINDOWLOG_LIMIT_DEFAULT`: what a decoder accepts unless told otherwise.
const DEFAULT_WINDOW_LOG_MAX: u32 = 27;

pub(super) const FORMATTED_DICTIONARY: [u8; 4] = [0x37, 0xa4, 0x30, 0xec];
pub(super) const FRAME_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const BLOCK_MAX: usize = 128 * 1024;

/// The errors of libzstd that can come up, with its texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    PrefixUnknown,
    FrameUnsupported,
    WindowTooLarge,
    Corrupted,
    ChecksumWrong,
    DictionaryWrong,
    SourceSizeWrong,
    /// Found by Node, not by libzstd.
    TrailingJunk,
}

impl From<Fault> for CodecError {
    fn from(fault: Fault) -> Self {
        let (errno, code, message) = match fault {
            Fault::PrefixUnknown => (10, "prefix_unknown", "Unknown frame descriptor"),
            Fault::FrameUnsupported => (
                14,
                "frameParameter_unsupported",
                "Unsupported frame parameter",
            ),
            Fault::WindowTooLarge => (
                16,
                "frameParameter_windowTooLarge",
                "Frame requires too much memory for decoding",
            ),
            Fault::Corrupted => (20, "corruption_detected", "Data corruption detected"),
            Fault::ChecksumWrong => (22, "checksum_wrong", "Restored data doesn't match checksum"),
            Fault::DictionaryWrong => (32, "dictionary_wrong", "Dictionary mismatch"),
            Fault::SourceSizeWrong => (72, "srcSize_wrong", "Src size is incorrect"),
            Fault::TrailingJunk => {
                let message = "Trailing junk found after the end of the compressed stream";
                return CodecError::new(message, 1, "ERR_TRAILING_JUNK_AFTER_STREAM_END");
            }
        };
        CodecError::new(message, errno, format!("ZSTD_error_{code}"))
    }
}

/// Whether `value` is one libzstd takes for the parameter. For most of them 0
/// means the default.
pub(super) fn in_bounds(value: u32, low: u32, high: u32) -> bool {
    value == 0 || (low..=high).contains(&value)
}

/// What one pass over a frame did.
struct Step {
    read: usize,
    written: usize,
    ended: bool,
}

/// The part of a frame that comes next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    BlockHeader,
    /// The content of a block, by its header.
    Block {
        header: [u8; 3],
        last: bool,
    },
    Checksum,
    End,
}

/// Decodes the blocks of a frame whose header has been read.
struct FrameBody {
    scratch: Box<DecoderScratch>,
    part: Part,
    /// Bytes the current part needs, and those that have come.
    need: usize,
    held: Vec<u8>,
    /// Output that did not fit.
    ready: Vec<u8>,
    taken: usize,
    hasher: Option<XxHash64>,
    /// What the header says about the length, and what has come.
    declared: Option<u64>,
    produced: u64,
}

impl FrameBody {
    fn new() -> Self {
        FrameBody {
            scratch: Box::new(DecoderScratch::new(0)),
            part: Part::End,
            need: 0,
            held: Vec::new(),
            ready: Vec::new(),
            taken: 0,
            hasher: None,
            declared: None,
            produced: 0,
        }
    }

    fn begin(&mut self, frame: &Frame, dictionary: Option<&Dictionary>) -> Result<(), Fault> {
        let window = usize::try_from(frame.window).map_err(|_| Fault::WindowTooLarge)?;
        self.scratch.reset(window);
        if let Some(dictionary) = dictionary {
            self.scratch.init_from_dict(dictionary);
        }
        self.part = Part::BlockHeader;
        self.need = 3;
        self.held.clear();
        self.ready.clear();
        self.taken = 0;
        self.hasher = frame.checksum.then(|| XxHash64::with_seed(0));
        self.declared = frame.content;
        self.produced = 0;
        Ok(())
    }

    fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Step, Fault> {
        let mut step = Step {
            read: 0,
            written: 0,
            ended: false,
        };
        loop {
            let n = (self.ready.len() - self.taken).min(output.len() - step.written);
            output[step.written..step.written + n]
                .copy_from_slice(&self.ready[self.taken..self.taken + n]);
            step.written += n;
            self.taken += n;
            if self.taken < self.ready.len() {
                return Ok(step);
            }
            self.ready.clear();
            self.taken = 0;
            if self.part == Part::End {
                step.ended = true;
                return Ok(step);
            }
            let rest = &input[step.read..];
            if self.held.is_empty() && rest.len() >= self.need {
                // All of it is here: no need to copy.
                step.read += self.need;
                let (now, _) = rest.split_at(self.need);
                self.part(now, output, &mut step.written)?;
                continue;
            }
            let n = rest.len().min(self.need - self.held.len());
            self.held.extend_from_slice(&rest[..n]);
            step.read += n;
            if self.held.len() < self.need {
                return Ok(step);
            }
            let held = std::mem::take(&mut self.held);
            self.part(&held, output, &mut step.written)?;
        }
    }

    /// Handles a part that is complete.
    fn part(&mut self, data: &[u8], output: &mut [u8], written: &mut usize) -> Result<(), Fault> {
        match self.part {
            Part::BlockHeader => {
                let header: [u8; 3] = data.try_into().map_err(|_| Fault::Corrupted)?;
                let bits = u32::from_le_bytes([header[0], header[1], header[2], 0]);
                let size = (bits >> 3) as usize;
                if size > BLOCK_MAX {
                    return Err(Fault::Corrupted);
                }
                // A block of one repeated byte has that byte only.
                self.need = if bits >> 1 & 3 == 1 { 1 } else { size };
                self.part = Part::Block {
                    header,
                    last: bits & 1 != 0,
                };
            }
            Part::Block { header, last } => {
                let mut decoder = block_decoder::new();
                let (header, _) = decoder
                    .read_block_header(&header[..])
                    .map_err(|_| Fault::Corrupted)?;
                decoder
                    .decode_block_content(&header, &mut self.scratch, data)
                    .map_err(|_| Fault::Corrupted)?;
                let fresh = self.scratch.buffer.take_fresh();
                self.produced += fresh.len() as u64;
                if self.declared.is_some_and(|n| self.produced > n) {
                    return Err(Fault::Corrupted);
                }
                if let Some(hasher) = &mut self.hasher {
                    hasher.write(fresh);
                }
                let n = fresh.len().min(output.len() - *written);
                output[*written..*written + n].copy_from_slice(&fresh[..n]);
                *written += n;
                self.ready.extend_from_slice(&fresh[n..]);
                if !last {
                    (self.part, self.need) = (Part::BlockHeader, 3);
                } else if self.declared.is_some_and(|n| self.produced != n) {
                    return Err(Fault::Corrupted);
                } else if self.hasher.is_some() {
                    (self.part, self.need) = (Part::Checksum, 4);
                } else {
                    self.part = Part::End;
                }
            }
            Part::Checksum => {
                let sum = self.hasher.as_ref().map_or(0, |h| h.finish() as u32);
                if data != sum.to_le_bytes() {
                    return Err(Fault::ChecksumWrong);
                }
                self.part = Part::End;
            }
            Part::End => {}
        }
        Ok(())
    }
}

/// Where the decoder is in a stream of frames.
enum Position {
    /// Between frames, or in a frame's header, whose bytes so far these are.
    Header(Vec<u8>),
    /// In a skippable frame with so many bytes left.
    Skipping(u64),
    Frame,
}

/// What the start of a frame says.
enum Header {
    Incomplete,
    Skippable(u32),
    Frame(Frame),
}

struct Frame {
    window: u64,
    dictionary: u32,
    content: Option<u64>,
    checksum: bool,
}

fn read_header(b: &[u8]) -> Result<Header, Fault> {
    let known = b.len().min(4);
    let skippable = b.first().is_some_and(|&x| x & 0xf0 == 0x50)
        && b[1..known.max(1)] == [0x2a, 0x4d, 0x18][..known.saturating_sub(1)];
    if skippable {
        return Ok(match b.get(4..8).and_then(|s| s.try_into().ok()) {
            Some(size) => Header::Skippable(u32::from_le_bytes(size)),
            None => Header::Incomplete,
        });
    }
    if b[..known] != FRAME_MAGIC[..known] {
        return Err(Fault::PrefixUnknown);
    }
    let Some(&descriptor) = b.get(4) else {
        return Ok(Header::Incomplete);
    };
    if descriptor & 0x08 != 0 {
        return Err(Fault::FrameUnsupported);
    }
    let single = descriptor & 0x20 != 0;
    let window_len = usize::from(!single);
    let id_len = [0, 1, 2, 4][usize::from(descriptor & 3)];
    let size_len = match descriptor >> 6 {
        0 => usize::from(single),
        n => 1 << n,
    };
    let Some(fields) = b.get(5..5 + window_len + id_len + size_len) else {
        return Ok(Header::Incomplete);
    };
    let number = |bytes: &[u8]| bytes.iter().rev().fold(0u64, |n, &x| n << 8 | u64::from(x));
    let (window, rest) = fields.split_at(window_len);
    let (id, size) = rest.split_at(id_len);
    let content = match size_len {
        0 => None,
        2 => Some(number(size) + 256),
        _ => Some(number(size)),
    };
    let window = match (window, content) {
        ([w], _) => {
            let base = 1u64 << (10 + (w >> 3));
            base + base / 8 * u64::from(w & 7)
        }
        (_, content) => content.unwrap_or_default(),
    };
    let dictionary = number(id) as u32;
    Ok(Header::Frame(Frame {
        window,
        dictionary,
        content,
        checksum: descriptor & 4 != 0,
    }))
}

pub struct ZstdDecompress {
    window_max: u64,
    dictionary: Option<Box<Dictionary>>,
    reject_garbage_after_end: bool,
    body: FrameBody,
    position: Position,
    /// Whether a frame has ended and nothing has come since.
    complete: bool,
    failed: Option<CodecError>,
}

impl ZstdDecompress {
    /// `params` is indexed by `ZSTD_d_*`; `u32::MAX` means unset.
    pub fn new(
        params: &[u32],
        dictionary: &[u8],
        reject_garbage_after_end: bool,
    ) -> Result<Self, InitError> {
        let mut window_log = DEFAULT_WINDOW_LOG_MAX;
        for (index, &value) in params.iter().enumerate().filter(|&(_, &v)| v != UNSET) {
            match index {
                100 if in_bounds(value, 10, 31) => {
                    window_log = if value == 0 {
                        DEFAULT_WINDOW_LOG_MAX
                    } else {
                        value
                    };
                }
                _ => return Err(PARAMETER_FAILED),
            }
        }
        let dictionary = if dictionary.is_empty() {
            None
        } else {
            Some(read_dictionary(dictionary)?)
        };
        Ok(ZstdDecompress {
            window_max: 1 << window_log,
            dictionary,
            reject_garbage_after_end,
            body: FrameBody::new(),
            position: Position::Header(Vec::new()),
            complete: false,
            failed: None,
        })
    }

    fn begin(&mut self, frame: &Frame) -> Result<(), Fault> {
        if frame.window > self.window_max {
            return Err(Fault::WindowTooLarge);
        }
        let known = self.dictionary.as_ref().map_or(0, |d| d.id);
        if frame.dictionary != 0 && frame.dictionary != known {
            return Err(Fault::DictionaryWrong);
        }
        self.body.begin(frame, self.dictionary.as_deref())
    }

    fn run(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Fault> {
        let (mut read, mut written) = (0, 0);
        loop {
            match &mut self.position {
                Position::Header(head) => {
                    let rest = &input[read..];
                    // What follows a frame is another one, or not ours to read.
                    if head.is_empty() && self.complete && !rest.is_empty() && !continues(rest) {
                        if self.reject_garbage_after_end {
                            return Err(Fault::TrailingJunk);
                        }
                        break;
                    }
                    let Some(&byte) = rest.first() else { break };
                    head.push(byte);
                    read += 1;
                    self.complete = false;
                    match read_header(head)? {
                        Header::Incomplete => {}
                        Header::Skippable(size) => self.position = Position::Skipping(size.into()),
                        Header::Frame(frame) => {
                            self.begin(&frame)?;
                            self.position = Position::Frame;
                        }
                    }
                }
                Position::Skipping(left) => {
                    let n = (*left).min((input.len() - read) as u64);
                    *left -= n;
                    read += n as usize;
                    if *left != 0 {
                        break;
                    }
                    self.position = Position::Header(Vec::new());
                    self.complete = true;
                }
                Position::Frame => {
                    let step = self.body.decode(&input[read..], &mut output[written..])?;
                    read += step.read;
                    written += step.written;
                    if !step.ended {
                        break;
                    }
                    self.position = Position::Header(Vec::new());
                    self.complete = true;
                }
            }
        }
        Ok(Progress {
            avail_out: output.len() - written,
            avail_in: input.len() - read,
        })
    }
}

/// Whether `rest`, right after a frame, begins another one.
fn continues(rest: &[u8]) -> bool {
    let known = &rest[..rest.len().min(4)];
    !known.is_empty() && !matches!(read_header(known), Err(Fault::PrefixUnknown))
}

/// A dictionary of `zstd --train`, or any data as one.
fn read_dictionary(data: &[u8]) -> Result<Box<Dictionary>, InitError> {
    if data.starts_with(&FORMATTED_DICTIONARY) && data.len() >= 8 {
        return Dictionary::decode_dict(data)
            .map(Box::new)
            .map_err(|_| InitError("Failed to load zstd dictionary"));
    }
    Ok(Box::new(Dictionary::raw(data)))
}

impl Codec for ZstdDecompress {
    fn write(
        &mut self,
        flush: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<Progress, CodecError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let left = self.run(input, output).map_err(|fault| {
            let error = CodecError::from(fault);
            self.failed = Some(error.clone());
            error
        })?;
        if flush == END && !self.complete && left.avail_out != 0 {
            return Err(CodecError::unexpected_end());
        }
        Ok(left)
    }

    fn reset(&mut self) -> Result<(), CodecError> {
        self.position = Position::Header(Vec::new());
        self.complete = false;
        self.failed = None;
        Ok(())
    }
}
