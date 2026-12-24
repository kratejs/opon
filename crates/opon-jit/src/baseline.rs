//! The baseline tier.
//!
//! Every value lives in the frame's registers between instructions, so nothing
//! is known from one template to the next, and any instruction can be entered
//! from or left to the interpreter. A template handles the usual types inline
//! and calls a helper for the rest.
//!
//! Fixed machine registers: `rbx` the frame's registers, `r12` the runtime,
//! `r13` the number tag, `r15` the bits no cell pointer has.

use crate::asm::*;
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

const BASE: u8 = RBX;
const RT: u8 = R12;
const TAG: u8 = R13;
const NOT_CELL: u8 = R15;

/// Spill slots of the optimizing tier, at `[rbp]`. They are shared by all
/// functions that run in one entry, so nothing in them survives a call.
pub const SPILL_SLOTS: usize = 128;
/// From `rbp` down to where the native stack is when no call is pending. The
/// word there is no code address, so a return never takes it for one.
const STACK_ORIGIN: i32 = 16;

/// What `Stubs::enter` pushes, and what it takes for spill slots. The return
/// address and an odd word keep the stack aligned.
pub const SAVED: [u8; 6] = [RBX, RBP, R12, R13, R14, R15];
pub const SPILL: i32 = SPILL_SLOTS as i32 * 8 + 8;

/// The first `Code::entry`: see `native::cold_entry`. It is part of the
/// program, so that code which is older than the other stubs has it too.
#[unsafe(naked)]
#[machine]
pub unsafe fn cold() {
    // `r12` is `RT`.
    std::arch::naked_asm!(
        "mov rdi, r12",
        "call {}",
        "jmp rax",
        sym native::cold_entry,
    )
}

/// See `CodeMemory::new`.
pub const UNWIND_INFO: &[u8] = &crate::unwind::INFO;
/// The same for code of regular expressions.
pub const UNWIND_REGEXP: &[u8] = &crate::unwind::REGEXP;

/// The code that all functions share, and the entry and exits of machine code.
pub fn make_stubs(memory: &Rc<RefCell<CodeMemory>>) -> Option<(Shared, Stubs, Block)> {
    let mut a = Asm::default();
    SAVED.iter().for_each(|&r| a.push(r));
    a.alu_imm(Alu::Sub, true, RSP, SPILL);
    a.mov(RBP, RSP);
    a.alu_imm(Alu::Sub, true, RSP, STACK_ORIGIN);
    a.store_imm(Mem::at(RSP, 0), 1);
    a.mov(RT, RDI);
    a.imm(TAG, NUMBER_TAG);
    a.imm(NOT_CELL, NOT_CELL_MASK);
    a.mov(RAX, RSI);
    let resume = a.pos();
    a.lea(RSP, Mem::at(RBP, -STACK_ORIGIN));
    a.load(RCX, Mem::at(RT, at::RT_FRAME as i32));
    limit_frames(&mut a);
    a.load(BASE, Mem::at(RCX, at::FRAME_BASE as i32));
    a.jmp_reg(RAX);

    let go_on = a.pos();
    a.imm(RAX, 0);
    let leave = a.pos();
    a.lea(RSP, Mem::at(RBP, SPILL));
    SAVED.iter().rev().for_each(|&r| a.pop(r));
    a.ret();
    let returned = a.pos();
    a.imm(RAX, 1);
    let jump = a.jmp();
    a.patch(jump, leave);

    let entry_ret = a.pos();
    a.store(Mem::at(RT, at::RT_NATIVE_VALUE as i32), RAX);
    a.alu_imm(Alu::Sub, true, RCX, at::FRAME_SIZE as i32);
    a.store(Mem::at(RT, at::RT_FRAME as i32), RCX);
    // The frame below all others has no code.
    a.load(RSI, Mem::at(RCX, at::FRAME_CODE as i32));
    a.test(true, RSI, RSI);
    let outermost = a.jcc(C::E);
    a.load(RDI, Mem::at(RCX, at::FRAME_BASE as i32));
    a.load32(RDX, Mem::at(RSI, at::CODE_REGISTERS as i32));
    a.lea(RDX, Mem::idx(RDI, RDX, 8, 0));
    a.store(Mem::at(RT, at::RT_TOP as i32), RDX);
    a.load(RDX, Mem::at(RSI, at::CODE_REALM as i32));
    a.store(Mem::at(RT, at::RT_REALM as i32), RDX);
    let here = a.pos();
    a.patch(outermost, here);
    a.imm(RAX, 2);
    let jump = a.jmp();
    a.patch(jump, leave);

    let ret = a.pos();
    a.test(true, RDX, RDX);
    let interpreted = a.jcc(C::E);
    a.mov(RSI, RDX);
    limit_frames(&mut a);
    // As if just called: the code there pops one word.
    a.lea(RSP, Mem::at(RBP, -STACK_ORIGIN - 8));
    a.jmp_reg(RSI);
    let here = a.pos();
    a.patch(interpreted, here);
    // The popped frame still says where the result goes.
    a.load32(
        RSI,
        Mem::at(RCX, (at::FRAME_SIZE + at::FRAME_RESULT) as i32),
    );
    a.load(BASE, Mem::at(RCX, at::FRAME_BASE as i32));
    a.store(Mem::idx(BASE, RSI, 8, 0), RAX);
    a.load(RSI, Mem::at(RCX, at::FRAME_CODE as i32));
    a.load32(RDX, Mem::at(RSI, at::CODE_REGISTERS as i32));
    a.lea(RDX, Mem::idx(BASE, RDX, 8, 0));
    a.store(Mem::at(RT, at::RT_TOP as i32), RDX);
    a.load(RDX, Mem::at(RSI, at::CODE_REALM as i32));
    a.store(Mem::at(RT, at::RT_REALM as i32), RDX);
    let jump = a.jmp();
    a.patch(jump, go_on);

    let deliver = a.pos();
    a.load(RAX, Mem::at(RT, at::RT_NATIVE_VALUE as i32));
    a.load(RCX, Mem::at(RT, at::RT_FRAME as i32));
    a.load(RDX, Mem::at(RCX, at::FRAME_NATIVE_PC as i32));
    let jump = a.jmp();
    a.patch(jump, ret);

    let small = crate::stubs::emit(&mut a);
    let iterate = crate::generators::step(&mut a);

    let entry = CodeMemory::install(memory, &a.code)?;
    // SAFETY: offsets inside the block; the code follows the signature.
    let (stubs, shared) = unsafe {
        let stubs = Stubs {
            enter: Some(std::mem::transmute::<
                *mut u8,
                Fn2<*mut Runtime, *const u8, u64>,
            >(entry.ptr)),
            go_on: entry.ptr.add(go_on),
            returned: entry.ptr.add(returned),
            cold: cold as *const () as *const u8,
            deliver: entry.ptr.add(deliver),
            truth: entry.ptr.add(small.truth),
            equal: entry.ptr.add(small.equal),
            get: entry.ptr.add(small.get),
            get_keyed: entry.ptr.add(small.get_keyed),
            put: entry.ptr.add(small.put),
            put_keyed: entry.ptr.add(small.put_keyed),
            unit: entry.ptr.add(small.unit),
            concat: entry.ptr.add(small.concat),
            next_in_map: entry.ptr.add(small.next_in_map),
            next_in_set: entry.ptr.add(small.next_in_set),
            // `set_stubs` fills these in.
            cells_32: std::ptr::null(),
            cells_48: std::ptr::null(),
        };
        let shared = Shared {
            resume: entry.ptr.add(resume),
            ret: entry.ptr.add(ret),
            entry_ret: entry.ptr.add(entry_ret),
            deliver: entry.ptr.add(deliver),
            iterate: Address::of3(crate::generators::as_helper(entry.ptr.add(iterate))),
        };
        (stubs, shared)
    };
    Some((shared, stubs, entry))
}

/// Allows as many linked calls from the frame in `rcx` as the native stack has
/// room for. Clobbers `rdx` and `rdi`.
fn limit_frames(a: &mut Asm) {
    a.lea(
        RDX,
        Mem::at(RCX, (native::LINKED_CALLS * at::FRAME_SIZE) as i32),
    );
    a.load(RDI, Mem::at(RT, at::RT_FRAMES_END as i32));
    a.alu(Alu::Cmp, true, RDX, RDI);
    a.cmov(C::A, RDX, RDI);
    a.store(Mem::at(RT, at::RT_FRAME_LIMIT as i32), RDX);
}

/// Code for the unusual case of an instruction, placed after everything else.
struct Slow {
    from: Vec<usize>,
    index: usize,
    helper: Helper,
}

/// Compiles a function that counts itself in `counters`.
pub fn compile(code: Internal<Code>, shared: Shared, counters: &Counters) -> Option<Made> {
    let mut c = Compiler::new(code, shared, counters);
    c.run();
    Some(Made {
        code: c.a.code,
        entries: c.entries,
        returns: c.returns,
        callees: c.callees,
        natives: c.natives,
    })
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
    /// Tables of `Switch`: where its address goes, and the instruction for each
    /// value.
    tables: Vec<(usize, Vec<usize>)>,
    /// Jumps that count down to being optimized: patch position and target.
    hot: Vec<(usize, usize)>,
    /// Jumps to instructions: patch position and target.
    jumps: Vec<(usize, usize)>,
    slow: Vec<Slow>,
    /// Jumps to the code that continues at the address in `rax`.
    tails: Vec<usize>,
    index: usize,
    /// Jumps to the slow case of the current instruction.
    bail: Vec<usize>,
}

fn reg(i: usize) -> Mem {
    Mem::at(BASE, i as i32 * 8)
}

impl Compiler<'_> {
    fn new(code: Internal<Code>, shared: Shared, counters: &Counters) -> Compiler<'_> {
        Compiler {
            a: Asm::default(),
            code,
            shared,
            entries: Vec::with_capacity(code.instructions.len()),
            returns: Vec::new(),
            callees: Vec::new(),
            natives: Vec::new(),
            counters,
            tables: Vec::new(),
            hot: Vec::new(),
            jumps: Vec::new(),
            slow: Vec::new(),
            tails: Vec::new(),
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
            let next = self.a.jmp();
            self.jumps.push((next, self.next_index()));
        }
        for (at, target) in std::mem::take(&mut self.hot) {
            self.patch_here(at);
            self.a.mov(RDI, RT);
            let pc = self.pc(target);
            self.a.imm(RSI, pc);
            self.a.imm(RAX, Address::of2(native::tier_up).word());
            self.a.call_reg(RAX);
            self.a.test(true, RAX, RAX);
            let next = self.a.jcc(C::E);
            self.jumps.push((next, target));
            let tail = self.a.jmp();
            self.tails.push(tail);
        }
        let tail = self.a.pos();
        for at in std::mem::take(&mut self.tails) {
            self.a.patch(at, tail);
        }
        self.a.imm(RCX, self.shared.resume as u64);
        self.a.jmp_reg(RCX);
        // Nothing follows the last instruction, which always leaves.
        let trap = self.a.pos();
        self.a.trap();
        for (at, target) in std::mem::take(&mut self.jumps) {
            let target = self.entries.get(target).map_or(trap, |&e| e as usize);
            self.a.patch(at, target);
        }
        for (at, targets) in std::mem::take(&mut self.tables) {
            self.a.nop(self.a.pos().next_multiple_of(4) - self.a.pos());
            let table = self.a.pos();
            self.a.patch(at, table);
            for target in targets {
                let from_table = self.entries[target] as i32 - table as i32;
                self.a.word32(from_table as u32);
            }
        }
    }

    /// Jumps through a table after the code. Other values than int32s are left
    /// to the interpreter: they mostly match no case, and doubles may.
    fn switch(&mut self, i: Instr) {
        use opon_bytecode::unit::Constant;
        let code = self.code;
        let Constant::JumpTable { min, offsets } = &code.function().constants[i.imm() as usize]
        else {
            unreachable!("checked by the compiler");
        };
        self.a.load(RAX, reg(i.a()));
        self.need_int(RAX);
        self.a.alu_imm(Alu::Sub, false, RAX, *min);
        self.a.alu_imm(Alu::Cmp, false, RAX, offsets.len() as i32);
        let none = self.a.jcc(C::Ae);
        self.jumps.push((none, self.next_index()));
        let at = self.a.lea_code(RCX);
        self.a.load_i32(RAX, Mem::idx(RCX, RAX, 4, 0));
        self.a.alu(Alu::Add, true, RAX, RCX);
        self.a.jmp_reg(RAX);
        // Without a case the instruction after this one goes on.
        let target = |&by: &i32| (self.index as i64 + 1 + by as i64) as usize;
        self.tables.push((at, offsets.iter().map(target).collect()));
        self.otherwise(native::step);
    }

    fn next_index(&self) -> usize {
        self.index + 1 + self.code.instructions[self.index].op().has_extra() as usize
    }

    // --- Pieces ---------------------------------------------------------------------

    /// Calls a helper for the current instruction and follows its answer.
    fn call_helper(&mut self, helper: Helper) {
        self.a.mov(RDI, RT);
        let pc = self.pc(self.index);
        self.a.imm(RSI, pc);
        self.a.imm(RAX, Address::of2(helper).word());
        self.a.call_reg(RAX);
        self.a.test(true, RAX, RAX);
        let tail = self.a.jcc(C::Ne);
        self.tails.push(tail);
    }

    fn bail_if(&mut self, cc: C) {
        let at = self.a.jcc(cc);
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
        self.a.alu(Alu::Cmp, true, r, TAG);
        self.bail_if(C::B);
    }
    /// Bails out unless `r` holds a cell. The empty value counts as one; it
    /// never gets here.
    fn need_cell(&mut self, r: u8) {
        self.a.test(true, r, NOT_CELL);
        self.bail_if(C::Ne);
    }
    /// Moves the number in `r` to `xmm`; bails out if it is none. Clobbers `r`.
    fn load_double(&mut self, xmm: u8, r: u8) {
        self.a.alu(Alu::Cmp, true, r, TAG);
        let int = self.a.jcc(C::Ae);
        self.a.test(true, r, TAG);
        self.bail_if(C::E);
        // Adding the tag takes off the double offset, modulo 2^64.
        self.a.alu(Alu::Add, true, r, TAG);
        self.a.movq_to_xmm(xmm, r);
        let done = self.a.jmp();
        self.patch_here(int);
        self.a.cvtsi2sd32(xmm, r);
        self.patch_here(done);
    }
    /// Stores a double; bails out on NaN, which has one fixed encoding.
    fn store_double(&mut self, dst: usize, xmm: u8) {
        self.a.ucomisd(xmm, xmm);
        self.bail_if(C::P);
        self.a.movq_from_xmm(RAX, xmm);
        self.a.alu(Alu::Sub, true, RAX, TAG);
        self.a.store(reg(dst), RAX);
    }
    fn patch_here(&mut self, at: usize) {
        let here = self.a.pos();
        self.a.patch(at, here);
    }
    fn store_int(&mut self, dst: usize, r: u8) {
        self.a.alu(Alu::Or, true, r, TAG);
        self.a.store(reg(dst), r);
    }
    /// Loads the second operand: a register, or `c` itself.
    fn operand(&mut self, r: u8, immediate: bool, i: Instr) {
        if immediate {
            self.a.imm(r, Value::int(i.c_signed()).0);
        } else {
            self.a.load(r, reg(i.c()));
        }
    }

    /// Counts a call, or a round of a loop that goes on at `target`.
    fn count(&mut self, is_call: bool, target: usize) {
        let counter = if is_call {
            &*self.counters.calls
        } else {
            self.counters.of(target)
        };
        self.a.imm(RAX, counter.as_ptr() as u64);
        self.a.dec_mem32(Mem::at(RAX, 0));
        let hot = self.a.jcc(C::E);
        self.hot.push((hot, target));
    }

    /// Jumps to another instruction, paying for going back.
    fn go(&mut self, offset: i32) {
        let target = (self.index as i64 + 1 + offset as i64) as usize;
        if offset < 0 {
            self.a.dec_mem32(Mem::at(RT, at::RT_FUEL as i32));
            let more = self.a.jcc(C::Ne);
            self.a.mov(RDI, RT);
            let pc = self.pc(target);
            self.a.imm(RSI, pc);
            self.a.imm(RAX, Address::of2(native::fuel).word());
            self.a.call_reg(RAX);
            self.a.test(true, RAX, RAX);
            let tail = self.a.jcc(C::Ne);
            self.tails.push(tail);
            self.patch_here(more);
            self.count(false, target);
        }
        let at = self.a.jmp();
        self.jumps.push((at, target));
    }
    /// Jumps when a condition holds.
    fn go_if(&mut self, cc: C, offset: i32) {
        if offset < 0 {
            let skip = self.a.jcc(cc.negate());
            self.go(offset);
            self.patch_here(skip);
        } else {
            let at = self.a.jcc(cc);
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
                self.a.load(RAX, reg(b));
                self.a.store(reg(a), RAX);
            }
            LoadInt => self.store_constant(a, Value::int(i.imm())),
            LoadConst => self.store_constant(a, self.code.constants[i.imm() as usize]),
            LoadSpecial => {
                self.a.imm(RAX, i.imm() as u64);
                for k in 0..=i.x() as usize {
                    self.a.store(reg(a + k), RAX);
                }
            }
            LoadThis => {
                self.a.load(RAX, Mem::at(BASE, -8));
                self.a.store(reg(a), RAX);
            }
            LoadCallee => {
                self.a.load(RAX, Mem::at(BASE, -16));
                self.a.store(reg(a), RAX);
            }
            LoadScope => {
                self.a.load(RAX, Mem::at(BASE, -16));
                self.a.load(RAX, Mem::at(RAX, FUNCTION_SCOPE));
                self.a.store(reg(a), RAX);
            }

            Add | AddI => self.arithmetic(i, 0x58, i.op() == AddI),
            Sub | SubI => self.arithmetic(i, 0x5C, i.op() == SubI),
            Mul | MulI => self.arithmetic(i, 0x59, i.op() == MulI),
            Div => {
                self.a.load(RAX, reg(b));
                self.a.load(RCX, reg(i.c()));
                self.load_double(0, RAX);
                self.load_double(1, RCX);
                self.a.sd(0x5E, 0, 1);
                self.store_double(a, 0);
                self.note(seen::DOUBLE);
                self.otherwise(native::step);
            }
            Mod => {
                self.a.load(RAX, reg(b));
                self.a.load(RCX, reg(i.c()));
                self.need_int(RAX);
                self.need_int(RCX);
                // Non-negative by positive: no overflow and no -0.
                self.a.test(false, RAX, RAX);
                self.bail_if(C::L);
                self.a.test(false, RCX, RCX);
                self.bail_if(C::Le);
                self.a.cdq();
                self.a.idiv32(RCX);
                self.store_int(a, RDX);
                self.note(seen::INT);
                self.otherwise(native::step);
            }
            BitAnd | BitAndI => self.bitwise(i, Alu::And, i.op() == BitAndI),
            BitOr | BitOrI => self.bitwise(i, Alu::Or, i.op() == BitOrI),
            BitXor => self.bitwise(i, Alu::Xor, false),
            Shl | ShlI => self.shift(i, 4, i.op() == ShlI),
            Shr | ShrI => self.shift(i, 7, i.op() == ShrI),
            UShr | UShrI => self.shift(i, 5, i.op() == UShrI),
            Inc | Dec => {
                self.a.load(RAX, reg(b));
                self.a.alu(Alu::Cmp, true, RAX, TAG);
                let double = self.a.jcc(C::B);
                let op = if i.op() == Inc { Alu::Add } else { Alu::Sub };
                self.a.alu_imm(op, false, RAX, 1);
                self.bail_if(C::O);
                self.store_int(a, RAX);
                self.note(seen::INT);
                let done = self.a.jmp();
                self.patch_here(double);
                self.note(seen::DOUBLE);
                self.load_double(0, RAX);
                self.a.imm(RCX, 1.0f64.to_bits());
                self.a.movq_to_xmm(1, RCX);
                self.a.sd(if i.op() == Inc { 0x58 } else { 0x5C }, 0, 1);
                self.store_double(a, 0);
                self.patch_here(done);
                self.otherwise(native::step);
            }
            ToNumber | ToNumeric => {
                self.a.load(RAX, reg(b));
                self.a.test(true, RAX, TAG);
                self.bail_if(C::E);
                self.a.store(reg(a), RAX);
                self.otherwise(native::step);
            }
            BitNot => {
                self.a.load(RAX, reg(b));
                self.need_int(RAX);
                self.a.alu_imm(Alu::Xor, false, RAX, -1);
                self.store_int(a, RAX);
                self.note(seen::INT);
                self.otherwise(native::step);
            }

            Not => {
                self.truth(b);
                self.a.setcc(C::E, RAX);
                self.a.alu_imm(Alu::Or, false, RAX, Value::FALSE.0 as i32);
                self.a.store(reg(a), RAX);
            }
            StrictEq | StrictNe => {
                self.a.load(RAX, reg(b));
                self.a.load(RCX, reg(i.c()));
                let cc = self.strict_equality(i.op() == StrictEq);
                self.a.setcc(cc, RAX);
                self.a.alu_imm(Alu::Or, false, RAX, Value::FALSE.0 as i32);
                self.a.store(reg(a), RAX);
            }
            Lt | Le | Gt | Ge => {
                self.a.load(RAX, reg(b));
                self.a.load(RCX, reg(i.c()));
                let compare = match i.op() {
                    Lt => Compare::Lt,
                    Le => Compare::Le,
                    Gt => Compare::Gt,
                    _ => Compare::Ge,
                };
                let double = self.compare_ints();
                self.a.setcc(compare.int(), RAX);
                let done = double.map(|double| {
                    let done = self.a.jmp();
                    self.patch_here(double);
                    let cc = self.compare_doubles(compare);
                    self.a.setcc(cc, RAX);
                    done
                });
                done.into_iter().for_each(|at| self.patch_here(at));
                self.a.alu_imm(Alu::Or, false, RAX, Value::FALSE.0 as i32);
                self.a.store(reg(a), RAX);
                self.otherwise(native::step);
            }

            Jmp => self.go(i.imm()),
            Switch => self.switch(i),
            JTrue => {
                self.truth(a);
                self.go_if(C::Ne, i.imm());
            }
            JFalse => {
                self.truth(a);
                self.go_if(C::E, i.imm());
            }
            JNullish | JNotNullish => {
                self.a.load(RAX, reg(a));
                self.a.alu_imm(Alu::And, true, RAX, !8);
                self.a.alu_imm(Alu::Cmp, true, RAX, Value::NULL.0 as i32);
                self.go_if(if i.op() == JNullish { C::E } else { C::Ne }, i.imm());
            }
            JUndefined | JNotUndefined => {
                self.a.load(RAX, reg(a));
                self.a
                    .alu_imm(Alu::Cmp, true, RAX, Value::UNDEFINED.0 as i32);
                self.go_if(if i.op() == JUndefined { C::E } else { C::Ne }, i.imm());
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
                self.a.load(RAX, reg(a));
                if matches!(i.op(), JStrictEqI | JStrictNeI) {
                    self.a.imm(RCX, Value::int(i.b_signed()).0);
                } else {
                    self.a.load(RCX, reg(b));
                }
                let cc = self.strict_equality(matches!(i.op(), JStrictEq | JStrictEqI));
                self.go_if(cc, i.c_signed());
            }

            GetScoped | PutScoped => {
                self.a.load(RAX, reg(b));
                for _ in 0..i.x() {
                    self.a.load(RAX, Mem::at(RAX, at::SCOPE_PARENT as i32));
                }
                let slot = Mem::at(RAX, (at::SCOPE_DATA + i.c() * 8) as i32);
                if i.op() == GetScoped {
                    self.a.load(RAX, slot);
                    self.a.store(reg(a), RAX);
                } else {
                    self.a.load(RCX, reg(a));
                    self.a.store(slot, RCX);
                }
            }
            GetScopedCheck => {
                self.a.load(RAX, reg(b));
                for _ in 0..i.x() {
                    self.a.load(RAX, Mem::at(RAX, at::SCOPE_PARENT as i32));
                }
                self.a
                    .load(RAX, Mem::at(RAX, (at::SCOPE_DATA + i.c() * 8) as i32));
                self.a.test(true, RAX, RAX);
                self.bail_if(C::E);
                self.a.store(reg(a), RAX);
                self.otherwise(native::step);
            }
            CheckInit | CheckThis => {
                self.a.load(RAX, reg(a));
                self.a.test(true, RAX, RAX);
                self.bail_if(C::E);
                self.otherwise(native::step);
            }

            GetProp | GetMethod => self.get_property(i),
            PutProp => self.put_property(i),
            DefineProp | PutGlobal => self.call_helper(native::named),
            GetGlobal => self.get_global(i),
            GetPrivate | PutPrivate | DefinePrivate => self.private(i),
            GetIndex => {
                self.element_address(b, i.c(), Kind::Array as i32, 0xFF);
                self.a
                    .load(RAX, Mem::idx(RDX, RCX, 8, at::ELEMENTS_DATA as i32));
                self.a.test(true, RAX, RAX);
                self.bail_if(C::E);
                self.a.store(reg(a), RAX);
                self.note(seen_index::ARRAY);
                self.otherwise(native::indexed);
            }
            PutIndex => {
                let mask = 0xFF | (flag::ELEMENTS_READONLY as i32) << 16;
                self.element_address(a, b, Kind::Array as i32, mask);
                self.a
                    .lea(RDX, Mem::idx(RDX, RCX, 8, at::ELEMENTS_DATA as i32));
                // Filling a hole may have to ask the prototypes.
                self.a.load(RAX, Mem::at(RDX, 0));
                self.a.test(true, RAX, RAX);
                self.bail_if(C::E);
                self.a.load(RAX, reg(i.c()));
                self.a.store(Mem::at(RDX, 0), RAX);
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
            Concat | In | InstanceOf | ToObject | ToString | ToKey | LoadArguments | LoadRest
            | Typeof | Runtime => self.call_helper(native::operate),
            Yield => {
                let registers = self.code.register_count;
                crate::generators::stop(&mut self.a, i, self.index, registers, self.shared.ret);
                self.stop(Address::of2(native::suspend_yield));
            }
            InitialYield => self.stop(Address::of2(native::start_generator)),
            Await => self.call_helper(native::suspend_await),
            _ => self.call_helper(native::step),
        }
    }

    /// Records operand types for the optimizer, where the interpreter has not
    /// done so before this was compiled. Clobbers `rsi` and the flags.
    fn note(&mut self, bits: u8) {
        if self.code.instructions[self.index].x() & bits != bits {
            let x = self.pc(self.index) + 1;
            self.a.imm(RSI, x);
            self.a.or_mem8_imm(Mem::at(RSI, 0), bits);
        }
    }

    fn store_constant(&mut self, dst: usize, value: Value) {
        // Constants are kept alive by the code, and cells do not move.
        self.a.imm(RAX, value.0);
        self.a.store(reg(dst), RAX);
    }

    fn arithmetic(&mut self, i: Instr, double_op: u8, immediate: bool) {
        self.a.load(RAX, reg(i.b()));
        self.operand(RCX, immediate, i);
        let mut to_double = Vec::new();
        self.a.alu(Alu::Cmp, true, RAX, TAG);
        to_double.push(self.a.jcc(C::B));
        if !immediate {
            self.a.alu(Alu::Cmp, true, RCX, TAG);
            to_double.push(self.a.jcc(C::B));
        }
        // Work on a copy: on overflow the slow case starts over, but the
        // operands in registers must survive for the double case.
        self.a.mov32(RDX, RAX);
        match double_op {
            0x58 => self.a.alu(Alu::Add, false, RDX, RCX),
            0x5C => self.a.alu(Alu::Sub, false, RDX, RCX),
            _ => self.a.imul32(RDX, RCX),
        }
        self.bail_if(C::O);
        if double_op == 0x59 {
            // A zero may have to be -0.
            self.a.test(false, RDX, RDX);
            self.bail_if(C::E);
        }
        self.store_int(i.a(), RDX);
        self.note(seen::INT);
        if i.x() & (seen::DOUBLE | seen::OVERFLOW) != 0 {
            let done = self.a.jmp();
            to_double.into_iter().for_each(|at| self.patch_here(at));
            self.load_double(0, RAX);
            self.load_double(1, RCX);
            self.a.sd(double_op, 0, 1);
            self.store_double(i.a(), 0);
            self.patch_here(done);
        } else {
            self.bail.append(&mut to_double);
        }
        self.otherwise(match i.op() {
            Op::Add | Op::AddI => native::operate,
            _ => native::step,
        });
    }

    fn bitwise(&mut self, i: Instr, op: Alu, immediate: bool) {
        self.a.load(RAX, reg(i.b()));
        self.operand(RCX, immediate, i);
        self.need_int(RAX);
        if !immediate {
            self.need_int(RCX);
        }
        self.a.alu(op, false, RAX, RCX);
        self.store_int(i.a(), RAX);
        self.note(seen::INT);
        self.otherwise(native::step);
    }

    fn shift(&mut self, i: Instr, digit: u8, immediate: bool) {
        self.a.load(RAX, reg(i.b()));
        self.operand(RCX, immediate, i);
        self.need_int(RAX);
        if !immediate {
            self.need_int(RCX);
        }
        self.a.shift32_cl(digit, RAX);
        if digit == 5 {
            // An unsigned result past 2^31 is no int32.
            self.a.test(false, RAX, RAX);
            self.bail_if(C::L);
        }
        // A shift by zero leaves the upper half as it was.
        self.a.mov32(RAX, RAX);
        self.store_int(i.a(), RAX);
        self.note(seen::INT);
        self.otherwise(native::step);
    }

    /// Compares `rax` and `rcx` as int32s. Returns where to go when one is
    /// not, or bails out if doubles have not been seen here.
    fn compare_ints(&mut self) -> Option<usize> {
        let x = self.code.instructions[self.index].x();
        self.a.mov(RDX, RAX);
        // Both are ints when the smaller word is.
        self.a.alu(Alu::And, true, RDX, RCX);
        self.a.alu(Alu::Cmp, true, RDX, TAG);
        let double = if x & seen::DOUBLE != 0 {
            Some(self.a.jcc(C::B))
        } else {
            self.bail_if(C::B);
            None
        };
        self.note(seen::INT);
        self.a.alu(Alu::Cmp, false, RAX, RCX);
        double
    }
    /// Compares `rax` and `rcx` as doubles. The condition is false for NaN.
    fn compare_doubles(&mut self, compare: Compare) -> C {
        self.load_double(0, RAX);
        self.load_double(1, RCX);
        match compare {
            Compare::Lt | Compare::Le => self.a.ucomisd(1, 0),
            Compare::Gt | Compare::Ge => self.a.ucomisd(0, 1),
        }
        if matches!(compare, Compare::Lt | Compare::Gt) {
            C::A
        } else {
            C::Ae
        }
    }
    fn compare_jump(&mut self, i: Instr, compare: Compare, when: bool, immediate: bool) {
        self.a.load(RAX, reg(i.a()));
        if immediate {
            self.a.imm(RCX, Value::int(i.b_signed()).0);
        } else {
            self.a.load(RCX, reg(i.b()));
        }
        let pick = |cc: C| if when { cc } else { cc.negate() };
        let double = self.compare_ints();
        self.go_if(pick(compare.int()), i.c_signed());
        if let Some(double) = double {
            let done = self.a.jmp();
            self.patch_here(double);
            let cc = self.compare_doubles(compare);
            self.go_if(pick(cc), i.c_signed());
            self.patch_here(done);
        }
        self.otherwise(native::step);
    }

    /// Leaves "not equal to zero" in the flags when register `r` is true.
    fn truth(&mut self, r: usize) {
        self.a.load(RAX, reg(r));
        self.a.mov(RCX, RAX);
        self.a.alu_imm(Alu::And, true, RCX, !1);
        self.a.alu_imm(Alu::Cmp, true, RCX, Value::FALSE.0 as i32);
        let other = self.a.jcc(C::Ne);
        self.a.alu_imm(Alu::And, false, RAX, 1);
        let done = self.a.jmp();
        self.patch_here(other);
        self.a.call_mem(Mem::at(RT, at::RT_TRUTH as i32));
        self.patch_here(done);
    }

    /// Compares `rax` and `rcx` with `===`. The returned condition holds when
    /// the answer is `equal`.
    fn strict_equality(&mut self, equal: bool) -> C {
        // Two int32s are equal exactly when their words are.
        self.a.mov(RDX, RAX);
        self.a.alu(Alu::And, true, RDX, RCX);
        self.a.alu(Alu::Cmp, true, RDX, TAG);
        let other = self.a.jcc(C::B);
        self.a.alu(Alu::Cmp, true, RAX, RCX);
        self.a.setcc(C::E, RAX);
        let done = self.a.jmp();
        self.patch_here(other);
        self.a.call_mem(Mem::at(RT, at::RT_EQUAL as i32));
        self.patch_here(done);
        self.a.test(false, RAX, RAX);
        if equal { C::Ne } else { C::E }
    }

    // --- Properties --------------------------------------------------------------------

    /// Loads the address of the instruction's cache into `rcx`. Caches are
    /// boxed with the code and stay where they are.
    fn load_ic(&mut self, i: Instr) -> IcKind {
        let ic = &raw const self.code.ics[i.index()];
        self.a.imm(RCX, ic as u64);
        // SAFETY: a cache of live code.
        unsafe { (*ic).kind }
    }
    fn need_ic_kind(&mut self, kind: IcKind) {
        // The cache may have been refilled in another way since.
        self.a
            .cmp_mem8_imm(Mem::at(RCX, at::IC_KIND as i32), kind as u8);
        self.bail_if(C::Ne);
    }
    fn need_epoch(&mut self) {
        self.a.load32(RDX, Mem::at(RT, at::RT_EPOCH as i32));
        self.a.cmp32_mem(RDX, Mem::at(RCX, at::IC_EPOCH as i32));
        self.bail_if(C::Ne);
    }
    /// Loads the cached slot of the object in `rax` into `rax`.
    fn load_slot(&mut self, inline: bool) {
        self.a.load32(RDX, Mem::at(RCX, at::IC_OFFSET as i32));
        if !inline {
            self.a.load(RAX, Mem::at(RAX, at::OBJECT_SLOTS as i32));
        }
        self.a.load(RAX, Mem::idx(RAX, RDX, 1, 0));
    }

    /// `IterNext` of a plain array whose next element is there. Everything else,
    /// the end included, is for the helper.
    fn iter_next(&mut self, i: Instr) {
        let (array, next, at) = (i.b(), i.b() + 1, i.b() + 2);
        // Built-in iterators keep their `next` method there.
        self.a.cmp_mem_imm(reg(next), Value::EMPTY.0 as i32);
        self.bail_if(C::Ne);
        self.a.load(RAX, reg(array));
        // Undefined when the loop is over.
        self.need_cell(RAX);
        self.a.load(RCX, reg(at));
        self.a.mov32(RCX, RCX);
        self.a.cmp32_mem(RCX, Mem::at(RAX, at::ARRAY_LENGTH as i32));
        self.bail_if(C::Ae);
        self.a.load(RDX, Mem::at(RAX, at::OBJECT_ELEMENTS as i32));
        self.a.cmp32_mem(RCX, Mem::at(RDX, at::ELEMENTS_LEN as i32));
        self.bail_if(C::Ae);
        self.a
            .load(RDX, Mem::idx(RDX, RCX, 8, at::ELEMENTS_DATA as i32));
        self.a.test(true, RDX, RDX);
        self.bail_if(C::E);
        self.a.store(reg(i.a()), RDX);
        self.a.alu_imm(Alu::Add, false, RCX, 1);
        self.store_int(at, RCX);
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
        self.a.imm(RCX, f.addr());
        self.natives.push(f);
        self.a.cmp_mem(RCX, reg(window));
        miss.push(self.a.jcc(C::Ne));
        self.a.load(RAX, reg(window + 1));
        self.a.test(true, RAX, NOT_CELL);
        miss.push(self.a.jcc(C::Ne));
        self.a
            .cmp_mem8_imm(Mem::at(RAX, at::CELL_KIND as i32), Kind::String as u8);
        miss.push(self.a.jcc(C::Ne));
        self.a.load(RCX, reg(window + 2));
        self.a.alu(Alu::Cmp, true, RCX, TAG);
        miss.push(self.a.jcc(C::B));
        self.a.mov32(RCX, RCX);
        self.a.cmp32_mem(RCX, Mem::at(RAX, 8));
        miss.push(self.a.jcc(C::Ae));
        self.a.call_mem(Mem::at(RT, at::RT_UNIT as i32));
        self.store_int(i.a(), RAX);
        let done = self.a.jmp();
        self.jumps.push((done, self.next_index()));
        miss.into_iter().for_each(|at| self.patch_here(at));
    }

    /// Joins two strings if that is what the operands of `+` are.
    fn probe_strings(&mut self, i: Instr) {
        let mut miss = Vec::new();
        for (r, operand) in [(RAX, i.b()), (RCX, i.c())] {
            self.a.load(r, reg(operand));
            self.a.test(true, r, NOT_CELL);
            miss.push(self.a.jcc(C::Ne));
            self.a
                .cmp_mem8_imm(Mem::at(r, at::CELL_KIND as i32), Kind::String as u8);
            miss.push(self.a.jcc(C::Ne));
        }
        self.a.call_mem(Mem::at(RT, at::RT_CONCAT as i32));
        self.a.test(true, RAX, RAX);
        miss.push(self.a.jcc(C::E));
        self.a.store(reg(i.a()), RAX);
        let done = self.a.jmp();
        self.jumps.push((done, self.next_index()));
        miss.into_iter().for_each(|at| self.patch_here(at));
    }

    /// Looks for a named property in the table that all code shares, and goes on
    /// after the instruction if that did it. Not before the place's own cache
    /// has seen a second shape: the optimizer goes by what that has learned.
    fn probe(&mut self, i: Instr) {
        let ic = &raw const self.code.ics[i.index()];
        // SAFETY: a cache of live code.
        let key = unsafe { (*ic).key.0 };
        self.a.imm(RCX, ic as u64);
        let mut miss = Vec::new();
        self.a.cmp_mem8_imm(Mem::at(RCX, at::IC_MISSES as i32), 2);
        miss.push(self.a.jcc(C::B));
        let puts = i.op() == Op::PutProp;
        let object = if puts { i.a() } else { i.b() };
        self.a.load(RAX, reg(object));
        self.a.test(true, RAX, NOT_CELL);
        miss.push(self.a.jcc(C::Ne));
        // The cache has to see each shape once: see `Ic::seen`.
        self.a.load32(RDX, Mem::at(RAX, 0));
        self.a.load32(RSI, Mem::at(RCX, at::IC_SEEN as i32));
        self.a.bt32(RSI, RDX);
        miss.push(self.a.jcc(C::Ae));
        if puts {
            self.a.load(RCX, reg(i.b()));
            self.a.store(Mem::at(RT, at::RT_NATIVE_VALUE as i32), RCX);
            self.a.imm(RCX, key | opon_vm::shared::WRITE);
            self.a.call_mem(Mem::at(RT, at::RT_PUT as i32));
        } else {
            self.a.imm(RCX, key);
            self.a.call_mem(Mem::at(RT, at::RT_GET as i32));
            self.a.test(true, RAX, RAX);
        }
        miss.push(self.a.jcc(C::E));
        if i.op() == Op::GetMethod {
            self.a.load(RCX, reg(object));
            self.a.store(reg(i.a() + 1), RCX);
        }
        if !puts {
            self.a.store(reg(i.a()), RAX);
        }
        let done = self.a.jmp();
        self.jumps.push((done, self.next_index()));
        miss.into_iter().for_each(|at| self.patch_here(at));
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
        self.a.load(RAX, reg(i.b()));
        self.need_cell(RAX);
        if i.op() == Op::GetMethod {
            self.a.mov(RSI, RAX);
        }
        self.a.load32(RDX, Mem::at(RAX, 0));
        self.a.cmp32_mem(RDX, Mem::at(RCX, at::IC_SHAPE as i32));
        self.bail_if(C::Ne);
        self.need_ic_kind(kind);
        match kind {
            IcKind::ArrayLength => {
                self.a.load32(RAX, Mem::at(RAX, at::ARRAY_LENGTH as i32));
                self.a.test(false, RAX, RAX);
                self.bail_if(C::L);
                self.a.alu(Alu::Or, true, RAX, TAG);
            }
            IcKind::Inline | IcKind::Slots => self.load_slot(kind == IcKind::Inline),
            _ => {
                self.need_epoch();
                self.a.load(RAX, Mem::at(RCX, at::IC_HOLDER as i32));
                self.load_slot(kind == IcKind::HolderInline);
            }
        }
        if i.op() == Op::GetMethod {
            self.a.store(reg(i.a() + 1), RSI);
        }
        self.a.store(reg(i.a()), RAX);
        self.otherwise(native::named);
    }

    fn put_property(&mut self, i: Instr) {
        let kind = self.load_ic(i);
        if !matches!(kind, IcKind::Inline | IcKind::Slots) {
            self.probe(i);
            return self.call_helper(native::named);
        }
        self.a.load(RAX, reg(i.a()));
        self.need_cell(RAX);
        self.a.load32(RDX, Mem::at(RAX, 0));
        self.a.cmp32_mem(RDX, Mem::at(RCX, at::IC_SHAPE as i32));
        self.bail_if(C::Ne);
        self.need_ic_kind(kind);
        self.a.load32(RDX, Mem::at(RCX, at::IC_OFFSET as i32));
        if kind == IcKind::Slots {
            self.a.load(RAX, Mem::at(RAX, at::OBJECT_SLOTS as i32));
        }
        self.a.load(RCX, reg(i.b()));
        self.a.store(Mem::idx(RAX, RDX, 1, 0), RCX);
        self.otherwise(native::named);
    }

    fn private(&mut self, i: Instr) {
        let index = self.code.instructions[self.index + 1].imm() as usize;
        let ic = &raw const self.code.ics[index];
        let gets = i.op() == Op::GetPrivate;
        let (object, key) = if gets { (i.b(), i.c()) } else { (i.a(), i.b()) };
        let adds = i.op() == Op::DefinePrivate;
        self.a.imm(RCX, ic as u64);
        self.a.load(RAX, reg(object));
        self.need_cell(RAX);
        self.a.load32(RDX, Mem::at(RAX, 0));
        self.a.cmp32_mem(RDX, Mem::at(RCX, at::IC_SHAPE as i32));
        self.bail_if(C::Ne);
        self.a.load(RDX, reg(key));
        self.a.cmp_mem(RDX, Mem::at(RCX, at::IC_HOLDER as i32));
        self.bail_if(C::Ne);
        self.need_ic_kind(if adds {
            IcKind::AddInline
        } else {
            IcKind::Inline
        });
        if adds {
            self.a.load32(RDX, Mem::at(RCX, at::IC_NEW_SHAPE as i32));
            self.a.store32(Mem::at(RAX, 0), RDX);
        }
        self.a.load32(RDX, Mem::at(RCX, at::IC_OFFSET as i32));
        if gets {
            self.a.load(RAX, Mem::idx(RAX, RDX, 1, 0));
            self.a.store(reg(i.a()), RAX);
        } else {
            self.a.load(RCX, reg(i.c()));
            self.a.store(Mem::idx(RAX, RDX, 1, 0), RCX);
        }
        self.otherwise(native::private);
    }

    fn get_global(&mut self, i: Instr) {
        let kind = self.load_ic(i);
        if !matches!(kind, IcKind::Inline | IcKind::Slots) {
            return self.call_helper(native::named);
        }
        self.a.load(RAX, Mem::at(RCX, at::IC_HOLDER as i32));
        self.a.test(true, RAX, RAX);
        self.bail_if(C::E);
        self.a.load32(RDX, Mem::at(RAX, 0));
        self.a.cmp32_mem(RDX, Mem::at(RCX, at::IC_SHAPE as i32));
        self.bail_if(C::Ne);
        self.need_epoch();
        self.need_ic_kind(kind);
        self.load_slot(kind == IcKind::Inline);
        // An uninitialised `let`.
        self.a.test(true, RAX, RAX);
        self.bail_if(C::E);
        self.a.store(reg(i.a()), RAX);
        self.otherwise(native::named);
    }

    /// Checks an indexed access to an array's dense elements. Leaves the
    /// elements in `rdx` and the index in `rcx`.
    fn element_address(&mut self, object: usize, key: usize, kind: i32, mask: i32) {
        self.a.load(RAX, reg(object));
        self.a.load(RCX, reg(key));
        self.need_cell(RAX);
        self.need_int(RCX);
        // Kind and flags in one compare.
        self.a.load32(RDX, Mem::at(RAX, at::CELL_KIND as i32));
        self.a.alu_imm(Alu::And, false, RDX, mask);
        self.a.alu_imm(Alu::Cmp, false, RDX, kind);
        self.bail_if(C::Ne);
        self.a.load(RDX, Mem::at(RAX, at::OBJECT_ELEMENTS as i32));
        // A negative index is a huge unsigned one.
        self.a.mov32(RCX, RCX);
        self.a.cmp32_mem(RCX, Mem::at(RDX, at::ELEMENTS_LEN as i32));
        self.bail_if(C::Ae);
    }

    // --- Calls ---------------------------------------------------------------------------

    fn call(&mut self, i: Instr, helper: CallHelper) {
        let callees = match i.op() {
            Op::Call => Callees::read(self.code.instructions[self.index + 1]),
            _ => Callees::None,
        };
        let known = match callees {
            Callees::One(f) if f.kind() == Kind::Function => Some(opon_vm::function::js(f).code),
            Callees::Closures(code) if !code.is_hosted() => Some(code),
            _ => None,
        };
        let mut returns = Vec::new();
        if i.op() == Op::Call
            && let Some(callee) = known
            && self.can_push(callee)
        {
            returns.push(self.push_call(i, callee));
        }
        let bail = std::mem::take(&mut self.bail);
        bail.into_iter().for_each(|at| self.patch_here(at));
        self.a.mov(RDI, RT);
        let pc = self.pc(self.index);
        self.a.imm(RSI, pc);
        returns.push(self.a.lea_code(RDX));
        self.a.imm(RAX, Address::of3(helper).word());
        self.a.call_reg(RAX);
        self.a.test(true, RAX, RAX);
        let done = self.a.jcc(C::E);
        self.jumps.push((done, self.next_index()));
        self.a.test(true, RDX, RDX);
        let tail = self.a.jcc(C::E);
        self.tails.push(tail);
        self.a.load(BASE, Mem::at(RT, at::RT_FRAME as i32));
        self.a.load(BASE, Mem::at(BASE, at::FRAME_BASE as i32));
        self.a.alu_imm(Alu::Sub, true, RSP, 8);
        self.a.call_reg(RAX);
        // Callees come back here with the result in `rax` and this frame,
        // which is the newest again, in `rcx`.
        returns.into_iter().for_each(|at| self.patch_here(at));
        self.returns.push((self.index as u32, self.a.pos() as u32));
        self.a.alu_imm(Alu::Add, true, RSP, 8);
        self.a.load(BASE, Mem::at(RCX, at::FRAME_BASE as i32));
        self.a.store(reg(i.a()), RAX);
        self.a.lea(RDX, reg(self.code.register_count as usize));
        self.a.store(Mem::at(RT, at::RT_TOP as i32), RDX);
        self.a.imm(RDX, self.code.realm.to_value().0);
        self.a.store(Mem::at(RT, at::RT_REALM as i32), RDX);
    }

    /// The callee takes over this frame and returns to its caller, whose
    /// address stays on the native stack.
    fn tail_call(&mut self, i: Instr) {
        let known = match Callees::read(self.code.instructions[self.index + 1]) {
            Callees::One(f) if f.kind() == Kind::Function => Some(opon_vm::function::js(f).code),
            Callees::Closures(code) if !code.is_hosted() => Some(code),
            _ => None,
        };
        if let Some(callee) = known
            && !self.code.flags.needs_arguments
            && self.can_push(callee)
        {
            let window = i.b();
            self.need_code(window, callee);
            self.a.load(RCX, Mem::at(RT, at::RT_FRAME as i32));
            let special = !frame_flag::ENTRY as i32;
            self.a
                .test_mem32_imm(Mem::at(RCX, at::FRAME_FLAGS as i32), special);
            self.bail_if(C::Ne);
            self.a.lea(RDI, reg(callee.register_count as usize));
            self.a.cmp_mem(RDI, Mem::at(RT, at::RT_TOP_LIMIT as i32));
            self.bail_if(C::Ae);
            self.a.dec_mem32(Mem::at(RT, at::RT_FUEL as i32));
            self.bail_if(C::E);
            for k in 0..i.c() + LINKAGE {
                self.a.load(RAX, reg(window + k));
                self.a
                    .store(Mem::at(BASE, (k as i32 - LINKAGE as i32) * 8), RAX);
            }
            for missing in i.c()..callee.param_count as usize {
                self.a.store_imm(reg(missing), Value::UNDEFINED.0 as i32);
            }
            self.a.store(Mem::at(RCX, at::FRAME_CODE as i32), RDX);
            self.a.store(Mem::at(RT, at::RT_TOP as i32), RDI);
            self.a.jmp_mem(Mem::at(RDX, at::CODE_ENTRY as i32));
        }
        let bail = std::mem::take(&mut self.bail);
        bail.into_iter().for_each(|at| self.patch_here(at));
        self.a.mov(RDI, RT);
        let pc = self.pc(self.index);
        self.a.imm(RSI, pc);
        self.a.imm(RAX, Address::of2(native::tail_call).word());
        self.a.call_reg(RAX);
        self.a.test(true, RAX, RAX);
        let done = self.a.jcc(C::E);
        self.jumps.push((done, self.next_index()));
        self.a.test(true, RDX, RDX);
        let tail = self.a.jcc(C::E);
        self.tails.push(tail);
        self.a.load(BASE, Mem::at(RT, at::RT_FRAME as i32));
        self.a.load(BASE, Mem::at(BASE, at::FRAME_BASE as i32));
        self.a.jmp_reg(RAX);
    }

    /// Bails out unless register `r` holds a function with this code, whose
    /// address is then in `rdx`.
    fn need_code(&mut self, r: usize, callee: Internal<Code>) {
        self.a.load(RAX, reg(r));
        self.need_cell(RAX);
        self.a
            .cmp_mem8_imm(Mem::at(RAX, at::CELL_KIND as i32), Kind::Function as u8);
        self.bail_if(C::Ne);
        self.a.imm(RDX, callee.to_value().0);
        self.callees.push(callee);
        self.a.cmp_mem(RDX, Mem::at(RAX, at::FUNCTION_CODE as i32));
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

    /// Calls a function if its code is `callee`, else bails out. Returns where
    /// to patch in the address it returns to.
    fn push_call(&mut self, i: Instr, callee: Internal<Code>) -> usize {
        let window = i.b() + LINKAGE;
        self.need_code(i.b(), callee);
        self.a
            .lea(RDI, reg(window + callee.register_count as usize));
        self.a.cmp_mem(RDI, Mem::at(RT, at::RT_TOP_LIMIT as i32));
        self.bail_if(C::Ae);
        self.a.load(RCX, Mem::at(RT, at::RT_FRAME as i32));
        self.a.lea(R8, Mem::at(RCX, at::FRAME_SIZE as i32));
        self.a.cmp_mem(R8, Mem::at(RT, at::RT_FRAME_LIMIT as i32));
        self.bail_if(C::Ae);
        self.a.dec_mem32(Mem::at(RT, at::RT_FUEL as i32));
        self.bail_if(C::E);
        for missing in i.c()..callee.param_count as usize {
            self.a
                .store_imm(reg(window + missing), Value::UNDEFINED.0 as i32);
        }
        let pc = self.pc(self.next_index());
        self.a.imm(RSI, pc);
        self.a.store(Mem::at(RCX, at::FRAME_PC as i32), RSI);
        let returns = self.a.lea_code(RSI);
        self.a.store(Mem::at(RCX, at::FRAME_NATIVE_PC as i32), RSI);
        self.a.lea(BASE, reg(window));
        self.a.store(Mem::at(R8, at::FRAME_CODE as i32), RDX);
        self.a.store(Mem::at(R8, at::FRAME_BASE as i32), BASE);
        let is_async = callee.flags.is_async && !callee.flags.is_generator;
        let flags = if is_async { frame_flag::ASYNC } else { 0 };
        self.a
            .store32_imm(Mem::at(R8, at::FRAME_RESULT as i32), i.a() as i32);
        self.a
            .store32_imm(Mem::at(R8, at::FRAME_FLAGS as i32), flags as i32);
        self.a.store(Mem::at(RT, at::RT_FRAME as i32), R8);
        self.a.store(Mem::at(RT, at::RT_TOP as i32), RDI);
        self.a.alu_imm(Alu::Sub, true, RSP, 8);
        self.a.call_mem(Mem::at(RDX, at::CODE_ENTRY as i32));
        returns
    }

    /// `Yield` and `InitialYield`, whose helper takes the frame away. When machine
    /// code waits for the value, this does what the stub `deliver` does, but as a
    /// return from the call it was, if it was.
    fn stop(&mut self, helper: Address) {
        self.a.mov(RDI, RT);
        let pc = self.pc(self.index);
        self.a.imm(RSI, pc);
        self.a.imm(RAX, helper.word());
        self.a.call_reg(RAX);
        self.a.imm(RCX, self.shared.deliver as u64);
        self.a.alu(Alu::Cmp, true, RAX, RCX);
        let tail = self.a.jcc(C::Ne);
        self.tails.push(tail);
        self.a.load(RAX, Mem::at(RT, at::RT_NATIVE_VALUE as i32));
        self.a.load(RCX, Mem::at(RT, at::RT_FRAME as i32));
        self.a.load(RDX, Mem::at(RCX, at::FRAME_NATIVE_PC as i32));
        self.a.cmp_mem(RDX, Mem::at(RSP, 0));
        let unlinked = self.a.jcc(C::Ne);
        self.a.ret();
        self.patch_here(unlinked);
        self.a.imm(RSI, self.shared.ret as u64);
        self.a.jmp_reg(RSI);
    }

    fn ret(&mut self, i: Instr) {
        self.a.load(RCX, Mem::at(RT, at::RT_FRAME as i32));
        if i.op() == Op::Ret {
            self.a.load(RAX, reg(i.a()));
        } else {
            self.a.imm(RAX, Value::UNDEFINED.0);
        }
        self.a.load32(RDX, Mem::at(RCX, at::FRAME_FLAGS as i32));
        self.a.test(false, RDX, RDX);
        let special = self.a.jcc(C::Ne);
        let pop = self.a.pos();
        self.a.alu_imm(Alu::Sub, true, RCX, at::FRAME_SIZE as i32);
        self.a.store(Mem::at(RT, at::RT_FRAME as i32), RCX);
        self.a.load(RDX, Mem::at(RCX, at::FRAME_NATIVE_PC as i32));
        self.a.cmp_mem(RDX, Mem::at(RSP, 0));
        let unlinked = self.a.jcc(C::Ne);
        self.a.ret();
        self.patch_here(unlinked);
        self.a.imm(RSI, self.shared.ret as u64);
        self.a.jmp_reg(RSI);
        self.patch_here(special);
        self.a
            .alu_imm(Alu::Cmp, false, RDX, frame_flag::ENTRY as i32);
        let other = self.a.jcc(C::Ne);
        self.a.imm(RSI, self.shared.entry_ret as u64);
        self.a.jmp_reg(RSI);
        self.patch_here(other);
        self.a
            .alu_imm(Alu::Cmp, false, RDX, frame_flag::CONSTRUCT as i32);
        self.bail_if(C::Ne);
        // A constructor's result counts only when it is an object.
        let mut keep_this = Vec::new();
        if i.op() == Op::Ret {
            self.a.test(true, RAX, NOT_CELL);
            keep_this.push(self.a.jcc(C::Ne));
            self.a
                .cmp_mem8_imm(Mem::at(RAX, at::CELL_KIND as i32), Kind::Object as u8);
            let object = self.a.jcc(C::Ae);
            self.a.patch(object, pop);
        }
        keep_this.into_iter().for_each(|at| self.patch_here(at));
        self.a.load(RAX, Mem::at(BASE, -8));
        let done = self.a.jmp();
        self.a.patch(done, pop);
        self.otherwise(native::return_special);
    }
}

/// `FunctionCell::scope`
const FUNCTION_SCOPE: i32 = std::mem::offset_of!(opon_vm::function::FunctionCell, scope) as i32;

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
            Compare::Lt => C::L,
            Compare::Le => C::Le,
            Compare::Gt => C::G,
            Compare::Ge => C::Ge,
        }
    }
}
