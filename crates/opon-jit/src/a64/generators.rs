//! Going on with a generator, and stopping it, in ARM64 code. What it does and
//! why is told in `generators.rs`, the same for x86-64: change both.

use super::asm::*;
use opon_bytecode::isa::Instr;
use opon_vm::cell::Kind;
use opon_vm::interp::frame_flag;
use opon_vm::machine::{Address, CallHelper};
use opon_vm::native::{self, layout as at};
use opon_vm::value::Value;

const BASE: u8 = 19;
const RT: u8 = 20;
const NOT_CELL: u8 = 22;
const LINKAGE: i32 = at::LINKAGE as i32 * 8;

fn rt(field: usize) -> Mem {
    Mem::at(RT, field as i32)
}
fn of(base: u8, field: usize) -> Mem {
    Mem::at(base, field as i32)
}
/// Where the saved registers of a coroutine are.
fn registers_of(a: &mut Asm, dst: u8, coroutine: u8) {
    a.load(dst, of(coroutine, at::COROUTINE_REGISTERS));
}
/// Whether the coroutine has arguments of its own.
fn has_arguments(a: &mut Asm, scratch: u8, coroutine: u8) -> usize {
    a.load(scratch, of(coroutine, at::COROUTINE_ARG_COUNT));
    a.jump_if(If::NonZero(true, scratch))
}

/// Writes a function that can be called for `native::iterate_at`: with the
/// runtime, the instruction and where to return to. Returns its place.
pub fn step(a: &mut Asm) -> usize {
    let start = a.pos();
    let mut slow = Vec::new();
    // x3: the caller's frame; x4: the iterator, and its `next`, in the registers
    // from `b` on.
    a.load_as(Move::U16, 12, Mem::at(1, 4));
    a.load(3, rt(at::RT_FRAME));
    a.load(4, of(3, at::FRAME_BASE));
    a.lea(4, Mem::idx(4, 12, 8, 0));
    a.load(5, Mem::at(4, 0));
    a.test(true, 5, NOT_CELL);
    slow.push(a.jump_if(C::Ne));
    a.load8(12, of(5, at::CELL_KIND));
    a.cmp_imm(false, 12, Kind::Generator as i64);
    slow.push(a.jump_if(C::Ne));
    a.load(12, rt(at::RT_REALM));
    a.load(12, of(12, at::REALM_GENERATOR_NEXT));
    a.load(13, Mem::at(4, 8));
    a.cmp(true, 12, 13);
    slow.push(a.jump_if(C::Ne));
    // x6: the coroutine; x7: its code; x8: the machine code of that.
    a.load(6, of(5, at::GENERATOR_COROUTINE));
    a.load8(12, of(6, at::COROUTINE_STATE));
    a.cmp_imm(false, 12, at::YIELDED as i64);
    slow.push(a.jump_if(C::Ne));
    slow.push(has_arguments(a, 12, 6));
    a.load(7, of(6, at::COROUTINE_CODE));
    a.load(8, of(7, at::CODE_NATIVE));
    slow.push(a.jump_if(If::Zero(true, 8)));
    // x9: the new top; x10: the new frame; x11: where the registers go.
    a.load32(9, of(7, at::CODE_REGISTERS));
    a.load(11, rt(at::RT_TOP));
    a.lea(9, Mem::idx(11, 9, 8, LINKAGE));
    a.load(12, rt(at::RT_TOP_LIMIT));
    a.cmp(true, 9, 12);
    slow.push(a.jump_if(C::Hs));
    a.add_imm(true, 10, 3, at::FRAME_SIZE as i64);
    a.load(12, rt(at::RT_FRAME_LIMIT));
    a.cmp(true, 10, 12);
    slow.push(a.jump_if(C::Hs));
    // `Runtime::tick` has to see the last of it go.
    a.load32(12, rt(at::RT_FUEL));
    a.cmp_imm(false, 12, 1);
    slow.push(a.jump_if(C::Ls));
    a.add_imm(false, 12, 12, -1);
    a.store32(rt(at::RT_FUEL), 12);

    // Nothing can go wrong any more. `stop` puts the value into the register
    // that the frame names, `a`; the optimizer counts on finding it there. The
    // flags are the upper half of that word.
    a.load_as(Move::U16, 12, Mem::at(1, 2));
    a.logic_imm(Logic::Or, true, 12, 12, (frame_flag::RESUMED as u64) << 32);
    a.store(of(10, at::FRAME_RESULT), 12);
    // The caller waits behind its instruction.
    a.add_imm(true, 12, 1, size_of::<Instr>() as i64);
    a.store(of(3, at::FRAME_PC), 12);
    a.store(of(3, at::FRAME_NATIVE_PC), 2);
    a.store(rt(at::RT_TOP), 9);
    // x13: where they are; x14: how many bytes. An odd one, the last, goes first,
    // and then there are two at least: the callee and `this`.
    registers_of(a, 13, 6);
    a.sub(true, 14, 9, 11);
    let even = a.jump_if(If::Clear(14, 3));
    a.add_imm(true, 14, 14, -8);
    a.load(4, Mem::idx(13, 14, 1, 0));
    a.store(Mem::idx(11, 14, 1, 0), 4);
    let here = a.pos();
    a.patch(even, here);
    a.mov(12, 11);
    copy_pairs(a, 12, 13, 14, (4, 5));
    // What the `yield` evaluates to, and that `next` was called.
    a.load_as(Move::U16, 12, of(6, at::COROUTINE_RESUME));
    a.lea(12, Mem::idx(11, 12, 8, LINKAGE));
    a.imm(13, Value::UNDEFINED.0);
    a.store(Mem::at(12, 0), 13);
    a.imm(13, at::RESUMED_BY_NEXT.0);
    a.store(Mem::at(12, 8), 13);

    a.store(of(10, at::FRAME_CODE), 7);
    a.store(of(10, at::FRAME_ARGS), 11);
    a.store32(of(10, at::FRAME_ARGC), ZR);
    a.add_imm(true, 12, 11, LINKAGE as i64);
    a.store(of(10, at::FRAME_BASE), 12);
    a.store(of(10, at::FRAME_NATIVE_PC), ZR);
    a.load(12, of(6, at::COROUTINE_NEW_TARGET));
    a.store(of(10, at::FRAME_NEW_TARGET), 12);
    a.store(of(10, at::FRAME_COROUTINE), 6);
    a.store(rt(at::RT_FRAME), 10);
    a.load(12, of(7, at::CODE_REALM));
    a.store(rt(at::RT_REALM), 12);
    a.imm(12, at::RUNNING as u64);
    a.store8(of(6, at::COROUTINE_STATE), 12);
    // Where the code goes on, and that it is to be called.
    a.load32(12, of(6, at::COROUTINE_PC));
    a.load(13, of(7, at::CODE_NATIVE_ENTRIES));
    a.load32(13, Mem::idx(13, 12, 4, 0));
    a.add(true, 0, 13, 8);
    a.imm(1, 1);
    a.ret(LR);

    let here = a.pos();
    slow.into_iter().for_each(|jump| a.patch(jump, here));
    // The arguments are still where they were.
    a.imm(16, Address::of3(native::iterate_at).word());
    a.jump_reg(16);
    start
}

/// Copies `bytes`, a multiple of 16 and not 0, from `from` to `to`. Changes all
/// five registers.
fn copy_pairs(a: &mut Asm, to: u8, from: u8, bytes: u8, (x, y): (u8, u8)) {
    let pair = a.pos();
    a.load_pair(x, y, from, 0);
    a.add_imm(true, from, from, 16);
    a.store_pair(to, 0, x, y);
    a.add_imm(true, to, to, 16);
    a.subs_imm(true, bytes, bytes, 16);
    let more = a.jump_if(C::Ne);
    a.patch(more, pair);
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
/// waits for the value, that is after `step` or `iterate_at`. Falls through,
/// with nothing done, if not.
pub fn stop(a: &mut Asm, i: Instr, pc: usize, registers: u32) {
    // `yield*` hands on result objects, which have to be looked into.
    if i.x() & 2 != 0 {
        return;
    }
    let mut slow = Vec::new();
    a.load(1, rt(at::RT_FRAME));
    a.load32(3, of(1, at::FRAME_FLAGS));
    a.cmp_imm(false, 3, frame_flag::RESUMED as i64);
    slow.push(a.jump_if(C::Ne));
    let caller = at::FRAME_NATIVE_PC as i32 - at::FRAME_SIZE as i32;
    a.load(2, Mem::at(1, caller));
    slow.push(a.jump_if(If::Zero(true, 2)));
    a.load(6, of(1, at::FRAME_COROUTINE));
    registers_of(a, 5, 6);
    let count = registers as i32 + at::LINKAGE as i32;
    if count % 2 != 0 {
        a.load(3, Mem::at(BASE, (count - 1) * 8 - LINKAGE));
        a.store(Mem::at(5, (count - 1) * 8), 3);
    }
    const MANY: i32 = 24;
    if count <= MANY {
        for k in (0..count - 1).step_by(2) {
            a.load_pair(3, 4, BASE, k * 8 - LINKAGE);
            a.store_pair(5, k * 8, 3, 4);
        }
    } else {
        a.add_imm(true, 7, BASE, -LINKAGE as i64);
        a.imm(8, (count & !1) as u64 * 8);
        copy_pairs(a, 5, 7, 8, (3, 4));
    }
    a.imm(3, pc as u64 + 1);
    a.store32(of(6, at::COROUTINE_PC), 3);
    a.imm(3, i.a() as u64);
    a.store_as(Move::U16, of(6, at::COROUTINE_RESUME), 3);
    a.imm(3, (i.x() & 1) as u64);
    a.store8(of(6, at::COROUTINE_RAW_THROW), 3);
    a.store8(of(6, at::COROUTINE_RAW_RESULT), ZR);
    a.imm(3, at::YIELDED as u64);
    a.store8(of(6, at::COROUTINE_STATE), 3);
    a.load(0, Mem::at(BASE, i.b() as i32 * 8));
    a.load32(3, of(1, at::FRAME_RESULT));
    // As a return: the caller's frame is the newest again.
    a.add_imm(true, 1, 1, -(at::FRAME_SIZE as i64));
    a.load(4, of(1, at::FRAME_BASE));
    a.store(Mem::idx(4, 3, 8, 0), 0);
    a.store(rt(at::RT_FRAME), 1);
    a.ret(2);
    let here = a.pos();
    slow.into_iter().for_each(|jump| a.patch(jump, here));
}
