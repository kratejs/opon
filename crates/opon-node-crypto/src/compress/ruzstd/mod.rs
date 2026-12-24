//! The block decoder of the `ruzstd` crate, version 0.9.1, by Moritz Borcherding
//! and others (MIT licence, see LICENSE in this directory;
//! <https://github.com/KillingSpark/zstd-rs>).
//!
//! It is a copy because the crate gives output out only once a whole window of
//! it has gathered or the frame has ended, which makes a stream that is flushed
//! wait for megabytes, and there is no way around that from outside. Changed:
//!
//! - `decoding/decode_buffer.rs` is new. It has no unsafe code, which leaves none
//!   here, and hands out the output of every block at once.
//! - The frame layer (`frame_decoder.rs`, `frame.rs`) is not used; `super::zstd`
//!   reads frames.
//! - Two assertions about malformed literals are errors.
//!
//! When `ruzstd` has a new release or advisory, compare the other files.

#![allow(
    dead_code,
    clippy::all,
    clippy::pedantic,
    reason = "kept as upstream has it"
)]

/// Upstream's tracing, which is off there too.
macro_rules! vprintln {
    ($($x:tt)*) => {};
}

pub mod blocks;
pub mod common;

pub mod bit_io {
    mod bit_reader;
    mod bit_reader_reverse;
    pub(crate) use bit_reader::*;
    pub(crate) use bit_reader_reverse::*;
}

pub mod fse {
    mod fse_decoder;
    pub use fse_decoder::*;
}

pub mod huff0 {
    mod huff0_decoder;
    pub use huff0_decoder::*;
}

pub mod decoding {
    pub mod block_decoder;
    pub mod decode_buffer;
    pub mod dictionary;
    pub mod errors;
    pub mod literals_section_decoder;
    pub mod scratch;
    pub mod sequence_execution;
    pub mod sequence_section_decoder;
}
