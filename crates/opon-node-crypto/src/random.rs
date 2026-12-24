//! Random numbers, always from the operating system.

use crypto_bigint::BoxedUint;
use rand_core::{TryCryptoRng, TryRng};

use crate::error::{CryptoError, Result};

/// The system's generator, as the RustCrypto crates want it.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRng;

impl TryRng for SystemRng {
    type Error = getrandom::Error;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        getrandom::u32()
    }
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        getrandom::u64()
    }
    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), Self::Error> {
        getrandom::fill(out)
    }
}

impl TryCryptoRng for SystemRng {}

pub fn fill(out: &mut [u8]) -> Result<()> {
    getrandom::fill(out).map_err(|_| CryptoError::failed("Unable to get random bytes"))
}

pub fn bytes(length: usize) -> Result<Vec<u8>> {
    let mut out = vec![0; length];
    fill(&mut out)?;
    Ok(out)
}

/// A number below `limit`, which is not zero, each as likely as the others.
pub fn below(limit: &BoxedUint) -> Result<BoxedUint> {
    let bits = limit.bit_width_vartime();
    let mut buffer = vec![0; bits.div_ceil(8) as usize];
    loop {
        fill(&mut buffer)?;
        if !bits.is_multiple_of(8) {
            buffer[0] &= 0xff >> (8 - bits % 8);
        }
        let n = BoxedUint::from_be_slice_truncated(&buffer, limit.bits_precision());
        if n < *limit {
            return Ok(n);
        }
    }
}
