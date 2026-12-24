//! The Keccak constructions whose parameters are known only at run time. The
//! permutation is that of the `keccak` crate.

use keccak::Keccak;
use zeroize::Zeroize as _;

#[derive(Clone)]
pub struct Sponge {
    state: [u64; 25],
    keccak: Keccak,
    /// In bytes, a multiple of 8.
    rate: usize,
    /// 12 rounds instead of 24, as TurboSHAKE has.
    short: bool,
    pad: u8,
    at: usize,
    squeezing: bool,
}

impl Sponge {
    /// `security` is 128 or 256; `pad` holds the domain bits and the first bit
    /// of the padding.
    pub fn new(security: usize, pad: u8, short: bool) -> Self {
        Sponge {
            state: [0; 25],
            keccak: Keccak::new(),
            rate: 200 - security / 4,
            short,
            pad,
            at: 0,
            squeezing: false,
        }
    }

    fn permute(&mut self) {
        let state = &mut self.state;
        if self.short {
            self.keccak.with_p1600::<12>(|p| p(state));
        } else {
            self.keccak.with_f1600(|p| p(state));
        }
        self.at = 0;
    }

    fn xor(&mut self, at: usize, byte: u8) {
        self.state[at / 8] ^= u64::from(byte) << (at % 8 * 8);
    }

    pub fn absorb(&mut self, mut data: &[u8]) {
        debug_assert!(!self.squeezing);
        while !data.is_empty() {
            if self.at == 0 && data.len() >= self.rate {
                let (block, rest) = data.split_at(self.rate);
                for (lane, bytes) in self.state.iter_mut().zip(block.as_chunks::<8>().0) {
                    *lane ^= u64::from_le_bytes(*bytes);
                }
                data = rest;
                self.permute();
                continue;
            }
            self.xor(self.at, data[0]);
            data = &data[1..];
            self.at += 1;
            if self.at == self.rate {
                self.permute();
            }
        }
    }

    pub fn squeeze(&mut self, out: &mut [u8]) {
        if !self.squeezing {
            self.xor(self.at, self.pad);
            self.xor(self.rate - 1, 0x80);
            self.permute();
            self.squeezing = true;
        }
        for byte in out {
            if self.at == self.rate {
                self.permute();
            }
            *byte = (self.state[self.at / 8] >> (self.at % 8 * 8)) as u8;
            self.at += 1;
        }
    }
}

impl Drop for Sponge {
    fn drop(&mut self) {
        self.state.zeroize();
    }
}

/// `left_encode` of SP 800-185.
fn left_encode(n: u64) -> Vec<u8> {
    let bytes = n.to_be_bytes();
    let skip = bytes.iter().take(7).take_while(|&&b| b == 0).count();
    let mut out = vec![(8 - skip) as u8];
    out.extend_from_slice(&bytes[skip..]);
    out
}

fn right_encode(n: u64) -> Vec<u8> {
    let mut out = left_encode(n);
    out.rotate_left(1);
    out
}

/// Absorbs `bytepad(encode_string(a) || encode_string(b) ..., rate)`.
fn absorb_padded(sponge: &mut Sponge, strings: &[&[u8]]) {
    let mut block = left_encode(sponge.rate as u64);
    for s in strings {
        block.extend(left_encode(s.len() as u64 * 8));
        block.extend_from_slice(s);
    }
    block.resize(block.len().next_multiple_of(sponge.rate), 0);
    sponge.absorb(&block);
    block.zeroize();
}

/// cSHAKE. Without both strings it is SHAKE.
pub fn cshake(security: usize, function: &[u8], customization: &[u8]) -> Sponge {
    if function.is_empty() && customization.is_empty() {
        return Sponge::new(security, 0x1f, false);
    }
    let mut sponge = Sponge::new(security, 0x04, false);
    absorb_padded(&mut sponge, &[function, customization]);
    sponge
}

/// KMAC of a given output length, which goes into the result.
#[derive(Clone)]
pub struct Kmac {
    sponge: Sponge,
}

impl Kmac {
    pub fn new(security: usize, key: &[u8], customization: &[u8]) -> Self {
        let mut sponge = cshake(security, b"KMAC", customization);
        absorb_padded(&mut sponge, &[key]);
        Kmac { sponge }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.sponge.absorb(data);
    }

    pub fn finish(&mut self, bits: usize) -> Vec<u8> {
        self.sponge.absorb(&right_encode(bits as u64));
        let mut out = vec![0; bits.div_ceil(8)];
        self.sponge.squeeze(&mut out);
        out
    }
}

/// TurboSHAKE with any domain byte from 1 to 0x7f.
pub fn turbo_shake(security: usize, domain: u8, data: &[u8], length: usize) -> Vec<u8> {
    let mut sponge = Sponge::new(security, domain, true);
    sponge.absorb(data);
    let mut out = vec![0; length];
    sponge.squeeze(&mut out);
    out
}
