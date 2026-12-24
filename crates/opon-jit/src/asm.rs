//! A small x86-64 encoder (register and memory operand forms), from Velo's
//! optimizing tier.

#![allow(dead_code)]

pub const RAX: u8 = 0;
pub const RCX: u8 = 1;
pub const RDX: u8 = 2;
pub const RBX: u8 = 3;
pub const RSP: u8 = 4;
pub const RBP: u8 = 5;
pub const RSI: u8 = 6;
pub const RDI: u8 = 7;
pub const R8: u8 = 8;
pub const R9: u8 = 9;
pub const R10: u8 = 10;
pub const R11: u8 = 11;
pub const R12: u8 = 12;
pub const R13: u8 = 13;
pub const R14: u8 = 14;
pub const R15: u8 = 15;

/// Condition codes (the low nibble of `jcc` / `setcc`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum C {
    O = 0x0,
    No = 0x1,
    B = 0x2,
    Ae = 0x3,
    E = 0x4,
    Ne = 0x5,
    Be = 0x6,
    A = 0x7,
    P = 0xA,
    Np = 0xB,
    L = 0xC,
    Ge = 0xD,
    Le = 0xE,
    G = 0xF,
}

impl C {
    pub fn negate(self) -> C {
        match self {
            C::O => C::No,
            C::No => C::O,
            C::B => C::Ae,
            C::Ae => C::B,
            C::E => C::Ne,
            C::Ne => C::E,
            C::Be => C::A,
            C::A => C::Be,
            C::P => C::Np,
            C::Np => C::P,
            C::L => C::Ge,
            C::Ge => C::L,
            C::Le => C::G,
            C::G => C::Le,
        }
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

/// ALU operations: the `/digit` of the 0x81 group and the base opcode of the
/// `r/m, r` form.
#[derive(Clone, Copy, Debug)]
pub enum Alu {
    Add,
    Or,
    And,
    Sub,
    Xor,
    Cmp,
}

impl Alu {
    fn digit(self) -> u8 {
        match self {
            Alu::Add => 0,
            Alu::Or => 1,
            Alu::And => 4,
            Alu::Sub => 5,
            Alu::Xor => 6,
            Alu::Cmp => 7,
        }
    }
    fn rm_r(self) -> u8 {
        match self {
            Alu::Add => 0x01,
            Alu::Or => 0x09,
            Alu::And => 0x21,
            Alu::Sub => 0x29,
            Alu::Xor => 0x31,
            Alu::Cmp => 0x39,
        }
    }
}

#[derive(Default)]
pub struct Asm {
    pub code: Vec<u8>,
}

impl Asm {
    pub fn pos(&self) -> usize {
        self.code.len()
    }
    fn b(&mut self, x: u8) {
        self.code.push(x);
    }
    fn d(&mut self, x: i32) {
        self.code.extend_from_slice(&x.to_le_bytes());
    }
    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8, force: bool) {
        let byte = 0x40 | (u8::from(w) << 3) | ((r >> 3) << 2) | ((x >> 3) << 1) | (b >> 3);
        if byte != 0x40 || force {
            self.b(byte);
        }
    }
    fn rex_m(&mut self, w: bool, r: u8, m: &Mem, force: bool) {
        let x = m.index.map_or(0, |(i, _)| i);
        self.rex(w, r, x, m.base, force);
    }
    fn modrm(&mut self, md: u8, reg: u8, rm: u8) {
        self.b((md << 6) | ((reg & 7) << 3) | (rm & 7));
    }
    fn mem(&mut self, reg: u8, m: &Mem) {
        let disp = m.disp;
        let need_disp = disp != 0 || (m.base & 7) == 5;
        let (md, small) = if !need_disp {
            (0, None)
        } else if (-128..=127).contains(&disp) {
            (1, Some(true))
        } else {
            (2, Some(false))
        };
        match m.index {
            Some((index, scale)) => {
                debug_assert!(index != RSP);
                self.modrm(md, reg, 4);
                let ss = match scale {
                    1 => 0,
                    2 => 1,
                    4 => 2,
                    _ => 3,
                };
                self.b((ss << 6) | ((index & 7) << 3) | (m.base & 7));
            }
            None => {
                self.modrm(md, reg, m.base);
                if (m.base & 7) == 4 {
                    self.b(0x24);
                }
            }
        }
        match small {
            Some(true) => self.b(disp as i8 as u8),
            Some(false) => self.d(disp),
            None => {}
        }
    }

    // ---- moves --------------------------------------------------------------

    pub fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.rex(true, src, 0, dst, false);
            self.b(0x89);
            self.modrm(3, src, dst);
        }
    }
    /// `mov dst32, src32` (zero-extends).
    pub fn mov32(&mut self, dst: u8, src: u8) {
        self.rex(false, src, 0, dst, false);
        self.b(0x89);
        self.modrm(3, src, dst);
    }
    pub fn imm(&mut self, dst: u8, value: u64) {
        if value == 0 {
            // xor r32, r32 (flags clobbered: callers that need flags avoid 0).
            self.rex(false, dst, 0, dst, false);
            self.b(0x31);
            self.modrm(3, dst, dst);
        } else if value <= u32::MAX as u64 {
            self.rex(false, 0, 0, dst, false);
            self.b(0xB8 + (dst & 7));
            self.d(value as u32 as i32);
        } else if (value as i64) >= i32::MIN as i64 && (value as i64) < 0 {
            // mov r/m64, imm32 (sign-extended)
            self.rex(true, 0, 0, dst, false);
            self.b(0xC7);
            self.modrm(3, 0, dst);
            self.d(value as i64 as i32);
        } else {
            self.rex(true, 0, 0, dst, false);
            self.b(0xB8 + (dst & 7));
            self.code.extend_from_slice(&value.to_le_bytes());
        }
    }
    /// `mov dst, imm` without touching flags.
    pub fn imm_keep_flags(&mut self, dst: u8, value: u64) {
        if value <= u32::MAX as u64 {
            self.rex(false, 0, 0, dst, false);
            self.b(0xB8 + (dst & 7));
            self.d(value as u32 as i32);
        } else {
            self.rex(true, 0, 0, dst, false);
            self.b(0xB8 + (dst & 7));
            self.code.extend_from_slice(&value.to_le_bytes());
        }
    }
    pub fn load(&mut self, dst: u8, m: Mem) {
        self.rex_m(true, dst, &m, false);
        self.b(0x8B);
        self.mem(dst, &m);
    }
    pub fn load32(&mut self, dst: u8, m: Mem) {
        self.rex_m(false, dst, &m, false);
        self.b(0x8B);
        self.mem(dst, &m);
    }
    pub fn load8(&mut self, dst: u8, m: Mem) {
        self.rex_m(false, dst, &m, false);
        self.b(0x0F);
        self.b(0xB6);
        self.mem(dst, &m);
    }
    pub fn store(&mut self, m: Mem, src: u8) {
        self.rex_m(true, src, &m, false);
        self.b(0x89);
        self.mem(src, &m);
    }
    pub fn store32(&mut self, m: Mem, src: u8) {
        self.rex_m(false, src, &m, false);
        self.b(0x89);
        self.mem(src, &m);
    }
    pub fn store8(&mut self, m: Mem, src: u8) {
        self.rex_m(false, src, &m, src >= 4);
        self.b(0x88);
        self.mem(src, &m);
    }
    pub fn lea(&mut self, dst: u8, m: Mem) {
        self.rex_m(true, dst, &m, false);
        self.b(0x8D);
        self.mem(dst, &m);
    }
    /// `movsxd dst, src32`.
    pub fn movsxd(&mut self, dst: u8, src: u8) {
        self.rex(true, dst, 0, src, false);
        self.b(0x63);
        self.modrm(3, dst, src);
    }

    // ---- arithmetic ---------------------------------------------------------

    pub fn alu(&mut self, op: Alu, w: bool, dst: u8, src: u8) {
        self.rex(w, src, 0, dst, false);
        self.b(op.rm_r());
        self.modrm(3, src, dst);
    }
    pub fn alu_imm(&mut self, op: Alu, w: bool, dst: u8, value: i32) {
        self.rex(w, 0, 0, dst, false);
        if (-128..=127).contains(&value) {
            self.b(0x83);
            self.modrm(3, op.digit(), dst);
            self.b(value as i8 as u8);
        } else {
            self.b(0x81);
            self.modrm(3, op.digit(), dst);
            self.d(value);
        }
    }
    /// `or byte [mem], imm8`
    pub fn or_mem8_imm(&mut self, m: Mem, value: u8) {
        self.rex_m(false, 0, &m, false);
        self.b(0x80);
        self.mem(1, &m);
        self.b(value);
    }
    /// `cmp byte [mem], imm8`.
    pub fn cmp_mem8_imm(&mut self, m: Mem, value: u8) {
        self.rex_m(false, 0, &m, false);
        self.b(0x80);
        self.mem(7, &m);
        self.b(value);
    }
    pub fn test(&mut self, w: bool, a: u8, b: u8) {
        self.rex(w, b, 0, a, false);
        self.b(0x85);
        self.modrm(3, b, a);
    }
    pub fn imul32(&mut self, dst: u8, src: u8) {
        self.rex(false, dst, 0, src, false);
        self.b(0x0F);
        self.b(0xAF);
        self.modrm(3, dst, src);
    }
    pub fn cdq(&mut self) {
        self.b(0x99);
    }
    pub fn idiv32(&mut self, src: u8) {
        self.rex(false, 0, 0, src, false);
        self.b(0xF7);
        self.modrm(3, 7, src);
    }
    fn shift(&mut self, digit: u8, dst: u8, by: u8) {
        self.rex(true, 0, 0, dst, false);
        self.b(0xC1);
        self.modrm(3, digit, dst);
        self.b(by);
    }
    pub fn shl(&mut self, dst: u8, by: u8) {
        self.shift(4, dst, by);
    }
    pub fn shr(&mut self, dst: u8, by: u8) {
        self.shift(5, dst, by);
    }
    pub fn sar(&mut self, dst: u8, by: u8) {
        self.shift(7, dst, by);
    }
    /// `setcc dst8; movzx dst32, dst8`.
    pub fn setcc(&mut self, cc: C, dst: u8) {
        self.rex(false, 0, 0, dst, dst >= 4);
        self.b(0x0F);
        self.b(0x90 + cc as u8);
        self.modrm(3, 0, dst);
        self.rex(false, dst, 0, dst, dst >= 4);
        self.b(0x0F);
        self.b(0xB6);
        self.modrm(3, dst, dst);
    }

    /// `cmp r32, [mem]`
    pub fn cmp32_mem(&mut self, reg: u8, m: Mem) {
        self.rex_m(false, reg, &m, false);
        self.b(0x3B);
        self.mem(reg, &m);
    }
    /// `cmp dword [mem], imm32`
    pub fn cmp_mem32_imm(&mut self, m: Mem, value: i32) {
        self.rex_m(false, 0, &m, false);
        self.b(0x81);
        self.mem(7, &m);
        self.d(value);
    }
    /// `dec dword [mem]`
    pub fn dec_mem32(&mut self, m: Mem) {
        self.rex_m(false, 0, &m, false);
        self.b(0xFF);
        self.mem(1, &m);
    }
    /// Shifts `dst32` by `cl`: digit 4 `shl`, 5 `shr`, 7 `sar`.
    pub fn shift32_cl(&mut self, digit: u8, dst: u8) {
        self.rex(false, 0, 0, dst, false);
        self.b(0xD3);
        self.modrm(3, digit, dst);
    }
    pub fn neg32(&mut self, dst: u8) {
        self.rex(false, 0, 0, dst, false);
        self.b(0xF7);
        self.modrm(3, 3, dst);
    }

    /// `cmp r64, [mem]`
    pub fn cmp_mem(&mut self, reg: u8, m: Mem) {
        self.rex_m(true, reg, &m, false);
        self.b(0x3B);
        self.mem(reg, &m);
    }
    /// `mov dword [mem], imm32`
    pub fn store32_imm(&mut self, m: Mem, value: i32) {
        self.rex_m(false, 0, &m, false);
        self.b(0xC7);
        self.mem(0, &m);
        self.d(value);
    }
    /// `mov qword [mem], imm32`, sign-extended.
    pub fn store_imm(&mut self, m: Mem, value: i32) {
        self.rex_m(true, 0, &m, false);
        self.b(0xC7);
        self.mem(0, &m);
        self.d(value);
    }
    /// `cmovcc dst, src` on 64 bits.
    pub fn cmov(&mut self, cc: C, dst: u8, src: u8) {
        self.rex(true, dst, 0, src, false);
        self.b(0x0F);
        self.b(0x40 + cc as u8);
        self.modrm(3, dst, src);
    }

    // ---- control ------------------------------------------------------------

    /// `lea dst, [rip + ...]`: the address of a position in this code, to be
    /// patched like a jump.
    pub fn lea_code(&mut self, dst: u8) -> usize {
        self.rex(true, dst, 0, 0, false);
        self.b(0x8D);
        self.modrm(0, dst, 5);
        let at = self.pos();
        self.d(0);
        at
    }
    pub fn jmp_mem(&mut self, m: Mem) {
        self.rex_m(false, 4, &m, false);
        self.b(0xFF);
        self.mem(4, &m);
    }
    pub fn call_mem(&mut self, m: Mem) {
        self.rex_m(false, 2, &m, false);
        self.b(0xFF);
        self.mem(2, &m);
    }

    pub fn jcc(&mut self, cc: C) -> usize {
        self.b(0x0F);
        self.b(0x80 + cc as u8);
        let at = self.pos();
        self.d(0);
        at
    }
    pub fn jmp(&mut self) -> usize {
        self.b(0xE9);
        let at = self.pos();
        self.d(0);
        at
    }
    pub fn jmp_reg(&mut self, reg: u8) {
        self.rex(false, 0, 0, reg, false);
        self.b(0xFF);
        self.modrm(3, 4, reg);
    }
    pub fn call_reg(&mut self, reg: u8) {
        self.rex(false, 0, 0, reg, false);
        self.b(0xFF);
        self.modrm(3, 2, reg);
    }
    /// `ud2`
    pub fn trap(&mut self) {
        self.b(0x0F);
        self.b(0x0B);
    }
    pub fn ret(&mut self) {
        self.b(0xC3);
    }
    pub fn push(&mut self, reg: u8) {
        self.rex(false, 0, 0, reg, false);
        self.b(0x50 + (reg & 7));
    }
    pub fn pop(&mut self, reg: u8) {
        self.rex(false, 0, 0, reg, false);
        self.b(0x58 + (reg & 7));
    }
    pub fn patch(&mut self, at: usize, target: usize) {
        let rel = (target as isize - (at as isize + 4)) as i32;
        self.code[at..at + 4].copy_from_slice(&rel.to_le_bytes());
    }

    // ---- floats ---------------------------------------------------------------

    pub fn movq_to_xmm(&mut self, xmm: u8, gpr: u8) {
        self.b(0x66);
        self.rex(true, xmm, 0, gpr, false);
        self.b(0x0F);
        self.b(0x6E);
        self.modrm(3, xmm, gpr);
    }
    pub fn movq_from_xmm(&mut self, gpr: u8, xmm: u8) {
        self.b(0x66);
        self.rex(true, xmm, 0, gpr, false);
        self.b(0x0F);
        self.b(0x7E);
        self.modrm(3, xmm, gpr);
    }
    /// `op sd xmm, xmm` (0x58 add, 0x5C sub, 0x59 mul, 0x5E div).
    pub fn sd(&mut self, op: u8, dst: u8, src: u8) {
        self.b(0xF2);
        self.rex(false, dst, 0, src, false);
        self.b(0x0F);
        self.b(op);
        self.modrm(3, dst, src);
    }
    pub fn ucomisd(&mut self, a: u8, b: u8) {
        self.b(0x66);
        self.rex(false, a, 0, b, false);
        self.b(0x0F);
        self.b(0x2E);
        self.modrm(3, a, b);
    }
    /// `cvtsi2sd xmm, r32`.
    pub fn cvtsi2sd32(&mut self, xmm: u8, gpr: u8) {
        self.b(0xF2);
        self.rex(false, xmm, 0, gpr, false);
        self.b(0x0F);
        self.b(0x2A);
        self.modrm(3, xmm, gpr);
    }

    /// `cvttsd2si r64, xmm`
    pub fn cvttsd2si(&mut self, wide: bool, gpr: u8, xmm: u8) {
        self.b(0xF2);
        self.rex(wide, gpr, 0, xmm, false);
        self.b(0x0F);
        self.b(0x2C);
        self.modrm(3, gpr, xmm);
    }
    /// `cvtsi2sd xmm, r64`
    pub fn cvtsi2sd64(&mut self, xmm: u8, gpr: u8) {
        self.b(0xF2);
        self.rex(true, xmm, 0, gpr, false);
        self.b(0x0F);
        self.b(0x2A);
        self.modrm(3, xmm, gpr);
    }
    /// An SSE operation with a memory operand: a prefix (or 0) and an opcode.
    pub fn sse_mem(&mut self, prefix: u8, op: u8, reg: u8, m: Mem) {
        if prefix != 0 {
            self.b(prefix);
        }
        self.rex_m(false, reg, &m, false);
        self.b(0x0F);
        self.b(op);
        self.mem(reg, &m);
    }
    /// The same between registers.
    pub fn sse(&mut self, prefix: u8, op: u8, dst: u8, src: u8) {
        if prefix != 0 {
            self.b(prefix);
        }
        self.rex(false, dst, 0, src, false);
        self.b(0x0F);
        self.b(op);
        self.modrm(3, dst, src);
    }
    /// An SSE operation on a constant after the code. Returns what to patch.
    pub fn sse_pool(&mut self, prefix: u8, op: u8, reg: u8) -> usize {
        if prefix != 0 {
            self.b(prefix);
        }
        self.rex(false, reg, 0, 0, false);
        self.b(0x0F);
        self.b(op);
        self.modrm(0, reg, 5);
        let at = self.pos();
        self.d(0);
        at
    }
    pub fn loadsd(&mut self, xmm: u8, m: Mem) {
        self.sse_mem(0xF2, 0x10, xmm, m);
    }
    pub fn storesd(&mut self, m: Mem, xmm: u8) {
        self.sse_mem(0xF2, 0x11, xmm, m);
    }
    /// `roundsd dst, src, mode`
    pub fn roundsd(&mut self, dst: u8, src: u8, mode: u8) {
        self.b(0x66);
        self.rex(false, dst, 0, src, false);
        self.code.extend_from_slice(&[0x0F, 0x3A, 0x0B]);
        self.modrm(3, dst, src);
        self.b(mode);
    }

    // ---- narrow memory and three operands -------------------------------------

    /// `lea dst32, [mem]`
    pub fn lea32(&mut self, dst: u8, m: Mem) {
        self.rex_m(false, dst, &m, false);
        self.b(0x8D);
        self.mem(dst, &m);
    }
    /// `movsx`/`movzx dst32, [mem]`: 0xB7 u16, 0xBE i8, 0xBF i16.
    pub fn load_small(&mut self, op: u8, dst: u8, m: Mem) {
        self.rex_m(false, dst, &m, false);
        self.b(0x0F);
        self.b(op);
        self.mem(dst, &m);
    }
    pub fn store16(&mut self, m: Mem, src: u8) {
        self.b(0x66);
        self.rex_m(false, src, &m, false);
        self.b(0x89);
        self.mem(src, &m);
    }
    /// `imul dst32, src32, imm`
    pub fn imul32_imm(&mut self, dst: u8, src: u8, value: i32) {
        self.rex(false, dst, 0, src, false);
        self.b(0x69);
        self.modrm(3, dst, src);
        self.d(value);
    }
    pub fn imul_imm(&mut self, dst: u8, src: u8, value: i32) {
        self.rex(true, dst, 0, src, false);
        self.b(0x69);
        self.modrm(3, dst, src);
        self.d(value);
    }
    /// Reverses the bytes of a register.
    pub fn bswap(&mut self, wide: bool, r: u8) {
        self.rex(wide, 0, 0, r, false);
        self.b(0x0F);
        self.b(0xC8 + (r & 7));
    }
    /// Shifts `dst32` by a constant: digits as `shift32_cl`.
    pub fn shift32(&mut self, digit: u8, dst: u8, by: u8) {
        self.rex(false, 0, 0, dst, false);
        self.b(0xC1);
        self.modrm(3, digit, dst);
        self.b(by);
    }
    /// Shifts 64-bit `dst` by `cl`: digits as `shift32_cl`.
    pub fn shift_cl(&mut self, digit: u8, dst: u8) {
        self.rex(true, 0, 0, dst, false);
        self.b(0xD3);
        self.modrm(3, digit, dst);
    }
    /// `test dst32, imm`
    pub fn test_imm8(&mut self, dst: u8, value: u8) {
        self.rex(false, 0, 0, dst, false);
        self.b(0xF7);
        self.modrm(3, 0, dst);
        self.d(value as i32);
    }
    /// `div r32`: `edx:eax` by it.
    pub fn div32(&mut self, src: u8) {
        self.rex(false, 0, 0, src, false);
        self.b(0xF7);
        self.modrm(3, 6, src);
    }
    /// `op dst, [mem]`
    pub fn alu_mem(&mut self, op: Alu, w: bool, dst: u8, m: Mem) {
        self.rex_m(w, dst, &m, false);
        self.b(op.rm_r() + 2);
        self.mem(dst, &m);
    }
    /// `cmp qword [mem], imm32`, sign-extended.
    pub fn cmp_mem_imm(&mut self, m: Mem, value: i32) {
        self.rex_m(true, 0, &m, false);
        self.b(0x81);
        self.mem(7, &m);
        self.d(value);
    }
    /// `test dword [mem], imm32`
    pub fn test_mem32_imm(&mut self, m: Mem, value: i32) {
        self.rex_m(false, 0, &m, false);
        self.b(0xF7);
        self.mem(0, &m);
        self.d(value);
    }
    /// `push imm32`
    pub fn push_imm(&mut self, value: i32) {
        self.b(0x68);
        self.d(value);
    }
    /// `call rel32`, to be patched.
    pub fn call(&mut self) -> usize {
        self.b(0xE8);
        let at = self.pos();
        self.d(0);
        at
    }
    /// `sete dst8` and so on, without widening.
    pub fn setcc8(&mut self, cc: C, dst: u8) {
        self.rex(false, 0, 0, dst, dst >= 4);
        self.b(0x0F);
        self.b(0x90 + cc as u8);
        self.modrm(3, 0, dst);
    }
    /// A no-op of up to 9 bytes.
    pub fn nop(&mut self, bytes: usize) {
        const NOPS: [&[u8]; 10] = [
            &[],
            &[0x90],
            &[0x66, 0x90],
            &[0x0F, 0x1F, 0x00],
            &[0x0F, 0x1F, 0x40, 0],
            &[0x0F, 0x1F, 0x44, 0, 0],
            &[0x66, 0x0F, 0x1F, 0x44, 0, 0],
            &[0x0F, 0x1F, 0x80, 0, 0, 0, 0],
            &[0x0F, 0x1F, 0x84, 0, 0, 0, 0, 0],
            &[0x66, 0x0F, 0x1F, 0x84, 0, 0, 0, 0, 0],
        ];
        let mut left = bytes;
        while left > 0 {
            let n = left.min(9);
            self.code.extend_from_slice(NOPS[n]);
            left -= n;
        }
    }

    // ---- packed SSE2 f64x2 --------------------------------------------------

    /// `movupd xmm, [mem]` (unaligned 128-bit load of two `f64`s).
    pub fn movupd_load(&mut self, xmm: u8, m: Mem) {
        self.b(0x66);
        self.rex_m(false, xmm, &m, false);
        self.b(0x0F);
        self.b(0x10);
        self.mem(xmm, &m);
    }
    /// `movapd dst, src`.
    pub fn movapd(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.b(0x66);
            self.rex(false, dst, 0, src, false);
            self.b(0x0F);
            self.b(0x28);
            self.modrm(3, dst, src);
        }
    }
    fn pd(&mut self, op: u8, dst: u8, src: u8) {
        self.b(0x66);
        self.rex(false, dst, 0, src, false);
        self.b(0x0F);
        self.b(op);
        self.modrm(3, dst, src);
    }
    /// `addpd dst, src`.
    pub fn addpd(&mut self, dst: u8, src: u8) {
        self.pd(0x58, dst, src);
    }
    /// `subpd dst, src`.
    #[allow(dead_code)]
    pub fn subpd(&mut self, dst: u8, src: u8) {
        self.pd(0x5C, dst, src);
    }
    /// `mulpd dst, src`.
    pub fn mulpd(&mut self, dst: u8, src: u8) {
        self.pd(0x59, dst, src);
    }
    /// `xorpd dst, src`.
    pub fn xorpd(&mut self, dst: u8, src: u8) {
        self.pd(0x57, dst, src);
    }
    /// `andpd dst, src`.
    pub fn andpd(&mut self, dst: u8, src: u8) {
        self.pd(0x54, dst, src);
    }
    /// `unpckhpd dst, src` (high `f64` of `src` into low `f64` of `dst`).
    pub fn unpckhpd(&mut self, dst: u8, src: u8) {
        self.pd(0x15, dst, src);
    }
    /// `cmppd dst, src, imm8` (`imm8 = 7`: `CMPORDPD`, all-1s iff both lanes ordered).
    pub fn cmppd(&mut self, dst: u8, src: u8, imm: u8) {
        self.pd(0xC2, dst, src);
        self.b(imm);
    }
    /// `movmskpd r32, xmm` (bit 0 = lane 0 sign, bit 1 = lane 1 sign).
    pub fn movmskpd(&mut self, gpr: u8, xmm: u8) {
        self.b(0x66);
        self.rex(false, gpr, 0, xmm, false);
        self.b(0x0F);
        self.b(0x50);
        self.modrm(3, gpr, xmm);
    }
    /// `cvtdq2pd dst, src` (two `i32`s in low 64 bits of `src` to two `f64`s).
    #[allow(dead_code)]
    pub fn cvtdq2pd(&mut self, dst: u8, src: u8) {
        self.b(0xF3);
        self.rex(false, dst, 0, src, false);
        self.b(0x0F);
        self.b(0xE6);
        self.modrm(3, dst, src);
    }

    // ---- AVX2 and BMI, for regular expressions ----------------------------------

    /// An instruction with a VEX prefix: opcode map (1 is 0F, 2 is 0F38, 3 is
    /// 0F3A), prefix (0 none, 1 is 66, 2 is F3, 3 is F2), `W`, 256 bits, opcode
    /// and operands. Returns what to patch if the last one is in the code.
    #[expect(clippy::too_many_arguments)]
    pub fn vex(
        &mut self,
        map: u8,
        prefix: u8,
        w: bool,
        long: bool,
        op: u8,
        reg: u8,
        other: u8,
        last: Operand,
    ) -> usize {
        let (x, b) = match last {
            Operand::Reg(r) => (0, r >> 3),
            Operand::Mem(m) => (m.index.map_or(0, |(i, _)| i >> 3), m.base >> 3),
            Operand::Code => (0, 0),
        };
        self.b(0xC4);
        self.b((((reg >> 3) ^ 1) << 7) | ((x ^ 1) << 6) | ((b ^ 1) << 5) | map);
        self.b((u8::from(w) << 7) | ((other ^ 15) << 3) | (u8::from(long) << 2) | prefix);
        self.b(op);
        match last {
            Operand::Reg(r) => self.modrm(3, reg, r),
            Operand::Mem(m) => self.mem(reg, &m),
            Operand::Code => {
                self.modrm(0, reg, 5);
                self.d(0);
            }
        }
        self.pos().saturating_sub(4)
    }
    /// An immediate byte that belongs to the instruction before.
    pub fn byte(&mut self, value: u8) {
        self.b(value);
    }
    /// `tzcnt dst32, src32`
    pub fn tzcnt32(&mut self, dst: u8, src: u8) {
        self.b(0xF3);
        self.rex(false, dst, 0, src, false);
        self.b(0x0F);
        self.b(0xBC);
        self.modrm(3, dst, src);
    }
    /// `bsr dst32, src32`: the highest set bit. The source must not be 0.
    pub fn bsr32(&mut self, dst: u8, src: u8) {
        self.rex(false, dst, 0, src, false);
        self.b(0x0F);
        self.b(0xBD);
        self.modrm(3, dst, src);
    }
    /// `mov byte [mem], imm8`
    pub fn store8_imm(&mut self, m: Mem, value: u8) {
        self.rex_m(false, 0, &m, false);
        self.b(0xC6);
        self.mem(0, &m);
        self.b(value);
    }
    pub fn movupd_store(&mut self, m: Mem, xmm: u8) {
        self.sse_mem(0x66, 0x11, xmm, m);
    }
    /// `test byte [mem], imm8`
    pub fn test_mem8_imm(&mut self, m: Mem, value: u8) {
        self.rex_m(false, 0, &m, false);
        self.b(0xF6);
        self.mem(0, &m);
        self.b(value);
    }
    /// `bt a, b` on 64 bits.
    pub fn bt(&mut self, a: u8, b: u8) {
        self.rex(true, b, 0, a, false);
        self.b(0x0F);
        self.b(0xA3);
        self.modrm(3, b, a);
    }
    /// `bt a, b` on 32 bits: the bit's number is taken modulo 32.
    pub fn bt32(&mut self, a: u8, b: u8) {
        self.rex(false, b, 0, a, false);
        self.b(0x0F);
        self.b(0xA3);
        self.modrm(3, b, a);
    }
    /// Data after the code.
    pub fn word32(&mut self, value: u32) {
        self.d(value as i32);
    }
    /// `movsxd dst, dword [mem]`
    pub fn load_i32(&mut self, dst: u8, m: Mem) {
        self.rex_m(true, dst, &m, false);
        self.b(0x63);
        self.mem(dst, &m);
    }
}

/// The last operand of [`Asm::vex`].
#[derive(Clone, Copy, Debug)]
pub enum Operand {
    Reg(u8),
    Mem(Mem),
    /// Somewhere in this code, to be patched like a jump.
    Code,
}

/// What the compiler for regular expressions needs besides, on every processor;
/// see `a64::like_x64`.
impl Asm {
    /// The start of a function that Rust calls. Windows has to find the way
    /// through this code, for crash handlers and debuggers: `unwind::REGEXP` says
    /// how. It takes a register that stays the same, and the stack is as odd as
    /// before.
    pub fn enter(&mut self) {
        if cfg!(windows) {
            self.push(RBP);
            self.mov(RBP, RSP);
            self.alu_imm(Alu::Sub, true, RSP, 8);
        }
    }
    /// Returns from it with the number in `rax`.
    pub fn exit(&mut self) {
        if cfg!(windows) {
            self.alu_imm(Alu::Add, true, RSP, 8);
            self.pop(RBP);
        }
        self.ret();
    }
    /// The start of a routine that is called with `call`...
    pub fn begin_routine(&mut self) {}
    /// ...its end...
    pub fn end_routine(&mut self) {
        self.ret();
    }
    /// ...or what comes in its place to go somewhere else.
    pub fn leave_routine(&mut self) {
        self.alu_imm(Alu::Add, true, RSP, 8);
    }
    /// Stores 32 bits that `patch_offset` fills in.
    pub fn store32_offset(&mut self, m: Mem) -> usize {
        self.store32_imm(m, 0);
        self.pos() - 4
    }
    pub fn patch_offset(&mut self, at: usize, value: u32) {
        self.code[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    /// Whether all jumps reach their targets.
    pub fn is_good(&self) -> bool {
        true
    }
    /// `vzeroupper`
    pub fn zero_upper(&mut self) {
        [0xC5, 0xF8, 0x77].iter().for_each(|&b| self.byte(b));
    }
    /// After `packuswb` of 32 bytes: puts the quarters in order.
    pub fn quarters_in_order(&mut self, x: u8) {
        self.vex(3, 1, true, true, 0x00, x, 0, Operand::Reg(x));
        self.byte(0xD8);
    }
    /// The words of `src`, each shifted right by 4: `vpsrlw`.
    pub fn words_down_4(&mut self, dst: u8, src: u8, long: bool) {
        self.vex(1, 1, false, long, 0x71, 2, dst, Operand::Reg(src));
        self.byte(4);
    }
}
