//! The block ciphers, chosen at run time.

use cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockAlg {
    Aes128,
    Aes192,
    Aes256,
    Aria128,
    Aria192,
    Aria256,
    Camellia128,
    Camellia192,
    Camellia256,
    Sm4,
    /// Triple DES with two keys.
    Des2,
    /// Triple DES with three keys.
    Des3,
}

/// Everything the modes ask of a cipher.
pub trait BlockCipher:
    BlockCipherEncrypt + BlockCipherDecrypt + KeyInit + Clone + Send + Sync + 'static
{
}
impl<C> BlockCipher for C where
    C: BlockCipherEncrypt + BlockCipherDecrypt + KeyInit + Clone + Send + Sync + 'static
{
}

/// Runs `$body` with `$C` standing for a cipher of 16-byte blocks, or `$des`
/// with `$D` for one of 8-byte blocks.
#[macro_export]
#[doc(hidden)]
macro_rules! with_block {
    ($alg:expr, $C:ident => $body:expr, $D:ident => $des:expr) => {{
        use $crate::block::BlockAlg as B;
        macro_rules! go {
            ($t:ty) => {{
                type $C = $t;
                $body
            }};
        }
        macro_rules! des {
            ($t:ty) => {{
                type $D = $t;
                $des
            }};
        }
        match $alg {
            B::Aes128 => go!(aes::Aes128),
            B::Aes192 => go!(aes::Aes192),
            B::Aes256 => go!(aes::Aes256),
            B::Aria128 => go!(aria::Aria128),
            B::Aria192 => go!(aria::Aria192),
            B::Aria256 => go!(aria::Aria256),
            B::Camellia128 => go!(camellia::Camellia128),
            B::Camellia192 => go!(camellia::Camellia192),
            B::Camellia256 => go!(camellia::Camellia256),
            B::Sm4 => go!(sm4::Sm4),
            B::Des2 => des!(des::TdesEde2),
            B::Des3 => des!(des::TdesEde3),
        }
    }};
}

impl BlockAlg {
    pub fn key_len(self) -> usize {
        match self {
            Self::Aes128 | Self::Aria128 | Self::Camellia128 | Self::Sm4 | Self::Des2 => 16,
            Self::Aes192 | Self::Aria192 | Self::Camellia192 | Self::Des3 => 24,
            Self::Aes256 | Self::Aria256 | Self::Camellia256 => 32,
        }
    }

    pub fn block_len(self) -> usize {
        if matches!(self, Self::Des2 | Self::Des3) {
            8
        } else {
            16
        }
    }
}

/// `C` keyed with `key`, which has the right length.
pub fn keyed<C: BlockCipher>(key: &[u8]) -> C {
    C::new_from_slice(key).expect("the key length was checked")
}

/// Encrypts one block in place.
pub fn encrypt<C: BlockCipher>(cipher: &C, block: &mut [u8]) {
    let block: &mut Block<C> = block.try_into().expect("one block");
    cipher.encrypt_block(block);
}

/// Decrypts one block in place.
pub fn decrypt<C: BlockCipher>(cipher: &C, block: &mut [u8]) {
    let block: &mut Block<C> = block.try_into().expect("one block");
    cipher.decrypt_block(block);
}
