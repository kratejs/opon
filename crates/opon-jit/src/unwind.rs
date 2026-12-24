//! How Windows gets from machine code to the Rust function that called it:
//! `UNWIND_INFO` for x86-64.
//!
//! One description does for all code. `rbp` stays the same from `Stubs::enter`
//! until it returns, whichever functions run and however much is on the
//! stack, so any place in the code counts as the body of one large function
//! that has only the prologue of `enter`. (In that prologue itself, and nowhere
//! else, this is wrong. Nothing there can fail.)

use crate::baseline::{SAVED, SPILL};

/// Of the code of functions: `Stubs::enter`.
pub static INFO: [u8; size(SAVED.len(), SPILL)] = describe(&SAVED, SPILL);
/// Of the code of regular expressions: `Asm::enter`.
pub static REGEXP: [u8; size(1, 0)] = describe(&[crate::asm::RBP], 0);

const fn codes(saved: usize, allocated: i32) -> usize {
    saved + 1 + if allocated > 0 { 2 } else { 0 }
}
const fn size(saved: usize, allocated: i32) -> usize {
    (4 + 2 * codes(saved, allocated)).next_multiple_of(4)
}

/// For a prologue that pushes registers, takes `allocated` bytes and copies
/// `rsp` to `rbp`.
const fn describe<const LEN: usize>(saved: &[u8], allocated: i32) -> [u8; LEN] {
    const SET_FRAME_REGISTER: u8 = 3;
    const ALLOCATE: u8 = 1;
    const PUSH: u8 = 0;
    let mut info = [0; LEN];
    // Version 1, a prologue of no bytes: it is always done.
    info[0] = 1;
    info[2] = codes(saved.len(), allocated) as u8;
    info[3] = crate::asm::RBP;
    // Backwards. The first byte of each would be its place in the prologue.
    info[5] = SET_FRAME_REGISTER;
    let mut at = 6;
    if allocated > 0 {
        info[at + 1] = ALLOCATE;
        let words = (allocated as u16 / 8).to_le_bytes();
        (info[at + 2], info[at + 3]) = (words[0], words[1]);
        at += 4;
    }
    let mut i = saved.len();
    while i > 0 {
        i -= 1;
        info[at + 1] = PUSH | saved[i] << 4;
        at += 2;
    }
    info
}
