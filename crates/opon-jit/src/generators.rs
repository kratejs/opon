//! Going on with a generator, and stopping it, in x86-64 code: the quick case of
//! `native::iterate_at` and of `native::suspend_yield`.
//!
//! The registers of a stopped generator are in its coroutine. A step copies them
//! to a new frame and calls the code behind the `yield`, which copies them back
//! at the next one and returns the value. Everything else, among it the first
//! step, the end and generators in the interpreter, is left to the functions.

use crate::asm::*;
use opon_bytecode::isa::Instr;
use opon_vm::cell::Kind;
use opon_vm::interp::frame_flag;
use opon_vm::machine::{Address, CallHelper};
use opon_vm::native::{self, layout as at};
use opon_vm::value::Value;

const RT: u8 = R12;
const BASE: u8 = RBX;
const NOT_CELL: u8 = R15;
const FRAME: i32 = at::FRAME_SIZE as i32;

fn rt(field: usize) -> Mem {
    Mem::at(RT, field as i32)
}
fn of(base: u8, field: usize) -> Mem {
    Mem::at(base, field as i32)
}

/// Writes a function that can be called for `native::iterate_at`: with the
/// runtime, the instruction and where to return to. Returns its place.
pub fn step(a: &mut Asm) -> usize {
    let start = a.pos();
    let mut slow = Vec::new();
    // The iterator and its `next` are in the registers from `b` on.
    a.load(RAX, Mem::at(RSI, 0));
    a.shr(RAX, 32);
    a.alu_imm(Alu::And, false, RAX, 0xFFFF);
    a.load(RCX, rt(at::RT_FRAME));
    a.load(R8, of(RCX, at::FRAME_BASE));
    a.lea(R8, Mem::idx(R8, RAX, 8, 0));
    a.load(RAX, Mem::at(R8, 0));
    a.test(true, RAX, NOT_CELL);
    slow.push(a.jcc(C::Ne));
    a.cmp_mem8_imm(of(RAX, at::CELL_KIND), Kind::Generator as u8);
    slow.push(a.jcc(C::Ne));
    a.load(R9, rt(at::RT_REALM));
    a.load(R9, of(R9, at::REALM_GENERATOR_NEXT));
    a.cmp_mem(R9, Mem::at(R8, 8));
    slow.push(a.jcc(C::Ne));
    // r9: the coroutine; r10: its code; r11: the machine code of that.
    a.load(R9, of(RAX, at::GENERATOR_COROUTINE));
    a.cmp_mem8_imm(of(R9, at::COROUTINE_STATE), at::YIELDED);
    slow.push(a.jcc(C::Ne));
    a.cmp_mem_imm(of(R9, at::COROUTINE_ARG_COUNT), 0);
    slow.push(a.jcc(C::Ne));
    a.load(R10, of(R9, at::COROUTINE_CODE));
    a.load(R11, of(R10, at::CODE_NATIVE));
    a.test(true, R11, R11);
    slow.push(a.jcc(C::E));
    // rdi: the new top.
    a.load32(RDI, of(R10, at::CODE_REGISTERS));
    a.load(RAX, rt(at::RT_TOP));
    a.lea(RDI, Mem::idx(RAX, RDI, 8, at::LINKAGE as i32 * 8));
    a.cmp_mem(RDI, rt(at::RT_TOP_LIMIT));
    slow.push(a.jcc(C::Ae));
    a.lea(R8, Mem::at(RCX, FRAME));
    a.cmp_mem(R8, rt(at::RT_FRAME_LIMIT));
    slow.push(a.jcc(C::Ae));
    // `Runtime::tick` has to see the last of it go.
    a.cmp_mem32_imm(rt(at::RT_FUEL), 1);
    slow.push(a.jcc(C::Be));
    a.dec_mem32(rt(at::RT_FUEL));

    // Nothing can go wrong any more. `stop` puts the value into the register
    // that the frame names, `a`; the optimizer counts on finding it there.
    a.load_small(0xB7, RAX, Mem::at(RSI, 2));
    a.store32(of(R8, at::FRAME_RESULT), RAX);
    a.load(RAX, rt(at::RT_TOP));
    // The caller waits behind its instruction.
    a.alu_imm(Alu::Add, true, RSI, size_of::<Instr>() as i32);
    a.store(of(RCX, at::FRAME_PC), RSI);
    a.store(of(RCX, at::FRAME_NATIVE_PC), RDX);
    a.store(rt(at::RT_TOP), RDI);
    // rax: where the registers go; rdi: how many bytes are left, from the end.
    a.load(RSI, of(R9, at::COROUTINE_REGISTERS));
    a.alu(Alu::Sub, true, RDI, RAX);
    a.mov(RCX, RDI);
    // An odd one goes first.
    a.test_imm8(RCX, 8);
    let even = a.jcc(C::E);
    a.alu_imm(Alu::Sub, true, RCX, 8);
    a.load(RDX, Mem::idx(RSI, RCX, 1, 0));
    a.store(Mem::idx(RAX, RCX, 1, 0), RDX);
    let here = a.pos();
    a.patch(even, here);
    let pair = a.pos();
    a.movupd_load(0, Mem::idx(RSI, RCX, 1, -16));
    a.movupd_store(Mem::idx(RAX, RCX, 1, -16), 0);
    a.alu_imm(Alu::Sub, true, RCX, 16);
    let more = a.jcc(C::Ne);
    a.patch(more, pair);
    // What the `yield` evaluates to, and that `next` was called.
    a.load_small(0xB7, RCX, of(R9, at::COROUTINE_RESUME));
    a.lea(RCX, Mem::idx(RAX, RCX, 8, at::LINKAGE as i32 * 8));
    a.imm(RDX, Value::UNDEFINED.0);
    a.store(Mem::at(RCX, 0), RDX);
    a.imm(RDX, at::RESUMED_BY_NEXT.0);
    a.store(Mem::at(RCX, 8), RDX);

    a.store(of(R8, at::FRAME_CODE), R10);
    a.store(of(R8, at::FRAME_ARGS), RAX);
    a.store32_imm(of(R8, at::FRAME_ARGC), 0);
    a.alu_imm(Alu::Add, true, RAX, at::LINKAGE as i32 * 8);
    a.store(of(R8, at::FRAME_BASE), RAX);
    a.store32_imm(of(R8, at::FRAME_FLAGS), frame_flag::RESUMED as i32);
    a.store_imm(of(R8, at::FRAME_NATIVE_PC), 0);
    a.load(RDX, of(R9, at::COROUTINE_NEW_TARGET));
    a.store(of(R8, at::FRAME_NEW_TARGET), RDX);
    a.store(of(R8, at::FRAME_COROUTINE), R9);
    a.store(rt(at::RT_FRAME), R8);
    a.load(RDX, of(R10, at::CODE_REALM));
    a.store(rt(at::RT_REALM), RDX);
    a.store8_imm(of(R9, at::COROUTINE_STATE), at::RUNNING);
    // Where the code goes on, and that it is to be called.
    a.load32(RCX, of(R9, at::COROUTINE_PC));
    a.load(RAX, of(R10, at::CODE_NATIVE_ENTRIES));
    a.load32(RAX, Mem::idx(RAX, RCX, 4, 0));
    a.alu(Alu::Add, true, RAX, R11);
    a.imm(RDX, 1);
    a.ret();

    let here = a.pos();
    slow.into_iter().for_each(|jump| a.patch(jump, here));
    // The other two arguments are still where they were.
    a.mov(RDI, RT);
    a.imm(RAX, Address::of3(native::iterate_at).word());
    a.jmp_reg(RAX);
    start
}

/// The type of what `step` makes.
///
/// # Safety
/// `at` is where it is.
pub unsafe fn as_helper(at: *const u8) -> CallHelper {
    // SAFETY: by the contract; `step` keeps to the convention.
    unsafe { std::mem::transmute::<*const u8, CallHelper>(at) }
}

/// `Yield` at index `pc` in code with this many registers, if optimized code
/// waits for the value, that is after `step` or `iterate_at`; `ret` is `Shared::ret`. Falls through, with nothing
/// done, if not.
pub fn stop(a: &mut Asm, i: Instr, pc: usize, registers: u32, ret: *const u8) {
    // `yield*` hands on result objects, which have to be looked into.
    if i.x() & 2 != 0 {
        return;
    }
    let mut slow = Vec::new();
    a.load(RCX, rt(at::RT_FRAME));
    a.cmp_mem32_imm(of(RCX, at::FRAME_FLAGS), frame_flag::RESUMED as i32);
    slow.push(a.jcc(C::Ne));
    a.load(RDX, Mem::at(RCX, at::FRAME_NATIVE_PC as i32 - FRAME));
    a.test(true, RDX, RDX);
    slow.push(a.jcc(C::E));
    a.load(R9, of(RCX, at::FRAME_COROUTINE));
    a.load(RSI, of(R9, at::COROUTINE_REGISTERS));
    let count = registers as i32 + at::LINKAGE as i32;
    let from = |k: i32| Mem::at(BASE, (k - at::LINKAGE as i32) * 8);
    const MANY: i32 = 24;
    if count <= MANY {
        for k in (0..count - 1).step_by(2) {
            a.movupd_load(0, from(k));
            a.movupd_store(Mem::at(RSI, k * 8), 0);
        }
        if count % 2 != 0 {
            a.load(RAX, from(count - 1));
            a.store(Mem::at(RSI, count * 8 - 8), RAX);
        }
    } else {
        a.imm(RDI, count as u64);
        let one = a.pos();
        a.load(RAX, Mem::idx(BASE, RDI, 8, -8 - at::LINKAGE as i32 * 8));
        a.store(Mem::idx(RSI, RDI, 8, -8), RAX);
        a.alu_imm(Alu::Sub, true, RDI, 1);
        let more = a.jcc(C::Ne);
        a.patch(more, one);
    }
    a.store32_imm(of(R9, at::COROUTINE_PC), pc as i32 + 1);
    a.imm(RAX, i.a() as u64);
    a.store16(of(R9, at::COROUTINE_RESUME), RAX);
    a.store8_imm(of(R9, at::COROUTINE_RAW_THROW), (i.x() & 1 != 0) as u8);
    a.store8_imm(of(R9, at::COROUTINE_RAW_RESULT), 0);
    a.store8_imm(of(R9, at::COROUTINE_STATE), at::YIELDED);
    a.load(RAX, Mem::at(BASE, i.b() as i32 * 8));
    a.load32(RSI, of(RCX, at::FRAME_RESULT));
    // As a return: the caller's frame is the newest again.
    a.alu_imm(Alu::Sub, true, RCX, FRAME);
    a.load(RDI, of(RCX, at::FRAME_BASE));
    a.store(Mem::idx(RDI, RSI, 8, 0), RAX);
    a.store(rt(at::RT_FRAME), RCX);
    a.cmp_mem(RDX, Mem::at(RSP, 0));
    let unlinked = a.jcc(C::Ne);
    a.ret();
    let here = a.pos();
    a.patch(unlinked, here);
    a.imm(RSI, ret as u64);
    a.jmp_reg(RSI);
    let here = a.pos();
    slow.into_iter().for_each(|jump| a.patch(jump, here));
}
