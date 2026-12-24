//! Brotli, on the `brotli` and `brotli-decompressor` crates.

use brotli::enc::StandardAlloc;
use brotli::enc::encode::{
    BrotliEncoderOperation as Op, BrotliEncoderParameter as Param, BrotliEncoderStateStruct,
};
use brotli::{BrotliDecompressStream, BrotliResult, BrotliState};

use super::{Codec, CodecError, INIT_FAILED, InitError, Progress};

/// A parameter left alone, in the array that `lib/zlib.js` fills.
const UNSET: u32 = u32::MAX;

/// `BROTLI_OPERATION_FINISH`.
const FINISH: u32 = 2;

type Encoder = BrotliEncoderStateStruct<StandardAlloc>;
type Decoder = BrotliState<StandardAlloc, StandardAlloc, StandardAlloc>;

pub struct BrotliEncoder {
    params: Vec<(Param, u32)>,
    dictionary: Vec<u8>,
    state: Box<Encoder>,
}

fn encoder(params: &[(Param, u32)], dictionary: &[u8]) -> Result<Box<Encoder>, InitError> {
    let mut state = Box::new(Encoder::new(StandardAlloc::default()));
    for &(name, value) in params {
        if !state.set_parameter(name, value) {
            return Err(INIT_FAILED);
        }
    }
    if !dictionary.is_empty() {
        state.set_custom_dictionary(dictionary.len(), dictionary);
    }
    Ok(state)
}

impl BrotliEncoder {
    /// `params` is indexed by `BROTLI_PARAM_*`; `u32::MAX` means unset.
    pub fn new(params: &[u32], dictionary: &[u8]) -> Result<Self, InitError> {
        let mut set = Vec::new();
        for (index, &value) in params.iter().enumerate().filter(|&(_, &v)| v != UNSET) {
            set.push(match index {
                0 => (Param::BROTLI_PARAM_MODE, value),
                1 => (Param::BROTLI_PARAM_QUALITY, value),
                2 => (Param::BROTLI_PARAM_LGWIN, value),
                3 => (Param::BROTLI_PARAM_LGBLOCK, value),
                4 if value > 1 => return Err(INIT_FAILED),
                4 => (Param::BROTLI_PARAM_DISABLE_LITERAL_CONTEXT_MODELING, value),
                5 => (Param::BROTLI_PARAM_SIZE_HINT, value),
                6 => (Param::BROTLI_PARAM_LARGE_WINDOW, value),
                // Postfix bits and direct distance codes steer the encoder's
                // choices only; this one makes its own.
                7 | 8 => continue,
                _ => return Err(INIT_FAILED),
            });
        }
        let state = encoder(&set, dictionary)?;
        Ok(BrotliEncoder {
            params: set,
            dictionary: dictionary.to_vec(),
            state,
        })
    }
}

impl Codec for BrotliEncoder {
    fn write(
        &mut self,
        flush: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<Progress, CodecError> {
        let op = match flush {
            0 => Op::BROTLI_OPERATION_PROCESS,
            1 => Op::BROTLI_OPERATION_FLUSH,
            2 => Op::BROTLI_OPERATION_FINISH,
            _ => Op::BROTLI_OPERATION_EMIT_METADATA,
        };
        let mut left = Progress {
            avail_out: output.len(),
            avail_in: input.len(),
        };
        let (mut read, mut written) = (0, 0);
        let ok = self.state.compress_stream(
            op,
            &mut left.avail_in,
            input,
            &mut read,
            &mut left.avail_out,
            output,
            &mut written,
            &mut None,
            &mut |_, _, _, _| (),
        );
        if ok {
            Ok(left)
        } else {
            Err(CodecError::new(
                "Compression failed",
                -2,
                "ERR_BROTLI_COMPRESSION_FAILED",
            ))
        }
    }

    fn reset(&mut self) -> Result<(), CodecError> {
        self.state = encoder(&self.params, &self.dictionary).map_err(reset_failed)?;
        Ok(())
    }
}

fn reset_failed(_: InitError) -> CodecError {
    CodecError::new(
        "Initialization failed",
        -2,
        "ERR_ZLIB_INITIALIZATION_FAILED",
    )
}

pub struct BrotliDecoder {
    large_window: bool,
    dictionary: Vec<u8>,
    state: Box<Decoder>,
    /// The error the decoder stopped with; it cannot be used after that.
    failed: Option<CodecError>,
}

fn decoder(large_window: bool, dictionary: &[u8]) -> Box<Decoder> {
    let alloc = StandardAlloc::default;
    let mut state = Box::new(if dictionary.is_empty() {
        Decoder::new(alloc(), alloc(), alloc())
    } else {
        Decoder::new_with_custom_dictionary(alloc(), alloc(), alloc(), dictionary.to_vec().into())
    });
    state.large_window = large_window;
    state
}

impl BrotliDecoder {
    /// `params` is indexed by `BROTLI_DECODER_PARAM_*`; `u32::MAX` means unset.
    pub fn new(params: &[u32], dictionary: &[u8]) -> Result<Self, InitError> {
        let mut large_window = false;
        for (index, &value) in params.iter().enumerate().filter(|&(_, &v)| v != UNSET) {
            match index {
                // Only says when the ring buffer grows.
                0 => {}
                1 => large_window = value != 0,
                _ => return Err(INIT_FAILED),
            }
        }
        let state = decoder(large_window, dictionary);
        Ok(BrotliDecoder {
            large_window,
            dictionary: dictionary.to_vec(),
            state,
            failed: None,
        })
    }
}

impl Codec for BrotliDecoder {
    fn write(
        &mut self,
        flush: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<Progress, CodecError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let mut left = Progress {
            avail_out: output.len(),
            avail_in: input.len(),
        };
        let (mut read, mut written, mut total) = (0, 0, 0);
        let result = BrotliDecompressStream(
            &mut left.avail_in,
            &mut read,
            input,
            &mut left.avail_out,
            &mut written,
            output,
            &mut total,
            &mut self.state,
        );
        match result {
            BrotliResult::ResultFailure => {
                let errno = self.state.error_code as i32;
                let error = CodecError::new("Decompression failed", errno, error_name(errno));
                self.failed = Some(error.clone());
                Err(error)
            }
            BrotliResult::NeedsMoreInput if flush == FINISH => Err(CodecError::unexpected_end()),
            _ => Ok(left),
        }
    }

    fn reset(&mut self) -> Result<(), CodecError> {
        self.state = decoder(self.large_window, &self.dictionary);
        self.failed = None;
        Ok(())
    }
}

/// `"ERR_"` and what `BrotliDecoderErrorString` says, as Node joins them.
fn error_name(code: i32) -> String {
    let name = match code {
        -1 => "FORMAT_EXUBERANT_NIBBLE",
        -2 => "FORMAT_RESERVED",
        -3 => "FORMAT_EXUBERANT_META_NIBBLE",
        -4 => "FORMAT_SIMPLE_HUFFMAN_ALPHABET",
        -5 => "FORMAT_SIMPLE_HUFFMAN_SAME",
        -6 => "FORMAT_CL_SPACE",
        -7 => "FORMAT_HUFFMAN_SPACE",
        -8 => "FORMAT_CONTEXT_MAP_REPEAT",
        -9 => "FORMAT_BLOCK_LENGTH_1",
        -10 => "FORMAT_BLOCK_LENGTH_2",
        -11 => "FORMAT_TRANSFORM",
        -12 => "FORMAT_DICTIONARY",
        -13 => "FORMAT_WINDOW_BITS",
        -14 => "FORMAT_PADDING_1",
        -15 => "FORMAT_PADDING_2",
        -16 => "FORMAT_DISTANCE",
        -17 => "FORMAT_BLOCK_SWITCH",
        -18 => "COMPOUND_DICTIONARY",
        -19 => "DICTIONARY_NOT_SET",
        -20 => "INVALID_ARGUMENTS",
        -21 => "ALLOC_CONTEXT_MODES",
        -22 => "ALLOC_TREE_GROUPS",
        -25 => "ALLOC_CONTEXT_MAP",
        -26 => "ALLOC_RING_BUFFER_1",
        -27 => "ALLOC_RING_BUFFER_2",
        -30 => "ALLOC_BLOCK_TYPE_TREES",
        _ => "UNREACHABLE",
    };
    format!("ERR__ERROR_{name}")
}
