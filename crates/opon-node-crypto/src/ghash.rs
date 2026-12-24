//! GHASH over data that comes in pieces, and the parts of GCM built on it.

use cipher::consts::U16;
use cipher::{Block, BlockSizeUser};
use ghash::GHash;
use ghash::universal_hash::UniversalHash as _;

use crate::block::{BlockAlg, BlockCipher, encrypt, keyed};
use crate::with_block;

#[derive(Clone)]
pub struct Ghash {
    state: GHash,
    held: [u8; 16],
    count: usize,
}

impl Ghash {
    pub fn new(key: &[u8; 16]) -> Self {
        Ghash {
            state: GHash::new(key.into()),
            held: [0; 16],
            count: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        if self.count != 0 {
            let n = data.len().min(16 - self.count);
            self.held[self.count..self.count + n].copy_from_slice(&data[..n]);
            self.count += n;
            data = &data[n..];
            if self.count < 16 {
                return;
            }
            self.state.update(&[self.held.into()]);
            self.count = 0;
        }
        let (blocks, rest) = ghash::Block::slice_as_chunks(data);
        self.state.update(blocks);
        self.held[..rest.len()].copy_from_slice(rest);
        self.count = rest.len();
    }

    /// Fills up the current block with zeros.
    pub fn pad(&mut self) {
        if self.count != 0 {
            self.held[self.count..].fill(0);
            self.state.update(&[self.held.into()]);
            self.count = 0;
        }
    }

    /// Adds the block with two lengths, given in bytes, and ends.
    pub fn finish(mut self, a: u64, b: u64) -> [u8; 16] {
        self.pad();
        let mut lengths = [0; 16];
        lengths[..8].copy_from_slice(&(a * 8).to_be_bytes());
        lengths[8..].copy_from_slice(&(b * 8).to_be_bytes());
        self.state.update(&[lengths.into()]);
        self.state.finalize().into()
    }
}

/// What GCM derives from key and IV.
pub struct GcmStart<C> {
    pub cipher: C,
    pub hash: Ghash,
    /// The first counter block, J0.
    pub counter: [u8; 16],
    /// The encryption of J0, which masks the tag.
    pub mask: [u8; 16],
}

impl<C: BlockCipher + BlockSizeUser<BlockSize = U16>> GcmStart<C> {
    pub fn new(key: &[u8], iv: &[u8]) -> Self {
        let cipher = keyed::<C>(key);
        let mut h = Block::<C>::default();
        cipher.encrypt_block(&mut h);
        let hash = Ghash::new(&h.into());
        let counter = if iv.len() == 12 {
            let mut c = [0; 16];
            c[..12].copy_from_slice(iv);
            c[15] = 1;
            c
        } else {
            let mut hash = hash.clone();
            hash.update(iv);
            hash.finish(0, iv.len() as u64)
        };
        let mut mask = counter;
        encrypt(&cipher, &mut mask);
        GcmStart {
            cipher,
            hash,
            counter,
            mask,
        }
    }
}

pub fn xor(a: &mut [u8], b: &[u8]) {
    for (a, b) in a.iter_mut().zip(b) {
        *a ^= b;
    }
}

/// GMAC: the tag of GCM over associated data alone.
#[derive(Clone)]
pub struct Gmac {
    hash: Ghash,
    mask: [u8; 16],
    length: u64,
}

impl Gmac {
    /// `alg` must have blocks of 16 bytes.
    pub fn new(alg: BlockAlg, key: &[u8], iv: &[u8]) -> Self {
        with_block!(alg, C => {
            let start = GcmStart::<C>::new(key, iv);
            Gmac { hash: start.hash, mask: start.mask, length: 0 }
        }, D => {
            let _ = keyed::<D>;
            unreachable!("GCM needs blocks of 16 bytes")
        })
    }

    pub fn update(&mut self, data: &[u8]) {
        self.hash.update(data);
        self.length += data.len() as u64;
    }

    pub fn finish(self) -> [u8; 16] {
        let mut tag = self.hash.finish(self.length, 0);
        xor(&mut tag, &self.mask);
        tag
    }
}
