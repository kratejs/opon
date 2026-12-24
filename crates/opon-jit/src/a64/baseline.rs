//! The baseline tier for ARM64: the same templates as in `crate::baseline`,
//! which has the words on what they rely on. An instruction without a template
//! here goes to the interpreter's `step`.
//!
//! Fixed machine registers: `x19` the frame's registers, `x20` the runtime,
//! `x21` the number tag, `x22` the bits no cell pointer has. All others are
//! scratch between instructions, `x17` for the assembler. `x18` belongs to the
//! system.
//!
//! **Calls** are made with `blr`, and returns with `ret` to `Frame::native_pc`.
//! `ret` may go anywhere: the processor's guess is the instruction after the
//! last `blr`, and a wrong one costs time only. So nothing has to be compared,
//! nothing grows with the depth of calls, and the stack pointer never moves
//! between `enter` and its exits.

use super::asm::*;
use super::{generators, stubs};
use crate::memory::{Block, CodeMemory};
use crate::tiers::{Counters, Made, Shared};
use opon_bytecode::isa::{Instr, Op, seen, seen_index};
use opon_vm::cell::{Kind, flag};
use opon_vm::code::{Callees, Code, IcKind};
use opon_vm::interp::{LINKAGE, frame_flag};
use opon_vm::machine::{Address, CallHelper, Fn2, Helper, machine};
use opon_vm::native::{self, Stubs, layout as at};
use opon_vm::object::{Internal, Object};
use opon_vm::value::{NOT_CELL_MASK, NUMBER_TAG};
use opon_vm::{Runtime, Value};
use std::cell::RefCell;
use std::rc::Rc;

pub const BASE: u8 = 19;
pub const RT: u8 = 20;
pub const TAG: u8 = 21;
pub const NOT_CELL: u8 = 22;
/// For the addresses of functions that are called.
const TARGET: u8 = 16;

/// Spill slots of the optimizing tier, at the stack pointer. They are shared by
/// all functions that run in one entry, so nothing in them survives a call.
pub const SPILL_SLOTS: usize = 128;
const SPILLS: i32 = SPILL_SLOTS as i32 * 8;
/// `x29`, `x30`, `x19` to `x28` and `d8` to `d15`.
const SAVED: i32 = 20 * 8;

/// The first `Code::entry`: see `native::cold_entry`. It is part of the
/// program, so that code which is older than the other stubs has it too.
#[unsafe(naked)]
#[machine]
pub unsafe fn cold() {
    // `x20` is `RT`. `x30` is not needed: returns go by the frame.
    std::arch::naked_asm!(
        "mov x0, x20",
        "bl {}",
        "br x0",
        sym native::cold_entry,
    )
}

fn rt(offset: usize) -> Mem {
    Mem::at(RT, offset as i32)
}

/// Goes on at the address in `x0` with the newest frame.
fn resume(a: &mut Asm) {
    a.load(1, rt(at::RT_FRAME));
    a.load(BASE, Mem::at(1, at::FRAME_BASE as i32));
    a.jump_reg(0);
}

/// Sets the runtime's `top` and realm for the frame in `x1`, whose registers
/// are in `x3`. The code's address is in `x4`.
fn set_top_and_realm(a: &mut Asm) {
    a.load32(5, Mem::at(4, at::CODE_REGISTERS as i32));
    a.lea(5, Mem::idx(3, 5, 8, 0));
    a.store(rt(at::RT_TOP), 5);
    a.load(5, Mem::at(4, at::CODE_REALM as i32));
    a.store(rt(at::RT_REALM), 5);
}

/// How Windows gets from machine code to the Rust function that called it: a
/// record of `.xdata`, as LLVM makes it for the prologue in `make_stubs`. One
/// does for all code: `x29` is the same from `enter` on until it returns, so any
/// place counts as the body of one large function. (Only the first few
/// instructions of a chunk count as the prologue. Nothing there can fail.)
pub const UNWIND_INFO: &[u8] = &describe::<24>(&[
    0xC0, 0x40, // sub sp, sp, #1024
    0xE1, // mov x29, sp
    0xD9, 0x92, 0xD9, 0x10, 0xD8, 0x8E, 0xD8, 0x0C, // d14, d12, d10, d8
    0xE6, 0xE6, 0xE6, 0xE6, 0xC8, 0x02, // the pairs after x19, and that
    0x40, // stp x29, x30, [sp]
    0x0A, // sub sp, sp, #160
    0xE4,
]);
/// The same for code of regular expressions: see `like_x64::Asm::enter`.
pub const UNWIND_REGEXP: &[u8] = &describe::<8>(&[
    0xE1, // mov x29, sp
    0x81, // stp x29, x30, [sp, #-16]!
    0xE4, 0xE3,
]);
/// A record with the largest length there is, no epilogue and these codes.
const fn describe<const LEN: usize>(codes: &[u8]) -> [u8; LEN] {
    assert!(codes.len() + 4 == LEN && LEN.is_multiple_of(4));
    let head = (0x3FFFFu32 | (codes.len() as u32 / 4) << 27).to_le_bytes();
    let mut info = [0; LEN];
    let mut i = 0;
    while i < LEN {
        info[i] = if i < 4 { head[i] } else { codes[i - 4] };
        i += 1;
    }
    info
}
const _: () = assert!(SPILLS == 1024 && SAVED == 160, "see UNWIND_INFO");

/// The code that all functions share, and the entry and exits of machine code.
pub fn make_stubs(memory: &Rc<RefCell<CodeMemory>>) -> Option<(Shared, Stubs, Block)> {
    let mut a = Asm::default();
    // A frame as the system's tools know it: `x29` stays on it while machine
    // code runs.
    a.add_imm(true, SP, SP, -(SAVED as i64));
    a.store_pair(SP, 0, FP, LR);
    for i in 0..5 {
        a.store_pair(SP, 16 + 16 * i, 19 + 2 * i as u8, 20 + 2 * i as u8);
    }
    for i in 0..4 {
        a.store_pair_float(SP, 96 + 16 * i, 8 + 2 * i as u8, 9 + 2 * i as u8);
    }
    a.mov_sp(FP, SP);
    a.add_imm(true, SP, SP, -(SPILLS as i64));
    a.mov(RT, 0);
    a.imm(TAG, NUMBER_TAG);
    a.imm(NOT_CELL, NOT_CELL_MASK);
    a.mov(0, 1);
    let resume_at = a.pos();
    resume(&mut a);

    let go_on = a.pos();
    a.imm(0, 0);
    let leave = a.pos();
    a.mov_sp(SP, FP);
    for i in 0..5 {
        a.load_pair(19 + 2 * i as u8, 20 + 2 * i as u8, SP, 16 + 16 * i);
    }
    for i in 0..4 {
        a.load_pair_float(8 + 2 * i as u8, 9 + 2 * i as u8, SP, 96 + 16 * i);
    }
    a.load_pair(FP, LR, SP, 0);
    a.add_imm(true, SP, SP, SAVED as i64);
    a.ret(LR);
    let returned = a.pos();
    a.imm(0, 1);
    let jump = a.jump();
    a.patch(jump, leave);

    let entry_ret = a.pos();
    a.store(rt(at::RT_NATIVE_VALUE), 0);
    a.add_imm(true, 1, 1, -(at::FRAME_SIZE as i64));
    a.store(rt(at::RT_FRAME), 1);
    // The frame below all others has no code.
    a.load(4, Mem::at(1, at::FRAME_CODE as i32));
    let outermost = a.jump_if(If::Zero(true, 4));
    a.load(3, Mem::at(1, at::FRAME_BASE as i32));
    set_top_and_realm(&mut a);
    let here = a.pos();
    a.patch(outermost, here);
    a.imm(0, 2);
    let jump = a.jump();
    a.patch(jump, leave);

    // The interpreter made the call: it goes on with the result in place.
    let ret = a.pos();
    // The popped frame still says where the result goes.
    let result = (at::FRAME_SIZE + at::FRAME_RESULT) as i32;
    a.load32(5, Mem::at(1, result));
    a.load(3, Mem::at(1, at::FRAME_BASE as i32));
    a.store(Mem::idx(3, 5, 8, 0), 0);
    a.load(4, Mem::at(1, at::FRAME_CODE as i32));
    set_top_and_realm(&mut a);
    let jump = a.jump();
    a.patch(jump, go_on);

    let deliver = a.pos();
    a.load(0, rt(at::RT_NATIVE_VALUE));
    a.load(1, rt(at::RT_FRAME));
    a.load(2, Mem::at(1, at::FRAME_NATIVE_PC as i32));
    let interpreted = a.jump_if(If::Zero(true, 2));
    a.patch(interpreted, ret);
    a.ret(2);

    let small = stubs::emit(&mut a);
    let iterate = generators::step(&mut a);

    let entry = CodeMemory::install(memory, &a.code)?;
    // SAFETY: offsets inside the block; the code follows the signature.
    let (stubs, shared) = unsafe {
        let mut stubs = Stubs {
            enter: Some(std::mem::transmute::<
                *mut u8,
                Fn2<*mut Runtime, *const u8, u64>,
            >(entry.ptr)),
            go_on: entry.ptr.add(go_on),
            returned: entry.ptr.add(returned),
            cold: cold as *const () as *const u8,
            deliver: entry.ptr.add(deliver),
            ..Stubs::default()
        };
        small.fill(&mut stubs, entry.ptr);
        let shared = Shared {
            resume: entry.ptr.add(resume_at),
            ret: entry.ptr.add(ret),
            entry_ret: entry.ptr.add(entry_ret),
            deliver: entry.ptr.add(deliver),
            iterate: Address::of3(generators::as_helper(entry.ptr.add(iterate))),
        };
        (stubs, shared)
    };
    Some((shared, stubs, entry))
}

/// Code for the unusual case of an instruction, placed after everything else.
struct Slow {
    from: Vec<usize>,
    index: usize,
    helper: Helper,
}
/// A call that cannot be made in place. The result is expected at `back`.
struct SlowCall {
    from: Vec<usize>,
    index: usize,
    helper: CallHelper,
    back: usize,
}
/// No fuel left before going back to the instruction `target`.
struct Refuel {
    from: usize,
    target: usize,
    back: usize,
}

/// Compiles a function that counts itself in `counters`.
pub fn compile(code: Internal<Code>, shared: Shared, counters: &Counters) -> Option<Made> {
    // Rare cases are at the end, so jumps are about as long as the code: some
    // 60 to 100 bytes for each instruction.
    let mut reach = match code.instructions.len() {
        0..300 => Reach::Near,
        300..8000 => Reach::Middle,
        _ => Reach::Far,
    };
    loop {
        let mut c = Compiler::new(code, shared, counters, reach);
        c.run();
        if !c.a.failed {
            return Some(Made {
                code: c.a.code,
                entries: c.entries,
                returns: c.returns,
                callees: c.callees,
                natives: c.natives,
            });
        }
        reach = reach.next()?;
    }
}

struct Compiler<'a> {
    a: Asm,
    code: Internal<Code>,
    shared: Shared,
    entries: Vec<u32>,
    /// Where callees return to, by the call.
    returns: Vec<(u32, u32)>,
    callees: Vec<Internal<Code>>,
    natives: Vec<Object>,
    counters: &'a Counters,
    /// Jumps that count down to being optimized: patch position and target.
    hot: Vec<(usize, usize)>,
    /// Jumps to instructions: patch position and target.
    jumps: Vec<(usize, usize)>,
    slow: Vec<Slow>,
    slow_calls: Vec<SlowCall>,
    refuel: Vec<Refuel>,
    /// Jumps to the code that continues at the address in `x0`.
    tails: Vec<usize>,
    /// Returns to callers that the interpreter runs: see `Shared::ret`.
    interpreted: Vec<usize>,
    index: usize,
    /// Jumps to the slow case of the current instruction.
    bail: Vec<usize>,
}

fn reg(i: usize) -> Mem {
    Mem::at(BASE, i as i32 * 8)
}

impl Compiler<'_> {
    fn new(
        code: Internal<Code>,
        shared: Shared,
        counters: &Counters,
        reach: Reach,
    ) -> Compiler<'_> {
        Compiler {
            a: Asm::new(reach),
            code,
            shared,
            entries: Vec::with_capacity(code.instructions.len()),
            returns: Vec::new(),
            callees: Vec::new(),
            natives: Vec::new(),
            counters,
            hot: Vec::new(),
            jumps: Vec::new(),
            slow: Vec::new(),
            slow_calls: Vec::new(),
            refuel: Vec::new(),
            tails: Vec::new(),
            interpreted: Vec::new(),
            index: 0,
            bail: Vec::new(),
        }
    }

    fn pc(&self, index: usize) -> u64 {
        // SAFETY: an instruction of the code, or one past the last.
        unsafe { self.code.instructions.as_ptr().add(index) as u64 }
    }

    fn run(&mut self) {
        let code = self.code;
        self.count(true, 0);
        for index in 0..code.instructions.len() {
            self.entries.push(self.a.pos() as u32);
            self.index = index;
            let i = code.instructions[index];
            if i.op() != Op::Extra {
                self.instruction(i);
                debug_assert!(self.bail.is_empty(), "{i:?} left a bail-out unbound");
            }
        }
        for slow in std::mem::take(&mut self.slow) {
            let here = self.a.pos();
            slow.from.iter().for_each(|&at| self.a.patch(at, here));
            self.index = slow.index;
            let i = code.instructions[slow.index];
            if matches!(i.op(), Op::GetProp | Op::GetMethod | Op::PutProp) {
                self.probe(i);
            }
            if i.op() == Op::Add && i.x() & seen::STRING != 0 {
                self.probe_strings(i);
            }
            self.call_helper(slow.helper);
            let next = self.a.jump();
            self.jumps.push((next, self.next_index()));
        }
        for call in std::mem::take(&mut self.slow_calls) {
            call.from.into_iter().for_each(|at| self.patch_here(at));
            self.index = call.index;
            self.call_by_helper(call.helper);
            let done = self.a.jump();
            self.a.patch(done, call.back);
        }
        for Refuel { from, target, back } in std::mem::take(&mut self.refuel) {
            self.patch_here(from);
            self.a.mov(0, RT);
            let pc = self.pc(target);
            self.a.imm(1, pc);
            self.call_rust(Address::of2(native::fuel));
            let tail = self.a.jump_if(If::NonZero(true, 0));
            self.tails.push(tail);
            let more = self.a.jump();
            self.a.patch(more, back);
        }
        for (at, target) in std::mem::take(&mut self.hot) {
            self.patch_here(at);
            self.a.mov(0, RT);
            let pc = self.pc(target);
            self.a.imm(1, pc);
            self.call_rust(Address::of2(native::tier_up));
            let next = self.a.jump_if(If::Zero(true, 0));
            self.jumps.push((next, target));
            let tail = self.a.jump();
            self.tails.push(tail);
        }
        let tail = self.a.pos();
        for at in std::mem::take(&mut self.tails) {
            self.a.patch(at, tail);
        }
        resume(&mut self.a);
        let interpreted = std::mem::take(&mut self.interpreted);
        interpreted.into_iter().for_each(|at| self.patch_here(at));
        self.jump_to(self.shared.ret);
        // Nothing follows the last instruction, which always leaves.
        let trap = self.a.pos();
        self.a.trap();
        for (at, target) in std::mem::take(&mut self.jumps) {
            let target = self.entries.get(target).map_or(trap, |&e| e as usize);
            self.a.patch(at, target);
        }
    }

    fn next_index(&self) -> usize {
        self.index + 1 + self.code.instructions[self.index].op().has_extra() as usize
    }

    // --- Pieces ---------------------------------------------------------------------

    fn call_rust(&mut self, address: Address) {
        self.a.imm(TARGET, address.word());
        self.a.call_reg(TARGET);
    }
    fn jump_to(&mut self, shared: *const u8) {
        self.a.imm(TARGET, shared as u64);
        self.a.jump_reg(TARGET);
    }

    /// Calls a helper for the current instruction and follows its answer.
    fn call_helper(&mut self, helper: Helper) {
        self.a.mov(0, RT);
        let pc = self.pc(self.index);
        self.a.imm(1, pc);
        self.call_rust(Address::of2(helper));
        let tail = self.a.jump_if(If::NonZero(true, 0));
        self.tails.push(tail);
    }

    fn bail_if(&mut self, when: impl Into<If>) {
        let at = self.a.jump_if(when);
        self.bail.push(at);
    }
    /// Sends the bail-outs so far to `helper`, which does the whole
    /// instruction.
    fn otherwise(&mut self, helper: Helper) {
        let from = std::mem::take(&mut self.bail);
        self.slow.push(Slow {
            from,
            index: self.index,
            helper,
        });
    }

    /// Bails out unless `r` holds an int32.
    fn need_int(&mut self, r: u8) {
        self.a.cmp(true, r, TAG);
        self.bail_if(C::Lo);
    }
    /// Compares so that `Lo` holds unless both registers hold an int32.
    fn both_ints(&mut self, a: u8, b: u8) {
        self.a.cmp(true, a, TAG);
        self.a.ccmp(true, b, TAG, 0, C::Hs);
    }
    /// Bails out unless `r` holds a cell. The empty value counts as one; it
    /// never gets here.
    fn need_cell(&mut self, r: u8) {
        self.a.test(true, r, NOT_CELL);
        self.bail_if(C::Ne);
    }
    /// Moves the number in `r` to the float register `x`; bails out if it is
    /// none. Clobbers `r`.
    fn load_double(&mut self, x: u8, r: u8) {
        self.a.cmp(true, r, TAG);
        let int = self.a.jump_if(C::Hs);
        self.a.test(true, r, TAG);
        self.bail_if(C::Eq);
        // Adding the tag takes off the double offset, modulo 2^64.
        self.a.add(true, r, r, TAG);
        self.a.float_of_bits(x, r);
        let done = self.a.jump();
        self.patch_here(int);
        self.a.float_of_int(false, x, r);
        self.patch_here(done);
    }
    /// Stores a double; bails out on NaN, which has one fixed encoding.
    /// Clobbers `x3`.
    fn store_double(&mut self, dst: usize, x: u8) {
        self.a.fcmp(x, x);
        self.bail_if(C::Vs);
        self.a.bits_of(3, x);
        self.a.sub(true, 3, 3, TAG);
        self.a.store(reg(dst), 3);
    }
    fn patch_here(&mut self, at: usize) {
        let here = self.a.pos();
        self.a.patch(at, here);
    }
    /// Stores the int in `r`, whose upper half is zero.
    fn store_int(&mut self, dst: usize, r: u8) {
        self.a.logic(Logic::Or, true, r, r, TAG);
        self.a.store(reg(dst), r);
    }
    /// Stores the 0 or 1 in `r` as a boolean.
    fn store_bool(&mut self, dst: usize, r: u8) {
        self.a.logic_imm(Logic::Or, true, r, r, Value::FALSE.0);
        self.a.store(reg(dst), r);
    }
    /// `dec dword [m]`. Returns the jump taken when it comes to zero. Clobbers
    /// `x9`.
    fn count_down(&mut self, m: Mem) -> usize {
        self.a.load32(9, m);
        self.a.add_imm(false, 9, 9, -1);
        self.a.store32(m, 9);
        self.a.jump_if(If::Zero(false, 9))
    }

    /// Counts a call, or a round of a loop that goes on at `target`.
    fn count(&mut self, is_call: bool, target: usize) {
        let counter = if is_call {
            &*self.counters.calls
        } else {
            self.counters.of(target)
        };
        self.a.imm(10, counter.as_ptr() as u64);
        let hot = self.count_down(Mem::at(10, 0));
        self.hot.push((hot, target));
    }

    /// Jumps to another instruction, paying for going back.
    fn go(&mut self, offset: i32) {
        let target = (self.index as i64 + 1 + offset as i64) as usize;
        if offset < 0 {
            let from = self.count_down(rt(at::RT_FUEL));
            let back = self.a.pos();
            self.refuel.push(Refuel { from, target, back });
            self.count(false, target);
        }
        let at = self.a.jump();
        self.jumps.push((at, target));
    }
    /// Jumps when a condition holds.
    fn go_if(&mut self, when: impl Into<If>, offset: i32) {
        let when = when.into();
        if offset < 0 {
            let skip = self.a.jump_if(when.negate());
            self.go(offset);
            self.patch_here(skip);
        } else {
            let at = self.a.jump_if(when);
            self.jumps
                .push((at, (self.index as i64 + 1 + offset as i64) as usize));
        }
    }

    // --- Instructions ---------------------------------------------------------------

    fn instruction(&mut self, i: Instr) {
        use Op::*;
        let (a, b) = (i.a(), i.b());
        match i.op() {
            Mov => {
                self.a.load(0, reg(b));
                self.a.store(reg(a), 0);
            }
            LoadInt => self.store_constant(a, Value::int(i.imm())),
            LoadConst => self.store_constant(a, self.code.constants[i.imm() as usize]),
            LoadSpecial => {
                self.a.imm(0, i.imm() as u64);
                self.fill(a, i.x() as usize + 1, 0);
            }
            LoadThis => {
                self.a.load(0, Mem::at(BASE, -8));
                self.a.store(reg(a), 0);
            }
            LoadCallee => {
                self.a.load(0, Mem::at(BASE, -16));
                self.a.store(reg(a), 0);
            }
            LoadScope => {
                self.a.load(0, Mem::at(BASE, -16));
                self.a.load(0, Mem::at(0, at::FUNCTION_SCOPE as i32));
                self.a.store(reg(a), 0);
            }

            Add | AddI => self.arithmetic(i, F2::Add, i.op() == AddI),
            Sub | SubI => self.arithmetic(i, F2::Sub, i.op() == SubI),
            Mul | MulI => self.arithmetic(i, F2::Mul, i.op() == MulI),
            Div => {
                self.a.load(0, reg(b));
                self.a.load(1, reg(i.c()));
                self.load_double(0, 0);
                self.load_double(1, 1);
                self.a.float2(F2::Div, 0, 0, 1);
                self.store_double(a, 0);
                self.note(seen::DOUBLE);
                self.otherwise(native::step);
            }
            Mod => {
                self.a.load(0, reg(b));
                self.a.load(1, reg(i.c()));
                self.both_ints(0, 1);
                self.bail_if(C::Lo);
                // Non-negative by positive: no overflow and no -0.
                self.bail_if(If::Set(0, 31));
                self.a.cmp_imm(false, 1, 0);
                self.bail_if(C::Le);
                self.a.udiv(false, 2, 0, 1);
                self.a.msub(false, 2, 2, 1, 0);
                self.store_int(a, 2);
                self.note(seen::INT);
                self.otherwise(native::step);
            }
            BitAnd | BitAndI => self.bitwise(i, Logic::And, i.op() == BitAndI),
            BitOr | BitOrI => self.bitwise(i, Logic::Or, i.op() == BitOrI),
            BitXor => self.bitwise(i, Logic::Xor, false),
            Shl | ShlI => self.shift(i, Shift::Lsl, i.op() == ShlI),
            Shr | ShrI => self.shift(i, Shift::Asr, i.op() == ShrI),
            UShr | UShrI => self.shift(i, Shift::Lsr, i.op() == UShrI),
            Inc | Dec => {
                let by = if i.op() == Inc { 1 } else { -1 };
                self.a.load(0, reg(b));
                self.a.cmp(true, 0, TAG);
                let double = self.a.jump_if(C::Lo);
                self.a.adds_imm(false, 0, 0, by);
                self.bail_if(C::Vs);
                self.store_int(a, 0);
                self.note(seen::INT);
                let done = self.a.jump();
                self.patch_here(double);
                self.note(seen::DOUBLE);
                self.load_double(0, 0);
                self.a.float_imm(1, (by as f64).to_bits());
                self.a.float2(F2::Add, 0, 0, 1);
                self.store_double(a, 0);
                self.patch_here(done);
                self.otherwise(native::step);
            }
            ToNumber | ToNumeric => {
                self.a.load(0, reg(b));
                self.a.test(true, 0, TAG);
                self.bail_if(C::Eq);
                self.a.store(reg(a), 0);
                self.otherwise(native::step);
            }
            BitNot => {
                self.a.load(0, reg(b));
                self.need_int(0);
                self.a.not(false, 0, 0);
                self.store_int(a, 0);
                self.note(seen::INT);
                self.otherwise(native::step);
            }

            Not => {
                self.truth(b);
                self.a.logic_imm(Logic::Xor, false, 1, 1, 1);
                self.store_bool(a, 1);
            }
            StrictEq | StrictNe => {
                self.a.load(0, reg(b));
                self.a.load(1, reg(i.c()));
                self.strict_equality();
                if i.op() == StrictNe {
                    self.a.logic_imm(Logic::Xor, false, 0, 0, 1);
                }
                self.store_bool(a, 0);
            }
            Lt | Le | Gt | Ge => {
                self.a.load(0, reg(b));
                self.a.load(1, reg(i.c()));
                let compare = match i.op() {
                    Lt => Compare::Lt,
                    Le => Compare::Le,
                    Gt => Compare::Gt,
                    _ => Compare::Ge,
                };
                let double = self.need_ints(false);
                self.a.cmp(false, 0, 1);
                self.a.cset(2, compare.int());
                if let Some(double) = double {
                    let done = self.a.jump();
                    self.patch_here(double);
                    self.compare_doubles();
                    self.a.cset(2, compare.double());
                    self.patch_here(done);
                }
                self.store_bool(a, 2);
                self.otherwise(native::step);
            }

            Jmp => self.go(i.imm()),
            JTrue => {
                self.truth(a);
                self.go_if(If::NonZero(false, 1), i.imm());
            }
            JFalse => {
                self.truth(a);
                self.go_if(If::Zero(false, 1), i.imm());
            }
            JNullish | JNotNullish => {
                self.a.load(0, reg(a));
                self.a.logic_imm(Logic::And, true, 0, 0, !8);
                self.a.cmp_imm(true, 0, Value::NULL.0 as i64);
                let cc = if i.op() == JNullish { C::Eq } else { C::Ne };
                self.go_if(cc, i.imm());
            }
            JUndefined | JNotUndefined => {
                self.a.load(0, reg(a));
                self.a.cmp_imm(true, 0, Value::UNDEFINED.0 as i64);
                let cc = if i.op() == JUndefined { C::Eq } else { C::Ne };
                self.go_if(cc, i.imm());
            }
            JLt | JLtI => self.compare_jump(i, Compare::Lt, true, i.op() == JLtI),
            JLe | JLeI => self.compare_jump(i, Compare::Le, true, i.op() == JLeI),
            JGt | JGtI => self.compare_jump(i, Compare::Gt, true, i.op() == JGtI),
            JGe | JGeI => self.compare_jump(i, Compare::Ge, true, i.op() == JGeI),
            JNotLt | JNotLtI => self.compare_jump(i, Compare::Lt, false, i.op() == JNotLtI),
            JNotLe | JNotLeI => self.compare_jump(i, Compare::Le, false, i.op() == JNotLeI),
            JNotGt | JNotGtI => self.compare_jump(i, Compare::Gt, false, i.op() == JNotGtI),
            JNotGe | JNotGeI => self.compare_jump(i, Compare::Ge, false, i.op() == JNotGeI),
            JStrictEq | JStrictNe | JStrictEqI | JStrictNeI => {
                self.a.load(0, reg(a));
                if matches!(i.op(), JStrictEqI | JStrictNeI) {
                    self.a.imm(1, Value::int(i.b_signed()).0);
                } else {
                    self.a.load(1, reg(b));
                }
                self.strict_equality();
                let equal = matches!(i.op(), JStrictEq | JStrictEqI);
                let when = if equal {
                    If::NonZero(false, 0)
                } else {
                    If::Zero(false, 0)
                };
                self.go_if(when, i.c_signed());
            }

            GetScoped | PutScoped | GetScopedCheck => {
                self.a.load(0, reg(b));
                for _ in 0..i.x() {
                    self.a.load(0, Mem::at(0, at::SCOPE_PARENT as i32));
                }
                let slot = Mem::at(0, (at::SCOPE_DATA + i.c() * 8) as i32);
                if i.op() == PutScoped {
                    self.a.load(1, reg(a));
                    self.a.store(slot, 1);
                    return;
                }
                self.a.load(0, slot);
                if i.op() == GetScopedCheck {
                    self.bail_if(If::Zero(true, 0));
                    self.otherwise(native::step);
                }
                self.a.store(reg(a), 0);
            }
            CheckInit | CheckThis => {
                self.a.load(0, reg(a));
                self.bail_if(If::Zero(true, 0));
                self.otherwise(native::step);
            }

            GetProp | GetMethod => self.get_property(i),
            PutProp => self.put_property(i),
            DefineProp | PutGlobal => self.call_helper(native::named),
            GetGlobal => self.get_global(i),
            GetPrivate | PutPrivate | DefinePrivate => self.private(i),
            GetIndex => {
                self.element_address(b, i.c(), 0xFF);
                self.a.load(0, Mem::at(2, at::ELEMENTS_DATA as i32));
                self.bail_if(If::Zero(true, 0));
                self.a.store(reg(a), 0);
                self.note(seen_index::ARRAY);
                self.otherwise(native::indexed);
            }
            PutIndex => {
                let mask = 0xFF | (flag::ELEMENTS_READONLY as u32) << 16;
                self.element_address(a, b, mask);
                let element = Mem::at(2, at::ELEMENTS_DATA as i32);
                // Filling a hole may have to ask the prototypes.
                self.a.load(0, element);
                self.bail_if(If::Zero(true, 0));
                self.a.load(0, reg(i.c()));
                self.a.store(element, 0);
                self.note(seen_index::ARRAY);
                self.otherwise(native::indexed);
            }

            Call => {
                self.char_code_at(i);
                self.call(i, native::call);
            }
            New => self.call(i, native::construct),
            SuperCall if i.x() == 0 => self.call(i, native::super_call),
            TailCall => self.tail_call(i),
            Ret | RetUndefined => self.ret(i),
            IterNext => self.iter_next(i),
            IterResume => self.call_helper(native::iter_resume),
            IterUnwrap => self.call_helper(native::iter_unwrap),
            CallSpread if i.x() == 0 => self.call(i, native::call_spread),
            Concat
            | In
            | InstanceOf
            | ToObject
            | ToString
            | ToKey
            | LoadArguments
            | LoadRest
            | Typeof
            | Op::Runtime => self.call_helper(native::operate),
            Yield => {
                generators::stop(&mut self.a, i, self.index, self.code.register_count);
                self.stop(Address::of2(native::suspend_yield));
            }
            InitialYield => self.stop(Address::of2(native::start_generator)),
            Await => self.call_helper(native::suspend_await),
            _ => self.call_helper(native::step),
        }
    }

    /// Records operand types for the optimizer, where the interpreter has not
    /// done so before this was compiled. Clobbers `x9` and `x10`, and the flags.
    fn note(&mut self, bits: u8) {
        if self.code.instructions[self.index].x() & bits != bits {
            let x = self.pc(self.index) + 1;
            self.a.imm(9, x);
            self.a.load8(10, Mem::at(9, 0));
            self.a.logic_imm(Logic::Or, false, 10, 10, bits as u64);
            self.a.store8(Mem::at(9, 0), 10);
        }
    }

    fn store_constant(&mut self, dst: usize, value: Value) {
        // Constants are kept alive by the code, and cells do not move.
        self.a.imm(0, value.0);
        self.a.store(reg(dst), 0);
    }
    /// Stores the word in `r` in `count` registers from `first`.
    fn fill(&mut self, first: usize, count: usize, r: u8) {
        let mut k = first;
        while k + 1 < first + count && k < 64 {
            self.a.store_pair(BASE, k as i32 * 8, r, r);
            k += 2;
        }
        for k in k..first + count {
            self.a.store(reg(k), r);
        }
    }
    /// Makes registers undefined. Clobbers `x5`.
    fn fill_undefined(&mut self, registers: std::ops::Range<usize>) {
        if !registers.is_empty() {
            self.a.imm(5, Value::UNDEFINED.0);
            self.fill(registers.start, registers.len(), 5);
        }
    }

    fn arithmetic(&mut self, i: Instr, op: F2, immediate: bool) {
        self.a.load(0, reg(i.b()));
        let n = i.c_signed() as i64;
        if immediate {
            self.a.cmp(true, 0, TAG);
        } else {
            self.a.load(1, reg(i.c()));
            self.both_ints(0, 1);
        }
        let to_double = self.a.jump_if(C::Lo);
        // The operands stay in their registers, for the slow case.
        match (op, immediate) {
            (F2::Add, true) => self.a.adds_imm(false, 2, 0, n),
            (F2::Add, false) => self.a.adds(false, 2, 0, 1),
            (F2::Sub, true) => self.a.subs_imm(false, 2, 0, n),
            (F2::Sub, false) => self.a.subs(false, 2, 0, 1),
            _ => {
                if immediate {
                    self.a.imm(1, Value::int(n as i32).0);
                }
                self.a.smull(2, 0, 1);
                self.a.cmp_sxtw(2, 2);
            }
        }
        if op == F2::Mul {
            self.bail_if(C::Ne);
            // A zero may have to be -0.
            self.bail_if(If::Zero(false, 2));
            self.a.mov32(2, 2);
        } else {
            self.bail_if(C::Vs);
        }
        self.store_int(i.a(), 2);
        self.note(seen::INT);
        if i.x() & (seen::DOUBLE | seen::OVERFLOW) != 0 {
            let done = self.a.jump();
            self.patch_here(to_double);
            self.load_double(0, 0);
            if immediate {
                self.a.imm(1, n as i32 as u32 as u64);
                self.a.float_of_int(false, 1, 1);
            } else {
                self.load_double(1, 1);
            }
            self.a.float2(op, 0, 0, 1);
            self.store_double(i.a(), 0);
            self.patch_here(done);
        } else {
            self.bail.push(to_double);
        }
        self.otherwise(match i.op() {
            Op::Add | Op::AddI => native::operate,
            _ => native::step,
        });
    }

    fn bitwise(&mut self, i: Instr, op: Logic, immediate: bool) {
        self.a.load(0, reg(i.b()));
        if immediate {
            self.need_int(0);
            let n = i.c_signed() as u32 as u64;
            self.a.logic_imm(op, false, 0, 0, n);
        } else {
            self.a.load(1, reg(i.c()));
            self.both_ints(0, 1);
            self.bail_if(C::Lo);
            self.a.logic(op, false, 0, 0, 1);
        }
        self.store_int(i.a(), 0);
        self.note(seen::INT);
        self.otherwise(native::step);
    }

    fn shift(&mut self, i: Instr, op: Shift, immediate: bool) {
        self.a.load(0, reg(i.b()));
        if immediate {
            self.need_int(0);
            let by = i.c_signed() as u8 & 31;
            self.a.shift_imm(op, false, 0, 0, by);
        } else {
            self.a.load(1, reg(i.c()));
            self.both_ints(0, 1);
            self.bail_if(C::Lo);
            self.a.shift(op, false, 0, 0, 1);
        }
        if op == Shift::Lsr {
            // An unsigned result past 2^31 is no int32.
            self.bail_if(If::Set(0, 31));
        }
        self.store_int(i.a(), 0);
        self.note(seen::INT);
        self.otherwise(native::step);
    }

    /// Makes sure that `x0` and, unless the other operand is a constant, `x1`
    /// are int32s. Returns where to go when one is not, or bails out if doubles
    /// have not been seen here.
    fn need_ints(&mut self, immediate: bool) -> Option<usize> {
        if immediate {
            self.a.cmp(true, 0, TAG);
        } else {
            self.both_ints(0, 1);
        }
        let x = self.code.instructions[self.index].x();
        let double = if x & seen::DOUBLE != 0 {
            Some(self.a.jump_if(C::Lo))
        } else {
            self.bail_if(C::Lo);
            None
        };
        self.note(seen::INT);
        double
    }
    /// Compares `x0` and `x1` as doubles.
    fn compare_doubles(&mut self) {
        self.load_double(0, 0);
        self.load_double(1, 1);
        self.a.fcmp(0, 1);
    }
    fn compare_jump(&mut self, i: Instr, compare: Compare, when: bool, immediate: bool) {
        self.a.load(0, reg(i.a()));
        if !immediate {
            self.a.load(1, reg(i.b()));
        }
        let pick = |cc: C| if when { cc } else { cc.negate() };
        let double = self.need_ints(immediate);
        if immediate {
            self.a.cmp_imm(false, 0, i.b_signed() as i64);
        } else {
            self.a.cmp(false, 0, 1);
        }
        self.go_if(pick(compare.int()), i.c_signed());
        if let Some(double) = double {
            let done = self.a.jump();
            self.patch_here(double);
            if immediate {
                self.a.imm(1, Value::int(i.b_signed()).0);
            }
            self.compare_doubles();
            self.go_if(pick(compare.double()), i.c_signed());
            self.patch_here(done);
        }
        self.otherwise(native::step);
    }

    /// Leaves 1 in `x1` if register `r` is true, else 0.
    fn truth(&mut self, r: usize) {
        self.a.load(0, reg(r));
        // `false` and `true` first.
        self.a.add_imm(true, 1, 0, -(Value::FALSE.0 as i64));
        self.a.cmp_imm(true, 1, 1);
        let done = self.a.jump_if(C::Ls);
        self.a.mov(16, 0);
        stubs::call(&mut self.a, at::RT_TRUTH);
        self.a.mov(1, 16);
        self.patch_here(done);
    }

    /// Compares `x0` and `x1` with `===`. Leaves 1 in `x0` if they are equal,
    /// else 0.
    fn strict_equality(&mut self) {
        // Two int32s are equal exactly when their words are.
        self.both_ints(0, 1);
        let other = self.a.jump_if(C::Lo);
        self.a.cmp(true, 0, 1);
        self.a.cset(0, C::Eq);
        let done = self.a.jump();
        self.patch_here(other);
        self.a.mov(16, 0);
        self.a.mov(15, 1);
        stubs::call(&mut self.a, at::RT_EQUAL);
        self.a.mov(0, 16);
        self.patch_here(done);
    }

    // --- Properties --------------------------------------------------------------------

    /// Loads the address of the instruction's cache into `x1`. Caches are
    /// boxed with the code and stay where they are.
    fn load_ic(&mut self, i: Instr) -> IcKind {
        let ic = &raw const self.code.ics[i.index()];
        self.a.imm(1, ic as u64);
        // SAFETY: a cache of live code.
        unsafe { (*ic).kind }
    }
    fn need_ic_kind(&mut self, kind: IcKind) {
        // The cache may have been refilled in another way since.
        self.a.load8(3, Mem::at(1, at::IC_KIND as i32));
        self.a.cmp_imm(false, 3, kind as i64);
        self.bail_if(C::Ne);
    }
    /// Bails out unless two words of 32 bits are equal.
    fn need_equal32(&mut self, a: Mem, b: Mem) {
        self.a.load32(2, a);
        self.a.load32(3, b);
        self.a.cmp(false, 2, 3);
        self.bail_if(C::Ne);
    }
    /// Checks the shape of the object in `x0`.
    fn need_ic_shape(&mut self) {
        self.need_equal32(Mem::at(0, 0), Mem::at(1, at::IC_SHAPE as i32));
    }
    fn need_epoch(&mut self) {
        self.need_equal32(rt(at::RT_EPOCH), Mem::at(1, at::IC_EPOCH as i32));
    }
    /// The cached slot of the object in `x0`. Clobbers `x0` and `x2`.
    fn slot(&mut self, inline: bool) -> Mem {
        self.a.load32(2, Mem::at(1, at::IC_OFFSET as i32));
        if !inline {
            self.a.load(0, Mem::at(0, at::OBJECT_SLOTS as i32));
        }
        Mem::idx(0, 2, 1, 0)
    }

    /// Goes on after the instruction, unless one of the jumps was taken.
    fn done_unless(&mut self, miss: Vec<usize>) {
        let done = self.a.jump();
        self.jumps.push((done, self.next_index()));
        miss.into_iter().for_each(|at| self.patch_here(at));
    }
    /// Jumps unless `r` holds a string. Clobbers `x3`.
    fn need_string(&mut self, r: u8, miss: &mut Vec<usize>) {
        self.a.test(true, r, NOT_CELL);
        miss.push(self.a.jump_if(C::Ne));
        self.a.load8(3, Mem::at(r, at::CELL_KIND as i32));
        self.a.cmp_imm(false, 3, Kind::String as i64);
        miss.push(self.a.jump_if(C::Ne));
    }

    /// `IterNext` of a plain array whose next element is there. Everything else,
    /// the end included, is for the helper.
    fn iter_next(&mut self, i: Instr) {
        let (array, next, at) = (i.b(), i.b() + 1, i.b() + 2);
        // Built-in iterators keep their `next` method there.
        const _: () = assert!(Value::EMPTY.0 == 0);
        self.a.load(0, reg(next));
        self.bail_if(If::NonZero(true, 0));
        self.a.load(0, reg(array));
        // Undefined when the loop is over.
        self.need_cell(0);
        self.a.load(1, reg(at));
        self.a.mov32(1, 1);
        self.a.load32(3, Mem::at(0, at::ARRAY_LENGTH as i32));
        self.a.cmp(false, 1, 3);
        self.bail_if(C::Hs);
        self.a.load(2, Mem::at(0, at::OBJECT_ELEMENTS as i32));
        self.a.load32(3, Mem::at(2, at::ELEMENTS_LEN as i32));
        self.a.cmp(false, 1, 3);
        self.bail_if(C::Hs);
        self.a.load(2, Mem::idx(2, 1, 8, at::ELEMENTS_DATA as i32));
        self.bail_if(If::Zero(true, 2));
        self.a.store(reg(i.a()), 2);
        self.a.add_imm(false, 1, 1, 1);
        self.store_int(at, 1);
        self.otherwise(native::iter_next);
    }

    /// A call that has only been of `charCodeAt`, as in every lexer: with an
    /// index inside the string it is done right here. The call follows, for
    /// everything else.
    fn char_code_at(&mut self, i: Instr) {
        let Callees::One(f) = Callees::read(self.code.instructions[self.index + 1]) else {
            return;
        };
        let known = f.kind() == Kind::NativeFunction
            && native::builtin(f) == Some(native::Builtin::CharCodeAt);
        if !known || i.c() != 1 {
            return;
        }
        let window = i.b();
        let mut miss = Vec::new();
        self.natives.push(f);
        self.a.load(0, reg(window));
        self.a.cmp_imm(true, 0, f.addr() as i64);
        miss.push(self.a.jump_if(C::Ne));
        self.a.load(16, reg(window + 1));
        self.need_string(16, &mut miss);
        self.a.load(15, reg(window + 2));
        self.a.cmp(true, 15, TAG);
        miss.push(self.a.jump_if(C::Lo));
        self.a.mov32(15, 15);
        // The string's length.
        self.a.load32(3, Mem::at(16, 8));
        self.a.cmp(false, 15, 3);
        miss.push(self.a.jump_if(C::Hs));
        stubs::call(&mut self.a, at::RT_UNIT);
        self.store_int(i.a(), 16);
        self.done_unless(miss);
    }

    /// Joins two strings if that is what the operands of `+` are.
    fn probe_strings(&mut self, i: Instr) {
        let mut miss = Vec::new();
        for (r, operand) in [(16, i.b()), (15, i.c())] {
            self.a.load(r, reg(operand));
            self.need_string(r, &mut miss);
        }
        stubs::call(&mut self.a, at::RT_CONCAT);
        miss.push(self.a.jump_if(If::Zero(true, 16)));
        self.a.store(reg(i.a()), 16);
        self.done_unless(miss);
    }

    /// Looks for a named property in the table that all code shares, and goes on
    /// after the instruction if that did it. Not before the place's own cache
    /// has seen a second shape: the optimizer goes by what that has learned.
    fn probe(&mut self, i: Instr) {
        let ic = &raw const self.code.ics[i.index()];
        // SAFETY: a cache of live code.
        let key = unsafe { (*ic).key.0 };
        let mut miss = Vec::new();
        self.a.imm(1, ic as u64);
        self.a.load8(3, Mem::at(1, at::IC_MISSES as i32));
        self.a.cmp_imm(false, 3, 2);
        miss.push(self.a.jump_if(C::Lo));
        let puts = i.op() == Op::PutProp;
        let object = if puts { i.a() } else { i.b() };
        self.a.load(16, reg(object));
        self.a.test(true, 16, NOT_CELL);
        miss.push(self.a.jump_if(C::Ne));
        if puts {
            self.a.load(1, reg(i.b()));
            self.a.store(rt(at::RT_NATIVE_VALUE), 1);
            self.a.imm(15, key | opon_vm::shared::WRITE);
            stubs::call(&mut self.a, at::RT_PUT);
        } else {
            self.a.imm(15, key);
            stubs::call(&mut self.a, at::RT_GET);
        }
        miss.push(self.a.jump_if(If::Zero(true, 16)));
        if i.op() == Op::GetMethod {
            self.a.load(1, reg(object));
            self.a.store(reg(i.a() + 1), 1);
        }
        if !puts {
            self.a.store(reg(i.a()), 16);
        }
        self.done_unless(miss);
    }

    /// Private names: the cache is in the extra word, and the name, a symbol, in
    /// `Ic::holder`.
    fn private(&mut self, i: Instr) {
        let index = self.code.instructions[self.index + 1].imm() as usize;
        let ic = &raw const self.code.ics[index];
        let gets = i.op() == Op::GetPrivate;
        let (object, key) = if gets { (i.b(), i.c()) } else { (i.a(), i.b()) };
        let adds = i.op() == Op::DefinePrivate;
        self.a.imm(1, ic as u64);
        self.a.load(0, reg(object));
        self.need_cell(0);
        self.need_ic_shape();
        self.a.load(2, reg(key));
        self.a.load(3, Mem::at(1, at::IC_HOLDER as i32));
        self.a.cmp(true, 2, 3);
        self.bail_if(C::Ne);
        self.need_ic_kind(if adds {
            IcKind::AddInline
        } else {
            IcKind::Inline
        });
        if adds {
            self.a.load32(2, Mem::at(1, at::IC_NEW_SHAPE as i32));
            self.a.store32(Mem::at(0, 0), 2);
        }
        let slot = self.slot(true);
        if gets {
            self.a.load(0, slot);
            self.a.store(reg(i.a()), 0);
        } else {
            self.a.load(1, reg(i.c()));
            self.a.store(slot, 1);
        }
        self.otherwise(native::private);
    }

    fn get_property(&mut self, i: Instr) {
        let kind = self.load_ic(i);
        if !matches!(
            kind,
            IcKind::Inline
                | IcKind::Slots
                | IcKind::HolderInline
                | IcKind::HolderSlots
                | IcKind::ArrayLength
        ) {
            if kind != IcKind::Getter {
                self.probe(i);
            }
            return self.call_helper(native::named);
        }
        self.a.load(0, reg(i.b()));
        self.need_cell(0);
        if i.op() == Op::GetMethod {
            self.a.mov(4, 0);
        }
        self.need_ic_shape();
        self.need_ic_kind(kind);
        match kind {
            IcKind::ArrayLength => {
                self.a.load32(0, Mem::at(0, at::ARRAY_LENGTH as i32));
                self.bail_if(If::Set(0, 31));
                self.a.logic(Logic::Or, true, 0, 0, TAG);
            }
            IcKind::Inline | IcKind::Slots => {
                let slot = self.slot(kind == IcKind::Inline);
                self.a.load(0, slot);
            }
            _ => {
                self.need_epoch();
                self.a.load(0, Mem::at(1, at::IC_HOLDER as i32));
                let slot = self.slot(kind == IcKind::HolderInline);
                self.a.load(0, slot);
            }
        }
        if i.op() == Op::GetMethod {
            self.a.store(reg(i.a() + 1), 4);
        }
        self.a.store(reg(i.a()), 0);
        self.otherwise(native::named);
    }

    fn put_property(&mut self, i: Instr) {
        let kind = self.load_ic(i);
        if !matches!(kind, IcKind::Inline | IcKind::Slots) {
            self.probe(i);
            return self.call_helper(native::named);
        }
        self.a.load(0, reg(i.a()));
        self.need_cell(0);
        self.need_ic_shape();
        self.need_ic_kind(kind);
        let slot = self.slot(kind == IcKind::Inline);
        self.a.load(1, reg(i.b()));
        self.a.store(slot, 1);
        self.otherwise(native::named);
    }

    fn get_global(&mut self, i: Instr) {
        let kind = self.load_ic(i);
        if !matches!(kind, IcKind::Inline | IcKind::Slots) {
            return self.call_helper(native::named);
        }
        self.a.load(0, Mem::at(1, at::IC_HOLDER as i32));
        self.bail_if(If::Zero(true, 0));
        self.need_ic_shape();
        self.need_epoch();
        self.need_ic_kind(kind);
        let slot = self.slot(kind == IcKind::Inline);
        self.a.load(0, slot);
        // An uninitialised `let`.
        self.bail_if(If::Zero(true, 0));
        self.a.store(reg(i.a()), 0);
        self.otherwise(native::named);
    }

    /// Checks an indexed access to an array's dense elements. `mask` is for the
    /// kind and flags. Leaves the element's address, less `ELEMENTS_DATA`, in
    /// `x2`.
    fn element_address(&mut self, object: usize, key: usize, mask: u32) {
        self.a.load(0, reg(object));
        self.a.load(1, reg(key));
        self.need_cell(0);
        self.need_int(1);
        // Kind and flags in one compare.
        if mask == 0xFF {
            self.a.load8(2, Mem::at(0, at::CELL_KIND as i32));
        } else {
            self.a.load32(2, Mem::at(0, at::CELL_KIND as i32));
            self.a.logic_imm(Logic::And, false, 2, 2, mask as u64);
        }
        self.a.cmp_imm(false, 2, Kind::Array as i64);
        self.bail_if(C::Ne);
        self.a.load(2, Mem::at(0, at::OBJECT_ELEMENTS as i32));
        // A negative index is a huge unsigned one.
        self.a.mov32(1, 1);
        self.a.load32(3, Mem::at(2, at::ELEMENTS_LEN as i32));
        self.a.cmp(false, 1, 3);
        self.bail_if(C::Hs);
        self.a.lea(2, Mem::idx(2, 1, 8, 0));
    }

    // --- Calls ---------------------------------------------------------------------------

    /// The code of the function that has been called here, if only one has.
    fn known_callee(&self) -> Option<Internal<Code>> {
        match Callees::read(self.code.instructions[self.index + 1]) {
            Callees::One(f) if f.kind() == Kind::Function => Some(opon_vm::function::js(f).code),
            Callees::Closures(code) if !code.is_hosted() => Some(code),
            _ => None,
        }
    }

    /// `x19` for the newest frame.
    fn load_base(&mut self) {
        self.a.load(BASE, rt(at::RT_FRAME));
        self.a.load(BASE, Mem::at(BASE, at::FRAME_BASE as i32));
    }

    /// Lets a helper make the call, or push the callee's frame. Goes on after
    /// this with the result in `x0` and this frame in `x1`, unless the helper
    /// did everything.
    fn call_by_helper(&mut self, helper: CallHelper) {
        self.a.mov(0, RT);
        let pc = self.pc(self.index);
        self.a.imm(1, pc);
        let next = self.a.lea_code(2);
        self.call_rust(Address::of3(helper));
        let done = self.a.jump_if(If::Zero(true, 0));
        self.jumps.push((done, self.next_index()));
        let tail = self.a.jump_if(If::Zero(true, 1));
        self.tails.push(tail);
        self.load_base();
        self.a.call_reg(0);
        self.patch_here(next);
    }

    fn call(&mut self, i: Instr, helper: CallHelper) {
        if i.op() == Op::Call
            && let Some(callee) = self.known_callee()
            && self.can_push(callee)
        {
            self.push_call(i, callee);
            let from = std::mem::take(&mut self.bail);
            self.slow_calls.push(SlowCall {
                from,
                index: self.index,
                helper,
                back: self.a.pos(),
            });
        } else {
            self.call_by_helper(helper);
        }
        // Callees come back here, or to where they were called, with the result
        // in `x0` and this frame, which is the newest again, in `x1`.
        self.returns.push((self.index as u32, self.a.pos() as u32));
        self.a.load(BASE, Mem::at(1, at::FRAME_BASE as i32));
        self.a.store(reg(i.a()), 0);
        self.a.lea(2, reg(self.code.register_count as usize));
        self.a.store(rt(at::RT_TOP), 2);
        self.a.imm(2, self.code.realm.to_value().0);
        self.a.store(rt(at::RT_REALM), 2);
    }

    /// The callee takes over this frame and returns to its caller.
    fn tail_call(&mut self, i: Instr) {
        if let Some(callee) = self.known_callee()
            && !self.code.flags.needs_arguments
            && self.can_push(callee)
        {
            let window = i.b();
            self.need_code(window, callee);
            self.a.load(1, rt(at::RT_FRAME));
            self.a.load32(3, Mem::at(1, at::FRAME_FLAGS as i32));
            self.a.test_imm(false, 3, !frame_flag::ENTRY as u64);
            self.bail_if(C::Ne);
            self.a.lea(3, reg(callee.register_count as usize));
            self.a.load(4, rt(at::RT_TOP_LIMIT));
            self.a.cmp(true, 3, 4);
            self.bail_if(C::Hs);
            let empty = self.count_down(rt(at::RT_FUEL));
            self.bail.push(empty);
            for k in 0..i.c() + LINKAGE {
                self.a.load(0, reg(window + k));
                self.a
                    .store(Mem::at(BASE, (k as i32 - LINKAGE as i32) * 8), 0);
            }
            self.fill_undefined(i.c()..callee.param_count as usize);
            self.a.store(Mem::at(1, at::FRAME_CODE as i32), 2);
            self.a.store(rt(at::RT_TOP), 3);
            self.a.load(TARGET, Mem::at(2, at::CODE_ENTRY as i32));
            self.a.jump_reg(TARGET);
        }
        let bail = std::mem::take(&mut self.bail);
        bail.into_iter().for_each(|at| self.patch_here(at));
        self.a.mov(0, RT);
        let pc = self.pc(self.index);
        self.a.imm(1, pc);
        self.call_rust(Address::of2(native::tail_call));
        let done = self.a.jump_if(If::Zero(true, 0));
        self.jumps.push((done, self.next_index()));
        let tail = self.a.jump_if(If::Zero(true, 1));
        self.tails.push(tail);
        self.load_base();
        self.a.jump_reg(0);
    }

    /// Bails out unless register `r` holds a function with this code, whose
    /// address is then in `x2`.
    fn need_code(&mut self, r: usize, callee: Internal<Code>) {
        self.a.load(0, reg(r));
        self.need_cell(0);
        self.a.load8(3, Mem::at(0, at::CELL_KIND as i32));
        self.a.cmp_imm(false, 3, Kind::Function as i64);
        self.bail_if(C::Ne);
        self.a.imm(2, callee.to_value().0);
        self.callees.push(callee);
        self.a.load(3, Mem::at(0, at::FUNCTION_CODE as i32));
        self.a.cmp(true, 2, 3);
        self.bail_if(C::Ne);
    }

    /// Whether `push_call` can call `callee`.
    fn can_push(&self, callee: Internal<Code>) -> bool {
        !callee.flags.needs_arguments
            && callee.function_flags & flag::CLASS == 0
            && callee.realm == self.code.realm
            && !callee.entry.is_null()
            && !callee.is_late()
    }

    /// Calls a function if its code is `callee`, else bails out. It returns to
    /// where this ends.
    fn push_call(&mut self, i: Instr, callee: Internal<Code>) {
        let window = i.b() + LINKAGE;
        self.need_code(i.b(), callee);
        self.a.lea(3, reg(window + callee.register_count as usize));
        self.a.load(4, rt(at::RT_TOP_LIMIT));
        self.a.cmp(true, 3, 4);
        self.bail_if(C::Hs);
        self.a.load(1, rt(at::RT_FRAME));
        self.a.lea(4, Mem::at(1, at::FRAME_SIZE as i32));
        self.a.load(5, rt(at::RT_FRAME_LIMIT));
        self.a.cmp(true, 4, 5);
        self.bail_if(C::Hs);
        let empty = self.count_down(rt(at::RT_FUEL));
        self.bail.push(empty);
        self.fill_undefined(window + i.c()..window + callee.param_count as usize);
        let pc = self.pc(self.next_index());
        self.a.imm(5, pc);
        self.a.store(Mem::at(1, at::FRAME_PC as i32), 5);
        let returns = self.a.lea_code(5);
        self.a.store(Mem::at(1, at::FRAME_NATIVE_PC as i32), 5);
        self.a.lea(BASE, reg(window));
        self.a.store(Mem::at(4, at::FRAME_CODE as i32), 2);
        self.a.store(Mem::at(4, at::FRAME_BASE as i32), BASE);
        let is_async = callee.flags.is_async && !callee.flags.is_generator;
        let flags = if is_async { frame_flag::ASYNC } else { 0 };
        // The result's register and the flags are one word.
        self.a.imm(5, i.a() as u64 | (flags as u64) << 32);
        self.a.store(Mem::at(4, at::FRAME_RESULT as i32), 5);
        self.a.store(rt(at::RT_FRAME), 4);
        self.a.store(rt(at::RT_TOP), 3);
        self.a.load(TARGET, Mem::at(2, at::CODE_ENTRY as i32));
        self.a.call_reg(TARGET);
        self.patch_here(returns);
    }

    /// Returns the value in `x0` to the newest frame, which is in `x1`.
    fn return_to_frame(&mut self) {
        self.a.load(2, Mem::at(1, at::FRAME_NATIVE_PC as i32));
        let at = self.a.jump_if(If::Zero(true, 2));
        self.interpreted.push(at);
        self.a.ret(2);
    }

    /// `Yield` and `InitialYield`, whose helper takes the frame away. When machine
    /// code waits for the value, this does what the stub `deliver` does, but as a
    /// return from the call it was, if it was.
    fn stop(&mut self, helper: Address) {
        self.a.mov(0, RT);
        let pc = self.pc(self.index);
        self.a.imm(1, pc);
        self.call_rust(helper);
        self.a.imm(1, self.shared.deliver as u64);
        self.a.cmp(true, 0, 1);
        let tail = self.a.jump_if(C::Ne);
        self.tails.push(tail);
        self.a.load(0, rt(at::RT_NATIVE_VALUE));
        self.a.load(1, rt(at::RT_FRAME));
        self.return_to_frame();
    }

    fn ret(&mut self, i: Instr) {
        self.a.load(1, rt(at::RT_FRAME));
        if i.op() == Op::Ret {
            self.a.load(0, reg(i.a()));
        } else {
            self.a.imm(0, Value::UNDEFINED.0);
        }
        self.a.load32(3, Mem::at(1, at::FRAME_FLAGS as i32));
        let special = self.a.jump_if(If::NonZero(false, 3));
        let pop = self.a.pos();
        self.a.add_imm(true, 1, 1, -(at::FRAME_SIZE as i64));
        self.a.store(rt(at::RT_FRAME), 1);
        self.return_to_frame();
        self.patch_here(special);
        self.a.cmp_imm(false, 3, frame_flag::ENTRY as i64);
        let other = self.a.jump_if(C::Ne);
        self.jump_to(self.shared.entry_ret);
        self.patch_here(other);
        self.a.cmp_imm(false, 3, frame_flag::CONSTRUCT as i64);
        self.bail_if(C::Ne);
        // A constructor's result counts only when it is an object.
        if i.op() == Op::Ret {
            self.a.test(true, 0, NOT_CELL);
            let no_cell = self.a.jump_if(C::Ne);
            self.a.load8(3, Mem::at(0, at::CELL_KIND as i32));
            self.a.cmp_imm(false, 3, Kind::Object as i64);
            let object = self.a.jump_if(C::Hs);
            self.a.patch(object, pop);
            self.patch_here(no_cell);
        }
        self.a.load(0, Mem::at(BASE, -8));
        let done = self.a.jump();
        self.a.patch(done, pop);
        self.otherwise(native::return_special);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Compare {
    Lt,
    Le,
    Gt,
    Ge,
}
impl Compare {
    fn int(self) -> C {
        match self {
            Compare::Lt => C::Lt,
            Compare::Le => C::Le,
            Compare::Gt => C::Gt,
            Compare::Ge => C::Ge,
        }
    }
    /// After `fcmp`. Does not hold for NaN, and its negation does.
    fn double(self) -> C {
        match self {
            Compare::Lt => C::Mi,
            Compare::Le => C::Ls,
            Compare::Gt => C::Gt,
            Compare::Ge => C::Ge,
        }
    }
}
