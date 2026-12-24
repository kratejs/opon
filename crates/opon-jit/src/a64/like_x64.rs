//! An assembler with the operations of `crate::asm` that the compiler for
//! regular expressions uses, making ARM64 code. So there is one compiler, and
//! what is added to it for x86-64 also works here, or does not compile.
//!
//! **Flags** are set by the operations that set them on x86-64, but for shifts
//! and `neg32`. Conditions for signed numbers and for zero hold after all of
//! them; those for unsigned numbers only after a comparison or subtraction, and
//! after `bt`.
//!
//! **Registers** have x86-64's names. All are ones that a caller has to save,
//! and the first arguments of a function are in the same ones.
//!
//! **Vectors** of 32 bytes are two registers. Numbers 0 to 5 are free for use;
//! from 8 on there is room for 8 constants, which are the same in both halves.

pub use super::asm::Mem;
use super::asm::{self as arm, Logic, Move, Shift, VBits, VLanes, ZR};

pub const RAX: u8 = 8;
pub const RCX: u8 = 3;
pub const RDX: u8 = 2;
pub const RSI: u8 = 1;
pub const RDI: u8 = 0;
pub const R8: u8 = 4;
pub const R9: u8 = 5;
pub const R10: u8 = 6;
pub const R11: u8 = 7;

/// Scratch for one operation; `x17` is the assembler's.
const S: u8 = 9;
const S2: u8 = 10;

/// Condition codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum C {
    B,
    Ae,
    E,
    Ne,
    Be,
    A,
    L,
    Ge,
    Le,
    G,
}
impl C {
    fn arm(self) -> arm::C {
        match self {
            C::B => arm::C::Lo,
            C::Ae => arm::C::Hs,
            C::E => arm::C::Eq,
            C::Ne => arm::C::Ne,
            C::Be => arm::C::Ls,
            C::A => arm::C::Hi,
            C::L => arm::C::Lt,
            C::Ge => arm::C::Ge,
            C::Le => arm::C::Le,
            C::G => arm::C::Gt,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Alu {
    Add,
    Or,
    And,
    Sub,
    Xor,
    Cmp,
}

/// The last operand of [`Asm::vex`].
#[derive(Clone, Copy, Debug)]
pub enum Operand {
    Reg(u8),
    Mem(Mem),
    /// Somewhere in this code, to be patched like a jump.
    Code,
}

/// The first constant.
const CONSTANTS: u8 = 8;
/// Scratch, the lower and upper half of numbers 6 and 7.
const T: [u8; 2] = [6, 7];
const T2: u8 = 22;
/// Has the bits 1, 2, 4 to 128 in its bytes, twice, from `enter` on.
const BITS: u8 = 23;

/// The register for a half of a vector.
fn half(r: u8, upper: usize) -> u8 {
    if r >= CONSTANTS {
        debug_assert!(r < CONSTANTS + 8);
        return 24 + r - CONSTANTS;
    }
    debug_assert!(r <= 5);
    r + 16 * upper as u8
}

#[derive(Default)]
pub struct Asm {
    a: arm::Asm,
}
impl std::ops::Deref for Asm {
    type Target = arm::Asm;
    fn deref(&self) -> &arm::Asm {
        &self.a
    }
}
impl std::ops::DerefMut for Asm {
    fn deref_mut(&mut self) -> &mut arm::Asm {
        &mut self.a
    }
}

impl Asm {
    // ---- functions ----------------------------------------------------------

    /// The start of a function that Rust calls.
    pub fn enter(&mut self) {
        self.a.push_pair(arm::FP, arm::LR);
        self.a.mov_sp(arm::FP, arm::SP);
        self.load_bits();
    }
    /// Returns from it with the number in `rax`.
    pub fn exit(&mut self) {
        self.a.mov32(0, RAX);
        self.a.pop_pair(arm::FP, arm::LR);
        self.a.ret(arm::LR);
    }
    /// The start of a routine that is called with `call`...
    pub fn begin_routine(&mut self) {
        self.a.push_pair(arm::LR, ZR);
    }
    /// ...its end...
    pub fn end_routine(&mut self) {
        self.a.pop_pair(arm::LR, ZR);
        self.a.ret(arm::LR);
    }
    /// ...or what comes in its place to go somewhere else.
    pub fn leave_routine(&mut self) {
        self.a.pop_pair(arm::LR, ZR);
    }
    fn load_bits(&mut self) {
        self.a.imm(S, 0x8040_2010_0804_0201);
        self.a.twice(BITS, S);
    }
    /// The stack pointer has to be a multiple of 16.
    pub fn push(&mut self, r: u8) {
        self.a.push_pair(r, ZR);
    }
    pub fn pop(&mut self, r: u8) {
        self.a.pop_pair(r, ZR);
    }
    /// Calls a Rust function. The result is in `rax`.
    pub fn call_reg(&mut self, r: u8) {
        self.a.call_reg(r);
        self.a.mov(RAX, 0);
        self.load_bits();
    }
    pub fn call(&mut self) -> usize {
        self.a.call()
    }

    // ---- jumps --------------------------------------------------------------

    pub fn jmp(&mut self) -> usize {
        self.a.jump()
    }
    pub fn jcc(&mut self, cc: C) -> usize {
        self.a.jump_if(cc.arm())
    }
    pub fn jmp_reg(&mut self, r: u8) {
        self.a.jump_reg(r);
    }
    /// Stores 32 bits that `patch_offset` fills in.
    pub fn store32_offset(&mut self, m: Mem) -> usize {
        let at = self.a.pos();
        self.a.wide_placeholder(S);
        self.a.store32(m, S);
        at
    }
    pub fn patch_offset(&mut self, at: usize, value: u32) {
        self.a.fill_placeholder(at, value);
    }
    /// Whether all jumps reach their targets.
    pub fn is_good(&self) -> bool {
        !self.a.failed
    }

    // ---- moves --------------------------------------------------------------

    pub fn load_i32(&mut self, dst: u8, m: Mem) {
        self.a.load_as(Move::I32, dst, m);
    }
    /// 0xB7 is the only one that is used: 16 bits, unsigned.
    pub fn load_small(&mut self, op: u8, dst: u8, m: Mem) {
        assert!(op == 0xB7);
        self.a.load_as(Move::U16, dst, m);
    }
    pub fn store_imm(&mut self, m: Mem, value: i32) {
        self.a.imm(S, value as i64 as u64);
        self.a.store(m, S);
    }
    pub fn store32_imm(&mut self, m: Mem, value: i32) {
        self.a.imm(S, value as u32 as u64);
        self.a.store32(m, S);
    }
    pub fn lea32(&mut self, dst: u8, m: Mem) {
        match m.index {
            None => self.a.add_imm(false, dst, m.base, m.disp as i64),
            Some((index, scale)) => {
                let shift = scale.trailing_zeros() as u8;
                self.a.add_shifted(false, dst, m.base, index, shift);
                if m.disp != 0 {
                    self.a.add_imm(false, dst, dst, m.disp as i64);
                }
            }
        }
    }

    // ---- arithmetic ---------------------------------------------------------

    pub fn alu(&mut self, op: Alu, w: bool, dst: u8, src: u8) {
        match op {
            Alu::Add => self.a.adds(w, dst, dst, src),
            Alu::Sub => self.a.subs(w, dst, dst, src),
            Alu::Cmp => self.a.cmp(w, dst, src),
            Alu::And => self.a.logic(Logic::Ands, w, dst, dst, src),
            Alu::Or | Alu::Xor => {
                let op = if matches!(op, Alu::Or) {
                    Logic::Or
                } else {
                    Logic::Xor
                };
                self.a.logic(op, w, dst, dst, src);
                self.a.test(w, dst, dst);
            }
        }
    }
    pub fn alu_imm(&mut self, op: Alu, w: bool, dst: u8, value: i32) {
        let bits = if w {
            value as i64 as u64
        } else {
            value as u32 as u64
        };
        match op {
            Alu::Add => self.a.adds_imm(w, dst, dst, value as i64),
            Alu::Sub => self.a.subs_imm(w, dst, dst, value as i64),
            Alu::Cmp => self.a.cmp_imm(w, dst, value as i64),
            Alu::And => self.a.logic_imm(Logic::Ands, w, dst, dst, bits),
            Alu::Or => {
                self.a.logic_imm(Logic::Or, w, dst, dst, bits);
                self.a.test(w, dst, dst);
            }
            Alu::Xor => {
                self.a.logic_imm(Logic::Xor, w, dst, dst, bits);
                self.a.test(w, dst, dst);
            }
        }
    }
    fn load_scratch(&mut self, w: bool, m: Mem) {
        if w {
            self.a.load(S, m);
        } else {
            self.a.load32(S, m);
        }
    }
    pub fn alu_mem(&mut self, op: Alu, w: bool, dst: u8, m: Mem) {
        self.load_scratch(w, m);
        self.alu(op, w, dst, S);
    }
    pub fn cmp_mem(&mut self, r: u8, m: Mem) {
        self.alu_mem(Alu::Cmp, true, r, m);
    }
    pub fn cmp32_mem(&mut self, r: u8, m: Mem) {
        self.alu_mem(Alu::Cmp, false, r, m);
    }
    pub fn cmp_mem32_imm(&mut self, m: Mem, value: i32) {
        self.a.load32(S, m);
        self.a.cmp_imm(false, S, value as i64);
    }
    pub fn cmp_mem8_imm(&mut self, m: Mem, value: u8) {
        self.a.load8(S, m);
        self.a.cmp_imm(false, S, value as i64);
    }
    pub fn test_mem8_imm(&mut self, m: Mem, value: u8) {
        self.a.load8(S, m);
        self.a.test_imm(false, S, value as u64);
    }
    pub fn dec_mem32(&mut self, m: Mem) {
        self.a.load32(S, m);
        self.a.subs_imm(false, S, S, 1);
        self.a.store32(m, S);
    }
    /// The carry is clear, and `Ae` holds, if bit `r % 64` of `dst` is clear.
    pub fn bt(&mut self, dst: u8, r: u8) {
        self.a.shift(Shift::Lsr, true, S, dst, r);
        self.a.logic_imm(Logic::And, true, S, S, 1);
        // Only without a borrow is a number at least another one.
        self.a.cmp(true, ZR, S);
    }
    /// Shifts by a constant: digit 4 `shl`, 5 `shr`, 7 `sar`.
    pub fn shift32(&mut self, digit: u8, dst: u8, by: u8) {
        let op = match digit {
            4 => Shift::Lsl,
            5 => Shift::Lsr,
            _ => Shift::Asr,
        };
        self.a.shift_imm(op, false, dst, dst, by);
    }
    pub fn shr(&mut self, dst: u8, by: u8) {
        self.a.shift_imm(Shift::Lsr, true, dst, dst, by);
    }
    pub fn neg32(&mut self, dst: u8) {
        self.a.sub(false, dst, ZR, dst);
    }
    pub fn cmov(&mut self, cc: C, dst: u8, src: u8) {
        self.a.csel(true, dst, src, dst, cc.arm());
    }
    /// 32 for 0.
    pub fn tzcnt32(&mut self, dst: u8, src: u8) {
        self.a.reverse_bits(dst, src);
        self.a.leading_zeros(dst, dst);
    }

    /// The place of the highest bit that is set. There has to be one.
    pub fn bsr32(&mut self, dst: u8, src: u8) {
        self.a.leading_zeros(dst, src);
        self.a.logic_imm(Logic::Xor, false, dst, dst, 31);
    }
    pub fn shl(&mut self, dst: u8, by: u8) {
        self.a.shift_imm(Shift::Lsl, true, dst, dst, by);
    }

    // ---- vectors ------------------------------------------------------------

    /// Data between or after the code.
    pub fn byte(&mut self, value: u8) {
        self.a.code.push(value);
    }
    /// What x86-64 needs before it goes on with other code.
    pub fn zero_upper(&mut self) {}

    /// After `packuswb` of 32 bytes: puts the quarters in order.
    pub fn quarters_in_order(&mut self, x: u8) {
        let (low, high) = (half(x, 0), half(x, 1));
        self.a.bits(VBits::Lower, T[0], low, high);
        self.a.bits(VBits::Upper, high, low, high);
        self.a.vmov(low, T[0]);
    }
    /// The words of `src`, each shifted right by 4.
    pub fn words_down_4(&mut self, dst: u8, src: u8, long: bool) {
        for i in 0..=long as usize {
            self.a.words_down_4(half(dst, i), half(src, i));
        }
    }

    /// The instructions with a VEX prefix that are used, by what they do on
    /// x86-64: opcode map, prefix, `W`, 32 bytes, opcode and operands. Returns
    /// what to patch if the last one is in the code.
    #[expect(clippy::too_many_arguments)]
    pub fn vex(
        &mut self,
        map: u8,
        prefix: u8,
        _w: bool,
        long: bool,
        op: u8,
        reg: u8,
        other: u8,
        last: Operand,
    ) -> usize {
        let halves = 0..=long as usize;
        // What has general registers.
        match (map, prefix, op, last) {
            // shrx reg, last, other
            (2, 3, 0xF7, Operand::Reg(src)) => {
                self.a.shift(Shift::Lsr, false, reg, src, other);
                return 0;
            }
            // andn reg, other, last
            (2, 0, 0xF2, Operand::Reg(src)) => {
                self.a.bic(false, reg, src, other);
                return 0;
            }
            // vpmovmskb
            (1, 1, 0xD7, Operand::Reg(x)) => {
                self.mask(reg, x, long);
                return 0;
            }
            _ => {}
        }
        // Moves from and to memory.
        match (map, prefix, op, last) {
            // vmovdqu, vbroadcasti128
            (1, 2, 0x6F, Operand::Mem(m)) => {
                let (base, disp) = self.vector_at(m);
                for i in halves {
                    self.a.load_vector(half(reg, i), base, disp + 16 * i as i32);
                }
                return 0;
            }
            (1, 2, 0x7F, Operand::Mem(m)) => {
                let (base, disp) = self.vector_at(m);
                for i in halves {
                    self.a
                        .store_vector(base, disp + 16 * i as i32, half(reg, i));
                }
                return 0;
            }
            (1, 2, 0x6F, Operand::Code) | (2, 1, 0x5A, Operand::Code) => {
                assert!(!long || op == 0x5A && reg >= CONSTANTS);
                return self.a.vector_pool(half(reg, 0));
            }
            // vmovq
            (1, 2, 0x7E, Operand::Mem(m)) => {
                self.a.load_as(Move::F64, half(reg, 0), m);
                return 0;
            }
            (1, 1, 0xD6, Operand::Mem(m)) => {
                self.a.store_as(Move::F64, m, half(reg, 0));
                return 0;
            }
            _ => {}
        }
        let mut patch = 0;
        for i in halves {
            let (d, a) = (half(reg, i), half(other, i));
            let b = match last {
                Operand::Reg(r) => half(r, i),
                Operand::Code => {
                    assert!(!long);
                    patch = self.a.vector_pool(T[1]);
                    T[1]
                }
                Operand::Mem(_) => unreachable!("only loads have memory operands"),
            };
            let words = |op| (op, true);
            let bytes = |op| (op, false);
            let (op, words) = match (map, prefix, op) {
                (1, 1, 0x74) => bytes(VLanes::Equal),
                (1, 1, 0x75) => words(VLanes::Equal),
                (1, 1, 0xDA) => bytes(VLanes::Min),
                (2, 1, 0x3A) => words(VLanes::Min),
                (1, 1, 0xDE) => bytes(VLanes::Max),
                (2, 1, 0x3E) => words(VLanes::Max),
                (1, 1, 0xF8) => bytes(VLanes::Sub),
                (1, 1, 0xF9) => words(VLanes::Sub),
                // vpackuswb of words that fit a byte.
                (1, 1, 0x67) => bytes(VLanes::Even),
                (1, 1, 0xDB) => {
                    self.a.bits(VBits::And, d, a, b);
                    continue;
                }
                (1, 1, 0xEB) => {
                    self.a.bits(VBits::Or, d, a, b);
                    continue;
                }
                (1, 1, 0xEF) => {
                    self.a.bits(VBits::Xor, d, a, b);
                    continue;
                }
                // vmovdqu between registers
                (1, 2, 0x6F) => {
                    self.a.vmov(d, b);
                    continue;
                }
                // vpshufb takes the low four bits of an index, or gives 0 if the
                // highest is set.
                (2, 1, 0x00) => {
                    self.a.fill(T[0], 0x8F);
                    self.a.bits(VBits::And, T[0], T[0], b);
                    self.a.lookup(d, a, T[0]);
                    continue;
                }
                other => panic!("no such vector instruction here: {other:x?}"),
            };
            self.a.lanes(op, words, d, a, b);
        }
        patch
    }

    /// A base and offset for loads of 16 bytes.
    fn vector_at(&mut self, m: Mem) -> (u8, i32) {
        if m.index.is_none() && m.disp >= 0 && m.disp % 16 == 0 && m.disp < 60_000 {
            return (m.base, m.disp);
        }
        self.a.lea(S2, m);
        (S2, 0)
    }

    /// One bit for each byte of `x`, which are all 0 or 255.
    fn mask(&mut self, dst: u8, x: u8, long: bool) {
        self.a.bits(VBits::And, T[1], half(x, 0), BITS);
        let mut upper = T[1];
        if long {
            self.a.bits(VBits::And, T2, half(x, 1), BITS);
            upper = T2;
        }
        // Eight sums of bits that differ become a byte, in three steps.
        self.a.lanes(VLanes::AddPairs, false, T[1], T[1], upper);
        self.a.lanes(VLanes::AddPairs, false, T[1], T[1], T[1]);
        self.a.lanes(VLanes::AddPairs, false, T[1], T[1], T[1]);
        self.a.first(long, dst, T[1]);
    }
}
