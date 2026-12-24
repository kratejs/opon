//! Number/string conversion, BigInt arithmetic, `Math` and date algorithms.
//!
//! Nothing here knows about the engine's values or allocates behind the
//! caller's back unless documented, and there is no global state.

// `!(x < y)` is how this crate says "or NaN".
#![allow(clippy::neg_cmp_op_on_partial_ord)]

pub mod bigint;
pub mod date;
pub mod format;
pub mod math;
pub mod parse;
