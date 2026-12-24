//! What `internalBinding('zlib')` needs: resumable compressors and
//! decompressors that report as Node's do.
//!
//! Every codec takes one chunk of input and one output buffer at a time and
//! answers with what is left of each ([`Progress`]). An error carries the three
//! values that Node hands to `onerror`: message, errno and code.

mod brotli;
mod ruzstd;
mod zlib;
mod zstd;
mod zstd_encode;
mod zstd_entropy;

pub use self::brotli::{BrotliDecoder, BrotliEncoder};
pub use self::zlib::{Zlib, ZlibMode, ZlibOptions, crc32};
pub use self::zstd::ZstdDecompress;
pub use self::zstd_encode::ZstdCompress;

/// What `process.versions.zlib` and `zlib.ZLIB_VERSION` stand for here: the
/// version whose behaviour is reproduced.
pub const ZLIB_VERSION: &str = "1.3.1";

/// What a call left over, in the order of Node's `writeState` array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub avail_out: usize,
    pub avail_in: usize,
}

/// The arguments of the `onerror` callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecError {
    pub message: String,
    pub errno: i32,
    pub code: String,
}

impl CodecError {
    fn new(message: impl Into<String>, errno: i32, code: impl Into<String>) -> Self {
        CodecError {
            message: message.into(),
            errno,
            code: code.into(),
        }
    }

    /// The input ended although the stream did not.
    fn unexpected_end() -> Self {
        Self::new("unexpected end of file", -5, "Z_BUF_ERROR")
    }
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodecError {}

/// `init` refused its arguments: Node throws `ERR_ZLIB_INITIALIZATION_FAILED`
/// with this message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitError(pub &'static str);

impl std::fmt::Display for InitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for InitError {}

const PARAMETER_FAILED: InitError = InitError("Setting parameter failed");
const INIT_FAILED: InitError = InitError("Initialization failed");

/// A codec behind a common face, for the one-shot helpers, tests and TLS.
pub trait Codec {
    /// Runs the codec over `input`, writing to `output`. `flush` is the value
    /// Node's constants give the operation for this kind of codec.
    fn write(
        &mut self,
        flush: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<Progress, CodecError>;
    /// Starts over with the same settings.
    fn reset(&mut self) -> Result<(), CodecError>;
}

/// Feeds all of `input` and collects all output, as `zlib.*Sync` does. At most
/// `limit` bytes are produced; more is reported as `None`.
pub fn run_to_end(
    codec: &mut dyn Codec,
    finish: u32,
    mut input: &[u8],
    limit: usize,
) -> Result<Option<Vec<u8>>, CodecError> {
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let left = codec.write(finish, input, &mut chunk)?;
        let have = chunk.len() - left.avail_out;
        if out.len() + have > limit {
            return Ok(None);
        }
        out.extend_from_slice(&chunk[..have]);
        input = &input[input.len() - left.avail_in..];
        if left.avail_out != 0 {
            return Ok(Some(out));
        }
    }
}
