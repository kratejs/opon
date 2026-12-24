//! BigInt cells. The arithmetic itself is in `opon_num::bigint`.

use crate::cell::{Cell, Kind};
use crate::error::ErrorKind;
use crate::machine::machine;
use crate::runtime::{Result, Runtime};
use crate::string::{JsString, Text};
use crate::value::Value;
use opon_bytecode::isa::Op;
use opon_num::bigint::{self as num, BigInt, Error, Int, Written};
use std::cmp::Ordering;
use std::ptr::NonNull;

/// Limbs follow, least significant first, without leading zeros. The header's
/// `shape` stays 0: inline caches compare that word of any cell.
#[repr(C)]
struct BigIntCell {
    header: Cell,
    len: u32,
    negative: u32,
}

const DATA: usize = size_of::<BigIntCell>();

/// Sign and limbs of a BigInt value.
#[inline]
pub fn int<'a>(value: Value) -> Int<'a> {
    debug_assert!(value.is_bigint());
    // SAFETY: the kind proves the layout. The value is reachable from the
    // caller's stack for as long as it uses the borrow.
    unsafe {
        let cell = value.0 as *const BigIntCell;
        let limbs = cell.add(1) as *const u64;
        let len = (*cell).len as usize;
        Int::new(
            (*cell).negative != 0,
            std::slice::from_raw_parts(limbs, len),
        )
    }
}

/// The value, if it is in range.
pub fn to_i64(value: Value) -> Option<i64> {
    let (int, limit) = (int(value), 1u64 << 63);
    match (int.negative, int.limbs) {
        (_, []) => Some(0),
        (false, &[n]) if n < limit => Some(n as i64),
        (true, &[n]) if n <= limit => Some((n as i64).wrapping_neg()),
        _ => None,
    }
}

pub fn is_zero(value: Value) -> bool {
    int(value).is_zero()
}
pub fn equals(a: Value, b: Value) -> bool {
    if let (Some(a), Some(b)) = (short(a), short(b)) {
        return a == b;
    }
    num::compare(int(a), int(b)) == Ordering::Equal
}
pub fn compare(a: Value, b: Value) -> Ordering {
    if let (Some((an, am)), Some((bn, bm))) = (short(a), short(b)) {
        let signed = |negative, m: u64| if negative { -(m as i128) } else { m as i128 };
        return signed(an, am).cmp(&signed(bn, bm));
    }
    num::compare(int(a), int(b))
}
pub fn compare_number(a: Value, b: f64) -> Option<Ordering> {
    num::compare_f64(int(a), b)
}

/// Sign and magnitude of a value of at most one limb.
#[inline(always)]
fn short(value: Value) -> Option<(bool, u64)> {
    // SAFETY: a BigInt cell, whose memory has room for a limb even when it has
    // none (see `build` and `new_short`).
    unsafe {
        let cell = value.0 as *const BigIntCell;
        let limb = *(cell.add(1) as *const u64);
        match (*cell).len {
            0 => Some((false, 0)),
            1 => Some(((*cell).negative != 0, limb)),
            _ => None,
        }
    }
}

/// A value of at most two limbs.
#[inline]
fn new_short(rt: &mut Runtime, negative: bool, magnitude: u128) -> Value {
    let header = Cell {
        shape: 0,
        kind: Kind::BigInt,
        gc: 0,
        flags: 0,
    };
    let cell = rt.alloc_cell(DATA + 16, header).cast::<BigIntCell>();
    let (low, high) = (magnitude as u64, (magnitude >> 64) as u64);
    // SAFETY: fresh cell with room for two limbs.
    unsafe {
        let limbs = cell.as_ptr().add(1) as *mut u64;
        limbs.write(low);
        limbs.add(1).write(high);
        (*cell.as_ptr()).len = if high != 0 { 2 } else { (low != 0) as u32 };
        (*cell.as_ptr()).negative = (negative && magnitude != 0) as u32;
    }
    Value::cell(cell)
}
#[inline]
fn new_i128(rt: &mut Runtime, n: i128) -> Value {
    new_short(rt, n < 0, n.unsigned_abs())
}

/// The operators on values of one limb, but for what fails or can get long.
#[inline]
fn binary_short(rt: &mut Runtime, op: Op, a: Value, b: Value) -> Option<Value> {
    let ((an, am), (bn, bm)) = (short(a)?, short(b)?);
    let signed = |negative, m: u64| if negative { -(m as i128) } else { m as i128 };
    let (x, y) = (signed(an, am), signed(bn, bm));
    Some(match op {
        Op::Add => new_i128(rt, x + y),
        Op::Sub => new_i128(rt, x - y),
        Op::Mul => new_short(rt, an != bn, am as u128 * bm as u128),
        Op::Div if bm != 0 => new_short(rt, an != bn, (am / bm) as u128),
        Op::Mod if bm != 0 => new_short(rt, an, (am % bm) as u128),
        Op::BitAnd => new_i128(rt, x & y),
        Op::BitOr => new_i128(rt, x | y),
        Op::BitXor => new_i128(rt, x ^ y),
        Op::Shl if !bn && bm < 64 => new_short(rt, an, (am as u128) << bm),
        Op::Shr if !bn => new_i128(rt, x >> bm.min(127)),
        _ => return None,
    })
}

/// For compiled code, a binary operator without a frame: `op` is an `Op` as a
/// number, and the operands are of any type. The answer is `EMPTY`, with nothing
/// done, unless both are BigInts of one limb and nothing can fail.
#[machine]
pub fn quick_binary(rt: &mut Runtime, op: u64, a: Value, b: Value) -> Value {
    if !a.is_bigint() || !b.is_bigint() {
        return Value::EMPTY;
    }
    binary_short(rt, Op::from_u8(op as u8), a, b).unwrap_or(Value::EMPTY)
}
/// Likewise `BigInt.asUintN` and, with `signed`, `BigInt.asIntN`, for up to 64
/// bits of a BigInt of any length.
#[machine]
pub fn quick_wrap(rt: &mut Runtime, bits: Value, value: Value, signed: u64) -> Value {
    if !bits.is_int() || !(1..=64).contains(&bits.as_int()) || !value.is_bigint() {
        return Value::EMPTY;
    }
    let (x, unused) = (int(value), 64 - bits.as_int() as u32);
    if signed != 0 {
        from_i64(rt, x.to_i64_wrapping() << unused >> unused)
    } else {
        from_u64(rt, x.to_u64_wrapping() & (!0 >> unused))
    }
}

/// Allocates room for `len` limbs, lets `write` fill it, and trims the result.
fn build(
    rt: &mut Runtime,
    len: usize,
    write: impl FnOnce(&mut [u64]) -> std::result::Result<Written, Error>,
) -> Result {
    let header = Cell {
        shape: 0,
        kind: Kind::BigInt,
        gc: 0,
        flags: 0,
    };
    // Never less than one: see `short`.
    let size = DATA + len.max(1) * 8;
    let cell = rt.alloc_cell(size, header).cast::<BigIntCell>();
    // SAFETY: fresh cell with room for `len` limbs, zeroed before it is lent.
    let result = unsafe {
        (*cell.as_ptr()).len = 0;
        (*cell.as_ptr()).negative = 0;
        let limbs = cell.as_ptr().add(1) as *mut u64;
        limbs.write_bytes(0, len);
        write(std::slice::from_raw_parts_mut(limbs, len))
    };
    match result {
        Ok(written) => {
            // SAFETY: a live cell; the limbs' borrow has ended.
            unsafe {
                (*cell.as_ptr()).len = written.len as u32;
                (*cell.as_ptr()).negative = (written.negative && written.len > 0) as u32;
            }
            Ok(Value::cell(cell))
        }
        Err(error) => fail(rt, error),
    }
}

#[cold]
fn fail(rt: &mut Runtime, error: Error) -> Result {
    let message = match error {
        Error::TooBig => "Maximum BigInt size exceeded",
        Error::DivisionByZero => "Division by zero",
        Error::NegativeExponent => "Exponent must be non-negative",
        #[allow(unreachable_patterns)]
        _ => "Invalid BigInt operation",
    };
    rt.throw_error(ErrorKind::Range, message)
}

pub fn from_int(rt: &mut Runtime, value: Int) -> Value {
    let len = value.limbs.len();
    let negative = value.negative;
    // The limbs may be another cell's: that one stays alive on the caller's
    // stack, and cells do not move.
    let limbs = value.limbs;
    build(rt, len, |out| {
        out.copy_from_slice(limbs);
        Ok(Written { negative, len })
    })
    .expect("copying cannot fail")
}
pub fn from_owned(rt: &mut Runtime, value: &BigInt) -> Value {
    from_int(rt, value.as_int())
}
fn from_result(rt: &mut Runtime, value: std::result::Result<BigInt, Error>) -> Result {
    match value {
        Ok(value) => Ok(from_owned(rt, &value)),
        Err(error) => fail(rt, error),
    }
}
pub fn from_i64(rt: &mut Runtime, n: i64) -> Value {
    new_i128(rt, n as i128)
}
pub fn from_u64(rt: &mut Runtime, n: u64) -> Value {
    new_short(rt, false, n as u128)
}
/// `None` unless `n` is an integer.
pub fn from_f64(rt: &mut Runtime, n: f64) -> Option<Value> {
    if n.abs() < 9007199254740992.0 {
        return (n.trunc() == n).then(|| from_i64(rt, n as i64));
    }
    let mut out = [0; num::F64_LIMBS];
    let w = num::from_f64(n, &mut out)?;
    Some(from_int(rt, Int::new(w.negative, &out[..w.len])))
}
/// `StringToBigInt`. `None` when the text is not one, or too big.
pub fn parse(rt: &mut Runtime, s: JsString) -> Option<Value> {
    let parsed = match s.text() {
        Text::Latin1(t) => num::parse(t),
        Text::Utf16(t) => num::parse(t),
    };
    Some(from_owned(rt, &parsed.ok()??))
}
pub fn to_string(rt: &mut Runtime, value: Value, radix: u32) -> Result<JsString> {
    let limbs = int(value).limbs.len();
    if limbs <= num::SHORT && radix == 10 {
        let mut buffer = [0; num::SHORT_TEXT];
        let start = num::write_short(int(value), &mut buffer);
        return Ok(rt.new_latin1(&buffer[start..]));
    }
    rt.work(limbs.saturating_mul(limbs))?;
    let mut out = Vec::new();
    num::write_text(int(value), radix, &mut out);
    Ok(rt.new_latin1(&out))
}

/// Applies a binary operator to two BigInts.
#[inline]
pub fn binary(rt: &mut Runtime, op: Op, a: Value, b: Value) -> Result {
    match binary_short(rt, op, a, b) {
        Some(result) => Ok(result),
        None => binary_long(rt, op, a, b),
    }
}

fn binary_long(rt: &mut Runtime, op: Op, a: Value, b: Value) -> Result {
    /// Fewer limbs take no time to speak of.
    const SHORT: usize = 8;
    let result = operate(rt, op, a, b)?;
    let limbs = |v| int(v).limbs.len();
    let (from, to) = (limbs(a).max(limbs(b)), limbs(result));
    if from.max(to) > SHORT {
        // An upper bound for what multiplying and dividing take.
        rt.work(match op {
            Op::Mul | Op::Div | Op::Mod => limbs(a).saturating_mul(limbs(b)),
            Op::Exp => to.saturating_mul(to),
            _ => from.max(to),
        })?;
    }
    Ok(result)
}

fn operate(rt: &mut Runtime, op: Op, a: Value, b: Value) -> Result {
    let (x, y) = (int(a), int(b));
    match op {
        Op::Add => build(rt, num::add_len(x, y), |out| num::add(x, y, out)),
        Op::Sub => build(rt, num::add_len(x, y), |out| num::sub(x, y, out)),
        Op::Mul => {
            if num::mul_too_big(x, y) {
                return fail(rt, Error::TooBig);
            }
            build(rt, num::mul_len(x, y), |out| num::mul(x, y, out))
        }
        Op::Div => build(rt, num::div_len(x, y), |out| num::div(x, y, out)),
        Op::Mod => build(rt, num::rem_len(x, y), |out| num::rem(x, y, out)),
        Op::Exp => {
            let result = num::pow(x, y);
            from_result(rt, result)
        }
        Op::BitAnd => build(rt, num::bitwise_len(x, y), |out| num::and(x, y, out)),
        Op::BitOr => build(rt, num::bitwise_len(x, y), |out| num::or(x, y, out)),
        Op::BitXor => build(rt, num::bitwise_len(x, y), |out| num::xor(x, y, out)),
        Op::Shl => shift(rt, x, num::shift_amount(y)),
        Op::Shr => shift(rt, x, num::shift_amount(y.neg())),
        Op::UShr => rt.throw_error(
            ErrorKind::Type,
            "BigInts have no unsigned right shift, use >> instead",
        ),
        _ => unreachable!("not a binary operator"),
    }
}

fn shift(rt: &mut Runtime, x: Int, by: num::Shift) -> Result {
    match by {
        num::Shift::Left(n) => match num::shl_len(x, n) {
            Ok(len) => build(rt, len, |out| num::shl(x, n, out)),
            Err(error) => fail(rt, error),
        },
        num::Shift::Right(n) => build(rt, num::shr_len(x, n), |out| Ok(num::shr(x, n, out))),
    }
}

/// `BigInt.asIntN`
pub fn as_int_n(rt: &mut Runtime, bits: u64, value: Value) -> Result {
    let x = int(value);
    if (1..=64).contains(&bits) {
        let unused = 64 - bits as u32;
        return Ok(from_i64(rt, x.to_i64_wrapping() << unused >> unused));
    }
    build(rt, num::as_int_n_len(bits, x), |out| {
        Ok(num::as_int_n(bits, x, out))
    })
}

/// `BigInt.asUintN`
pub fn as_uint_n(rt: &mut Runtime, bits: u64, value: Value) -> Result {
    let x = int(value);
    if (1..=64).contains(&bits) {
        return Ok(from_u64(rt, x.to_u64_wrapping() & (!0 >> (64 - bits))));
    }
    match num::as_uint_n_len(bits, x) {
        Ok(len) => build(rt, len, |out| num::as_uint_n(bits, x, out)),
        Err(error) => fail(rt, error),
    }
}

/// Applies `Neg`, `BitNot`, `Inc` or `Dec`.
pub fn unary(rt: &mut Runtime, op: Op, a: Value) -> Result {
    if let Some((negative, m)) = short(a) {
        let x = if negative { -(m as i128) } else { m as i128 };
        return Ok(match op {
            Op::Neg => new_i128(rt, -x),
            Op::BitNot => new_i128(rt, !x),
            Op::Inc => new_i128(rt, x + 1),
            Op::Dec => new_i128(rt, x - 1),
            _ => unreachable!("not a unary operator"),
        });
    }
    let x = int(a);
    let one = Int::new(false, &[1]);
    match op {
        Op::Neg => Ok(from_int(rt, x.neg())),
        Op::BitNot => build(rt, num::not_len(x), |out| num::not(x, out)),
        Op::Inc => build(rt, num::add_len(x, one), |out| num::add(x, one, out)),
        Op::Dec => build(rt, num::add_len(x, one), |out| num::sub(x, one, out)),
        _ => unreachable!("not a unary operator"),
    }
}

impl Runtime {
    /// `ToBigInt`
    pub fn to_bigint(&mut self, value: Value) -> Result {
        let primitive = self.to_primitive(value, crate::convert::Hint::Number)?;
        if primitive.is_bigint() {
            return Ok(primitive);
        }
        if primitive.is_bool() {
            return Ok(from_i64(self, primitive.as_bool() as i64));
        }
        if let Some(s) = primitive.as_string() {
            return match parse(self, s) {
                Some(value) => Ok(value),
                None => {
                    let text = self.describe(primitive);
                    let message = format!("Cannot convert {} to a BigInt", text.trim_matches('"'));
                    self.throw_syntax(&message)
                }
            };
        }
        let what = self.describe(primitive);
        self.throw_type(&format!("Cannot convert {what} to a BigInt"))
    }
}

/// So that the layout is stated once.
#[allow(dead_code)]
const _: () = assert!(DATA == 16 && align_of::<BigIntCell>() <= 8 && size_of::<NonNull<u8>>() == 8);
