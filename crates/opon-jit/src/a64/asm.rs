//! A small ARM64 encoder.
//!
//! Operations take any immediate and any offset: what does not fit an
//! instruction goes through [`TMP`], which belongs to the assembler. Nothing
//! else touches a register that was not named, and only operations that say so
//! change the flags.
//!
//! Branches reach a limited distance (`tbz` 32 KB, other conditional ones and
//! `adr` 1 MB). Code is made for a [`Reach`]; if [`Asm::patch`] finds a jump that
//! is too long, `failed` is set and the caller makes the code again for the next
//! one.

/// Scratch for the assembler itself, between two instructions of one operation.
pub const TMP: u8 = 17;
/// The zero register or, as a base and in `add_imm`, the stack pointer.
pub const ZR: u8 = 31;
pub const SP: u8 = 31;
pub const FP: u8 = 29;
pub const LR: u8 = 30;

/// Condition codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum C {
    Eq = 0,
    Ne = 1,
    /// Unsigned at least.
    Hs = 2,
    Lo = 3,
    /// Negative; after `fcmp`, less and not unordered.
    Mi = 4,
    Pl = 5,
    /// Overflow; after `fcmp`, unordered.
    Vs = 6,
    Vc = 7,
    Hi = 8,
    Ls = 9,
    Ge = 10,
    Lt = 11,
    Gt = 12,
    Le = 13,
}
impl C {
    pub fn negate(self) -> C {
        use C::*;
        match self {
            Eq => Ne,
            Ne => Eq,
            Hs => Lo,
            Lo => Hs,
            Mi => Pl,
            Pl => Mi,
            Vs => Vc,
            Vc => Vs,
            Hi => Ls,
            Ls => Hi,
            Ge => Lt,
            Lt => Ge,
            Gt => Le,
            Le => Gt,
        }
    }
}

/// When to jump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum If {
    Cc(C),
    /// The register, all of it if the flag is set, is zero...
    Zero(bool, u8),
    NonZero(bool, u8),
    /// The bit of the register is clear...
    Clear(u8, u8),
    Set(u8, u8),
}
impl If {
    pub fn negate(self) -> If {
        match self {
            If::Cc(c) => If::Cc(c.negate()),
            If::Zero(w, r) => If::NonZero(w, r),
            If::NonZero(w, r) => If::Zero(w, r),
            If::Clear(r, bit) => If::Set(r, bit),
            If::Set(r, bit) => If::Clear(r, bit),
        }
    }
}
impl From<C> for If {
    fn from(c: C) -> If {
        If::Cc(c)
    }
}

/// A memory operand `[base + index * scale + disp]`.
#[derive(Clone, Copy, Debug)]
pub struct Mem {
    pub base: u8,
    pub index: Option<(u8, u8)>,
    pub disp: i32,
}
impl Mem {
    pub fn at(base: u8, disp: i32) -> Mem {
        Mem {
            base,
            index: None,
            disp,
        }
    }
    pub fn idx(base: u8, index: u8, scale: u8, disp: i32) -> Mem {
        Mem {
            base,
            index: Some((index, scale)),
            disp,
        }
    }
}

/// What a load or store moves: `size` and `opc` of the instruction, and whether
/// it is a float register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    B8,
    B4,
    U8,
    I8,
    U16,
    I16,
    /// 4 bytes, sign-extended to 8.
    I32,
    F64,
    F32,
}
impl Move {
    /// Bits 30..32, whether it is a float register, and `opc` of the load.
    fn code(self) -> (u32, u32, u32) {
        match self {
            Move::B8 => (3, 0, 1),
            Move::B4 => (2, 0, 1),
            Move::U8 => (0, 0, 1),
            Move::I8 => (0, 0, 3),
            Move::U16 => (1, 0, 1),
            Move::I16 => (1, 0, 3),
            Move::I32 => (2, 0, 2),
            Move::F64 => (3, 1, 1),
            Move::F32 => (2, 1, 1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Logic {
    And = 0,
    Or = 1,
    Xor = 2,
    /// `and` that sets the flags: N and Z of the result, C and V clear.
    Ands = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Lsl = 0,
    Lsr = 1,
    Asr = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum F2 {
    Mul = 0,
    Div = 1,
    Add = 2,
    Sub = 3,
    /// NaN if one is; -0 is above 0.
    Max = 4,
    Min = 5,
}

/// `fmov`, `fabs`, ... between float registers: the opcode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum F1 {
    Mov = 0,
    Abs = 1,
    Neg = 2,
    Sqrt = 3,
    /// To a float.
    ToF32 = 4,
    Ceil = 9,
    Floor = 8 + 2,
    Trunc = 8 + 3,
}

/// Operations on the lanes of vectors: the instruction for bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum VLanes {
    /// All ones where equal.
    Equal = 0x6E20_8C00,
    /// Of unsigned numbers.
    Min = 0x6E20_6C00,
    Max = 0x6E20_6400,
    Sub = 0x6E20_8400,
    /// Sums of neighbours, those of the first operand first.
    AddPairs = 0x4E20_BC00,
    /// The even lanes of both.
    Even = 0x4E00_1800,
}
/// Operations on whole vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum VBits {
    And = 0x4E20_1C00,
    Or = 0x4EA0_1C00,
    Xor = 0x6E20_1C00,
    /// The lower halves of both.
    Lower = 0x4EC0_3800,
    Upper = 0x4EC0_7800,
}

/// How far jumps are taken to go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    /// 32 KB.
    #[default]
    Near,
    /// 1 MB.
    Middle,
    /// 16 MB.
    Far,
}
impl Reach {
    pub fn next(self) -> Option<Reach> {
        match self {
            Reach::Near => Some(Reach::Middle),
            Reach::Middle => Some(Reach::Far),
            Reach::Far => None,
        }
    }
}

#[derive(Default)]
pub struct Asm {
    pub code: Vec<u8>,
    pub reach: Reach,
    /// A jump was too long for `reach`: the code is of no use.
    pub failed: bool,
    /// The last position that was asked for: something may jump there.
    label: std::cell::Cell<usize>,
}

/// `N:immr:imms` of a logical immediate, if the value is one: a run of ones,
/// rotated, repeated over elements of 2 to 64 bits.
fn bitmask(wide: bool, value: u64) -> Option<u32> {
    let value = if wide {
        value
    } else {
        (value & 0xFFFF_FFFF) | value << 32
    };
    if value == 0 || value == u64::MAX {
        return None;
    }
    let mut size = 64;
    while size > 2 {
        let half = size / 2;
        let mask = (1u64 << half) - 1;
        if value & mask != value >> half & mask {
            break;
        }
        size = half;
    }
    let mask = u64::MAX >> (64 - size);
    let element = value & mask;
    // Rotated so that the run of ones starts at bit 0.
    let ones = element.count_ones();
    let run = (1u64 << ones) - 1;
    let rotate = |by: u32| {
        if by == 0 {
            run
        } else {
            (run >> by | run << (size - by)) & mask
        }
    };
    let immr = (0..size).find(|&by| rotate(by) == element)?;
    let imms = !(size * 2 - 1) & 0x3F | (ones - 1);
    let n = (size == 64) as u32;
    Some(n << 12 | immr << 6 | imms)
}

impl Asm {
    pub fn new(reach: Reach) -> Asm {
        Asm {
            reach,
            ..Asm::default()
        }
    }
    /// Where the next instruction goes.
    pub fn pos(&self) -> usize {
        self.label.set(self.code.len());
        self.code.len()
    }
    fn w(&mut self, word: u32) {
        self.code.extend_from_slice(&word.to_le_bytes());
    }
    fn word_at(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.code[at..at + 4].try_into().expect("four bytes"))
    }

    // ---- moves --------------------------------------------------------------

    pub fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.logic(Logic::Or, true, dst, ZR, src);
        }
    }
    /// The low half, zero-extended.
    pub fn mov32(&mut self, dst: u8, src: u8) {
        self.logic(Logic::Or, false, dst, ZR, src);
    }
    /// `mov sp, src` or `mov dst, sp`.
    pub fn mov_sp(&mut self, dst: u8, src: u8) {
        self.w(0x9100_0000 | (src as u32) << 5 | dst as u32);
    }
    pub fn imm(&mut self, dst: u8, value: u64) {
        let d = dst as u32;
        let part = |i: u32| (value >> (16 * i) & 0xFFFF) as u32;
        let zeros = (0..4).filter(|&i| part(i) == 0).count();
        let ones = (0..4).filter(|&i| part(i) == 0xFFFF).count();
        if zeros < 3
            && ones < 3
            && let Some(bits) = bitmask(true, value)
        {
            return self.w(0xB200_0000 | bits << 10 | 31 << 5 | d); // orr
        }
        if value <= u32::MAX as u64 && zeros < 3 && (part(0) == 0xFFFF || part(1) == 0xFFFF) {
            // movn of the low half, which clears the upper one.
            let (i, other) = if part(1) == 0xFFFF {
                (0, part(0))
            } else {
                (1, part(1))
            };
            return self.w(0x1280_0000 | i << 21 | (other ^ 0xFFFF) << 5 | d);
        }
        // movz or movn, then movk for what is not yet right.
        let (rest, first) = if ones > zeros {
            (0xFFFF, 0x9280_0000)
        } else {
            (0, 0xD280_0000u32)
        };
        let mut started = false;
        for i in (0..4).filter(|&i| part(i) != rest) {
            if started {
                self.w(0xF280_0000 | i << 21 | part(i) << 5 | d);
            } else {
                self.w(first | i << 21 | (part(i) ^ rest) << 5 | d);
                started = true;
            }
        }
        if !started {
            self.w(first | d);
        }
    }

    /// Computes `[base + index * scale]` into `TMP`, unless there is no index.
    fn plain(&mut self, m: Mem) -> (u8, i32) {
        match m.index {
            None => (m.base, m.disp),
            Some((index, scale)) => {
                self.add_shifted(true, TMP, m.base, index, scale.trailing_zeros() as u8);
                (TMP, m.disp)
            }
        }
    }
    fn access(&mut self, size: u32, float: u32, opc: u32, r: u8, m: Mem) {
        let head = size << 30 | 0b111 << 27 | float << 26 | opc << 22 | r as u32;
        if let Some((index, scale)) = m.index
            && m.disp == 0
            && (scale == 1 || scale.trailing_zeros() == size)
        {
            let shifted = (scale != 1 && size != 0) as u32;
            let register = 1 << 21 | (index as u32) << 16 | 0b011 << 13 | shifted << 12 | 2 << 10;
            return self.w(head | register | (m.base as u32) << 5);
        }
        let (base, disp) = self.plain(m);
        self.at_offset(size, head, base, disp);
    }
    fn at_offset(&mut self, size: u32, head: u32, base: u8, disp: i32) {
        let unit = 1 << size;
        if disp >= 0 && disp % unit == 0 && disp / unit < 4096 {
            if size == 3 && self.joins(head, base, disp) {
                return;
            }
            let offset = ((disp / unit) as u32) << 10;
            return self.w(head | 1 << 24 | offset | (base as u32) << 5);
        }
        if (-256..256).contains(&disp) {
            return self.w(head | (disp as u32 & 0x1FF) << 12 | (base as u32) << 5);
        }
        // The upper part of the offset first, so that the rest fits.
        let low = disp & 0xFFF;
        let high = disp - low;
        if low % unit == 0 && high.unsigned_abs() < 1 << 24 {
            self.add_imm(true, TMP, base, high as i64);
            return self.at_offset(size, head, TMP, low);
        }
        self.add_imm(true, TMP, base, disp as i64);
        self.at_offset(size, head, TMP, 0);
    }
    /// Makes one instruction of this load or store of 8 bytes and the one before,
    /// if that is of the word next to it and nothing jumps to between them.
    fn joins(&mut self, head: u32, base: u8, disp: i32) -> bool {
        let Some(at) = self.code.len().checked_sub(4) else {
            return false;
        };
        if self.label.get() == self.code.len() {
            return false;
        }
        let before = self.word_at(at);
        let r = |word: u32| (word & 31) as u8;
        // The same in all but the register and the offset.
        if before & 0xFFC0_03E0 != head & 0xFFC0_0000 | 1 << 24 | (base as u32) << 5 {
            return false;
        }
        let other = (before >> 10 & 0xFFF) as i32 * 8;
        let (first, second, low) = match disp - other {
            8 => (r(before), r(head), other),
            -8 => (r(head), r(before), disp),
            _ => return false,
        };
        let (float, load) = (head >> 26 & 1 != 0, head >> 22 & 1 != 0);
        // The first load must not change what the second one reads or writes.
        if low >= 512 || load && (first == second || !float && r(before) == base) {
            return false;
        }
        self.code.truncate(at);
        let head = (float as u32) << 26 | (load as u32) << 22;
        self.pair(
            0xA900_0000 & !((float as u32) << 31) | (float as u32) << 30 | head,
            first,
            second,
            base,
            low,
        );
        true
    }
    pub fn load_as(&mut self, what: Move, dst: u8, m: Mem) {
        let (size, float, opc) = what.code();
        self.access(size, float, opc, dst, m);
    }
    pub fn store_as(&mut self, what: Move, m: Mem, src: u8) {
        let (size, float, _) = what.code();
        self.access(size, float, 0, src, m);
    }
    pub fn load(&mut self, dst: u8, m: Mem) {
        self.load_as(Move::B8, dst, m);
    }
    pub fn load32(&mut self, dst: u8, m: Mem) {
        self.load_as(Move::B4, dst, m);
    }
    pub fn load8(&mut self, dst: u8, m: Mem) {
        self.load_as(Move::U8, dst, m);
    }
    pub fn store(&mut self, m: Mem, src: u8) {
        self.store_as(Move::B8, m, src);
    }
    pub fn store32(&mut self, m: Mem, src: u8) {
        self.store_as(Move::B4, m, src);
    }
    pub fn store8(&mut self, m: Mem, src: u8) {
        self.store_as(Move::U8, m, src);
    }
    /// The address `m`.
    pub fn lea(&mut self, dst: u8, m: Mem) {
        match m.index {
            None => self.add_imm(true, dst, m.base, m.disp as i64),
            Some((index, scale)) => {
                let shift = scale.trailing_zeros() as u8;
                self.add_shifted(true, dst, m.base, index, shift);
                if m.disp != 0 {
                    self.add_imm(true, dst, dst, m.disp as i64);
                }
            }
        }
    }
    fn pair(&mut self, head: u32, a: u8, b: u8, base: u8, disp: i32) {
        assert!(
            disp % 8 == 0 && (-512..512).contains(&disp),
            "a pair at {disp}"
        );
        let offset = ((disp / 8) as u32 & 0x7F) << 15;
        self.w(head | offset | (b as u32) << 10 | (base as u32) << 5 | a as u32);
    }
    /// Two words at `[base + disp]`, which has to be within 512 bytes.
    pub fn load_pair(&mut self, a: u8, b: u8, base: u8, disp: i32) {
        self.pair(0xA940_0000, a, b, base, disp);
    }
    pub fn store_pair(&mut self, base: u8, disp: i32, a: u8, b: u8) {
        self.pair(0xA900_0000, a, b, base, disp);
    }
    pub fn load_pair_float(&mut self, a: u8, b: u8, base: u8, disp: i32) {
        self.pair(0x6D40_0000, a, b, base, disp);
    }
    pub fn store_pair_float(&mut self, base: u8, disp: i32, a: u8, b: u8) {
        self.pair(0x6D00_0000, a, b, base, disp);
    }

    // ---- arithmetic ---------------------------------------------------------

    /// `add`, or `sub` for a negative value; `adds` and `subs` if `flags`.
    fn add_sub_imm(&mut self, wide: bool, flags: bool, dst: u8, src: u8, value: i64) {
        let head = |sub: bool| {
            (wide as u32) << 31 | (sub as u32) << 30 | (flags as u32) << 29 | 0x1100_0000
        };
        let by = value.unsigned_abs();
        let sub = value < 0;
        let regs = |dst: u8, src: u8| (src as u32) << 5 | dst as u32;
        if by < 4096 {
            self.w(head(sub) | (by as u32) << 10 | regs(dst, src));
        } else if by & 0xFFF == 0 && by < 1 << 24 {
            self.w(head(sub) | 1 << 22 | (by as u32 >> 12) << 10 | regs(dst, src));
        } else if by < 1 << 24 && !flags {
            self.w(head(sub) | 1 << 22 | (by as u32 >> 12) << 10 | regs(dst, src));
            self.w(head(sub) | (by as u32 & 0xFFF) << 10 | regs(dst, dst));
        } else {
            assert!(src != TMP, "the scratch register holds an operand");
            let bits = if wide {
                value as u64
            } else {
                value as u32 as u64
            };
            self.imm(TMP, bits);
            // Extended, as the stack pointer can take part in that form only.
            let extend = if wide { 0b011 } else { 0b010 };
            let add = head(false) & !0x1100_0000 | 0x0B20_0000;
            self.w(add | (TMP as u32) << 16 | extend << 13 | regs(dst, src));
        }
    }
    /// `dst = src + value`. Register 31 is the stack pointer.
    pub fn add_imm(&mut self, wide: bool, dst: u8, src: u8, value: i64) {
        if value != 0 {
            self.add_sub_imm(wide, false, dst, src, value);
        } else if dst == SP || src == SP {
            self.mov_sp(dst, src);
        } else if wide {
            self.mov(dst, src);
        } else {
            self.mov32(dst, src);
        }
    }
    /// The same setting the flags of a comparison of `src` with `-value`.
    pub fn adds_imm(&mut self, wide: bool, dst: u8, src: u8, value: i64) {
        self.add_sub_imm(wide, true, dst, src, value);
    }
    /// `dst = src - value`, setting the flags as comparing them does.
    pub fn subs_imm(&mut self, wide: bool, dst: u8, src: u8, value: i64) {
        // Taking away 0 sets the carry, which adding it does not.
        if (0..4096).contains(&value) {
            let head = (wide as u32) << 31 | 0x7100_0000;
            self.w(head | (value as u32) << 10 | (src as u32) << 5 | dst as u32);
        } else if (0..1 << 24).contains(&value) && value & 0xFFF == 0
            || value < 0 && value > -(1 << 24) && (value & 0xFFF == 0 || value > -4096)
        {
            self.add_sub_imm(wide, true, dst, src, -value);
        } else {
            assert!(src != TMP, "the scratch register holds an operand");
            let bits = if wide {
                value as u64
            } else {
                value as u32 as u64
            };
            self.imm(TMP, bits);
            self.subs(wide, dst, src, TMP);
        }
    }
    pub fn cmp_imm(&mut self, wide: bool, r: u8, value: i64) {
        self.subs_imm(wide, ZR, r, value);
    }
    fn three(&mut self, wide: bool, head: u32, dst: u8, a: u8, b: u8) {
        self.w((wide as u32) << 31 | head | (b as u32) << 16 | (a as u32) << 5 | dst as u32);
    }
    pub fn add(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x0B00_0000, dst, a, b);
    }
    pub fn adds(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x2B00_0000, dst, a, b);
    }
    pub fn sub(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x4B00_0000, dst, a, b);
    }
    pub fn subs(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x6B00_0000, dst, a, b);
    }
    pub fn cmp(&mut self, wide: bool, a: u8, b: u8) {
        self.subs(wide, ZR, a, b);
    }
    /// `dst = a + (b << shift)`
    pub fn add_shifted(&mut self, wide: bool, dst: u8, a: u8, b: u8, shift: u8) {
        self.three(wide, 0x0B00_0000 | (shift as u32) << 10, dst, a, b);
    }
    /// `cmp a, b, sxtw`: 64 bits with the low half of `b`, sign-extended.
    pub fn cmp_sxtw(&mut self, a: u8, b: u8) {
        self.w(0xEB20_C01F | (b as u32) << 16 | (a as u32) << 5);
    }
    /// If `cc` holds, `cmp a, b`; otherwise the flags become `nzcv`.
    pub fn ccmp(&mut self, wide: bool, a: u8, b: u8, nzcv: u8, cc: C) {
        let head = 0x7A40_0000 | (cc as u32) << 12;
        self.three(wide, head, nzcv, a, b);
    }
    /// The same with a constant below 32: compares with `-value`.
    pub fn ccmn_imm(&mut self, wide: bool, a: u8, value: u8, nzcv: u8, cc: C) {
        debug_assert!(value < 32);
        let head = 0x3A40_0800 | (cc as u32) << 12;
        self.three(wide, head, nzcv, a, value);
    }
    pub fn logic(&mut self, op: Logic, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x0A00_0000 | (op as u32) << 29, dst, a, b);
    }
    /// `dst = a op value`; `dst` may be 31 for `Ands` only.
    pub fn logic_imm(&mut self, op: Logic, wide: bool, dst: u8, a: u8, value: u64) {
        if let Some(bits) = bitmask(wide, value) {
            let head = (wide as u32) << 31 | (op as u32) << 29 | 0x1200_0000;
            return self.w(head | bits << 10 | (a as u32) << 5 | dst as u32);
        }
        assert!(a != TMP, "the scratch register holds an operand");
        self.imm(TMP, if wide { value } else { value as u32 as u64 });
        self.logic(op, wide, dst, a, TMP);
    }
    /// Sets N and Z from `a & b`.
    pub fn test(&mut self, wide: bool, a: u8, b: u8) {
        self.logic(Logic::Ands, wide, ZR, a, b);
    }
    pub fn test_imm(&mut self, wide: bool, a: u8, value: u64) {
        self.logic_imm(Logic::Ands, wide, ZR, a, value);
    }
    /// `dst = !src`
    pub fn not(&mut self, wide: bool, dst: u8, src: u8) {
        self.three(wide, 0x2A20_0000, dst, ZR, src);
    }
    pub fn mul(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x1B00_7C00, dst, a, b);
    }
    /// All 64 bits of the product of two signed ints.
    pub fn smull(&mut self, dst: u8, a: u8, b: u8) {
        self.w(0x9B20_7C00 | (b as u32) << 16 | (a as u32) << 5 | dst as u32);
    }
    /// `dst = c - a * b`
    pub fn msub(&mut self, wide: bool, dst: u8, a: u8, b: u8, c: u8) {
        self.three(wide, 0x1B00_8000 | (c as u32) << 10, dst, a, b);
    }
    /// Division by 0 gives 0, and of the smallest int by -1 itself.
    pub fn sdiv(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x1AC0_0C00, dst, a, b);
    }
    pub fn udiv(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x1AC0_0800, dst, a, b);
    }
    /// Shifts by the low 5 or 6 bits of `by`.
    pub fn shift(&mut self, op: Shift, wide: bool, dst: u8, a: u8, by: u8) {
        self.three(wide, 0x1AC0_2000 | (op as u32) << 10, dst, a, by);
    }
    pub fn shift_imm(&mut self, op: Shift, wide: bool, dst: u8, a: u8, by: u8) {
        let bits: u32 = if wide { 64 } else { 32 };
        let by = by as u32;
        debug_assert!(by < bits);
        let (signed, immr, imms) = match op {
            Shift::Lsl => (false, (bits - by) % bits, bits - 1 - by),
            Shift::Lsr => (false, by, bits - 1),
            Shift::Asr => (true, by, bits - 1),
        };
        let head = if signed { 0x1300_0000 } else { 0x5300_0000 };
        let sf = (wide as u32) << 31 | (wide as u32) << 22;
        self.w(head | sf | immr << 16 | imms << 10 | (a as u32) << 5 | dst as u32);
    }
    /// The bytes in the other order.
    pub fn reverse(&mut self, wide: bool, dst: u8, src: u8) {
        let op = if wide { 0xDAC0_0C00 } else { 0x5AC0_0800 };
        self.w(op | (src as u32) << 5 | dst as u32);
    }
    /// Zeros above the highest one of 32 bits.
    pub fn leading_zeros(&mut self, dst: u8, src: u8) {
        self.w(0x5AC0_1000 | (src as u32) << 5 | dst as u32);
    }
    /// 32 bits in the other order.
    pub fn reverse_bits(&mut self, dst: u8, src: u8) {
        self.w(0x5AC0_0000 | (src as u32) << 5 | dst as u32);
    }
    /// `dst = a & !b`
    pub fn bic(&mut self, wide: bool, dst: u8, a: u8, b: u8) {
        self.three(wide, 0x0A20_0000, dst, a, b);
    }
    /// `dst = if cc { a } else { b }`
    pub fn csel(&mut self, wide: bool, dst: u8, a: u8, b: u8, cc: C) {
        self.three(wide, 0x1A80_0000 | (cc as u32) << 12, dst, a, b);
    }
    /// `dst = cc as u64`
    pub fn cset(&mut self, dst: u8, cc: C) {
        self.three(false, 0x1A80_0400 | (cc.negate() as u32) << 12, dst, ZR, ZR);
    }

    // ---- control ------------------------------------------------------------

    /// The address of a position in this code, to be patched like a jump.
    pub fn lea_code(&mut self, dst: u8) -> usize {
        let at = self.pos();
        self.w(0x1000_0000 | dst as u32);
        if self.reach == Reach::Far {
            self.w(0x9100_0000 | (dst as u32) << 5 | dst as u32);
            self.w(0x9100_0000 | (dst as u32) << 5 | dst as u32);
        }
        at
    }
    /// Jumps on a condition. Returns what to patch.
    pub fn jump_if(&mut self, when: impl Into<If>) -> usize {
        let when = when.into();
        let bit = matches!(when, If::Clear(..) | If::Set(..));
        let long = match self.reach {
            Reach::Near => false,
            Reach::Middle => bit,
            Reach::Far => true,
        };
        if long {
            self.branch(when.negate());
            let skip = self.code.len() - 4;
            let at = self.jump();
            let here = self.pos();
            self.patch(skip, here);
            return at;
        }
        self.branch(when);
        self.code.len() - 4
    }
    fn branch(&mut self, when: If) {
        self.w(match when {
            If::Cc(c) => 0x5400_0000 | c as u32,
            If::Zero(w, r) => (w as u32) << 31 | 0x3400_0000 | r as u32,
            If::NonZero(w, r) => (w as u32) << 31 | 0x3500_0000 | r as u32,
            If::Clear(r, bit) | If::Set(r, bit) => {
                let set = matches!(when, If::Set(..)) as u32;
                let (high, low) = ((bit >> 5) as u32, (bit & 31) as u32);
                high << 31 | 0x3600_0000 | set << 24 | low << 19 | r as u32
            }
        });
    }
    pub fn jump(&mut self) -> usize {
        self.w(0x1400_0000);
        self.code.len() - 4
    }
    pub fn jump_reg(&mut self, r: u8) {
        self.w(0xD61F_0000 | (r as u32) << 5);
    }
    /// Calls something in this code. Returns what to patch.
    pub fn call(&mut self) -> usize {
        self.w(0x9400_0000);
        self.code.len() - 4
    }
    /// Two words onto the stack, whose pointer stays a multiple of 16.
    pub fn push_pair(&mut self, a: u8, b: u8) {
        self.w(0xA9BF_03E0 | (b as u32) << 10 | a as u32);
    }
    pub fn pop_pair(&mut self, a: u8, b: u8) {
        self.w(0xA8C1_03E0 | (b as u32) << 10 | a as u32);
    }
    /// A constant of 32 bits that `fill_placeholder` puts in later.
    pub fn wide_placeholder(&mut self, dst: u8) {
        self.w(0x5280_0000 | dst as u32);
        self.w(0x72A0_0000 | dst as u32);
    }
    pub fn fill_placeholder(&mut self, at: usize, value: u32) {
        for (at, half) in [(at, value & 0xFFFF), (at + 4, value >> 16)] {
            let word = self.word_at(at) | half << 5;
            self.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
    pub fn call_reg(&mut self, r: u8) {
        self.w(0xD63F_0000 | (r as u32) << 5);
    }
    /// Jumps to the address in `r`, which the processor takes for a return.
    pub fn ret(&mut self, r: u8) {
        self.w(0xD65F_0000 | (r as u32) << 5);
    }
    pub fn trap(&mut self) {
        self.w(0xD420_0000);
    }
    pub fn nop(&mut self) {
        self.w(0xD503_201F);
    }
    /// Makes the jump, address or load of a constant at `at` go to `target`.
    pub fn patch(&mut self, at: usize, target: usize) {
        let word = self.word_at(at);
        let by = target as i64 - at as i64;
        debug_assert!(by % 4 == 0 || word & 0x1F00_0000 == 0x1000_0000);
        // Position and size of the field.
        let (shift, bits) = if word & 0x7C00_0000 == 0x1400_0000 {
            (0, 26)
        } else if word & 0x7E00_0000 == 0x3600_0000 {
            (5, 14)
        } else if word & 0x1F00_0000 == 0x1000_0000 {
            return self.patch_address(at, word, by);
        } else {
            (5, 19)
        };
        let by = by / 4;
        if by < -(1 << (bits - 1)) || by >= 1 << (bits - 1) {
            self.failed = true;
            return;
        }
        let mask = ((1u32 << bits) - 1) << shift;
        let word = word & !mask | (by as u32) << shift & mask;
        self.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
    fn patch_address(&mut self, at: usize, word: u32, by: i64) {
        if self.reach == Reach::Far {
            // From the address of the first of three instructions.
            if by.unsigned_abs() >= 1 << 24 {
                self.failed = true;
                return;
            }
            let (sub, by) = ((by < 0) as u32, by.unsigned_abs() as u32);
            for (i, bits) in [(1, 1 << 22 | (by >> 12) << 10), (2, (by & 0xFFF) << 10)] {
                let at = at + 4 * i;
                let head = self.word_at(at) & 0x3FF | 0x9100_0000 | sub << 30;
                self.code[at..at + 4].copy_from_slice(&(head | bits).to_le_bytes());
            }
            return;
        }
        if !(-(1 << 20)..1 << 20).contains(&by) {
            self.failed = true;
            return;
        }
        let by = by as u32 & 0x1F_FFFF;
        let word = word & 0x9F00_001F | (by & 3) << 29 | (by >> 2) << 5;
        self.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }

    // ---- floats ---------------------------------------------------------------

    /// The bits of `x` to a general register.
    pub fn bits_of(&mut self, dst: u8, x: u8) {
        self.w(0x9E66_0000 | (x as u32) << 5 | dst as u32);
    }
    pub fn float_of_bits(&mut self, x: u8, src: u8) {
        self.w(0x9E67_0000 | (src as u32) << 5 | x as u32);
    }
    pub fn float2(&mut self, op: F2, dst: u8, a: u8, b: u8) {
        self.w(0x1E60_0800 | (op as u32) << 12 | (b as u32) << 16 | (a as u32) << 5 | dst as u32);
    }
    pub fn float1(&mut self, op: F1, dst: u8, src: u8) {
        if op == F1::Mov && dst == src {
            return;
        }
        self.w(0x1E60_4000 | (op as u32) << 15 | (src as u32) << 5 | dst as u32);
    }
    /// A float to a double.
    pub fn widen(&mut self, dst: u8, src: u8) {
        self.w(0x1E22_C000 | (src as u32) << 5 | dst as u32);
    }
    pub fn fcmp(&mut self, a: u8, b: u8) {
        self.w(0x1E60_2000 | (b as u32) << 16 | (a as u32) << 5);
    }
    /// Compares with 0.
    pub fn fcmp_zero(&mut self, a: u8) {
        self.w(0x1E60_2008 | (a as u32) << 5);
    }
    /// A signed integer to a double.
    pub fn float_of_int(&mut self, wide: bool, x: u8, src: u8) {
        self.w((wide as u32) << 31 | 0x1E62_0000 | (src as u32) << 5 | x as u32);
    }
    /// An unsigned one.
    pub fn float_of_uint(&mut self, wide: bool, x: u8, src: u8) {
        self.w((wide as u32) << 31 | 0x1E63_0000 | (src as u32) << 5 | x as u32);
    }
    /// A double to a signed integer, towards zero. Out of range gives the
    /// nearest integer, and NaN 0.
    pub fn int_of_float(&mut self, wide: bool, dst: u8, x: u8) {
        self.w((wide as u32) << 31 | 0x1E78_0000 | (x as u32) << 5 | dst as u32);
    }
    /// `ToInt32` of JavaScript, on processors that have it (`jsconv`). Changes
    /// the flags.
    pub fn js_int_of_float(&mut self, dst: u8, x: u8) {
        self.w(0x1E7E_0000 | (x as u32) << 5 | dst as u32);
    }
    // ---- vectors of 16 bytes ---------------------------------------------------

    fn vector(&mut self, head: u32, dst: u8, a: u8, b: u8) {
        self.w(head | (b as u32) << 16 | (a as u32) << 5 | dst as u32);
    }
    /// An operation on each byte or, if `words`, on each 16 bits.
    pub fn lanes(&mut self, op: VLanes, words: bool, dst: u8, a: u8, b: u8) {
        self.vector(op as u32 | (words as u32) << 22, dst, a, b);
    }
    pub fn bits(&mut self, op: VBits, dst: u8, a: u8, b: u8) {
        self.vector(op as u32, dst, a, b);
    }
    pub fn vmov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.bits(VBits::Or, dst, src, src);
        }
    }
    /// The words of `src`, each shifted right by 4.
    pub fn words_down_4(&mut self, dst: u8, src: u8) {
        self.vector(0x6F1C_0400, dst, src, 0);
    }
    /// The bytes of `table` at the indexes in `at`, 0 for those above 15.
    pub fn lookup(&mut self, dst: u8, table: u8, at: u8) {
        self.vector(0x4E00_0000, dst, table, at);
    }
    /// The same byte sixteen times.
    pub fn fill(&mut self, dst: u8, byte: u8) {
        let (high, low) = ((byte >> 5) as u32, (byte & 31) as u32);
        self.w(0x4F00_E400 | high << 16 | low << 5 | dst as u32);
    }
    /// The same 8 bytes twice.
    pub fn twice(&mut self, dst: u8, src: u8) {
        self.vector(0x4E08_0C00, dst, src, 0);
    }
    /// The first 32 bits of a vector, or if not `wide` the first 16.
    pub fn first(&mut self, wide: bool, dst: u8, src: u8) {
        self.vector(if wide { 0x0E04_3C00 } else { 0x0E02_3C00 }, dst, src, 0);
    }
    pub fn load_vector(&mut self, dst: u8, base: u8, disp: i32) {
        debug_assert!(disp >= 0 && disp % 16 == 0);
        self.w(0x3DC0_0000 | (disp as u32 / 16) << 10 | (base as u32) << 5 | dst as u32);
    }
    pub fn store_vector(&mut self, base: u8, disp: i32, src: u8) {
        debug_assert!(disp >= 0 && disp % 16 == 0);
        self.w(0x3D80_0000 | (disp as u32 / 16) << 10 | (base as u32) << 5 | src as u32);
    }
    /// Loads 16 bytes that are in this code. Returns what to patch.
    pub fn vector_pool(&mut self, dst: u8) -> usize {
        self.w(0x9C00_0000 | dst as u32);
        self.code.len() - 4
    }

    /// A constant that `fmov` can make: 1, 2, 0.5, 10 and the like.
    pub fn float_imm(&mut self, x: u8, bits: u64) -> bool {
        if bits == 0 {
            self.float_of_bits(x, ZR);
            return true;
        }
        // aBbbbbbb bbcdefgh and 48 zeros.
        let b = bits >> 54 & 0xFF;
        if bits & 0xFFFF_FFFF_FFFF != 0 || b != 0 && b != 0xFF || (bits >> 62 ^ b) & 1 == 0 {
            return false;
        }
        let imm8 = (bits >> 56 & 0x80 | bits >> 48 & 0x7F) as u32;
        self.w(0x1E60_1000 | imm8 << 13 | x as u32);
        true
    }
    /// Loads a constant after the code. Returns what to patch.
    pub fn float_pool(&mut self, x: u8) -> usize {
        self.w(0x5C00_0000 | x as u32);
        self.code.len() - 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each line of `a64.txt` has the word that LLVM's assembler makes of a text.
    const REFERENCE: &str = include_str!("a64.txt");

    fn check(name: &str, wrong: &mut Vec<String>, f: impl FnOnce(&mut Asm)) {
        let mut a = Asm::default();
        f(&mut a);
        let got: Vec<String> = a
            .code
            .chunks(4)
            .map(|w| format!("{:08x}", u32::from_le_bytes(w.try_into().unwrap())))
            .collect();
        let texts: Vec<&str> = name.split("; ").collect();
        let want: Vec<&str> = texts
            .iter()
            .map(|text| {
                let line = REFERENCE.lines().find(|l| l.get(9..) == Some(text));
                line.map_or("missing", |l| &l[..8])
            })
            .collect();
        if want != got {
            wrong.push(format!("{name}: want {want:?}, got {got:?}"));
        }
    }

    macro_rules! encodings {
        ($($text:literal => $method:ident($($arg:expr),*);)*) => {
            /// The texts, for making `a64.txt`; see `a64.sh`.
            const TEXTS: &[&str] = &[$($text),*];
            #[test]
            fn encodings() {
                let mut wrong = Vec::new();
                $(check($text, &mut wrong, |a| { let _ = a.$method($($arg),*); });)*
                assert!(wrong.is_empty(), "{}", wrong.join("\n"));
            }
        };
    }
    use C::*;
    encodings! {
        "mov x1, x2" => mov(1, 2);
        "mov w3, w30" => mov32(3, 30);
        "mov sp, x29" => mov_sp(SP, FP);
        "mov x29, sp" => mov_sp(FP, SP);
        "mov x5, #0" => imm(5, 0);
        "mov x5, #65535" => imm(5, 65535);
        "mov x5, #305397760" => imm(5, 0x1234_0000);
        "mov x5, #-1" => imm(5, u64::MAX);
        "mov x5, #-11" => imm(5, -11i64 as u64);
        "mov w5, #-11" => imm(5, -11i32 as u32 as u64);
        "mov w5, #-65537" => imm(5, 0xFFFE_FFFF);
        "mov x5, #-562949953421312" => imm(5, 0xFFFE_0000_0000_0000);
        "mov x5, #6148914691236517205" => imm(5, 0x5555_5555_5555_5555);
        "movz x7, #22136; movk x7, #4660, lsl #16" => imm(7, 0x1234_5678);
        "movz x7, #57072; movk x7, #39612, lsl #16; movk x7, #22136, lsl #32; movk x7, #4660, lsl #48"
            => imm(7, 0x1234_5678_9ABC_DEF0);
        "movn x7, #60875; movk x7, #4660, lsl #16" => imm(7, 0xFFFF_FFFF_1234_1234);
        "ldr x1, [x2]" => load(1, Mem::at(2, 0));
        "ldr x1, [x2, #32760]" => load(1, Mem::at(2, 32760));
        "ldr x1, [sp, #16]" => load(1, Mem::at(SP, 16));
        "ldur x1, [x2, #-8]" => load(1, Mem::at(2, -8));
        "ldur x1, [x2, #-256]" => load(1, Mem::at(2, -256));
        "ldur x1, [x2, #3]" => load(1, Mem::at(2, 3));
        "add x17, x2, #8, lsl #12; ldr x1, [x17]" => load(1, Mem::at(2, 32768));
        "add x17, x2, #8, lsl #12; ldr x1, [x17, #4088]" => load(1, Mem::at(2, 36856));
        "sub x17, x2, #1, lsl #12; ldr x1, [x17, #3832]" => load(1, Mem::at(2, -264));
        "ldr x1, [x2, x3]" => load(1, Mem::idx(2, 3, 1, 0));
        "ldr x1, [x2, x3, lsl #3]" => load(1, Mem::idx(2, 3, 8, 0));
        "add x17, x2, x3, lsl #3; ldr x1, [x17, #24]" => load(1, Mem::idx(2, 3, 8, 24));
        "add x17, x2, x3, lsl #2; ldr x1, [x17]" => load(1, Mem::idx(2, 3, 4, 0));
        "ldr w1, [x2, #16380]" => load32(1, Mem::at(2, 16380));
        "ldr w1, [x2, x3, lsl #2]" => load32(1, Mem::idx(2, 3, 4, 0));
        "ldrb w1, [x2, #4095]" => load8(1, Mem::at(2, 4095));
        "ldrb w1, [x2, x3]" => load8(1, Mem::idx(2, 3, 1, 0));
        "ldrsb w1, [x2, #1]" => load_as(Move::I8, 1, Mem::at(2, 1));
        "ldrh w1, [x2, #2]" => load_as(Move::U16, 1, Mem::at(2, 2));
        "ldrsh w1, [x2, x3, lsl #1]" => load_as(Move::I16, 1, Mem::idx(2, 3, 2, 0));
        "ldr d1, [x2, #8]" => load_as(Move::F64, 1, Mem::at(2, 8));
        "ldr d1, [x2, x3, lsl #3]" => load_as(Move::F64, 1, Mem::idx(2, 3, 8, 0));
        "ldr s1, [x2, #4]" => load_as(Move::F32, 1, Mem::at(2, 4));
        "str x1, [x2, #8]" => store(Mem::at(2, 8), 1);
        "str xzr, [x2, x3, lsl #3]" => store(Mem::idx(2, 3, 8, 0), ZR);
        "str w1, [x2, #8]" => store32(Mem::at(2, 8), 1);
        "strb w1, [x2, #8]" => store8(Mem::at(2, 8), 1);
        "strh w1, [x2, #8]" => store_as(Move::U16, Mem::at(2, 8), 1);
        "str d1, [x2, #8]" => store_as(Move::F64, Mem::at(2, 8), 1);
        "stur d1, [x2, #-8]" => store_as(Move::F64, Mem::at(2, -8), 1);
        "str s1, [x2, x3, lsl #2]" => store_as(Move::F32, Mem::idx(2, 3, 4, 0), 1);
        "ldp x1, x2, [x3, #-512]" => load_pair(1, 2, 3, -512);
        "stp x1, x2, [sp, #504]" => store_pair(SP, 504, 1, 2);
        "ldp d8, d9, [x3, #16]" => load_pair_float(8, 9, 3, 16);
        "stp d8, d9, [x3, #16]" => store_pair_float(3, 16, 8, 9);
        "add x1, x2, #4095" => add_imm(true, 1, 2, 4095);
        "add w1, w2, #1" => add_imm(false, 1, 2, 1);
        "sub x1, x2, #8" => add_imm(true, 1, 2, -8);
        "sub sp, sp, #512" => add_imm(true, SP, SP, -512);
        "add x1, x2, #1, lsl #12" => add_imm(true, 1, 2, 4096);
        "add x1, x2, #18, lsl #12; add x1, x1, #837" => add_imm(true, 1, 2, 0x12345);
        "movz x17, #22136; movk x17, #4660, lsl #16; add x1, x2, x17, uxtx"
            => add_imm(true, 1, 2, 0x1234_5678);
        "adds w1, w2, #7" => adds_imm(false, 1, 2, 7);
        "subs w1, w2, #7" => subs_imm(false, 1, 2, 7);
        "cmp w2, #0" => cmp_imm(false, 2, 0);
        "cmp x2, #4095" => cmp_imm(true, 2, 4095);
        "cmn x2, #1" => cmp_imm(true, 2, -1);
        "cmp x2, #2, lsl #12" => cmp_imm(true, 2, 8192);
        "cmn w2, #2, lsl #12" => cmp_imm(false, 2, -8192);
        "movz x17, #4097; cmp x2, x17" => cmp_imm(true, 2, 4097);
        "add x1, x2, x3" => add(true, 1, 2, 3);
        "adds w1, w2, w3" => adds(false, 1, 2, 3);
        "sub w1, w2, w3" => sub(false, 1, 2, 3);
        "subs x1, x2, x3" => subs(true, 1, 2, 3);
        "cmp w2, w3" => cmp(false, 2, 3);
        "add x1, x2, x3, lsl #3" => add_shifted(true, 1, 2, 3, 3);
        "cmp x2, w3, sxtw" => cmp_sxtw(2, 3);
        "ccmp x1, x2, #0, hs" => ccmp(true, 1, 2, 0, Hs);
        "ccmn x1, #1, #1, vc" => ccmn_imm(true, 1, 1, 1, Vc);
        "and x1, x2, x3" => logic(Logic::And, true, 1, 2, 3);
        "orr w1, w2, w3" => logic(Logic::Or, false, 1, 2, 3);
        "eor x1, x2, x3" => logic(Logic::Xor, true, 1, 2, 3);
        "tst x2, x3" => test(true, 2, 3);
        "and x1, x2, #0xfffffffffffffff7" => logic_imm(Logic::And, true, 1, 2, !8);
        "and w1, w2, #0x1" => logic_imm(Logic::And, false, 1, 2, 1);
        "orr w1, w2, #0x6" => logic_imm(Logic::Or, false, 1, 2, 6);
        "eor w1, w2, #0xf0f0f0f0" => logic_imm(Logic::Xor, false, 1, 2, 0xF0F0_F0F0);
        "tst x2, #0xfffe000000000000" => test_imm(true, 2, 0xFFFE << 48);
        "tst w2, #0x80000001" => test_imm(false, 2, 0x8000_0001);
        "movz x17, #5; and w1, w2, w17" => logic_imm(Logic::And, false, 1, 2, 5);
        "mvn w1, w2" => not(false, 1, 2);
        "mul w1, w2, w3" => mul(false, 1, 2, 3);
        "smull x1, w2, w3" => smull(1, 2, 3);
        "msub w1, w2, w3, w4" => msub(false, 1, 2, 3, 4);
        "sdiv w1, w2, w3" => sdiv(false, 1, 2, 3);
        "udiv x1, x2, x3" => udiv(true, 1, 2, 3);
        "lsl w1, w2, w3" => shift(Shift::Lsl, false, 1, 2, 3);
        "lsr x1, x2, x3" => shift(Shift::Lsr, true, 1, 2, 3);
        "asr w1, w2, w3" => shift(Shift::Asr, false, 1, 2, 3);
        "lsl w1, w2, #5" => shift_imm(Shift::Lsl, false, 1, 2, 5);
        "lsl x1, x2, #0" => shift_imm(Shift::Lsl, true, 1, 2, 0);
        "lsr x1, x2, #63" => shift_imm(Shift::Lsr, true, 1, 2, 63);
        "asr w1, w2, #31" => shift_imm(Shift::Asr, false, 1, 2, 31);
        "asr x1, x2, #1" => shift_imm(Shift::Asr, true, 1, 2, 1);
        "rev x1, x2" => reverse(true, 1, 2);
        "rev w1, w2" => reverse(false, 1, 2);
        "clz w1, w2" => leading_zeros(1, 2);
        "rbit w1, w2" => reverse_bits(1, 2);
        "bic w1, w2, w3" => bic(false, 1, 2, 3);
        "cmeq v1.16b, v2.16b, v3.16b" => lanes(VLanes::Equal, false, 1, 2, 3);
        "cmeq v1.8h, v2.8h, v31.8h" => lanes(VLanes::Equal, true, 1, 2, 31);
        "umin v1.16b, v2.16b, v3.16b" => lanes(VLanes::Min, false, 1, 2, 3);
        "umin v1.8h, v2.8h, v3.8h" => lanes(VLanes::Min, true, 1, 2, 3);
        "umax v1.16b, v2.16b, v3.16b" => lanes(VLanes::Max, false, 1, 2, 3);
        "umax v1.8h, v2.8h, v3.8h" => lanes(VLanes::Max, true, 1, 2, 3);
        "sub v1.16b, v2.16b, v3.16b" => lanes(VLanes::Sub, false, 1, 2, 3);
        "sub v1.8h, v2.8h, v3.8h" => lanes(VLanes::Sub, true, 1, 2, 3);
        "addp v1.16b, v2.16b, v3.16b" => lanes(VLanes::AddPairs, false, 1, 2, 3);
        "uzp1 v1.16b, v2.16b, v3.16b" => lanes(VLanes::Even, false, 1, 2, 3);
        "and v1.16b, v2.16b, v3.16b" => bits(VBits::And, 1, 2, 3);
        "orr v1.16b, v2.16b, v3.16b" => bits(VBits::Or, 1, 2, 3);
        "eor v1.16b, v2.16b, v3.16b" => bits(VBits::Xor, 1, 2, 3);
        "zip1 v1.2d, v2.2d, v3.2d" => bits(VBits::Lower, 1, 2, 3);
        "zip2 v1.2d, v2.2d, v3.2d" => bits(VBits::Upper, 1, 2, 3);
        "mov v1.16b, v2.16b" => vmov(1, 2);
        "ushr v1.8h, v2.8h, #4" => words_down_4(1, 2);
        "tbl v1.16b, { v2.16b }, v3.16b" => lookup(1, 2, 3);
        "movi v1.16b, #143" => fill(1, 0x8F);
        "dup v1.2d, x2" => twice(1, 2);
        "mov w1, v2.s[0]" => first(true, 1, 2);
        "umov w1, v2.h[0]" => first(false, 1, 2);
        "ldr q1, [x2, #32]" => load_vector(1, 2, 32);
        "str q1, [x2, #32]" => store_vector(2, 32, 1);
        "csel x1, x2, x3, gt" => csel(true, 1, 2, 3, Gt);
        "cset w1, lt" => cset(1, Lt);
        "br x16" => jump_reg(16);
        "blr x16" => call_reg(16);
        "ret x2" => ret(2);
        "stp x29, x30, [sp, #-16]!" => push_pair(29, 30);
        "ldp x29, x30, [sp], #16" => pop_pair(29, 30);
        "ldrsw x1, [x2, #4]" => load_as(Move::I32, 1, Mem::at(2, 4));
        "movz w1, #0; movk w1, #0, lsl #16" => wide_placeholder(1);
        "brk #0" => trap();
        "nop" => nop();
        "fmov x1, d2" => bits_of(1, 2);
        "fmov d1, x2" => float_of_bits(1, 2);
        "fadd d1, d2, d3" => float2(F2::Add, 1, 2, 3);
        "fsub d1, d2, d3" => float2(F2::Sub, 1, 2, 3);
        "fmul d1, d2, d3" => float2(F2::Mul, 1, 2, 3);
        "fdiv d1, d2, d3" => float2(F2::Div, 1, 2, 3);
        "fmax d1, d2, d3" => float2(F2::Max, 1, 2, 3);
        "fmin d1, d2, d3" => float2(F2::Min, 1, 2, 3);
        "fmov d1, d2" => float1(F1::Mov, 1, 2);
        "fabs d1, d2" => float1(F1::Abs, 1, 2);
        "fneg d1, d2" => float1(F1::Neg, 1, 2);
        "fsqrt d1, d2" => float1(F1::Sqrt, 1, 2);
        "fcvt s1, d2" => float1(F1::ToF32, 1, 2);
        "frintp d1, d2" => float1(F1::Ceil, 1, 2);
        "frintm d1, d2" => float1(F1::Floor, 1, 2);
        "frintz d1, d2" => float1(F1::Trunc, 1, 2);
        "fcvt d1, s2" => widen(1, 2);
        "fcmp d1, d2" => fcmp(1, 2);
        "fcmp d1, #0.0" => fcmp_zero(1);
        "scvtf d1, w2" => float_of_int(false, 1, 2);
        "scvtf d1, x2" => float_of_int(true, 1, 2);
        "ucvtf d1, w2" => float_of_uint(false, 1, 2);
        "fcvtzs w1, d2" => int_of_float(false, 1, 2);
        "fcvtzs x1, d2" => int_of_float(true, 1, 2);
        "fjcvtzs w1, d2" => js_int_of_float(1, 2);
        "fmov d1, #1.0" => float_imm(1, 1f64.to_bits());
        "fmov d1, #-0.5" => float_imm(1, (-0.5f64).to_bits());
        "fmov d1, #31.0" => float_imm(1, 31f64.to_bits());
        "fmov d1, xzr" => float_imm(1, 0);
    }

    /// Prints the texts for the assembler: `cargo test print_texts -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore = "makes the reference"]
    fn print_texts() {
        let all = TEXTS.iter().chain(JUMPS).flat_map(|t| t.split("; "));
        let mut seen = Vec::new();
        for text in all.filter(|t| !t.is_empty()) {
            if !seen.contains(&text) {
                println!("TEXT {text}");
                seen.push(text);
            }
        }
    }

    const JUMPS: &[&str] = &[
        "b.lo .+4096",
        "b.eq .-4",
        "cbz x3, .+1048572",
        "cbnz w3, .-1048576",
        "tbz x3, #49, .+32764",
        "tbnz w3, #0, .-32768",
        "b .+134217724",
        "b .-16",
        "adr x3, .+1048575",
        "adr x3, .-7",
        "ldr d3, .+1024",
        "ldr q3, .-1024",
        "bl .-16",
    ];

    /// Jumps to and from everywhere, with the bytes between left out.
    #[test]
    fn jumps() {
        let mut wrong = Vec::new();
        let mut jump = |i: usize, by: i64, emit: &dyn Fn(&mut Asm) -> usize| {
            check(JUMPS[i], &mut wrong, |a| {
                // Only the distance counts.
                let at = emit(a);
                let from = 1usize << 40;
                let _ = from;
                patch_by(a, at, by);
            });
        };
        jump(0, 4096, &|a| a.jump_if(Lo));
        jump(1, -4, &|a| a.jump_if(Eq));
        jump(2, 1048572, &|a| a.jump_if(If::Zero(true, 3)));
        jump(3, -1048576, &|a| a.jump_if(If::NonZero(false, 3)));
        jump(4, 32764, &|a| a.jump_if(If::Clear(3, 49)));
        jump(5, -32768, &|a| a.jump_if(If::Set(3, 0)));
        jump(6, 134217724, &|a| a.jump());
        jump(7, -16, &|a| a.jump());
        jump(8, 1048575, &|a| a.lea_code(3));
        jump(9, -7, &|a| a.lea_code(3));
        jump(10, 1024, &|a| a.float_pool(3));
        jump(11, -1024, &|a| a.vector_pool(3));
        jump(12, -16, &|a| a.call());
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
    /// Patches as if the target were `by` away, before the start, too.
    fn patch_by(a: &mut Asm, at: usize, by: i64) {
        a.patch(at, (at as i64 + by) as usize);
        assert!(!a.failed);
    }

    #[test]
    fn too_far() {
        for (by, emit) in [
            (1 << 15, If::Clear(1, 2)),
            (1 << 20, If::Cc(Eq)),
            (1 << 20, If::Zero(true, 1)),
        ] {
            let mut a = Asm::default();
            let at = a.jump_if(emit);
            a.patch(at, by);
            assert!(a.failed);
            let mut a = Asm::new(Reach::Far);
            let at = a.jump_if(emit);
            a.patch(at, by);
            assert!(!a.failed);
        }
    }

    /// Adjacent words are moved in pairs, but not across a label.
    #[test]
    fn pairs() {
        let at = |disp| Mem::at(3, disp);
        let words = |f: &dyn Fn(&mut Asm)| {
            let mut a = Asm::default();
            f(&mut a);
            let words: Vec<u32> = a
                .code
                .chunks(4)
                .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
                .collect();
            words
        };
        assert_eq!(
            words(&|a| (a.load(1, at(8)), a.load(2, at(16))).1),
            words(&|a| a.load_pair(1, 2, 3, 8))
        );
        assert_eq!(
            words(&|a| (a.store(at(16), 1), a.store(at(8), 2)).1),
            words(&|a| a.store_pair(3, 8, 2, 1))
        );
        let float = Move::F64;
        assert_eq!(
            words(&|a| (a.load_as(float, 8, at(0)), a.load_as(float, 9, at(8))).1),
            words(&|a| a.load_pair_float(8, 9, 3, 0))
        );
        assert_eq!(
            words(&|a| (a.store_as(float, at(0), 8), a.store_as(float, at(8), 8)).1),
            words(&|a| a.store_pair_float(3, 0, 8, 8))
        );
        // The first overwrites the base; both load the same register; a label;
        // different sorts; too far apart; out of reach.
        let apart: [&dyn Fn(&mut Asm); 7] = [
            &|a| (a.load(3, at(8)), a.load(2, at(16))).1,
            &|a| (a.load(1, at(8)), a.load(1, at(16))).1,
            &|a| {
                a.load(1, at(8));
                a.pos();
                a.load(2, at(16));
            },
            &|a| (a.load(1, at(8)), a.store(at(16), 2)).1,
            &|a| (a.load(1, at(8)), a.load_as(float, 2, at(16))).1,
            &|a| (a.load(1, at(8)), a.load(2, at(24))).1,
            &|a| (a.load(1, at(512)), a.load(2, at(520))).1,
        ];
        for f in apart {
            assert_eq!(words(f).len(), 2);
        }
        // A pair does not become a part of another.
        let three = |a: &mut Asm| (0..3).for_each(|i| a.store(at(8 * i), 1));
        assert_eq!(words(&three).len(), 2);
    }

    /// Runs the few instructions that make constants. Register 31 is 0. Returns
    /// the registers and what the last comparison took away.
    fn execute(a: &Asm, x1: u64) -> ([u64; 32], Option<u64>) {
        let (mut x, mut compared) = ([0u64; 32], None);
        x[1] = x1;
        for word in a.code.chunks(4) {
            let w = u32::from_le_bytes(word.try_into().unwrap());
            let (d, n, m) = (w as usize & 31, w as usize >> 5 & 31, w as usize >> 16 & 31);
            let wide = w >> 31 != 0;
            let (shift, part) = (16 * (w >> 21 & 3), (w >> 5 & 0xFFFF) as u64);
            let imm12 = ((w >> 10 & 0xFFF) as u64) << (12 * (w >> 22 & 1));
            let value = match w & 0x7F80_0000 {
                0x5280_0000 => part << shift,
                0x1280_0000 => !(part << shift),
                0x7280_0000 => x[d] & !(0xFFFF << shift) | part << shift,
                0x3200_0000 if n == 31 => decode(w >> 10 & 0x1FFF),
                0x1100_0000 => x[n].wrapping_add(imm12),
                0x5100_0000 => x[n].wrapping_sub(imm12),
                0x7100_0000 | 0x3100_0000 if d == 31 => {
                    let sub = w >> 30 & 1 != 0;
                    compared = Some(if sub { imm12 } else { imm12.wrapping_neg() });
                    continue;
                }
                0x6B00_0000 if d == 31 => {
                    compared = Some(x[m]);
                    continue;
                }
                0x0B00_0000 => x[n].wrapping_add(x[m]),
                0x2A00_0000 => x[n] | x[m],
                _ => panic!("{w:08x} is not expected here"),
            };
            x[d] = if wide { value } else { value as u32 as u64 };
        }
        (x, compared)
    }

    /// Constants with every sort of 16-bit part in every place: addresses change
    /// from run to run, so what is wrong for few of them is hard to find later.
    #[test]
    fn constants() {
        let parts = [
            0u64, 1, 0x7FFF, 0x8000, 0xFFF0, 0xFFFE, 0xFFFF, 0x1234, 0x5555, 0x1000,
        ];
        let mut values: Vec<u64> = (0..10_000)
            .map(|i| {
                let part = |k: u32| parts[i / 10usize.pow(k) % 10];
                part(0) | part(1) << 16 | part(2) << 32 | part(3) << 48
            })
            .collect();
        for bit in 0..64 {
            let one = 1u64 << bit;
            let near = [one, one - 1, one + 1, !one, one.wrapping_neg()];
            values.extend(near.iter().flat_map(|v| [*v, v.wrapping_mul(3)]));
        }
        for &value in &values {
            let mut a = Asm::default();
            a.imm(5, value);
            assert!(a.code.len() <= 16);
            assert_eq!(execute(&a, 0).0[5], value, "mov {value:#x}");
            for wide in [false, true] {
                let cut = |v: u64| if wide { v } else { v as u32 as u64 };
                let by = if wide {
                    value as i64
                } else {
                    value as i32 as i64
                };
                let mut a = Asm::default();
                a.add_imm(wide, 5, 1, by);
                let start = 0x7F12_3456_789A;
                let sum = cut(start).wrapping_add(cut(value));
                assert_eq!(execute(&a, start).0[5], cut(sum), "add {wide} {by:#x}");
                let mut a = Asm::default();
                a.cmp_imm(wide, 1, by);
                let compared = execute(&a, start).1.expect("a comparison");
                assert_eq!(cut(compared), cut(value), "cmp {wide} {by:#x}");
            }
        }
    }

    /// Every logical immediate there is, decoded as the manual says.
    #[test]
    fn bitmasks() {
        let mut count = 0;
        for size in [2u32, 4, 8, 16, 32, 64] {
            for ones in 1..size {
                for rotate in 0..size {
                    let run = (1u64 << ones) - 1;
                    let mask = u64::MAX >> (64 - size);
                    let element = if rotate == 0 {
                        run
                    } else {
                        (run >> rotate | run << (size - rotate)) & mask
                    };
                    let value = (0..64 / size).fold(0, |v, i| v | element << (i * size));
                    let bits = bitmask(true, value).expect("it is one");
                    assert_eq!(decode(bits), value, "{value:x}");
                    if size < 64 {
                        assert_eq!(bitmask(false, value & 0xFFFF_FFFF), Some(bits));
                    }
                    count += 1;
                }
            }
        }
        assert_eq!(count, 5334);
        for not in [0, u64::MAX, 5, 0xFFFE_0000_0000_0002, 0x1234] {
            assert_eq!(bitmask(true, not), None);
        }
    }
    /// `DecodeBitMasks` of the manual.
    fn decode(bits: u32) -> u64 {
        let (n, immr, imms) = (bits >> 12, bits >> 6 & 63, bits & 63);
        let len = 31 - (n << 6 | !imms & 63).leading_zeros();
        let size = 1 << len;
        let (s, r) = (imms & (size - 1), immr & (size - 1));
        let welem = u64::MAX >> (63 - s);
        let element = (0..size).fold(0u64, |e, i| e | (welem >> ((i + r) % size) & 1) << i);
        (0..64 / size).fold(0, |v, i| v | element << (i * size))
    }
}
