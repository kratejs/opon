use super::*;
use std::fmt;

/// An owned integer; [`BigInt::as_int`] gives access to the operations.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct BigInt {
    negative: bool,
    limbs: Vec<u64>,
}

impl From<i64> for BigInt {
    fn from(v: i64) -> Self {
        Self::from_parts(v < 0, vec![v.unsigned_abs()])
    }
}

impl From<u64> for BigInt {
    fn from(v: u64) -> Self {
        Self::from_parts(false, vec![v])
    }
}

impl From<i128> for BigInt {
    fn from(v: i128) -> Self {
        let m = v.unsigned_abs();
        Self::from_parts(v < 0, vec![m as u64, (m >> 64) as u64])
    }
}

impl<'a> From<Int<'a>> for BigInt {
    fn from(v: Int<'a>) -> Self {
        Self::from_parts(v.negative, v.limbs.to_vec())
    }
}

impl BigInt {
    /// From a sign and little-endian limbs, which may have leading zeros.
    pub fn from_parts(negative: bool, mut limbs: Vec<u64>) -> Self {
        limbs.truncate(arith::trimmed_len(&limbs));
        Self {
            negative: negative && !limbs.is_empty(),
            limbs,
        }
    }

    pub fn into_parts(self) -> (bool, Vec<u64>) {
        (self.negative, self.limbs)
    }

    #[inline]
    pub fn as_int(&self) -> Int<'_> {
        Int {
            negative: self.negative,
            limbs: &self.limbs,
        }
    }

    fn build(
        len: usize,
        f: impl FnOnce(&mut [u64]) -> Result<Written, Error>,
    ) -> Result<Self, Error> {
        let mut limbs = vec![0; len];
        let w = f(&mut limbs)?;
        limbs.truncate(w.len);
        Ok(Self {
            negative: w.negative,
            limbs,
        })
    }

    pub fn from_f64(x: f64) -> Option<Self> {
        let mut limbs = [0; F64_LIMBS];
        let w = from_f64(x, &mut limbs)?;
        Some(Self::from_parts(w.negative, limbs[..w.len].to_vec()))
    }

    pub fn to_f64(&self) -> f64 {
        self.as_int().to_f64()
    }

    pub fn add(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        Self::build(add_len(a, b), |out| add(a, b, out))
    }

    pub fn sub(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        Self::build(add_len(a, b), |out| sub(a, b, out))
    }

    pub fn mul(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        if mul_too_big(a, b) {
            return Err(Error::TooBig);
        }
        Self::build(mul_len(a, b), |out| mul(a, b, out))
    }

    pub fn div(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        Self::build(div_len(a, b), |out| div(a, b, out))
    }

    pub fn rem(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        Self::build(rem_len(a, b), |out| rem(a, b, out))
    }

    pub fn pow(&self, e: &Self) -> Result<Self, Error> {
        pow(self.as_int(), e.as_int())
    }

    pub fn neg(&self) -> Self {
        self.as_int().neg().into()
    }

    pub fn and(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        Self::build(bitwise_len(a, b), |out| and(a, b, out))
    }

    pub fn or(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        Self::build(bitwise_len(a, b), |out| or(a, b, out))
    }

    pub fn xor(&self, b: &Self) -> Result<Self, Error> {
        let (a, b) = (self.as_int(), b.as_int());
        Self::build(bitwise_len(a, b), |out| xor(a, b, out))
    }

    pub fn not(&self) -> Result<Self, Error> {
        let a = self.as_int();
        Self::build(not_len(a).max(2), |out| not(a, out))
    }

    fn shift(&self, amount: Shift) -> Result<Self, Error> {
        let a = self.as_int();
        match amount {
            Shift::Left(n) => Self::build(shl_len(a, n)?, |out| shl(a, n, out)),
            Shift::Right(n) => Self::build(shr_len(a, n), |out| Ok(shr(a, n, out))),
        }
    }

    pub fn shl(&self, count: &Self) -> Result<Self, Error> {
        self.shift(shift_amount(count.as_int()))
    }

    pub fn shr(&self, count: &Self) -> Result<Self, Error> {
        let count = count.as_int();
        if count.is_zero() {
            return Ok(self.clone());
        }
        self.shift(shift_amount(count.neg()))
    }

    pub fn as_int_n(&self, bits: u64) -> Self {
        let a = self.as_int();
        let mut limbs = vec![0; as_int_n_len(bits, a)];
        let w = as_int_n(bits, a, &mut limbs);
        limbs.truncate(w.len);
        Self::from_parts(w.negative, limbs)
    }

    pub fn as_uint_n(&self, bits: u64) -> Result<Self, Error> {
        let a = self.as_int();
        Self::build(as_uint_n_len(bits, a)?, |out| as_uint_n(bits, a, out))
    }

    pub fn to_text(&self, radix: u32) -> String {
        let mut out = Vec::new();
        write_text(self.as_int(), radix, &mut out);
        String::from_utf8(out).unwrap_or_default()
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        compare(self.as_int(), other.as_int())
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text(10))
    }
}

impl fmt::Debug for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}n")
    }
}
