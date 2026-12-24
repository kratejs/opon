//! `string_decoder`: decodes a stream of bytes piece by piece. The state is in
//! a buffer of the library's.

use crate::encoding::{self, Encoding};
use crate::support::{slice_of, throw_code};
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Result, Runtime, Value};

// Fields of the state; the first four bytes are of an unfinished character.
const MISSING: usize = 4;
const BUFFERED: usize = 5;
const ENCODING: usize = 6;

/// (state, bytes)
pub fn decode(rt: &mut Runtime, args: &Args) -> Result {
    let (Some(state), Some(bytes)) = (slice_of(args.get(0)), slice_of(args.get(1))) else {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_INVALID_ARG_TYPE",
            "The \"buf\" argument must be an instance of Buffer, TypedArray, or DataView.",
        );
    };
    let encoding = Encoding::from_number(state[ENCODING] as i32).unwrap_or(Encoding::Utf8);
    // One byte, one character.
    if matches!(
        encoding,
        Encoding::Ascii | Encoding::Latin1 | Encoding::Hex | Encoding::Buffer
    ) {
        return encoding::decode(rt, bytes, encoding);
    }
    let mut rest = &bytes[..];
    let mut start = Value::EMPTY;
    if state[MISSING] > 0 {
        if encoding == Encoding::Utf8 {
            // A byte that does not go on with the character ends it.
            for i in 0..(state[MISSING] as usize).min(rest.len()) {
                if rest[i] & 0xC0 != 0x80 {
                    let buffered = state[BUFFERED] as usize;
                    state[buffered..buffered + i].copy_from_slice(&rest[..i]);
                    state[BUFFERED] += i as u8;
                    state[MISSING] = 0;
                    rest = &rest[i..];
                    break;
                }
            }
        }
        let count = (state[MISSING] as usize).min(rest.len());
        let buffered = state[BUFFERED] as usize;
        state[buffered..buffered + count].copy_from_slice(&rest[..count]);
        rest = &rest[count..];
        state[MISSING] -= count as u8;
        state[BUFFERED] += count as u8;
        if state[MISSING] == 0 {
            let whole = state[..state[BUFFERED] as usize].to_vec();
            state[BUFFERED] = 0;
            start = encoding::decode(rt, &whole, encoding)?;
            // Half of a surrogate pair waits for the other half.
            if encoding == Encoding::Utf16
                && let Some(s) = start.as_string()
                && s.len() == 1
                && (0xD800..0xDC00).contains(&s.text().at(0))
            {
                state[MISSING] = 2;
                state[BUFFERED] = 2;
                state[..2].copy_from_slice(&whole[..2]);
                start = Value::EMPTY;
                if !rest.is_empty() {
                    let count = rest.len().min(2);
                    state[2..2 + count].copy_from_slice(&rest[..count]);
                    rest = &rest[count..];
                    state[MISSING] -= count as u8;
                    state[BUFFERED] += count as u8;
                    if state[MISSING] == 0 {
                        let pair = state[..4].to_vec();
                        state[BUFFERED] = 0;
                        start = encoding::decode(rt, &pair, encoding)?;
                    }
                }
            }
        }
    }
    if rest.is_empty() {
        return Ok(if start.is_empty() {
            rt.empty_string().into()
        } else {
            start
        });
    }
    let (keep, missing) = unfinished(rest, encoding);
    if keep > 0 {
        let (whole, tail) = rest.split_at(rest.len() - keep);
        state[..keep].copy_from_slice(tail);
        state[BUFFERED] = keep as u8;
        state[MISSING] = missing as u8;
        rest = whole;
    }
    let body = if rest.is_empty() {
        rt.empty_string().into()
    } else {
        encoding::decode(rt, rest, encoding)?
    };
    match (start.as_string(), body.as_string()) {
        (Some(start), Some(body)) => Ok(rt.concat_strings(start, body).into()),
        _ => Ok(body),
    }
}

/// How many bytes at the end belong to a character that is not finished, and
/// how many it lacks.
fn unfinished(bytes: &[u8], encoding: Encoding) -> (usize, usize) {
    match encoding {
        Encoding::Utf8 => {
            for back in 1..=bytes.len().min(4) {
                let byte = bytes[bytes.len() - back];
                let length = match byte {
                    0x80..0xC0 => continue,
                    0xC2..0xE0 => 2,
                    0xE0..0xF0 => 3,
                    0xF0..0xF5 => 4,
                    _ => return (0, 0),
                };
                if back >= length {
                    return (0, 0);
                }
                // What can no longer become a character is decoded at once.
                let tail = &bytes[bytes.len() - back..];
                let is_possible = match std::str::from_utf8(tail) {
                    Err(error) => error.error_len().is_none(),
                    Ok(_) => false,
                };
                return if is_possible {
                    (back, length - back)
                } else {
                    (0, 0)
                };
            }
            (0, 0)
        }
        Encoding::Utf16 => {
            if bytes.len() % 2 == 1 {
                return (1, 1);
            }
            let last = u16::from_le_bytes([bytes[bytes.len() - 2], bytes[bytes.len() - 1]]);
            if (0xD800..0xDC00).contains(&last) {
                (2, 2)
            } else {
                (0, 0)
            }
        }
        _ => match bytes.len() % 3 {
            0 => (0, 0),
            keep => (keep, 3 - keep),
        },
    }
}

/// What is left when the stream ends.
pub fn flush(rt: &mut Runtime, args: &Args) -> Result {
    let Some(state) = slice_of(args.get(0)) else {
        return Ok(rt.empty_string().into());
    };
    let encoding = Encoding::from_number(state[ENCODING] as i32).unwrap_or(Encoding::Utf8);
    if encoding == Encoding::Utf16 && state[BUFFERED] % 2 == 1 {
        state[BUFFERED] -= 1;
    }
    let bytes = state[..(state[BUFFERED] as usize).min(4)].to_vec();
    (state[MISSING], state[BUFFERED]) = (0, 0);
    encoding::decode(rt, &bytes, encoding)
}
