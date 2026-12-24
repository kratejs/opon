//! The part of Temporal that needs no JavaScript engine: calendars, time
//! zones, durations, rounding and text. All arithmetic is on integers.
//!
//! Names follow the abstract operations of the specification where there is
//! one. Values that come from user code are doubles until they are validated.

pub mod calendar;
pub mod duration;
pub mod format;
pub mod iso;
pub mod parse;
pub mod relative;
pub mod round;
pub mod zone;

/// What a failing operation throws, and its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Range(&'static str),
    Type(&'static str),
}
pub type Result<T = ()> = std::result::Result<T, Error>;

pub(crate) const fn range<T>(message: &'static str) -> Result<T> {
    Err(Error::Range(message))
}

pub(crate) const OUT_OF_RANGE: &str = "Date is outside of the supported range";

/// What to do with a field that is too large: the `overflow` option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    Constrain,
    Reject,
}

#[cfg(test)]
mod tests;
