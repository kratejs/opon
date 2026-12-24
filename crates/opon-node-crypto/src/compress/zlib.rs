//! Deflate, zlib and gzip, on `zlib-rs` through its zlib-shaped interface.

use std::ffi::{CStr, c_int};

use libz_rs_sys as z;

use super::{Codec, CodecError, Progress};

/// Node's `node_zlib_mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ZlibMode {
    Deflate = 1,
    Inflate = 2,
    Gzip = 3,
    Gunzip = 4,
    DeflateRaw = 5,
    InflateRaw = 6,
    Unzip = 7,
}

impl ZlibMode {
    pub fn from_number(n: u32) -> Option<Self> {
        Some(match n {
            1 => Self::Deflate,
            2 => Self::Inflate,
            3 => Self::Gzip,
            4 => Self::Gunzip,
            5 => Self::DeflateRaw,
            6 => Self::InflateRaw,
            7 => Self::Unzip,
            _ => return None,
        })
    }

    fn compresses(self) -> bool {
        matches!(self, Self::Deflate | Self::Gzip | Self::DeflateRaw)
    }
}

#[derive(Clone, Debug)]
pub struct ZlibOptions {
    pub window_bits: i32,
    pub level: i32,
    pub mem_level: i32,
    pub strategy: i32,
    pub dictionary: Vec<u8>,
    /// Stop at the end of the first gzip member instead of reading on.
    pub reject_garbage_after_end: bool,
}

impl Default for ZlibOptions {
    fn default() -> Self {
        ZlibOptions {
            window_bits: 15,
            level: -1,
            mem_level: 8,
            strategy: 0,
            dictionary: Vec::new(),
            reject_garbage_after_end: false,
        }
    }
}

/// One stream of any [`ZlibMode`].
pub struct Zlib {
    /// The mode asked for.
    mode: ZlibMode,
    /// The mode in use: `Unzip` turns into `Gunzip` or `Inflate` once the first
    /// two bytes are known.
    current: ZlibMode,
    options: ZlibOptions,
    /// Boxed, as the state behind it points back to it.
    stream: Box<z::z_stream>,
    /// Set by the first write, as zlib's state takes a while to set up and many
    /// streams are never written to.
    started: bool,
    /// How many of the two gzip magic bytes `Unzip` has seen.
    magic_seen: u8,
}

// SAFETY: the stream owns its state outright; nothing in it is tied to a
// thread, and `&Zlib` gives no access to it.
unsafe impl Send for Zlib {}
unsafe impl Sync for Zlib {}

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// The largest piece handed to zlib at once: its counters have 32 bits.
const MAX_PIECE: usize = 1 << 30;

fn code_name(err: c_int) -> &'static str {
    match err {
        z::Z_OK => "Z_OK",
        z::Z_STREAM_END => "Z_STREAM_END",
        z::Z_NEED_DICT => "Z_NEED_DICT",
        z::Z_ERRNO => "Z_ERRNO",
        z::Z_STREAM_ERROR => "Z_STREAM_ERROR",
        z::Z_DATA_ERROR => "Z_DATA_ERROR",
        z::Z_MEM_ERROR => "Z_MEM_ERROR",
        z::Z_BUF_ERROR => "Z_BUF_ERROR",
        z::Z_VERSION_ERROR => "Z_VERSION_ERROR",
        _ => "Z_UNKNOWN",
    }
}

impl Zlib {
    pub fn new(mode: ZlibMode, options: ZlibOptions) -> Self {
        Zlib {
            mode,
            current: mode,
            options,
            stream: Box::new(z::z_stream::default()),
            started: false,
            magic_seen: 0,
        }
    }

    pub fn mode(&self) -> ZlibMode {
        self.mode
    }

    /// The error for `err`, with zlib's own message if it left one.
    fn error(&self, err: c_int, message: &str) -> CodecError {
        let own = if self.stream.msg.is_null() {
            None
        } else {
            // SAFETY: zlib's messages are static NUL-terminated strings.
            Some(
                unsafe { CStr::from_ptr(self.stream.msg) }
                    .to_string_lossy()
                    .into_owned(),
            )
        };
        CodecError::new(
            own.unwrap_or_else(|| message.to_owned()),
            err,
            code_name(err),
        )
    }

    /// `windowBits` in zlib's encoding, which also selects the wrapper.
    fn window_bits(&self) -> c_int {
        let bits = self.options.window_bits;
        match self.mode {
            ZlibMode::Gzip | ZlibMode::Gunzip => bits + 16,
            ZlibMode::Unzip => bits + 32,
            ZlibMode::DeflateRaw | ZlibMode::InflateRaw => -bits,
            ZlibMode::Deflate | ZlibMode::Inflate => bits,
        }
    }

    fn start(&mut self) -> Result<(), CodecError> {
        if self.started {
            return Ok(());
        }
        let bits = self.window_bits();
        let size = size_of::<z::z_stream>() as c_int;
        let version = z::zlibVersion();
        let stream = &mut *self.stream;
        // SAFETY: `stream` is a valid, zeroed stream that has no state yet, and
        // it stays where it is until `drop`.
        let err = unsafe {
            if self.mode.compresses() {
                let o = &self.options;
                z::deflateInit2_(
                    stream,
                    o.level,
                    z::Z_DEFLATED,
                    bits,
                    o.mem_level,
                    o.strategy,
                    version,
                    size,
                )
            } else {
                z::inflateInit2_(stream, bits, version, size)
            }
        };
        if err != z::Z_OK {
            return Err(self.error(err, "Zlib error"));
        }
        self.started = true;
        self.load_dictionary()
    }

    /// Where zlib wants the dictionary up front. `Inflate` asks for it later.
    fn load_dictionary(&mut self) -> Result<(), CodecError> {
        let dict = &self.options.dictionary;
        if dict.is_empty() {
            return Ok(());
        }
        let (ptr, len) = (dict.as_ptr(), dict.len() as z::uInt);
        // SAFETY: the stream is initialised for the direction of `mode`; the
        // pointer and length describe `dict`, which zlib copies from.
        let err = unsafe {
            match self.mode {
                ZlibMode::Deflate | ZlibMode::DeflateRaw => {
                    z::deflateSetDictionary(&mut *self.stream, ptr, len)
                }
                ZlibMode::InflateRaw => z::inflateSetDictionary(&mut *self.stream, ptr, len),
                _ => z::Z_OK,
            }
        };
        if err == z::Z_OK {
            Ok(())
        } else {
            Err(self.error(err, "Failed to set dictionary"))
        }
    }

    /// Changes level and strategy from here on.
    pub fn params(&mut self, level: i32, strategy: i32) -> Result<(), CodecError> {
        self.start()?;
        if !self.mode.compresses() {
            return Ok(());
        }
        // `deflateParams` may flush, which needs valid buffers even when empty.
        let mut nothing = [0u8; 1];
        self.stream.next_in = nothing.as_ptr();
        self.stream.avail_in = 0;
        self.stream.next_out = nothing.as_mut_ptr();
        self.stream.avail_out = 0;
        // SAFETY: an initialised deflate stream whose buffers are empty.
        let err = unsafe { z::deflateParams(&mut *self.stream, level, strategy) };
        if err != z::Z_OK && err != z::Z_BUF_ERROR {
            return Err(self.error(err, "Failed to set parameters"));
        }
        self.options.level = level;
        self.options.strategy = strategy;
        Ok(())
    }

    fn inflate_reset(&mut self) -> c_int {
        // SAFETY: only called on an initialised inflate stream.
        unsafe { z::inflateReset(&mut *self.stream) }
    }

    /// Decides whether `Unzip` input is gzip, by its first two bytes, which may
    /// come in separate chunks.
    fn detect(&mut self, input: &[u8]) {
        for &byte in input.iter().take(2 - self.magic_seen as usize) {
            if byte != GZIP_MAGIC[self.magic_seen as usize] {
                self.current = ZlibMode::Inflate;
                return;
            }
            self.magic_seen += 1;
        }
        if self.magic_seen == 2 {
            self.current = ZlibMode::Gunzip;
        }
    }

    /// One pass over at most [`MAX_PIECE`] bytes of input and output.
    fn step(&mut self, flush: c_int, input: &[u8], output: &mut [u8]) -> (c_int, usize, usize) {
        let stream = &mut *self.stream;
        stream.next_in = input.as_ptr();
        stream.avail_in = input.len() as z::uInt;
        stream.next_out = output.as_mut_ptr();
        stream.avail_out = output.len() as z::uInt;
        // SAFETY (all calls below): the stream is initialised for this
        // direction, and its buffers are the two slices, which outlive the call.
        let err = if self.mode.compresses() {
            unsafe { z::deflate(stream, flush) }
        } else {
            unsafe {
                let mut err = z::inflate(stream, flush);
                let dict = &self.options.dictionary;
                if self.mode != ZlibMode::InflateRaw && err == z::Z_NEED_DICT && !dict.is_empty() {
                    err = z::inflateSetDictionary(stream, dict.as_ptr(), dict.len() as z::uInt);
                    if err == z::Z_OK {
                        err = z::inflate(stream, flush);
                    } else if err == z::Z_DATA_ERROR {
                        // Tells a wrong dictionary from corrupt input.
                        err = z::Z_NEED_DICT;
                    }
                }
                while self.current == ZlibMode::Gunzip
                    && !self.options.reject_garbage_after_end
                    && err == z::Z_STREAM_END
                    && stream.avail_in > 0
                    && *stream.next_in != 0
                {
                    // Another gzip member follows; zeros would be padding.
                    z::inflateReset(stream);
                    err = z::inflate(stream, flush);
                }
                err
            }
        };
        (
            err,
            input.len() - stream.avail_in as usize,
            output.len() - stream.avail_out as usize,
        )
    }

    fn check(&self, err: c_int, flush: c_int, avail_out: usize) -> Result<(), CodecError> {
        match err {
            z::Z_OK | z::Z_BUF_ERROR if avail_out != 0 && flush == z::Z_FINISH => {
                Err(self.error(z::Z_BUF_ERROR, "unexpected end of file"))
            }
            z::Z_OK | z::Z_BUF_ERROR | z::Z_STREAM_END => Ok(()),
            z::Z_NEED_DICT if self.options.dictionary.is_empty() => {
                Err(self.error(err, "Missing dictionary"))
            }
            z::Z_NEED_DICT => Err(self.error(err, "Bad dictionary")),
            _ => Err(self.error(err, "Zlib error")),
        }
    }
}

impl Codec for Zlib {
    fn write(
        &mut self,
        flush: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<Progress, CodecError> {
        self.start()?;
        if self.current == ZlibMode::Unzip {
            self.detect(input);
        }
        let flush = flush as c_int;
        let (mut read, mut written) = (0, 0);
        loop {
            let piece = &input[read..input.len().min(read + MAX_PIECE)];
            let last = read + piece.len() == input.len();
            let end = output.len().min(written + MAX_PIECE);
            // Only the last piece may be finished or flushed.
            let how = if last { flush } else { z::Z_NO_FLUSH };
            let (err, took, gave) = self.step(how, piece, &mut output[written..end]);
            (read, written) = (read + took, written + gave);
            let left = Progress {
                avail_out: output.len() - written,
                avail_in: input.len() - read,
            };
            // Go on only if a limit of ours, not of the caller, was in the way.
            let more = err == z::Z_OK
                && left.avail_out != 0
                && ((!last && left.avail_in != 0) || (written == end && end != output.len()));
            if !more {
                self.check(err, flush, left.avail_out)?;
                return Ok(left);
            }
        }
    }

    fn reset(&mut self) -> Result<(), CodecError> {
        self.start()?;
        let err = if self.mode.compresses() {
            // SAFETY: an initialised deflate stream.
            unsafe { z::deflateReset(&mut *self.stream) }
        } else {
            self.inflate_reset()
        };
        if err != z::Z_OK {
            return Err(self.error(err, "Failed to reset stream"));
        }
        self.load_dictionary()
    }
}

impl Drop for Zlib {
    fn drop(&mut self) {
        if self.started {
            // SAFETY: the stream was initialised for this direction and is not
            // used again.
            unsafe {
                if self.mode.compresses() {
                    z::deflateEnd(&mut *self.stream);
                } else {
                    z::inflateEnd(&mut *self.stream);
                }
            }
        }
    }
}

/// Continues the CRC-32 `value` over `data`.
pub fn crc32(data: &[u8], value: u32) -> u32 {
    let mut hasher = crc32fast::Hasher::new_with_initial(value);
    hasher.update(data);
    hasher.finalize()
}
