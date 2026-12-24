//! The modes of operation, over pieces of data.
//!
//! Primitives, CBC, CFB, OFB, CTR, GHASH, Poly1305, SIV and GCM-SIV come from
//! the RustCrypto crates. What is put together here is what those crates offer
//! only for lengths fixed at compile time (CCM, OCB, GCM with any IV) or not at
//! all (CFB1, the three kinds of ciphertext stealing, key wrapping with another
//! IV, XTS as in GB/T 17964 besides IEEE 1619).

use cipher::consts::{U8, U16};
use cipher::{
    Block, BlockModeDecrypt, BlockModeEncrypt, BlockSizeUser, InnerIvInit as _, KeyIvInit as _,
    StreamCipher, StreamCipherCoreWrapper, StreamCipherSeek as _,
};
use subtle::ConstantTimeEq as _;

use crate::block::{BlockCipher, decrypt, encrypt, keyed};
use crate::cipher::{CipherInfo, CtsMode, Mode};
use crate::error::{Lib, Ossl, Result};
use crate::ghash::{GcmStart, Ghash, xor};
use crate::mac::Poly1305;
use crate::with_block;

const BAD_DECRYPT: Ossl = Ossl::new(Lib::Provider, 100, "bad decrypt");
const WRONG_FINAL_LENGTH: Ossl = Ossl::new(Lib::Provider, 107, "wrong final block length");
const DUPLICATED_KEYS: Ossl = Ossl::new(Lib::Provider, 149, "xts duplicated keys");

/// The data cannot be processed; or, when decrypting, is not authentic.
#[derive(Debug)]
pub struct Refused;

pub struct Setup<'a> {
    pub info: &'static CipherInfo,
    pub encrypting: bool,
    pub key: &'a [u8],
    pub iv: &'a [u8],
    pub tag_len: usize,
    pub cts: CtsMode,
    pub xts_ieee: bool,
}

pub trait Engine: Send + Sync {
    fn set_padding(&mut self, _on: bool) {}
    fn aad(&mut self, _data: &[u8], _plaintext_len: Option<usize>) {}
    /// Appends to `out` what `data` leads to. The modes that authenticate
    /// before they decrypt look at `tag`.
    fn update(&mut self, data: &[u8], tag: Option<&[u8]>, out: &mut Vec<u8>)
    -> Result<(), Refused>;
    /// Ends the message. An AEAD whose tag is still to be compared, or was made
    /// by encrypting, leaves it in `tag`.
    fn finish(self: Box<Self>, tag: &mut Option<Vec<u8>>) -> Result<Vec<u8>>;
}

/// A cipher with blocks of 16 bytes.
trait Wide: BlockCipher + BlockSizeUser<BlockSize = U16> {}
impl<C: BlockCipher + BlockSizeUser<BlockSize = U16>> Wide for C {}

/// The key stream of a block cipher mode, from an IV of the right length.
macro_rules! stream {
    ($core:ty, $cipher:expr, $iv:expr) => {{
        let iv: &[u8] = $iv;
        let iv = iv.try_into().expect("the length of the IV was checked");
        StreamCipherCoreWrapper::from_core(<$core>::inner_iv_init($cipher, iv))
    }};
}

pub fn start(s: &Setup<'_>) -> Result<Box<dyn Engine>> {
    match s.info.mode {
        Mode::ChaCha => return Ok(Box::new(ChaCha::new(s))),
        Mode::ChaChaPoly => return Ok(Box::new(ChaChaPoly::new(s))),
        Mode::GcmSiv => return Ok(Box::new(Buffered::new(s, gcm_siv))),
        Mode::Siv => return Ok(Box::new(Siv::new(s))),
        _ => {}
    }
    let alg = s.info.block.expect("every other mode has a block cipher");
    with_block!(alg, C => {
        Ok(match s.info.mode {
            Mode::Gcm => Box::new(Gcm::<C>::new(s)),
            Mode::Ccm => Box::new(Ccm::<C>::new(s)),
            Mode::Ocb => Box::new(Ocb::<C>::new(s)),
            Mode::Ctr => {
                Box::new(Stream(stream!(ctr::CtrCore<C, ctr::flavors::Ctr128BE>, keyed(s.key), s.iv)))
            }
            Mode::Ofb => Box::new(Stream(stream!(ofb::OfbCore<C>, keyed(s.key), s.iv))),
            Mode::Xts => {
                if bool::from(s.key[..s.key.len() / 2].ct_eq(&s.key[s.key.len() / 2..])) {
                    return Err(DUPLICATED_KEYS.into());
                }
                Box::new(Buffered::new(s, xts::<C>))
            }
            Mode::CbcCts => Box::new(Buffered::new(s, cts::<C>)),
            Mode::Wrap | Mode::WrapPad => Box::new(Buffered::new(s, wrap::<C>)),
            _ => any_block::<C>(s),
        })
    }, D => {
        Ok(match s.info.mode {
            Mode::Des3Wrap => Box::new(Buffered::new(s, des3_wrap::<D>)),
            Mode::Ofb => Box::new(Stream(stream!(ofb::OfbCore<D>, keyed(s.key), s.iv))),
            _ => any_block::<D>(s),
        })
    })
}

/// The modes that work with blocks of any size.
fn any_block<C: BlockCipher>(s: &Setup<'_>) -> Box<dyn Engine> {
    let cipher = keyed::<C>(s.key);
    let iv = || s.iv.try_into().expect("the length of the IV was checked");
    match (s.info.mode, s.encrypting) {
        (Mode::Ecb, true) => Box::new(Encryptor::new(EcbMode(cipher))),
        (Mode::Ecb, false) => Box::new(Decryptor::new(EcbMode(cipher))),
        (Mode::Cbc, true) => Box::new(Encryptor::new(Cbc(cbc::Encryptor::<C>::inner_iv_init(
            cipher,
            iv(),
        )))),
        (Mode::Cbc, false) => Box::new(Decryptor::new(Cbc(cbc::Decryptor::<C>::inner_iv_init(
            cipher,
            iv(),
        )))),
        (mode, encrypting) => Box::new(Cfb {
            cipher,
            register: s.iv.to_vec(),
            pad: Vec::new(),
            mode,
            encrypting,
        }),
    }
}

// ---------------------------------------------------------------------------
// ECB and CBC, with padding
// ---------------------------------------------------------------------------

/// Whole blocks in place, in one direction.
trait Blocks: Send + Sync {
    const SIZE: usize;
    fn encrypt(&mut self, data: &mut [u8]);
    fn decrypt(&mut self, data: &mut [u8]);
}

struct EcbMode<C>(C);

impl<C: BlockCipher> Blocks for EcbMode<C> {
    const SIZE: usize = size_of::<Block<C>>();
    fn encrypt(&mut self, data: &mut [u8]) {
        self.0
            .encrypt_blocks(Block::<C>::slice_as_chunks_mut(data).0);
    }
    fn decrypt(&mut self, data: &mut [u8]) {
        self.0
            .decrypt_blocks(Block::<C>::slice_as_chunks_mut(data).0);
    }
}

struct Cbc<M>(M);

impl<C: BlockCipher> Blocks for Cbc<cbc::Encryptor<C>> {
    const SIZE: usize = size_of::<Block<C>>();
    fn encrypt(&mut self, data: &mut [u8]) {
        self.0
            .encrypt_blocks(Block::<C>::slice_as_chunks_mut(data).0);
    }
    fn decrypt(&mut self, _: &mut [u8]) {}
}

impl<C: BlockCipher> Blocks for Cbc<cbc::Decryptor<C>> {
    const SIZE: usize = size_of::<Block<C>>();
    fn encrypt(&mut self, _: &mut [u8]) {}
    fn decrypt(&mut self, data: &mut [u8]) {
        self.0
            .decrypt_blocks(Block::<C>::slice_as_chunks_mut(data).0);
    }
}

struct Encryptor<M> {
    mode: M,
    held: Vec<u8>,
    padding: bool,
}

impl<M> Encryptor<M> {
    fn new(mode: M) -> Self {
        Encryptor {
            mode,
            held: Vec::new(),
            padding: true,
        }
    }
}

impl<M: Blocks> Engine for Encryptor<M> {
    fn set_padding(&mut self, on: bool) {
        self.padding = on;
    }

    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        let total = self.held.len() + data.len();
        let whole = total - total % M::SIZE;
        if whole == 0 {
            self.held.extend_from_slice(data);
            return Ok(());
        }
        let take = whole - self.held.len();
        out.reserve_exact(whole);
        out.append(&mut self.held);
        out.extend_from_slice(&data[..take]);
        self.held.extend_from_slice(&data[take..]);
        self.mode.encrypt(out);
        Ok(())
    }

    fn finish(mut self: Box<Self>, _: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        if !self.padding {
            return if self.held.is_empty() {
                Ok(self.held)
            } else {
                Err(WRONG_FINAL_LENGTH.into())
            };
        }
        let pad = M::SIZE - self.held.len();
        self.held.resize(M::SIZE, pad as u8);
        self.mode.encrypt(&mut self.held);
        Ok(self.held)
    }
}

struct Decryptor<M> {
    mode: M,
    /// Ciphertext: a part of a block, or a whole one that may be the last.
    held: Vec<u8>,
    padding: bool,
}

impl<M> Decryptor<M> {
    fn new(mode: M) -> Self {
        Decryptor {
            mode,
            held: Vec::new(),
            padding: true,
        }
    }
}

impl<M: Blocks> Engine for Decryptor<M> {
    fn set_padding(&mut self, on: bool) {
        self.padding = on;
    }

    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        let total = self.held.len() + data.len();
        let mut whole = total - total % M::SIZE;
        if self.padding && whole == total && whole != 0 {
            // It may be the padded one.
            whole -= M::SIZE;
        }
        if whole == 0 {
            self.held.extend_from_slice(data);
            return Ok(());
        }
        out.reserve_exact(total);
        out.append(&mut self.held);
        out.extend_from_slice(data);
        self.held.extend_from_slice(&out[whole..]);
        out.truncate(whole);
        self.mode.decrypt(out);
        Ok(())
    }

    fn finish(mut self: Box<Self>, _: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        if !self.padding {
            return if self.held.is_empty() {
                Ok(self.held)
            } else {
                Err(WRONG_FINAL_LENGTH.into())
            };
        }
        if self.held.len() != M::SIZE {
            return Err(WRONG_FINAL_LENGTH.into());
        }
        self.mode.decrypt(&mut self.held);
        // All of the block is looked at, whatever is found.
        let n = self.held[M::SIZE - 1];
        let mut bad = u8::from(n == 0) | u8::from(usize::from(n) > M::SIZE);
        for (i, &byte) in self.held.iter().rev().enumerate() {
            let inside = u8::from(i < usize::from(n)).wrapping_neg();
            bad |= inside & (byte ^ n);
        }
        if bad != 0 {
            return Err(BAD_DECRYPT.into());
        }
        self.held.truncate(M::SIZE - usize::from(n));
        Ok(self.held)
    }
}

// ---------------------------------------------------------------------------
// Stream ciphers and those used as such
// ---------------------------------------------------------------------------

struct Stream<S>(S);

impl<S: StreamCipher + Send + Sync> Engine for Stream<S> {
    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        out.extend_from_slice(data);
        self.0.try_apply_keystream(out).map_err(|_| Refused)
    }
    fn finish(self: Box<Self>, _: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

/// CFB with segments of a block, a byte or a bit.
struct Cfb<C> {
    cipher: C,
    register: Vec<u8>,
    /// CFB with whole blocks: the rest of the encrypted register.
    pad: Vec<u8>,
    mode: Mode,
    encrypting: bool,
}

impl<C: BlockCipher> Cfb<C> {
    fn keystream(&self) -> Vec<u8> {
        let mut block = self.register.clone();
        encrypt(&self.cipher, &mut block);
        block
    }

    fn shift(&mut self, byte: u8) {
        self.register.rotate_left(1);
        *self.register.last_mut().expect("not empty") = byte;
    }

    fn whole(&mut self, data: &mut [u8]) {
        let size = self.register.len();
        let mut rest = data;
        // Whole blocks on a block boundary, which decryption does in parallel.
        if self.pad.is_empty() && rest.len() >= size {
            let whole = rest.len() - rest.len() % size;
            let (blocks, tail) = rest.split_at_mut(whole);
            let last = blocks[whole - size..].to_vec();
            let iv = self.register.as_slice().try_into().expect("a block");
            let chunks = Block::<C>::slice_as_chunks_mut(blocks).0;
            if self.encrypting {
                cfb_mode::Encryptor::<C>::inner_iv_init(self.cipher.clone(), iv)
                    .encrypt_blocks(chunks);
                self.register.copy_from_slice(&blocks[whole - size..]);
            } else {
                cfb_mode::Decryptor::<C>::inner_iv_init(self.cipher.clone(), iv)
                    .decrypt_blocks(chunks);
                self.register = last;
            }
            rest = tail;
        }
        for byte in rest {
            if self.pad.is_empty() {
                self.pad = self.keystream();
                self.pad.reverse();
            }
            let given = *byte;
            *byte ^= self.pad.pop().unwrap_or_default();
            let at = size - self.pad.len() - 1;
            self.register[at] = if self.encrypting { *byte } else { given };
        }
    }

    fn bits(&mut self, data: &mut [u8]) {
        for byte in data {
            let mut result = 0;
            for i in (0..8).rev() {
                let given = *byte >> i & 1;
                let made = given ^ self.keystream()[0] >> 7;
                result |= made << i;
                let mut carry = if self.encrypting { made } else { given };
                for b in self.register.iter_mut().rev() {
                    (*b, carry) = (*b << 1 | carry, *b >> 7);
                }
            }
            *byte = result;
        }
    }
}

impl<C: BlockCipher> Engine for Cfb<C> {
    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        out.extend_from_slice(data);
        match self.mode {
            Mode::Cfb8 => {
                for byte in out {
                    let given = *byte;
                    *byte ^= self.keystream()[0];
                    self.shift(if self.encrypting { *byte } else { given });
                }
            }
            Mode::Cfb1 => self.bits(out),
            _ => self.whole(out),
        }
        Ok(())
    }
    fn finish(self: Box<Self>, _: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

/// OpenSSL's `chacha20`, whose 16-byte IV starts with a 64-bit counter.
struct ChaCha(chacha20::ChaCha20Legacy);

impl ChaCha {
    fn new(s: &Setup<'_>) -> Self {
        let (counter, nonce) = s.iv.split_at(8);
        let key = s.key.try_into().expect("the key length was checked");
        let mut core = chacha20::ChaCha20LegacyCore::new(key, nonce.try_into().expect("8 bytes"));
        let counter = u64::from_le_bytes(counter.try_into().expect("8 bytes"));
        cipher::StreamCipherSeekCore::set_block_pos(&mut core, counter);
        ChaCha(StreamCipherCoreWrapper::from_core(core))
    }
}

impl Engine for ChaCha {
    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        out.extend_from_slice(data);
        self.0.try_apply_keystream(out).map_err(|_| Refused)
    }
    fn finish(self: Box<Self>, _: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

// ---------------------------------------------------------------------------
// AEADs that stream
// ---------------------------------------------------------------------------

/// How much is encrypted before it is authenticated: enough for the wide code
/// paths, little enough to stay in the first-level cache.
const STRIDE: usize = 4096;

struct Gcm<C: Wide> {
    stream: ctr::Ctr32BE<C>,
    hash: Ghash,
    mask: [u8; 16],
    encrypting: bool,
    aad_len: u64,
    text_len: u64,
}

impl<C: Wide> Gcm<C> {
    fn new(s: &Setup<'_>) -> Self {
        let start = GcmStart::<C>::new(s.key, s.iv);
        let mut counter = start.counter;
        let next = u32::from_be_bytes([counter[12], counter[13], counter[14], counter[15]]);
        counter[12..].copy_from_slice(&next.wrapping_add(1).to_be_bytes());
        Gcm {
            stream: stream!(ctr::CtrCore<C, ctr::flavors::Ctr32BE>, start.cipher, &counter),
            hash: start.hash,
            mask: start.mask,
            encrypting: s.encrypting,
            aad_len: 0,
            text_len: 0,
        }
    }
}

impl<C: Wide> Engine for Gcm<C> {
    fn aad(&mut self, data: &[u8], _: Option<usize>) {
        self.hash.update(data);
        self.aad_len += data.len() as u64;
    }

    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        if data.is_empty() {
            return Ok(());
        }
        if self.text_len == 0 {
            self.hash.pad();
        }
        self.text_len += data.len() as u64;
        // 2^39 - 256 bits: the counter must not come round.
        if self.text_len > (1 << 36) - 32 {
            return Err(Refused);
        }
        out.extend_from_slice(data);
        for piece in out.chunks_mut(STRIDE) {
            if !self.encrypting {
                self.hash.update(piece);
            }
            self.stream
                .try_apply_keystream(piece)
                .map_err(|_| Refused)?;
            if self.encrypting {
                self.hash.update(piece);
            }
        }
        Ok(())
    }

    fn finish(self: Box<Self>, tag: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        let mut t = self.hash.finish(self.aad_len, self.text_len);
        xor(&mut t, &self.mask);
        *tag = Some(t.to_vec());
        Ok(Vec::new())
    }
}

struct ChaChaPoly {
    stream: chacha20::ChaCha20,
    mac: Poly1305,
    encrypting: bool,
    aad_len: u64,
    text_len: u64,
}

impl ChaChaPoly {
    fn new(s: &Setup<'_>) -> Self {
        let mut stream = chacha20::ChaCha20::new_from_slices(s.key, s.iv).expect("lengths checked");
        let mut key = [0; 32];
        stream.apply_keystream(&mut key);
        stream.seek(64u32);
        ChaChaPoly {
            stream,
            mac: Poly1305::new(&key),
            encrypting: s.encrypting,
            aad_len: 0,
            text_len: 0,
        }
    }
}

impl Engine for ChaChaPoly {
    fn aad(&mut self, data: &[u8], _: Option<usize>) {
        self.mac.update(data);
        self.aad_len += data.len() as u64;
    }

    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        if data.is_empty() {
            return Ok(());
        }
        if self.text_len == 0 {
            self.mac.pad();
        }
        self.text_len += data.len() as u64;
        out.extend_from_slice(data);
        for piece in out.chunks_mut(STRIDE) {
            if !self.encrypting {
                self.mac.update(piece);
            }
            self.stream
                .try_apply_keystream(piece)
                .map_err(|_| Refused)?;
            if self.encrypting {
                self.mac.update(piece);
            }
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>, tag: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        self.mac.pad();
        self.mac.update(&self.aad_len.to_le_bytes());
        self.mac.update(&self.text_len.to_le_bytes());
        *tag = Some(self.mac.finish().to_vec());
        Ok(Vec::new())
    }
}

/// OCB3, RFC 7253.
struct Ocb<C> {
    cipher: C,
    encrypting: bool,
    l_star: [u8; 16],
    l_dollar: [u8; 16],
    /// `L_i`, as far as needed so far.
    l: Vec<[u8; 16]>,
    offset: [u8; 16],
    checksum: [u8; 16],
    blocks: u64,
    held: Vec<u8>,
    aad_held: Vec<u8>,
    aad_offset: [u8; 16],
    aad_sum: [u8; 16],
    aad_blocks: u64,
}

fn double(block: [u8; 16]) -> [u8; 16] {
    dbl::Dbl::dbl(cipher::array::Array::<u8, U16>::from(block)).into()
}

impl<C: Wide> Ocb<C> {
    fn new(s: &Setup<'_>) -> Self {
        let cipher = keyed::<C>(s.key);
        let mut l_star = [0; 16];
        encrypt(&cipher, &mut l_star);
        let l_dollar = double(l_star);
        // The nonce, right-aligned behind a one bit, with the tag length on top.
        let mut nonce = [0u8; 16];
        nonce[0] = ((s.tag_len * 8 % 128) as u8) << 1;
        nonce[15 - s.iv.len()] |= 1;
        nonce[16 - s.iv.len()..].copy_from_slice(s.iv);
        let bottom = usize::from(nonce[15] & 0x3f);
        nonce[15] &= 0xc0;
        encrypt(&cipher, &mut nonce);
        let mut stretch = [0u8; 24];
        stretch[..16].copy_from_slice(&nonce);
        for i in 0..8 {
            stretch[16 + i] = nonce[i] ^ nonce[i + 1];
        }
        let mut offset = [0; 16];
        for (i, byte) in offset.iter_mut().enumerate() {
            let pair = u16::from_be_bytes([stretch[i + bottom / 8], stretch[i + bottom / 8 + 1]]);
            *byte = (pair << (bottom % 8) >> 8) as u8;
        }
        Ocb {
            cipher,
            encrypting: s.encrypting,
            l_star,
            l_dollar,
            l: vec![double(l_dollar)],
            offset,
            checksum: [0; 16],
            blocks: 0,
            held: Vec::new(),
            aad_held: Vec::new(),
            aad_offset: [0; 16],
            aad_sum: [0; 16],
            aad_blocks: 0,
        }
    }

    fn l(&mut self, block: u64) -> [u8; 16] {
        let i = block.trailing_zeros() as usize;
        while self.l.len() <= i {
            self.l.push(double(self.l[self.l.len() - 1]));
        }
        self.l[i]
    }

    fn aad_block(&mut self, mut block: [u8; 16]) {
        self.aad_blocks += 1;
        let l = self.l(self.aad_blocks);
        xor(&mut self.aad_offset, &l);
        xor(&mut block, &self.aad_offset);
        encrypt(&self.cipher, &mut block);
        xor(&mut self.aad_sum, &block);
    }

    /// Whole blocks, eight at a time for the ciphers that gain by it.
    fn text(&mut self, data: &mut [u8]) {
        for group in data.chunks_mut(128) {
            let mut offsets = [[0u8; 16]; 8];
            for (block, offset) in group.as_chunks_mut::<16>().0.iter_mut().zip(&mut offsets) {
                self.blocks += 1;
                let l = self.l(self.blocks);
                xor(&mut self.offset, &l);
                *offset = self.offset;
                if self.encrypting {
                    xor(&mut self.checksum, block);
                }
                xor(block, offset);
            }
            let blocks = Block::<C>::slice_as_chunks_mut(group).0;
            if self.encrypting {
                self.cipher.encrypt_blocks(blocks);
            } else {
                self.cipher.decrypt_blocks(blocks);
            }
            for (block, offset) in group.as_chunks_mut::<16>().0.iter_mut().zip(&offsets) {
                xor(block, offset);
                if !self.encrypting {
                    xor(&mut self.checksum, block);
                }
            }
        }
    }
}

impl<C: Wide> Engine for Ocb<C> {
    fn aad(&mut self, data: &[u8], _: Option<usize>) {
        self.aad_held.extend_from_slice(data);
        let held = std::mem::take(&mut self.aad_held);
        let (blocks, rest) = held.as_chunks::<16>();
        for block in blocks {
            self.aad_block(*block);
        }
        self.aad_held = rest.to_vec();
    }

    fn update(&mut self, data: &[u8], _: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), Refused> {
        out.reserve_exact(self.held.len() + data.len());
        out.append(&mut self.held);
        out.extend_from_slice(data);
        let whole = out.len() - out.len() % 16;
        self.held.extend_from_slice(&out[whole..]);
        out.truncate(whole);
        self.text(out);
        Ok(())
    }

    fn finish(mut self: Box<Self>, tag: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        let mut last = std::mem::take(&mut self.held);
        if !last.is_empty() {
            xor(&mut self.offset, &self.l_star);
            let mut pad = self.offset;
            encrypt(&self.cipher, &mut pad);
            if self.encrypting {
                xor(&mut self.checksum, &last);
            }
            let n = last.len();
            xor(&mut last, &pad);
            if !self.encrypting {
                xor(&mut self.checksum, &last);
            }
            self.checksum[n] ^= 0x80;
        }
        if !self.aad_held.is_empty() {
            let mut block = [0; 16];
            block[..self.aad_held.len()].copy_from_slice(&self.aad_held);
            block[self.aad_held.len()] = 0x80;
            xor(&mut self.aad_offset, &self.l_star);
            xor(&mut block, &self.aad_offset);
            encrypt(&self.cipher, &mut block);
            xor(&mut self.aad_sum, &block);
        }
        let mut t = self.checksum;
        xor(&mut t, &self.offset);
        xor(&mut t, &self.l_dollar);
        encrypt(&self.cipher, &mut t);
        xor(&mut t, &self.aad_sum);
        *tag = Some(t.to_vec());
        Ok(last)
    }
}

// ---------------------------------------------------------------------------
// AEADs that need the message at once
// ---------------------------------------------------------------------------

/// CCM, NIST SP 800-38C.
struct Ccm<C> {
    cipher: C,
    encrypting: bool,
    iv: Vec<u8>,
    tag_len: usize,
    aad: Vec<u8>,
    expected: Option<usize>,
    tag: Option<Vec<u8>>,
}

impl<C: Wide> Ccm<C> {
    fn new(s: &Setup<'_>) -> Self {
        Ccm {
            cipher: keyed(s.key),
            encrypting: s.encrypting,
            iv: s.iv.to_vec(),
            tag_len: s.tag_len,
            aad: Vec::new(),
            expected: None,
            tag: None,
        }
    }

    fn mac(&self, text: &[u8]) -> [u8; 16] {
        let q = 15 - self.iv.len();
        let mut x = [0u8; 16];
        x[0] =
            u8::from(!self.aad.is_empty()) << 6 | (((self.tag_len - 2) / 2) << 3 | (q - 1)) as u8;
        x[1..=self.iv.len()].copy_from_slice(&self.iv);
        x[16 - q..].copy_from_slice(&(text.len() as u64).to_be_bytes()[8 - q..]);
        encrypt(&self.cipher, &mut x);
        if !self.aad.is_empty() {
            let mut head = Vec::with_capacity(self.aad.len() + 10);
            match u16::try_from(self.aad.len()) {
                Ok(n) if n < 0xff00 => head.extend(n.to_be_bytes()),
                _ => {
                    head.extend([0xff, 0xfe]);
                    head.extend((self.aad.len() as u32).to_be_bytes());
                }
            }
            head.extend_from_slice(&self.aad);
            self.absorb(&mut x, &head);
        }
        self.absorb(&mut x, text);
        x
    }

    fn absorb(&self, x: &mut [u8; 16], data: &[u8]) {
        for block in data.chunks(16) {
            xor(x, block);
            encrypt(&self.cipher, x);
        }
    }

    /// Applies the key stream to the text; returns the mask of the tag.
    fn apply(&self, text: &mut [u8]) -> [u8; 16] {
        let mut counter = [0u8; 16];
        counter[0] = (14 - self.iv.len()) as u8;
        counter[1..=self.iv.len()].copy_from_slice(&self.iv);
        let mut stream =
            stream!(ctr::CtrCore<C, ctr::flavors::Ctr128BE>, self.cipher.clone(), &counter);
        let mut mask = [0; 16];
        stream.apply_keystream(&mut mask);
        stream.apply_keystream(text);
        mask
    }
}

impl<C: Wide> Engine for Ccm<C> {
    fn aad(&mut self, data: &[u8], plaintext_len: Option<usize>) {
        self.aad.extend_from_slice(data);
        self.expected = plaintext_len;
    }

    fn update(
        &mut self,
        data: &[u8],
        tag: Option<&[u8]>,
        out: &mut Vec<u8>,
    ) -> Result<(), Refused> {
        if self.expected.is_some_and(|n| n != data.len()) {
            return Err(Refused);
        }
        out.extend_from_slice(data);
        if self.encrypting {
            let mut mac = self.mac(data);
            xor(&mut mac, &self.apply(out));
            self.tag = Some(mac.to_vec());
            return Ok(());
        }
        let tag = tag.ok_or(Refused)?;
        let mask = self.apply(out);
        let mut mac = self.mac(out);
        xor(&mut mac, &mask);
        if bool::from(mac[..self.tag_len].ct_eq(tag)) {
            Ok(())
        } else {
            out.fill(0);
            Err(Refused)
        }
    }

    fn finish(mut self: Box<Self>, tag: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        if self.tag.is_none() && self.encrypting {
            // No data came: the message is empty.
            let mut none = Vec::new();
            let _ = Engine::update(&mut *self, &[], None, &mut none);
        }
        *tag = self.tag;
        Ok(Vec::new())
    }
}

/// AES-SIV, RFC 5297, where every piece of associated data is one of its own.
struct Siv {
    bits: usize,
    key: Vec<u8>,
    encrypting: bool,
    headers: Vec<Vec<u8>>,
    tag: Option<Vec<u8>>,
}

impl Siv {
    fn new(s: &Setup<'_>) -> Self {
        Siv {
            bits: s.key.len() * 4,
            key: s.key.to_vec(),
            encrypting: s.encrypting,
            headers: Vec::new(),
            tag: None,
        }
    }

    fn run<C>(&self, text: &mut [u8], tag: Option<&[u8]>) -> Result<Vec<u8>, Refused>
    where
        aes_siv::siv::CmacSiv<C>: aes_siv::KeyInit,
        C: Wide,
    {
        use aes_siv::KeyInit as _;
        let mut siv = aes_siv::siv::CmacSiv::<C>::new_from_slice(&self.key).map_err(|_| Refused)?;
        match tag {
            None => siv
                .encrypt_inout_detached(&self.headers, text.into())
                .map(|t| t.to_vec())
                .map_err(|_| Refused),
            Some(tag) => {
                let tag = tag.try_into().map_err(|_| Refused)?;
                siv.decrypt_inout_detached(&self.headers, text.into(), tag)
                    .map_err(|_| Refused)?;
                Ok(tag.to_vec())
            }
        }
    }
}

impl Drop for Siv {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.key);
    }
}

impl Engine for Siv {
    fn aad(&mut self, data: &[u8], _: Option<usize>) {
        self.headers.push(data.to_vec());
    }

    fn update(
        &mut self,
        data: &[u8],
        tag: Option<&[u8]>,
        out: &mut Vec<u8>,
    ) -> Result<(), Refused> {
        out.extend_from_slice(data);
        let tag = if self.encrypting {
            None
        } else {
            Some(tag.ok_or(Refused)?)
        };
        self.tag = Some(match self.bits {
            128 => self.run::<aes::Aes128>(out, tag)?,
            192 => self.run::<aes::Aes192>(out, tag)?,
            _ => self.run::<aes::Aes256>(out, tag)?,
        });
        Ok(())
    }

    fn finish(mut self: Box<Self>, tag: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        if self.encrypting {
            *tag = self.tag.take();
        }
        Ok(Vec::new())
    }
}

/// A transformation of the whole message at once.
type Transform = fn(&Whole<'_>, &mut Vec<u8>) -> Result<Option<Vec<u8>>, Refused>;

struct Whole<'a> {
    info: &'static CipherInfo,
    encrypting: bool,
    key: &'a [u8],
    iv: &'a [u8],
    aad: &'a [u8],
    tag: Option<&'a [u8]>,
    cts: CtsMode,
    xts_ieee: bool,
}

struct Buffered {
    info: &'static CipherInfo,
    encrypting: bool,
    key: Vec<u8>,
    iv: Vec<u8>,
    aad: Vec<u8>,
    cts: CtsMode,
    xts_ieee: bool,
    transform: Transform,
    tag: Option<Vec<u8>>,
}

impl Buffered {
    fn new(s: &Setup<'_>, transform: Transform) -> Self {
        Buffered {
            info: s.info,
            encrypting: s.encrypting,
            key: s.key.to_vec(),
            iv: s.iv.to_vec(),
            aad: Vec::new(),
            cts: s.cts,
            xts_ieee: s.xts_ieee,
            transform,
            tag: None,
        }
    }
}

impl Drop for Buffered {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.key);
    }
}

impl Engine for Buffered {
    fn aad(&mut self, data: &[u8], _: Option<usize>) {
        self.aad.extend_from_slice(data);
    }

    fn update(
        &mut self,
        data: &[u8],
        tag: Option<&[u8]>,
        out: &mut Vec<u8>,
    ) -> Result<(), Refused> {
        out.extend_from_slice(data);
        let whole = Whole {
            info: self.info,
            encrypting: self.encrypting,
            key: &self.key,
            iv: &self.iv,
            aad: &self.aad,
            tag,
            cts: self.cts,
            xts_ieee: self.xts_ieee,
        };
        self.tag = (self.transform)(&whole, out)?;
        Ok(())
    }

    fn finish(mut self: Box<Self>, tag: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        *tag = self.tag.take();
        Ok(Vec::new())
    }
}

#[expect(clippy::ptr_arg, reason = "all of the kind have one type")]
fn gcm_siv(w: &Whole<'_>, data: &mut Vec<u8>) -> Result<Option<Vec<u8>>, Refused> {
    use aead::{AeadInOut, KeyInit};
    fn run<A: AeadInOut + KeyInit>(
        w: &Whole<'_>,
        data: &mut [u8],
    ) -> Result<Option<Vec<u8>>, Refused> {
        let aead = A::new_from_slice(w.key).map_err(|_| Refused)?;
        let nonce = w.iv.try_into().map_err(|_| Refused)?;
        if w.encrypting {
            let tag = aead
                .encrypt_inout_detached(nonce, w.aad, data.into())
                .map_err(|_| Refused)?;
            return Ok(Some(tag.to_vec()));
        }
        let tag = w.tag.ok_or(Refused)?.try_into().map_err(|_| Refused)?;
        aead.decrypt_inout_detached(nonce, w.aad, data.into(), tag)
            .map_err(|_| Refused)?;
        Ok(None)
    }
    match w.key.len() {
        16 => run::<aes_gcm_siv::Aes128GcmSiv>(w, data),
        _ => run::<aes_gcm_siv::Aes256GcmSiv>(w, data),
    }
}

// ---------------------------------------------------------------------------
// XTS, ciphertext stealing and key wrapping
// ---------------------------------------------------------------------------

#[expect(clippy::ptr_arg, reason = "all of the kind have one type")]
fn xts<C: Wide>(w: &Whole<'_>, data: &mut Vec<u8>) -> Result<Option<Vec<u8>>, Refused> {
    if data.len() < 16 {
        return Err(Refused);
    }
    let (k1, k2) = w.key.split_at(w.key.len() / 2);
    let (text, tweak) = (keyed::<C>(k1), keyed::<C>(k2));
    // IEEE 1619 and GB/T 17964 differ in the order of the bits when the tweak is
    // multiplied for the next block.
    let gb = w.info.block == Some(crate::block::BlockAlg::Sm4) && !w.xts_ieee;
    let next = |t: [u8; 16]| {
        if gb {
            let n = u128::from_be_bytes(t);
            (n >> 1 ^ (n & 1).wrapping_neg() & 0xe1 << 120).to_be_bytes()
        } else {
            let n = u128::from_le_bytes(t);
            (n << 1 ^ (n >> 127).wrapping_neg() & 0x87).to_le_bytes()
        }
    };
    let mut t: [u8; 16] = w.iv.try_into().map_err(|_| Refused)?;
    encrypt(&tweak, &mut t);
    let tail = data.len() % 16;
    let plain = data.len() / 16 - usize::from(tail != 0);
    let (whole, rest) = data.split_at_mut(plain * 16);
    // Several blocks at a time, for the ciphers that gain by it.
    for group in whole.chunks_mut(128) {
        let mut tweaks = [0u8; 128];
        for slot in tweaks[..group.len()].as_chunks_mut::<16>().0 {
            slot.copy_from_slice(&t);
            t = next(t);
        }
        xor(group, &tweaks);
        let blocks = Block::<C>::slice_as_chunks_mut(group).0;
        if w.encrypting {
            text.encrypt_blocks(blocks)
        } else {
            text.decrypt_blocks(blocks)
        }
        xor(group, &tweaks);
    }
    if tail != 0 {
        let apply = |block: &mut [u8], t: &[u8; 16]| {
            xor(block, t);
            if w.encrypting {
                encrypt(&text, block)
            } else {
                decrypt(&text, block)
            }
            xor(block, t);
        };
        let (first, second) = if w.encrypting {
            (t, next(t))
        } else {
            (next(t), t)
        };
        let (block, part) = rest.split_at_mut(16);
        apply(block, &first);
        part.swap_with_slice(&mut block[..tail]);
        apply(block, &second);
    }
    Ok(None)
}

/// CBC with ciphertext stealing, SP 800-38A addendum.
fn cts<C: Wide>(w: &Whole<'_>, data: &mut Vec<u8>) -> Result<Option<Vec<u8>>, Refused> {
    let len = data.len();
    if len < 16 {
        return Err(Refused);
    }
    let tail = len % 16;
    // Whether the last two blocks stand in reverse order.
    let swapped = match w.cts {
        _ if len == 16 => false,
        CtsMode::Cs1 => false,
        CtsMode::Cs2 => tail != 0,
        CtsMode::Cs3 => true,
    };
    let last = if tail == 0 { 16 } else { tail };
    let iv = w.iv.try_into().map_err(|_| Refused)?;
    if w.encrypting {
        data.resize(len.next_multiple_of(16), 0);
        cbc::Encryptor::<C>::inner_iv_init(keyed(w.key), iv)
            .encrypt_blocks(Block::<C>::slice_as_chunks_mut(data).0);
        if len > 16 {
            // The next to last block is cut; the last one stays whole.
            let n = data.len();
            let end: [u8; 16] = data[n - 16..].try_into().map_err(|_| Refused)?;
            data.truncate(n - 32 + last);
            data.extend_from_slice(&end);
            if swapped {
                data[n - 32..].rotate_left(last);
            }
        }
        return Ok(None);
    }
    if len == 16 {
        cbc::Decryptor::<C>::inner_iv_init(keyed(w.key), iv)
            .decrypt_blocks(Block::<C>::slice_as_chunks_mut(data).0);
        return Ok(None);
    }
    let start = len - 16 - last;
    if swapped {
        data[start..].rotate_left(16);
    }
    // Now: ..., the cut block, the whole one. Decrypting the whole one gives
    // what was cut from the other.
    let cipher = keyed::<C>(w.key);
    let whole: [u8; 16] = data[len - 16..].try_into().map_err(|_| Refused)?;
    let mut end = whole;
    decrypt(&cipher, &mut end);
    data.truncate(start + last);
    data.extend_from_slice(&end[last..]);
    data.extend_from_slice(&whole);
    cbc::Decryptor::<C>::inner_iv_init(cipher, iv)
        .decrypt_blocks(Block::<C>::slice_as_chunks_mut(data).0);
    data.truncate(len);
    Ok(None)
}

/// AES key wrapping, RFC 3394 and, with padding, RFC 5649.
fn wrap<C: Wide>(w: &Whole<'_>, data: &mut Vec<u8>) -> Result<Option<Vec<u8>>, Refused> {
    let len = data.len();
    if len == 0 {
        return Ok(None);
    }
    let cipher = keyed::<C>(w.key);
    let pad = w.info.mode == Mode::WrapPad;
    let forward = |block: &mut [u8]| {
        if w.info.inverse {
            decrypt(&cipher, block)
        } else {
            encrypt(&cipher, block)
        }
    };
    let backward = |block: &mut [u8]| {
        if w.info.inverse {
            encrypt(&cipher, block)
        } else {
            decrypt(&cipher, block)
        }
    };
    if w.encrypting {
        let mut a = [0u8; 8];
        if pad {
            a[..4].copy_from_slice(w.iv);
            a[4..].copy_from_slice(&u32::try_from(len).map_err(|_| Refused)?.to_be_bytes());
            data.resize(len.next_multiple_of(8), 0);
        } else {
            a.copy_from_slice(w.iv);
            if len < 16 || !len.is_multiple_of(8) {
                return Err(Refused);
            }
        }
        let n = data.len() / 8;
        data.splice(..0, a);
        if n == 1 {
            forward(data);
            return Ok(None);
        }
        let mut block = [0u8; 16];
        block[..8].copy_from_slice(&a);
        for t in 1..=6 * n as u64 {
            let at = 8 * ((t as usize - 1) % n + 1);
            block[8..].copy_from_slice(&data[at..at + 8]);
            forward(&mut block);
            xor(&mut block[..8], &t.to_be_bytes());
            data[at..at + 8].copy_from_slice(&block[8..]);
        }
        data[..8].copy_from_slice(&block[..8]);
        return Ok(None);
    }
    if len < if pad { 16 } else { 24 } || !len.is_multiple_of(8) {
        return Err(Refused);
    }
    let n = len / 8 - 1;
    let mut block = [0u8; 16];
    if n == 1 {
        backward(data);
        block[..8].copy_from_slice(&data[..8]);
    } else {
        block[..8].copy_from_slice(&data[..8]);
        for t in (1..=6 * n as u64).rev() {
            let at = 8 * ((t as usize - 1) % n + 1);
            xor(&mut block[..8], &t.to_be_bytes());
            block[8..].copy_from_slice(&data[at..at + 8]);
            backward(&mut block);
            data[at..at + 8].copy_from_slice(&block[8..]);
        }
    }
    data.drain(..8);
    let ok = if pad {
        let size = u32::from_be_bytes([block[4], block[5], block[6], block[7]]) as usize;
        let fits = size <= data.len() && size + 8 > data.len();
        let zeros = fits && bool::from(data[size..].ct_eq(&[0; 8][..data.len() - size]));
        if zeros {
            data.truncate(size);
        }
        bool::from(block[..4].ct_eq(w.iv)) && zeros
    } else {
        bool::from(block[..8].ct_eq(w.iv))
    };
    if ok {
        Ok(None)
    } else {
        data.fill(0);
        Err(Refused)
    }
}

/// Triple DES key wrapping, RFC 3217.
fn des3_wrap<C: BlockCipher + BlockSizeUser<BlockSize = U8>>(
    w: &Whole<'_>,
    data: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>, Refused> {
    use digest::Digest as _;
    const IV: [u8; 8] = [0x4a, 0xdd, 0xa2, 0x2c, 0x79, 0xe8, 0x21, 0x05];
    let len = data.len();
    if len == 0 {
        return Ok(None);
    }
    if !len.is_multiple_of(8) {
        return Err(Refused);
    }
    let cbc = |iv: &[u8; 8], data: &mut [u8]| {
        let blocks = Block::<C>::slice_as_chunks_mut(data).0;
        if w.encrypting {
            cbc::Encryptor::<C>::inner_iv_init(keyed(w.key), iv.into()).encrypt_blocks(blocks);
        } else {
            cbc::Decryptor::<C>::inner_iv_init(keyed(w.key), iv.into()).decrypt_blocks(blocks);
        }
    };
    if w.encrypting {
        let sum = sha1::Sha1::digest(&data[..]);
        data.extend_from_slice(&sum[..8]);
        let mut iv = [0; 8];
        getrandom::fill(&mut iv).map_err(|_| Refused)?;
        cbc(&iv, data);
        data.splice(..0, iv);
        data.reverse();
        cbc(&IV, data);
        return Ok(None);
    }
    if len < 24 {
        return Err(Refused);
    }
    cbc(&IV, data);
    data.reverse();
    let iv: [u8; 8] = data[..8].try_into().map_err(|_| Refused)?;
    data.drain(..8);
    cbc(&iv, data);
    let sum = data.split_off(data.len() - 8);
    if bool::from(sha1::Sha1::digest(&data[..])[..8].ct_eq(&sum)) {
        Ok(None)
    } else {
        data.fill(0);
        Err(Refused)
    }
}
