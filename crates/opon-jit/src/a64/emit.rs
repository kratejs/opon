//! ARM64 code for the optimizer's graph. On ARM64 this is the module
//! `opt::emit`; the one for x86-64 has the same outline.
//!
//! Fixed registers are those of the baseline tier: `x19` the outermost frame's
//! registers, `x20` the runtime, `x21` the number tag, `x22` the bits no cell
//! pointer has, `sp` the spill slots. `x14` to `x16`, `d0` and `d1` are scratch
//! inside one instruction and `x17` inside the assembler. The small stubs may
//! change `x11` to `x13`, too. The rest, but for `x18`, `x29` and `x30`, is the
//! allocator's.
//!
//! A failed check jumps to a stub that puts the exit's number into `x17` and goes
//! to the function's common exit, which saves all registers and calls
//! [`super::exit::leave`].

use super::alloc::*;
use super::build::Graph;
use super::exit::Exits;
use super::ir::*;
use crate::a64::asm::*;
use crate::a64::baseline::{BASE, NOT_CELL, RT, SPILL_SLOTS, TAG};
use crate::a64::stubs;
use crate::tiers::Shared;
use opon_bytecode::isa::Op as Bc;
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::code::{Callees, Code};
use opon_vm::interp::frame_flag;
use opon_vm::iterate::Stepper;
use opon_vm::native::{self, layout as at};
use opon_vm::object::Internal;
use opon_vm::string::{JsString, STRING_DATA, str_flag};

/// Scratch. The first also takes results and addresses to call.
const S0: u8 = 16;
const S1: u8 = 15;
const S2: u8 = 14;

/// `StringCell::len`
const STRING_LEN: i32 = 8;

/// General registers for values, those last that Rust functions preserve.
pub const GENERAL: [u8; 17] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 23, 24, 25, 26, 27, 28];
/// Float registers for values, likewise.
pub const FLOATS: [u8; 30] = [
    2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 8, 9, 10, 11,
    12, 13, 14, 15,
];
/// Whether Rust functions preserve the last of them.
pub const FLOATS_PRESERVED: bool = true;
fn is_preserved(l: &Loc) -> bool {
    matches!(l, Loc::Reg(23..=28) | Loc::Xmm(8..=15))
}

/// Slots after the spilled values where registers wait out a call.
const SAVED: usize = 40;

/// Bytes that the general and float registers take when saved, in this order.
const SAVE_BYTES: i32 = 512;
/// Of the words saved, which is the first float register...
pub const SAVED_FLOATS: usize = 32;
/// ...and which has the address of the spill slots, in place of `x31`.
pub const SAVED_SPILLS: usize = 31;

pub struct Emitted {
    pub code: Vec<u8>,
    pub entry: usize,
}

/// Compiles the graph. `None` if it needs more stack than there is.
pub fn emit(
    graph: &Graph,
    al: &Allocation,
    exits: &mut Exits,
    shared: Shared,
    free_list: &dyn Fn(usize) -> Option<*const u8>,
) -> Option<Emitted> {
    if al.slots as usize + SAVED >= SPILL_SLOTS {
        return None;
    }
    let f = &graph.f;
    let mut uses = vec![0u32; f.values.len()];
    for block in &f.blocks {
        for inst in &block.insts {
            inst.args.iter().for_each(|&a| uses[a as usize] += 1);
            if let Some(s) = inst.state {
                f.state_values(s).for_each(|v| uses[v as usize] += 1);
            }
        }
        if let Term::Branch(v, ..) = block.term {
            uses[v as usize] += 1;
        }
    }
    // Some 10 bytes for each value; the verifier takes much more.
    let mut reach = match f.values.len() * if exits.verify { 40 } else { 1 } {
        0..2000 => Reach::Near,
        2000..80_000 => Reach::Middle,
        _ => Reach::Far,
    };
    loop {
        let mut e = Emitter {
            a: Asm::new(reach),
            f,
            graph,
            al,
            exits,
            shared,
            free_list,
            uses: &uses,
            labels: vec![usize::MAX; f.blocks.len()],
            jumps: Vec::new(),
            stubs: Vec::new(),
            stub_of: HashMap::default(),
            tails: Vec::new(),
            interpreted: Vec::new(),
            slow: Vec::new(),
            pool: Vec::new(),
            index: 0,
            has_jsconv: std::arch::is_aarch64_feature_detected!("jsconv"),
        };
        e.run();
        if !e.a.failed {
            return Some(Emitted {
                code: e.a.code,
                entry: 0,
            });
        }
        // Exits of the first try stay in the list, unused.
        reach = reach.next()?;
    }
}

/// Code for a rare case, placed after everything else.
enum Slow {
    /// A step of an iterator that needed no frame.
    Iterated { from: Vec<usize>, back: usize },
    /// Boxing a NaN: the scratch or result register to fill, and back.
    Nan { from: usize, dst: u8, back: usize },
    /// A call of a Rust function, whose result goes to `S0`.
    Call {
        from: Vec<usize>,
        args: Vec<Arg>,
        address: Address,
        saved: Vec<Loc>,
        back: usize,
    },
    /// A call of a stub, which keeps all registers but the scratch ones, with
    /// one or two values.
    Stub {
        from: Vec<usize>,
        args: [Option<V>; 2],
        stub: usize,
        dst: u8,
        back: usize,
    },
    /// `S0` holds a value whose lowest bit is the answer.
    LowestBit { from: Vec<usize>, back: usize },
    /// Out of fuel at a state.
    Fuel {
        from: usize,
        state: S,
        dst: u8,
        back: usize,
    },
    /// A call the runtime has to look at.
    CallJs {
        from: Vec<usize>,
        helper: Address,
        pc: u64,
        /// See `native::call_at`.
        window: u64,
        place: i32,
        back: usize,
    },
    /// A call whose helper did everything and put the result in a register of
    /// the frame.
    Done {
        from: Vec<usize>,
        place: i32,
        back: usize,
    },
}

#[derive(Clone, Copy)]
enum Arg {
    Runtime,
    Imm(u64),
    Value(V),
}

/// A second operand.
enum Operand {
    Reg(u8),
    Imm(i32),
}

struct Emitter<'a> {
    a: Asm,
    f: &'a Func,
    graph: &'a Graph,
    al: &'a Allocation,
    exits: &'a mut Exits,
    shared: Shared,
    free_list: &'a dyn Fn(usize) -> Option<*const u8>,
    uses: &'a [u32],
    labels: Vec<usize>,
    jumps: Vec<(usize, B)>,
    /// Jumps to exits: patch position and exit number.
    stubs: Vec<(usize, u32)>,
    stub_of: HashMap<S, u32>,
    /// Jumps to the code that goes on at the address in `x0`.
    tails: Vec<usize>,
    /// Returns to callers that the interpreter runs: see `Shared::ret`.
    interpreted: Vec<usize>,
    slow: Vec<Slow>,
    /// Constants after the code, and what refers to each.
    pool: Vec<(u64, Vec<usize>)>,
    /// Number of the instruction being emitted.
    index: u32,
    /// Whether the processor has `ToInt32`.
    has_jsconv: bool,
}

fn frame_reg(s: i32) -> Mem {
    Mem::at(BASE, s * 8)
}
fn spill(slot: u32) -> Mem {
    Mem::at(SP, slot as i32 * 8)
}
fn rt(offset: usize) -> Mem {
    Mem::at(RT, offset as i32)
}

impl Emitter<'_> {
    fn run(&mut self) {
        if self.graph.contexts.len() > 1 {
            self.raise_top();
        }
        let order = &self.al.order;
        for (i, &b) in order.iter().enumerate() {
            let block = &self.f.blocks[b as usize];
            let is_header = block.preds.len() > 1
                && block
                    .preds
                    .iter()
                    .any(|&p| self.labels[p as usize] == usize::MAX);
            if is_header && !block.cold {
                self.align();
            }
            self.labels[b as usize] = self.a.pos();
            self.block(b, order.get(i + 1).copied());
        }
        while let Some(slow) = self.slow.pop() {
            self.slow_case(slow);
        }
        let tails = std::mem::take(&mut self.tails);
        tails.into_iter().for_each(|at| self.here(at));
        self.jump_to(self.shared.resume);
        let interpreted = std::mem::take(&mut self.interpreted);
        interpreted.into_iter().for_each(|at| self.here(at));
        self.jump_to(self.shared.ret);
        self.exit_stubs();
        for (at, b) in std::mem::take(&mut self.jumps) {
            self.a.patch(at, self.labels[b as usize]);
        }
        self.align();
        for (bits, at) in std::mem::take(&mut self.pool) {
            let here = self.a.pos();
            self.a.code.extend_from_slice(&bits.to_le_bytes());
            at.into_iter().for_each(|at| self.a.patch(at, here));
        }
    }
    fn align(&mut self) {
        while !self.a.pos().is_multiple_of(16) {
            self.a.nop();
        }
    }
    fn jump_to(&mut self, shared: *const u8) {
        self.a.imm(S0, shared as u64);
        self.a.jump_reg(S0);
    }
    fn call_rust(&mut self, address: Address) {
        self.a.imm(S0, address.word());
        self.a.call_reg(S0);
    }

    // --- Places ----------------------------------------------------------------------------

    fn loc(&self, v: V) -> Loc {
        self.al.loc[v as usize]
    }
    fn constant(&self, v: V) -> Option<u64> {
        match self.loc(v) {
            Loc::Const(bits) => Some(bits),
            _ => None,
        }
    }
    /// A constant that is, sign-extended, one of 32 bits.
    fn small(&self, v: V) -> Option<i32> {
        let bits = self.constant(v)?;
        match self.f.repr(v) {
            Repr::I32 => Some(bits as i32),
            _ => i32::try_from(bits as i64).ok(),
        }
    }
    /// A register holding a value: its own, or `scratch`.
    fn get(&mut self, v: V, scratch: u8) -> u8 {
        match self.loc(v) {
            Loc::Reg(r) => return r,
            Loc::Spill(s) => self.a.load(scratch, spill(s)),
            Loc::Const(bits) => self.a.imm(scratch, bits),
            loc => panic!("v{v} is in no general register: {loc:?}"),
        }
        scratch
    }
    /// The same, or the zero register. For what is only read, and not as an
    /// address.
    fn get_or_zero(&mut self, v: V, scratch: u8) -> u8 {
        if self.constant(v) == Some(0) {
            ZR
        } else {
            self.get(v, scratch)
        }
    }
    /// The same for a double.
    fn get_float(&mut self, v: V, scratch: u8) -> u8 {
        match self.loc(v) {
            Loc::Xmm(x) => return x,
            Loc::Spill(s) => self.a.load_as(Move::F64, scratch, spill(s)),
            Loc::Const(bits) => self.load_float(scratch, bits),
            loc => panic!("v{v} is in no float register: {loc:?}"),
        }
        scratch
    }
    fn load_float(&mut self, x: u8, bits: u64) {
        if self.a.float_imm(x, bits) {
        } else if self.a.reach == Reach::Far {
            self.a.imm(TMP, bits);
            self.a.float_of_bits(x, TMP);
        } else {
            let at = self.a.float_pool(x);
            match self.pool.iter_mut().find(|p| p.0 == bits) {
                Some(p) => p.1.push(at),
                None => self.pool.push((bits, vec![at])),
            }
        }
    }
    /// A register, or a constant if it is small.
    fn operand(&mut self, v: V, scratch: u8) -> Operand {
        match self.small(v) {
            Some(n) => Operand::Imm(n),
            None => Operand::Reg(self.get(v, scratch)),
        }
    }
    /// The register to compute a result in.
    fn dst(&self, v: V) -> u8 {
        if let Loc::Reg(r) = self.loc(v) { r } else { S0 }
    }
    fn dst_float(&self, v: V) -> u8 {
        if let Loc::Xmm(x) = self.loc(v) { x } else { 0 }
    }
    fn put(&mut self, v: V, r: u8) {
        match self.loc(v) {
            Loc::Reg(d) => self.a.mov(d, r),
            Loc::Spill(s) => self.a.store(spill(s), r),
            _ => {}
        }
    }
    fn put_float(&mut self, v: V, x: u8) {
        match self.loc(v) {
            Loc::Xmm(d) => self.a.float1(F1::Mov, d, x),
            Loc::Spill(s) => self.a.store_as(Move::F64, spill(s), x),
            _ => {}
        }
    }
    fn here(&mut self, at: usize) {
        let here = self.a.pos();
        self.a.patch(at, here);
    }

    /// Moves values to places all at once.
    fn moves(&mut self, mut moves: Vec<(Loc, Loc)>) {
        moves.retain(|m| m.0 != m.1 && m.1 != Loc::None);
        while !moves.is_empty() {
            let ready = (0..moves.len()).find(|&i| moves.iter().all(|m| m.0 != moves[i].1));
            if let Some(i) = ready {
                let (from, to) = moves.swap_remove(i);
                self.move_one(from, to);
                continue;
            }
            // Only cycles are left: park one of the values.
            let from = moves[0].0;
            let park = if matches!(from, Loc::Xmm(_)) {
                Loc::Xmm(1)
            } else {
                Loc::Reg(S1)
            };
            self.move_one(from, park);
            moves
                .iter_mut()
                .filter(|m| m.0 == from)
                .for_each(|m| m.0 = park);
        }
    }
    /// Clobbers `S0`.
    fn move_one(&mut self, from: Loc, to: Loc) {
        match (from, to) {
            (Loc::Reg(a), Loc::Reg(b)) => self.a.mov(b, a),
            (Loc::Spill(a), Loc::Reg(b)) => self.a.load(b, spill(a)),
            (Loc::Const(bits), Loc::Reg(b)) => self.a.imm(b, bits),
            (Loc::Reg(a), Loc::Spill(b)) => self.a.store(spill(b), a),
            (Loc::Spill(a), Loc::Spill(b)) => {
                self.a.load(S0, spill(a));
                self.a.store(spill(b), S0);
            }
            (Loc::Const(0), Loc::Spill(b)) => self.a.store(spill(b), ZR),
            (Loc::Const(bits), Loc::Spill(b)) => {
                self.a.imm(S0, bits);
                self.a.store(spill(b), S0);
            }
            (Loc::Xmm(a), Loc::Xmm(b)) => self.a.float1(F1::Mov, b, a),
            (Loc::Spill(a), Loc::Xmm(b)) => self.a.load_as(Move::F64, b, spill(a)),
            (Loc::Xmm(a), Loc::Spill(b)) => self.a.store_as(Move::F64, spill(b), a),
            (Loc::Const(bits), Loc::Xmm(b)) => self.load_float(b, bits),
            _ => unreachable!("{from:?} to {to:?}"),
        }
    }

    // --- Exits -------------------------------------------------------------------------------

    /// The number of the exit for a state.
    fn exit_number(&mut self, s: S) -> u32 {
        if let Some(&n) = self.stub_of.get(&s) {
            return n;
        }
        let state = &self.f.states[s as usize];
        // Cells to make, each with its fields.
        let mut cells: Vec<V> = state.fields.iter().map(|x| x.0).collect();
        cells.dedup();
        let number = |v: V| cells.iter().position(|&c| c == v).expect("has fields") as u32;
        let loc = |v: V| {
            if self.f.virtuals.contains_key(&v) {
                Loc::Cell(number(v), 0)
            } else if let Some(&(cell, by)) = self.f.inner.get(&v) {
                Loc::Cell(number(cell), by)
            } else {
                self.al.loc[v as usize]
            }
        };
        let place = |r: &(i32, V)| (r.0, loc(r.1), self.f.repr(r.1));
        let regs = state.regs.iter().map(place).collect();
        let real = |r: &&(i32, V)| !self.f.virtuals.contains_key(&r.1);
        let clean = state.clean.iter().filter(real).map(place).collect();
        let made = cells
            .iter()
            .map(|cell| {
                let Virtual { size, header } = self.f.virtuals[cell];
                let own = state.fields.iter().filter(|x| x.0 == *cell);
                let fields = own.map(|x| (x.1, loc(x.2), self.f.repr(x.2))).collect();
                super::exit::Made {
                    size,
                    header,
                    fields,
                }
            })
            .collect();
        let n = self.exits.add(state, regs, clean, made);
        self.stub_of.insert(s, n);
        n
    }
    fn exit_if(&mut self, when: impl Into<If>, inst: &Inst) {
        let at = self.a.jump_if(when);
        self.exit_from(at, inst);
    }
    fn exit_from(&mut self, at: usize, inst: &Inst) {
        let n = self.exit_number(inst.state.expect("a check has a state"));
        self.stubs.push((at, n));
    }

    fn exit_stubs(&mut self) {
        let mut stubs = std::mem::take(&mut self.stubs);
        stubs.sort_by_key(|s| s.1);
        let mut to_common = Vec::new();
        let mut last = u32::MAX;
        let mut here = 0;
        for (at, n) in stubs {
            if n != last {
                here = self.a.pos();
                self.a.imm(TMP, n as u64);
                to_common.push(self.a.jump());
                last = n;
            }
            self.a.patch(at, here);
        }
        to_common.into_iter().for_each(|at| self.here(at));
        self.save_all();
        self.call_rust(Address::of4(super::exit::leave));
        self.a.add_imm(true, SP, SP, SAVE_BYTES as i64);
        self.jump_to(self.shared.resume);
    }

    /// Saves every register below the stack pointer and sets up the call that
    /// looks at them. The exit's number is in `TMP`.
    fn save_all(&mut self) {
        self.a.add_imm(true, SP, SP, -(SAVE_BYTES as i64));
        for i in 0..15u8 {
            self.a.store_pair(SP, 16 * i as i32, 2 * i, 2 * i + 1);
        }
        for i in 0..16u8 {
            self.a
                .store_pair_float(SP, 256 + 16 * i as i32, 2 * i, 2 * i + 1);
        }
        self.a.add_imm(true, S0, SP, SAVE_BYTES as i64);
        self.a.store_pair(SP, 240, LR, S0);
        self.a.mov(0, RT);
        self.a.mov_sp(1, SP);
        self.a.mov(2, TMP);
        self.a.imm(3, self.exits.address());
    }
    /// Puts back what `save_all` saved, but for `x17` and what never changes.
    fn restore_all(&mut self) {
        for i in 0..8u8 {
            self.a.load_pair(2 * i, 2 * i + 1, SP, 16 * i as i32);
        }
        self.a.load(16, Mem::at(SP, 128));
        for i in 0..3u8 {
            self.a
                .load_pair(23 + 2 * i, 24 + 2 * i, SP, 8 * (23 + 2 * i as i32));
        }
        for i in 0..16u8 {
            self.a
                .load_pair_float(2 * i, 2 * i + 1, SP, 256 + 16 * i as i32);
        }
        self.a.add_imm(true, SP, SP, SAVE_BYTES as i64);
    }

    // --- Blocks --------------------------------------------------------------------------------

    fn block(&mut self, b: B, next: Option<B>) {
        let block = &self.f.blocks[b as usize];
        let first = self.al.first[b as usize];
        let mut i = 0;
        while i < block.insts.len() {
            let inst = &block.insts[i];
            self.index = first + i as u32;
            if let Some(s) = inst.state
                && self.exits.verify
            {
                self.verify(s);
            }
            // A test used once, by the check or branch right after it.
            if inst.res != NO_VALUE && self.uses[inst.res as usize] == 1 && is_test(&inst.op) {
                if let Some(guard) = block.insts.get(i + 1)
                    && let Op::Guard(wanted) = guard.op
                    && guard.args[0] == inst.res
                {
                    self.index += 1;
                    if self.exits.verify {
                        self.verify(guard.state.expect("a check has a state"));
                    }
                    let fails = self.test(inst, !wanted);
                    fails.into_iter().for_each(|at| self.exit_from(at, guard));
                    i += 2;
                    continue;
                }
                if let Term::Branch(v, yes, no) = block.term
                    && v == inst.res
                    && i + 1 == block.insts.len()
                {
                    return self.branch(inst, yes, no, next);
                }
            }
            self.inst(inst);
            i += 1;
        }
        self.index = first + block.insts.len() as u32;
        match block.term {
            Term::Jump(to) => {
                self.phi_moves(b, to);
                if Some(to) != next {
                    let at = self.a.jump();
                    self.jumps.push((at, to));
                }
            }
            Term::Branch(v, yes, no) => {
                let r = self.get(v, S0);
                let (when, to, other) = if Some(yes) == next {
                    (If::Zero(false, r), no, yes)
                } else {
                    (If::NonZero(false, r), yes, no)
                };
                let at = self.a.jump_if(when);
                self.jumps.push((at, to));
                if Some(other) != next {
                    let at = self.a.jump();
                    self.jumps.push((at, other));
                }
            }
            Term::Stop => {}
            Term::None => unreachable!("block {b} does not end"),
        }
    }

    fn phi_moves(&mut self, from: B, to: B) {
        let target = &self.f.blocks[to as usize];
        let Some(edge) = target.preds.iter().position(|&p| p == from) else {
            return;
        };
        let phis = target.insts.iter().take_while(|i| i.op == Op::Phi);
        let moves = phis
            .map(|p| (self.loc(p.args[edge]), self.loc(p.res)))
            .collect();
        self.moves(moves);
    }

    fn branch(&mut self, inst: &Inst, yes: B, no: B, next: Option<B>) {
        // Falls through to whichever block comes next.
        let (when, to, other) = if Some(yes) == next {
            (false, no, yes)
        } else {
            (true, yes, no)
        };
        for at in self.test(inst, when) {
            self.jumps.push((at, to));
        }
        if Some(other) != next {
            let at = self.a.jump();
            self.jumps.push((at, other));
        }
    }

    /// Jumps, to be patched, when the test comes out as `when`; falls through
    /// otherwise.
    fn test(&mut self, inst: &Inst, when: bool) -> Vec<usize> {
        if let Some(test) = self.simple_test(inst) {
            return vec![self.a.jump_if(if when { test } else { test.negate() })];
        }
        let Op::IsTy(ty) = inst.op else {
            unreachable!("{:?} is no test", inst.op)
        };
        let has = self.f.ty(inst.args[0]);
        let r = self.get(inst.args[0], S1);
        let (yes, no) = self.has_type(r, has, ty);
        if when {
            // Falling through means yes.
            yes.into_iter().for_each(|at| self.here(at));
            let jump = self.a.jump();
            no.into_iter().for_each(|at| self.here(at));
            vec![jump]
        } else {
            yes.into_iter().for_each(|at| self.here(at));
            no
        }
    }

    /// Prepares a test that comes down to one condition.
    fn simple_test(&mut self, inst: &Inst) -> Option<If> {
        let args = &inst.args;
        Some(match inst.op {
            Op::Cmp(cc) => self.compare(false, cc, args[0], args[1]),
            Op::CmpWord(cc) => self.compare(true, cc, args[0], args[1]),
            Op::CmpFloat(cc) => {
                let x = self.get_float(args[0], 0);
                if self.constant(args[1]) == Some(0) {
                    self.a.fcmp_zero(x);
                } else {
                    let y = self.get_float(args[1], 1);
                    self.a.fcmp(x, y);
                }
                // None holds for NaN, and the negation of each does.
                If::Cc(match cc {
                    FloatCc::Eq => C::Eq,
                    FloatCc::Lt => C::Mi,
                    FloatCc::Le => C::Ls,
                    FloatCc::Gt => C::Gt,
                    FloatCc::Ge => C::Ge,
                })
            }
            Op::HasShape(id) => {
                let r = self.get(args[0], S0);
                self.a.load32(S0, Mem::at(r, 0));
                self.a.cmp_imm(false, S0, id as i64);
                If::Cc(C::Eq)
            }
            _ => return None,
        })
    }

    /// Compares two values. Returns the condition for `cc`.
    fn compare(&mut self, wide: bool, cc: Cc, x: V, y: V) -> If {
        let x = self.get(x, S0);
        let y = self.operand(y, S1);
        match (cc, &y) {
            (Cc::Eq, Operand::Imm(0)) => return If::Zero(wide, x),
            (Cc::Ne, Operand::Imm(0)) => return If::NonZero(wide, x),
            (Cc::Lt, Operand::Imm(0)) => return If::Set(x, if wide { 63 } else { 31 }),
            (Cc::Ge, Operand::Imm(0)) => return If::Clear(x, if wide { 63 } else { 31 }),
            _ => {}
        }
        match y {
            Operand::Imm(n) => self.a.cmp_imm(wide, x, n as i64),
            Operand::Reg(y) => self.a.cmp(wide, x, y),
        }
        If::Cc(condition(cc))
    }

    /// Tests whether the word in `r`, of a type in `has`, is of one in `ty`.
    /// Returns jumps for yes and for no; falling through means yes. Clobbers
    /// `S0`, which `r` may not be, and `S2`.
    fn has_type(&mut self, r: u8, has: Ty, ty: Ty) -> (Vec<usize>, Vec<usize>) {
        let wanted = has.and(ty);
        let (mut yes, mut no) = (Vec::new(), Vec::new());
        if wanted == has {
            return (yes, no);
        }
        if wanted == Ty::NONE {
            no.push(self.a.jump());
            return (yes, no);
        }
        // All but the empty value.
        if has.is(Ty::ALL) && wanted == Ty(has.0 & !Ty::INTERNAL.0) {
            no.push(self.a.jump_if(If::Zero(true, r)));
            return (yes, no);
        }
        let mut parts: Vec<Ty> = Vec::new();
        for group in [Ty::NUMBER, Ty::CELL, Ty::NULLISH, Ty::BOOL] {
            if wanted.may(group) {
                parts.push(wanted.and(group));
            }
        }
        let count = parts.len();
        for (i, part) in parts.into_iter().enumerate() {
            no.drain(..).for_each(|at| self.here(at));
            self.has_part(r, has, part, &mut no);
            if i + 1 < count {
                yes.push(self.a.jump());
            }
        }
        (yes, no)
    }

    /// Jumps to `no` unless `r` has a type in `part`, which is inside one of
    /// the groups above.
    fn has_part(&mut self, r: u8, has: Ty, part: Ty, no: &mut Vec<usize>) {
        if part.is(Ty::NUMBER) {
            if part == Ty::NUMBER || !has.may(Ty::INT) || !has.may(Ty::DOUBLE) && part.may(Ty::INT)
            {
                self.a.test(true, r, TAG);
                no.push(self.a.jump_if(C::Eq));
            } else if part == Ty::INT {
                self.a.cmp(true, r, TAG);
                no.push(self.a.jump_if(C::Lo));
            } else {
                self.a.cmp(true, r, TAG);
                no.push(self.a.jump_if(C::Hs));
                self.a.test(true, r, TAG);
                no.push(self.a.jump_if(C::Eq));
            }
        } else if part.is(Ty::NULLISH) {
            if part == Ty::NULLISH {
                self.a.logic_imm(Logic::And, true, S0, r, !8);
                self.a.cmp_imm(true, S0, Value::NULL.0 as i64);
            } else {
                let value = if part == Ty::NULL {
                    Value::NULL
                } else {
                    Value::UNDEFINED
                };
                self.a.cmp_imm(true, r, value.0 as i64);
            }
            no.push(self.a.jump_if(C::Ne));
        } else if part == Ty::BOOL {
            self.a.logic_imm(Logic::And, true, S0, r, !1);
            self.a.cmp_imm(true, S0, Value::FALSE.0 as i64);
            no.push(self.a.jump_if(C::Ne));
        } else {
            self.need_cell(r, has, no);
            let cells = has.and(Ty::CELL);
            if part == cells {
                return;
            }
            self.a.load8(S0, Mem::at(r, at::CELL_KIND as i32));
            let mut check = |e: &mut Self, kind_of: Kind, fails: C| {
                e.a.cmp_imm(false, S0, kind_of as i64);
                no.push(e.a.jump_if(fails));
            };
            match part {
                Ty::STRING => check(self, Kind::String, C::Ne),
                Ty::ARRAY => check(self, Kind::Array, C::Ne),
                Ty::FUNCTION => check(self, Kind::Function, C::Lo),
                Ty::OBJECT => check(self, Kind::Object, C::Lo),
                _ => {
                    // Rare mixtures: look each kind up in a set of them.
                    let mut set = 0u64;
                    for k in 1..64u8 {
                        if kind_ty(k).is_some_and(|t| part.may(t)) {
                            set |= 1 << k;
                        }
                    }
                    self.a.imm(S2, set);
                    self.a.shift(Shift::Lsr, true, S2, S2, S0);
                    no.push(self.a.jump_if(If::Clear(S2, 0)));
                }
            }
        }
    }

    /// Jumps to `no` unless the word is a cell.
    fn need_cell(&mut self, r: u8, has: Ty, no: &mut Vec<usize>) {
        if has.may(Ty(!(Ty::CELL.0 | Ty::INTERNAL.0))) {
            self.a.test(true, r, NOT_CELL);
            no.push(self.a.jump_if(C::Ne));
        }
        if has.may(Ty::INTERNAL) {
            no.push(self.a.jump_if(If::Zero(true, r)));
        }
    }
    /// Leaves, or jumps for `no`, unless the byte is this one. Clobbers `S0`.
    fn compare_byte(&mut self, m: Mem, value: u8) -> If {
        self.a.load8(S0, m);
        if value == 0 {
            return If::NonZero(false, S0);
        }
        self.a.cmp_imm(false, S0, value as i64);
        If::Cc(C::Ne)
    }

    // --- Instructions ------------------------------------------------------------------------------

    /// Every operation is named here, so that a new one cannot be forgotten.
    fn inst(&mut self, inst: &Inst) {
        let (args, res) = (&inst.args, inst.res);
        match inst.op {
            Op::Const(_) | Op::Phi => {}
            Op::LoadReg(s) => {
                let d = self.dst(res);
                self.a.load(d, frame_reg(s));
                self.put(res, d);
            }
            Op::StoreReg(s) => self.store_boxed(frame_reg(s), args[0]),
            Op::Box => {
                let d = self.dst(res);
                self.boxed(args[0], d);
                self.put(res, d);
            }
            Op::UnboxInt | Op::BoolToInt | Op::Low32 => {
                let r = self.get(args[0], S0);
                let d = self.dst(res);
                self.a.mov32(d, r);
                self.put(res, d);
            }
            Op::Refine => self.same(args[0], res),
            Op::AddRaw(by) => {
                let r = self.get(args[0], S0);
                let d = self.dst(res);
                self.a.add_imm(true, d, r, by as i64);
                self.put(res, d);
            }
            Op::UnboxBool => {
                let r = self.get(args[0], S0);
                let d = self.dst(res);
                self.a.logic_imm(Logic::And, false, d, r, 1);
                self.put(res, d);
            }
            Op::ToF64 | Op::CheckNumber => self.number_to_float(inst),
            Op::TruncF64 => self.truncate(inst),
            Op::U32ToF64 => {
                let r = self.get(args[0], S0);
                let d = self.dst_float(res);
                self.a.float_of_uint(false, d, r);
                self.put_float(res, d);
            }
            Op::ClampU8 => {
                let r = self.get(args[0], S0);
                self.a.imm(S1, 255);
                self.a.cmp(false, r, S1);
                self.a.csel(false, S0, r, S1, C::Lt);
                self.a.cmp_imm(false, S0, 0);
                self.a.csel(false, S0, S0, ZR, C::Gt);
                self.put(res, S0);
            }

            Op::FromSwapped(width) => {
                let r = self.get(args[0], S0);
                self.swap(width, r);
                if !matches!(width, Width::F64 | Width::F32) {
                    return self.put(res, S0);
                }
                let d = self.dst_float(res);
                self.a.float_of_bits(d, S0);
                if width == Width::F32 {
                    self.a.widen(d, d);
                }
                self.put_float(res, d);
            }
            Op::ToSwapped(width) => {
                let r = if matches!(width, Width::F64 | Width::F32) {
                    let mut x = self.get_float(args[0], 0);
                    if width == Width::F32 {
                        self.a.float1(F1::ToF32, 1, x);
                        x = 1;
                    }
                    self.a.bits_of(S0, x);
                    S0
                } else {
                    self.get(args[0], S0)
                };
                self.swap(width, r);
                self.put(res, S0);
            }

            Op::CheckInt { zero_sign } => self.check_int(inst, zero_sign),
            Op::CheckTy(ty) => {
                let has = self.f.ty(args[0]);
                let r = self.get(args[0], S1);
                let (yes, no) = self.has_type(r, has, ty);
                yes.into_iter().for_each(|at| self.here(at));
                no.into_iter().for_each(|at| self.exit_from(at, inst));
                self.put(res, r);
            }
            Op::CheckShape(id) => {
                let has = self.f.ty(args[0]);
                let r = self.get(args[0], S1);
                let mut no = Vec::new();
                self.need_cell(r, has, &mut no);
                self.a.load32(S0, Mem::at(r, 0));
                self.a.cmp_imm(false, S0, id as i64);
                no.push(self.a.jump_if(C::Ne));
                no.into_iter().for_each(|at| self.exit_from(at, inst));
                self.put(res, r);
            }
            Op::CheckWord(bits) => {
                let r = self.get(args[0], S0);
                self.a.cmp_imm(true, r, bits as i64);
                self.exit_if(C::Ne, inst);
            }
            Op::CheckCode(bits) => {
                let has = self.f.ty(args[0]);
                let r = self.get(args[0], S1);
                let mut no = Vec::new();
                self.need_cell(r, has, &mut no);
                let fails =
                    self.compare_byte(Mem::at(r, at::CELL_KIND as i32), Kind::Function as u8);
                no.push(self.a.jump_if(fails));
                self.a.load(S0, Mem::at(r, at::FUNCTION_CODE as i32));
                self.a.cmp_imm(true, S0, bits as i64);
                no.push(self.a.jump_if(C::Ne));
                no.into_iter().for_each(|at| self.exit_from(at, inst));
                self.put(res, r);
            }
            Op::Guard(wanted) => {
                let r = self.get(args[0], S0);
                let fails = if wanted {
                    If::Zero(false, r)
                } else {
                    If::NonZero(false, r)
                };
                self.exit_if(fails, inst);
            }
            Op::CheckIndex => {
                // Lengths of typed arrays have 64 bits; ints are zero-extended.
                let wide = self.f.repr(args[1]) == Repr::Raw;
                let fails = self.compare(wide, Cc::Uge, args[0], args[1]);
                self.exit_if(fails, inst);
            }
            Op::CheckRuntime32(offset, value) => {
                self.a.load32(S0, rt(offset as usize));
                self.a.cmp_imm(false, S0, value as i64);
                self.exit_if(C::Ne, inst);
            }
            Op::CheckRuntime8(offset, value) => {
                let fails = self.compare_byte(rt(offset as usize), value);
                self.exit_if(fails, inst);
            }
            Op::CheckHeader(mask, value) => {
                let r = self.get(args[0], S0);
                let word = Mem::at(r, at::CELL_KIND as i32);
                let fails = if mask == 0xFF {
                    self.compare_byte(word, value as u8)
                } else {
                    self.a.load32(S0, word);
                    if value == 0 {
                        self.a.test_imm(false, S0, mask as u64);
                    } else {
                        self.a.logic_imm(Logic::And, false, S0, S0, mask as u64);
                        self.a.cmp_imm(false, S0, value as i64);
                    }
                    If::Cc(C::Ne)
                };
                self.exit_if(fails, inst);
            }
            Op::Exit => {
                let at = self.a.jump();
                self.exit_from(at, inst);
            }

            Op::Int(op) => self.int(op, inst),
            Op::IntChecked(op) => self.int_checked(op, inst),
            Op::IntMod => self.int_mod(inst),
            Op::IntDivExact => self.int_div(inst),
            Op::Float(op) => {
                let x = self.get_float(args[0], 0);
                let y = self.get_float(args[1], 1);
                let d = self.dst_float(res);
                let op = match op {
                    FloatOp::Add => F2::Add,
                    FloatOp::Sub => F2::Sub,
                    FloatOp::Mul => F2::Mul,
                    FloatOp::Div => F2::Div,
                };
                self.a.float2(op, d, x, y);
                self.put_float(res, d);
            }
            Op::FloatFn(op) => {
                let x = self.get_float(args[0], 0);
                let d = self.dst_float(res);
                let op = match op {
                    FloatFn::Neg => F1::Neg,
                    FloatFn::Abs => F1::Abs,
                    FloatFn::Sqrt => F1::Sqrt,
                    FloatFn::Floor => F1::Floor,
                    FloatFn::Ceil => F1::Ceil,
                    FloatFn::Trunc => F1::Trunc,
                };
                self.a.float1(op, d, x);
                self.put_float(res, d);
            }

            Op::IntMin | Op::IntMax => {
                let x = self.get(args[0], S0);
                let y = self.get(args[1], S1);
                let d = self.dst(res);
                let cc = if inst.op == Op::IntMax { C::Gt } else { C::Lt };
                self.a.cmp(false, x, y);
                self.a.csel(false, d, x, y, cc);
                self.put(res, d);
            }
            Op::FloatMin | Op::FloatMax => {
                let x = self.get_float(args[0], 0);
                let y = self.get_float(args[1], 1);
                let d = self.dst_float(res);
                // As JavaScript has them, with NaN and the sign of zero.
                let max = inst.op == Op::FloatMax;
                self.a.float2(if max { F2::Max } else { F2::Min }, d, x, y);
                self.put_float(res, d);
            }
            Op::Cmp(_) | Op::CmpWord(_) | Op::CmpFloat(_) | Op::HasShape(_) => {
                let d = self.dst(res);
                let test = self.simple_test(inst).expect("one of those");
                self.condition_to(d, test);
                self.put(res, d);
            }
            Op::IsTy(_) => {
                let yes = self.test(inst, true);
                let d = self.dst(res);
                self.a.imm(d, 0);
                let done = self.a.jump();
                yes.into_iter().for_each(|at| self.here(at));
                self.a.imm(d, 1);
                self.here(done);
                self.put(res, d);
            }
            Op::Not => {
                let r = self.get(args[0], S0);
                let d = self.dst(res);
                self.a.logic_imm(Logic::Xor, false, d, r, 1);
                self.put(res, d);
            }
            Op::Truthy => self.truthy(inst),
            Op::StrictEq => self.strict_equal(inst),
            Op::ObjectOr => {
                let r = self.get(args[0], S1);
                let has = self.f.ty(args[0]);
                let (yes, no) = self.has_type(r, has, Ty::OBJECT);
                yes.into_iter().for_each(|at| self.here(at));
                self.a.mov(S0, r);
                let done = self.a.jump();
                no.into_iter().for_each(|at| self.here(at));
                let other = self.get(args[1], S0);
                self.a.mov(S0, other);
                self.here(done);
                self.put(res, S0);
            }

            Op::Load(width, disp) => {
                let base = self.get(args[0], S0);
                self.load(inst, width, Mem::at(base, disp));
            }
            Op::LoadIndexed(width, scale, disp) => {
                let m = self.indexed(args[0], args[1], scale, disp);
                self.load(inst, width, m);
            }
            Op::ElementOrUndefined => {
                let elements = self.get(args[0], S0);
                let index = self.get(args[1], S1);
                match self.operand(args[2], S2) {
                    Operand::Imm(n) => self.a.cmp_imm(false, index, n as i64),
                    Operand::Reg(len) => self.a.cmp(false, index, len),
                }
                // Nothing else of the operands is in the result's register.
                let d = self.dst(res);
                let outside = self.a.jump_if(C::Hs);
                self.a
                    .load(d, Mem::idx(elements, index, 8, at::ELEMENTS_DATA as i32));
                let found = self.a.jump_if(If::NonZero(true, d));
                self.here(outside);
                self.a.imm(d, Value::UNDEFINED.0);
                self.here(found);
                self.put(res, d);
            }
            Op::Store(width, disp) => {
                let base = self.get(args[0], S0);
                self.store(width, Mem::at(base, disp), args[1]);
            }
            Op::StoreIndexed(width, scale, disp) => {
                let m = self.indexed(args[0], args[1], scale, disp);
                self.store(width, m, args[2]);
            }
            Op::StoreImm32(disp, value) => {
                let base = self.get(args[0], S0);
                self.a.imm(S1, value as u64);
                self.a.store32(Mem::at(base, disp), S1);
            }

            Op::Alloc { size, header } => self.alloc(inst, size, header),
            Op::CallLeaf(leaf) | Op::PureLeaf(leaf) => self.leaf(inst, leaf),
            Op::CharCode => {
                let s = self.get(args[0], S0);
                self.a.load32(S2, Mem::at(s, at::CELL_KIND as i32));
                let special = str_flag::ROPE | str_flag::SLICE | str_flag::TWO_BYTE;
                self.a.test_imm(false, S2, (special as u64) << 16);
                let from = vec![self.a.jump_if(C::Ne)];
                let d = self.dst(res);
                let m = match self.constant(args[1]) {
                    Some(n) if n < 1 << 24 => Mem::at(s, STRING_DATA as i32 + n as i32),
                    _ => {
                        let index = self.get(args[1], S1);
                        Mem::idx(s, index, 1, STRING_DATA as i32)
                    }
                };
                self.a.load8(d, m);
                let back = self.a.pos();
                self.slow.push(Slow::Stub {
                    from,
                    args: [Some(args[0]), Some(args[1])],
                    stub: at::RT_UNIT,
                    dst: d,
                    back,
                });
                self.put(res, d);
            }
            Op::StepTable { of_map, pairs } => {
                self.value_to(args[0], S0);
                let mut from = Vec::new();
                self.need_cell(S0, self.f.ty(args[0]), &mut from);
                self.a.imm(S1, pairs as u64);
                let stub = if of_map {
                    at::RT_NEXT_IN_MAP
                } else {
                    at::RT_NEXT_IN_SET
                };
                stubs::call(&mut self.a, stub);
                from.push(self.a.jump_if(If::Zero(true, S0)));
                let stepper = if of_map { Stepper::Map } else { Stepper::Set };
                let args = vec![Arg::Runtime, Arg::Value(args[0]), Arg::Imm(pairs as u64)];
                self.otherwise(from, native::stepper(stepper).0, args);
                self.put(res, S0);
            }
            Op::Concat => {
                self.value_to(args[0], S0);
                self.value_to(args[1], S1);
                stubs::call(&mut self.a, at::RT_CONCAT);
                let from = vec![self.a.jump_if(If::Zero(true, S0))];
                let args = vec![Arg::Runtime, Arg::Value(args[0]), Arg::Value(args[1])];
                self.otherwise(from, Address::of3(native::concat), args);
                self.put(res, S0);
            }
            Op::CharString => {
                let unit = self.get(args[0], S0);
                let mut from = Vec::new();
                if self.f.values[args[0] as usize].range.1 > 0xFF {
                    self.a.cmp_imm(false, unit, 0x100);
                    from.push(self.a.jump_if(C::Hs));
                }
                self.a.load(S1, rt(at::RT_CHARS));
                self.a.load(S0, Mem::idx(S1, unit, 8, 0));
                if !from.is_empty() {
                    let args = vec![Arg::Runtime, Arg::Value(args[0])];
                    self.otherwise(from, Address::of2(native::char_string), args);
                }
                self.put(res, S0);
            }
            Op::GetShared(key) => {
                let stub = if key == 0 {
                    at::RT_GET_KEYED
                } else {
                    at::RT_GET
                };
                self.shared(inst, (key == 0).then(|| args[1]), key, stub);
            }
            Op::PutShared(key) => {
                let r = self.get_or_zero(args[1], S0);
                self.a.store(rt(at::RT_NATIVE_VALUE), r);
                let stub = if args.len() > 2 {
                    at::RT_PUT_KEYED
                } else {
                    at::RT_PUT
                };
                self.shared(inst, args.get(2).copied(), key, stub);
            }
            Op::CallHelper(address, _) => self.helper(inst, address),
            Op::CallTest(address, _) => {
                self.helper(inst, address);
                self.put(res, S1);
            }
            Op::CallJs(site) => self.call_js(inst, site),
            Op::CheckTail(registers) => {
                self.a.load(S1, rt(at::RT_FRAME));
                self.a.load32(S0, Mem::at(S1, at::FRAME_FLAGS as i32));
                self.a.test_imm(false, S0, !frame_flag::ENTRY as u64);
                self.exit_if(C::Ne, inst);
                self.a.lea(S0, frame_reg(registers as i32));
                self.a.load(S1, rt(at::RT_TOP_LIMIT));
                self.a.cmp(true, S0, S1);
                self.exit_if(C::Hs, inst);
                self.a.load32(S0, rt(at::RT_FUEL));
                self.a.cmp_imm(false, S0, 1);
                self.exit_if(C::Ls, inst);
                self.a.add_imm(false, S0, S0, -1);
                self.a.store32(rt(at::RT_FUEL), S0);
            }
            Op::TailCallJs(site) => self.tail_call(site),
            Op::TailCallAny => {
                let state = &self.f.states[inst.state.expect("says where") as usize];
                let code = self.graph.contexts[state.context as usize].code;
                // SAFETY: an instruction of the code.
                let pc = unsafe { code.instructions.as_ptr().add(state.pc as usize) };
                self.a.mov(0, RT);
                self.a.imm(1, pc as u64);
                self.call_rust(Address::of2(native::tail_call));
                let done = self.a.jump_if(If::Zero(true, 0));
                let tail = self.a.jump_if(If::Zero(true, 1));
                self.tails.push(tail);
                self.load_base();
                self.a.jump_reg(0);
                self.here(done);
                // SAFETY: as above.
                self.a.load(S0, frame_reg(unsafe { *pc }.a() as i32));
                self.put(res, S0);
            }
            Op::PushFrames(context) => self.push_frames(context),
            Op::PopFrames(context) => self.pop_frames(context),
            Op::Fuel => {
                let r = self.get(args[0], S0);
                let d = self.dst(res);
                self.a.add_imm(false, d, r, -1);
                let from = self.a.jump_if(If::Zero(false, d));
                let back = self.a.pos();
                self.slow.push(Slow::Fuel {
                    from,
                    state: inst.state.expect("says where"),
                    dst: d,
                    back,
                });
                self.put(res, d);
            }
            Op::Return => self.ret(inst),
        }
    }

    /// Asks the table that all code shares about a property of the first
    /// operand. The result is the stub's.
    fn shared(&mut self, inst: &Inst, key: Option<V>, known: u64, stub: usize) {
        let object = inst.args[0];
        self.value_to(object, S0);
        match key {
            Some(key) => self.value_to(key, S1),
            None => self.a.imm(S1, known),
        }
        let mut no = Vec::new();
        self.need_cell(S0, self.f.ty(object), &mut no);
        stubs::call(&mut self.a, stub);
        if !no.is_empty() {
            let done = self.a.jump();
            no.into_iter().for_each(|at| self.here(at));
            self.a.imm(S0, 0);
            self.here(done);
        }
        self.put(inst.res, S0);
    }

    /// Lets a Rust function find the result for the jumps in `from`, which then
    /// is in `S0` as it is here.
    fn otherwise(&mut self, from: Vec<usize>, address: Address, args: Vec<Arg>) {
        let back = self.a.pos();
        let saved = self.live_registers();
        self.slow.push(Slow::Call {
            from,
            args,
            address,
            saved,
            back,
        });
    }

    /// The number of this width in `r` with its bytes reversed, in `S0`.
    fn swap(&mut self, width: Width, r: u8) {
        self.a
            .reverse(matches!(width, Width::F64 | Width::B8), S0, r);
        // Those that were the last two are the first two now.
        match width {
            Width::U16 => self.a.shift_imm(Shift::Lsr, false, S0, S0, 16),
            Width::I16 => self.a.shift_imm(Shift::Asr, false, S0, S0, 16),
            Width::B8 | Width::B4 | Width::U8 | Width::I8 | Width::F64 | Width::F32 => {}
        }
    }

    /// `d = when as u64`
    fn condition_to(&mut self, d: u8, when: If) {
        match when {
            If::Cc(cc) => self.a.cset(d, cc),
            If::Zero(wide, r) | If::NonZero(wide, r) => {
                self.a.cmp_imm(wide, r, 0);
                let zero = matches!(when, If::Zero(..));
                self.a.cset(d, if zero { C::Eq } else { C::Ne });
            }
            // Only the sign is ever asked for.
            If::Clear(r, bit) | If::Set(r, bit) => {
                self.a.cmp_imm(bit == 63, r, 0);
                let clear = matches!(when, If::Clear(..));
                self.a.cset(d, if clear { C::Ge } else { C::Lt });
            }
        }
    }

    /// A value under a new name.
    fn same(&mut self, from: V, to: V) {
        if self.f.repr(to) == Repr::F64 {
            let x = self.get_float(from, 0);
            self.put_float(to, x);
        } else {
            let r = self.get(from, S0);
            self.put(to, r);
        }
    }

    /// Puts a value into `d` as a word.
    fn boxed(&mut self, v: V, d: u8) {
        if let Some(bits) = self.constant(v) {
            let word = super::exit::boxed(bits, self.f.repr(v));
            return self.a.imm(d, word.0);
        }
        match self.f.repr(v) {
            Repr::Word => {
                let r = self.get(v, d);
                self.a.mov(d, r);
            }
            Repr::I32 => {
                let r = self.get(v, d);
                self.a.logic(Logic::Or, true, d, r, TAG);
            }
            Repr::Bool => {
                let r = self.get(v, d);
                self.a.add_imm(true, d, r, Value::FALSE.0 as i64);
            }
            Repr::F64 => {
                let x = self.get_float(v, 0);
                self.a.fcmp(x, x);
                let nan = self.a.jump_if(C::Vs);
                self.a.bits_of(d, x);
                self.a.sub(true, d, d, TAG);
                let back = self.a.pos();
                self.slow.push(Slow::Nan {
                    from: nan,
                    dst: d,
                    back,
                });
            }
            Repr::Raw => unreachable!("an address is no value"),
        }
    }
    fn store_boxed(&mut self, m: Mem, v: V) {
        let r = match (self.f.repr(v), self.loc(v)) {
            (Repr::Word, Loc::Reg(r)) => r,
            (Repr::Word, Loc::Const(0)) => ZR,
            _ => {
                self.boxed(v, S0);
                S0
            }
        };
        self.a.store(m, r);
    }

    fn number_to_float(&mut self, inst: &Inst) {
        let (v, d) = (inst.args[0], self.dst_float(inst.res));
        let ty = self.f.ty(v);
        let r = self.get(v, S0);
        if self.f.repr(v) == Repr::I32 || ty.is(Ty::INT) {
            self.a.float_of_int(false, d, r);
        } else {
            let mut done = Vec::new();
            if ty.may(Ty::INT) {
                self.a.cmp(true, r, TAG);
                let double = self.a.jump_if(C::Lo);
                self.a.float_of_int(false, d, r);
                done.push(self.a.jump());
                self.here(double);
            }
            if !ty.is(Ty::NUMBER) {
                self.a.test(true, r, TAG);
                self.exit_if(C::Eq, inst);
            }
            // Adding the tag takes off the double offset, modulo 2^64.
            self.a.add(true, S0, r, TAG);
            self.a.float_of_bits(d, S0);
            done.into_iter().for_each(|at| self.here(at));
        }
        self.put_float(inst.res, d);
    }

    fn truncate(&mut self, inst: &Inst) {
        let x = self.get_float(inst.args[0], 0);
        let d = self.dst(inst.res);
        if self.has_jsconv {
            self.a.js_int_of_float(d, x);
            return self.put(inst.res, d);
        }
        self.a.int_of_float(true, S0, x);
        // Out of range gives the smallest or the largest integer: overflow in
        // taking away 1 or adding it. NaN gives 0, as it should.
        self.a.cmp_imm(true, S0, 1);
        self.a.ccmn_imm(true, S0, 1, 1, C::Vc);
        let from = vec![self.a.jump_if(C::Vs)];
        let back = self.a.pos();
        let saved = self.live_registers();
        self.slow.push(Slow::Call {
            from,
            args: vec![Arg::Value(inst.args[0])],
            address: Address::of1(native::to_int32),
            saved,
            back,
        });
        self.a.mov32(d, S0);
        self.put(inst.res, d);
    }

    /// The double `x` as an int in `d`; leaves if it is none. Clobbers `d1`.
    fn exact_int(&mut self, d: u8, x: u8, inst: &Inst) {
        self.a.int_of_float(false, d, x);
        self.a.float_of_int(false, 1, d);
        // Not equal for NaN, which became 0.
        self.a.fcmp(1, x);
        self.exit_if(C::Ne, inst);
    }
    fn check_int(&mut self, inst: &Inst, zero_sign: bool) {
        let v = inst.args[0];
        let d = self.dst(inst.res);
        if self.f.repr(v) == Repr::F64 {
            let x = self.get_float(v, 0);
            self.exact_int(S0, x, inst);
            if zero_sign {
                let nonzero = self.a.jump_if(If::NonZero(false, S0));
                self.a.bits_of(S1, x);
                self.exit_if(If::Set(S1, 63), inst);
                self.here(nonzero);
            }
            self.a.mov32(d, S0);
            return self.put(inst.res, d);
        }
        let r = self.get(v, S0);
        self.a.cmp(true, r, TAG);
        if zero_sign || !self.f.ty(v).may(Ty::DOUBLE) {
            self.exit_if(C::Lo, inst);
            self.a.mov32(d, r);
            return self.put(inst.res, d);
        }
        // An index may be held as a double.
        let int = self.a.jump_if(C::Hs);
        self.a.test(true, r, TAG);
        self.exit_if(C::Eq, inst);
        self.a.add(true, S1, r, TAG);
        self.a.float_of_bits(0, S1);
        self.exact_int(S1, 0, inst);
        self.a.mov32(d, S1);
        let done = self.a.jump();
        self.here(int);
        self.a.mov32(d, r);
        self.here(done);
        self.put(inst.res, d);
    }

    // --- Integers ----------------------------------------------------------------------------------

    fn int(&mut self, op: IntOp, inst: &Inst) {
        let d = self.dst(inst.res);
        let x = self.get(inst.args[0], S0);
        let y = self.operand(inst.args[1], S1);
        let logic = match op {
            IntOp::And => Logic::And,
            IntOp::Or => Logic::Or,
            _ => Logic::Xor,
        };
        let shift = match op {
            IntOp::Shl => Shift::Lsl,
            IntOp::Shr => Shift::Lsr,
            _ => Shift::Asr,
        };
        match (op, y) {
            (IntOp::Add, Operand::Imm(n)) => self.a.add_imm(false, d, x, n as i64),
            (IntOp::Add, Operand::Reg(y)) => self.a.add(false, d, x, y),
            (IntOp::Sub, Operand::Imm(n)) => self.a.add_imm(false, d, x, -(n as i64)),
            (IntOp::Sub, Operand::Reg(y)) => self.a.sub(false, d, x, y),
            (IntOp::Mul, Operand::Reg(y)) => self.a.mul(false, d, x, y),
            (IntOp::Mul, Operand::Imm(n)) => match n {
                3 | 5 | 9 => {
                    let by = (n - 1).trailing_zeros() as u8;
                    self.a.add_shifted(false, d, x, x, by);
                }
                n if n > 0 && (n as u32).is_power_of_two() => {
                    let by = n.trailing_zeros() as u8;
                    self.a.shift_imm(Shift::Lsl, false, d, x, by);
                }
                n => {
                    self.a.imm(S1, n as u32 as u64);
                    self.a.mul(false, d, x, S1);
                }
            },
            (IntOp::And | IntOp::Or | IntOp::Xor, Operand::Imm(n)) => {
                self.a.logic_imm(logic, false, d, x, n as u32 as u64)
            }
            (IntOp::And | IntOp::Or | IntOp::Xor, Operand::Reg(y)) => {
                self.a.logic(logic, false, d, x, y)
            }
            (IntOp::Shl | IntOp::Shr | IntOp::Sar, Operand::Imm(n)) => {
                self.a.shift_imm(shift, false, d, x, n as u8 & 31)
            }
            (IntOp::Shl | IntOp::Shr | IntOp::Sar, Operand::Reg(y)) => {
                self.a.shift(shift, false, d, x, y)
            }
        }
        self.put(inst.res, d);
    }

    fn int_checked(&mut self, op: IntOp, inst: &Inst) {
        let (vx, vy) = (inst.args[0], inst.args[1]);
        // Not a register that the state needs.
        let d = self.dst(inst.res);
        let x = self.get(vx, S0);
        let y = self.operand(vy, S1);
        match (op, y) {
            (IntOp::Add, Operand::Imm(n)) => self.a.adds_imm(false, d, x, n as i64),
            (IntOp::Add, Operand::Reg(y)) => self.a.adds(false, d, x, y),
            (IntOp::Sub, Operand::Imm(n)) => self.a.subs_imm(false, d, x, n as i64),
            (IntOp::Sub, Operand::Reg(y)) => self.a.subs(false, d, x, y),
            (IntOp::Mul, y) => {
                let y = match y {
                    Operand::Imm(n) => {
                        self.a.imm(S1, n as u32 as u64);
                        S1
                    }
                    Operand::Reg(y) => y,
                };
                self.a.smull(S2, x, y);
                self.a.cmp_sxtw(S2, S2);
                self.exit_if(C::Ne, inst);
                let range = |v: V| self.f.values[v as usize].range;
                let (rx, ry) = (range(vx), range(vy));
                if rx.0 < 0 && ry.0 <= 0 && ry.1 >= 0 || ry.0 < 0 && rx.0 <= 0 && rx.1 >= 0 {
                    // A zero is -0 when one factor is negative.
                    let nonzero = self.a.jump_if(If::NonZero(false, S2));
                    self.a.logic(Logic::Or, false, S1, x, y);
                    self.exit_if(If::Set(S1, 31), inst);
                    self.here(nonzero);
                }
                self.a.mov32(d, S2);
                return self.put(inst.res, d);
            }
            _ => unreachable!("{op:?} cannot overflow"),
        }
        self.exit_if(C::Vs, inst);
        self.put(inst.res, d);
    }

    fn int_mod(&mut self, inst: &Inst) {
        let d = self.dst(inst.res);
        let x = self.get(inst.args[0], S0);
        match self.operand(inst.args[1], S1) {
            Operand::Imm(n) if (n as u32).is_power_of_two() => {
                if n == 1 {
                    self.a.imm(d, 0);
                } else {
                    self.a.logic_imm(Logic::And, false, d, x, n as u64 - 1);
                }
            }
            y => {
                let y = match y {
                    Operand::Imm(n) => {
                        self.a.imm(S1, n as u32 as u64);
                        S1
                    }
                    Operand::Reg(y) => y,
                };
                self.a.udiv(false, S2, x, y);
                self.a.msub(false, d, S2, y, x);
            }
        }
        self.put(inst.res, d);
    }

    fn int_div(&mut self, inst: &Inst) {
        let x = self.get(inst.args[0], S0);
        let y = self.get(inst.args[1], S1);
        if !self.small(inst.args[1]).is_some_and(|n| n > 0) {
            // By 0, and by -1, which can overflow.
            self.a.add_imm(false, S2, y, 1);
            self.a.cmp_imm(false, S2, 1);
            self.exit_if(C::Ls, inst);
            // -0
            let nonzero = self.a.jump_if(If::NonZero(false, x));
            self.exit_if(If::Set(y, 31), inst);
            self.here(nonzero);
        }
        self.a.sdiv(false, S2, x, y);
        self.a.msub(false, S1, S2, y, x);
        self.exit_if(If::NonZero(false, S1), inst);
        let d = self.dst(inst.res);
        self.a.mov32(d, S2);
        self.put(inst.res, d);
    }

    // --- Tests with rare cases elsewhere -------------------------------------------------------------

    fn truthy(&mut self, inst: &Inst) {
        let v = inst.args[0];
        let has = self.f.ty(v);
        let r = self.get(v, S1);
        let special = Ty::NULLISH.or(Ty::BOOL).or(Ty::INTERNAL);
        if has.is(special) {
            // The lowest bit of these tells.
            self.a.logic_imm(Logic::And, false, S0, r, 1);
            return self.put(inst.res, S0);
        }
        let mut low = Vec::new();
        if has.may(special) {
            self.a.mov(S0, r);
            self.a.cmp_imm(true, r, 16);
            low.push(self.a.jump_if(C::Lo));
        }
        // What the stub has to look at.
        let mut from = Vec::new();
        if has.may(Ty::NUMBER) {
            self.a.test(true, r, NOT_CELL);
            from.push(self.a.jump_if(C::Ne));
        }
        let kind = Mem::at(r, at::CELL_KIND as i32);
        if has.may(Ty::OBJECT) {
            self.a.load32(S0, kind);
            if has.may(Ty::STRING.or(Ty::OTHER_CELL)) {
                self.a.logic_imm(Logic::And, false, S2, S0, 0xFF);
                self.a.cmp_imm(false, S2, Kind::Object as i64);
                from.push(self.a.jump_if(C::Lo));
            }
            self.a.test_imm(false, S0, (flag::IS_HTMLDDA as u64) << 16);
            from.push(self.a.jump_if(C::Ne));
            self.a.imm(S0, 1);
        } else if has.may(Ty::STRING) {
            if has.may(Ty::OTHER_CELL) {
                let fails = self.compare_byte(kind, Kind::String as u8);
                from.push(self.a.jump_if(fails));
            }
            self.a.load32(S0, Mem::at(r, STRING_LEN));
            self.a.cmp_imm(false, S0, 0);
            self.a.cset(S0, C::Ne);
        } else {
            from.push(self.a.jump());
        }
        let back = self.a.pos();
        if !low.is_empty() {
            self.slow.push(Slow::LowestBit { from: low, back });
        }
        if !from.is_empty() {
            self.slow.push(Slow::Stub {
                from,
                args: [Some(v), None],
                stub: at::RT_TRUTH,
                dst: S0,
                back,
            });
        }
        self.put(inst.res, S0);
    }

    /// `===` with a string that is known and interned: another interned one is
    /// not equal, and mostly nor is one of another length.
    fn equals_name(&mut self, inst: &Inst, v: V, name: u64) {
        let has = self.f.ty(v);
        let r = self.get(v, S1);
        self.a.cmp_imm(true, r, name as i64);
        let yes = self.a.jump_if(C::Eq);
        let mut no = Vec::new();
        let is_string = has.is(Ty::STRING);
        if !is_string {
            self.need_cell(r, has, &mut no);
        }
        self.a.load32(S0, Mem::at(r, at::CELL_KIND as i32));
        if !is_string {
            self.a.logic_imm(Logic::And, false, S2, S0, 0xFF);
            self.a.cmp_imm(false, S2, Kind::String as i64);
            no.push(self.a.jump_if(C::Ne));
        }
        let interned = str_flag::INTERNED.trailing_zeros() as u8 + 16;
        no.push(self.a.jump_if(If::Set(S0, interned)));
        // SAFETY: a string, which the code keeps alive.
        let len = unsafe { JsString::from_cell(name) }.len();
        self.a.load32(S0, Mem::at(r, STRING_LEN));
        self.a.cmp_imm(false, S0, len as i64);
        let from = vec![self.a.jump_if(C::Eq)];
        no.into_iter().for_each(|at| self.here(at));
        self.a.imm(S0, 0);
        let done = self.a.jump();
        self.here(yes);
        self.a.imm(S0, 1);
        self.here(done);
        self.equal_by_stub(from, inst);
    }
    /// Leaves the cases in `from` to a stub, and the answer in the result.
    fn equal_by_stub(&mut self, from: Vec<usize>, inst: &Inst) {
        let back = self.a.pos();
        self.slow.push(Slow::Stub {
            from,
            args: [Some(inst.args[0]), Some(inst.args[1])],
            stub: at::RT_EQUAL,
            dst: S0,
            back,
        });
        self.put(inst.res, S0);
    }

    fn strict_equal(&mut self, inst: &Inst) {
        let (x, y) = (inst.args[0], inst.args[1]);
        for (v, other) in [(x, y), (y, x)] {
            if let Some(bits) = self.constant(other)
                && self.f.ty(other) == Ty::STRING
                // SAFETY: a string, which the code keeps alive.
                && unsafe { JsString::from_cell(bits) }.is_interned()
            {
                return self.equals_name(inst, v, bits);
            }
        }
        let rx = self.get(x, S1);
        let ry = self.get(y, S2);
        self.a.cmp(true, rx, ry);
        let differ = self.a.jump_if(C::Ne);
        // The same word is the same value, unless it is NaN.
        let mut from = Vec::new();
        if self.f.ty(x).may(Ty::DOUBLE) {
            self.a.cmp(true, rx, TAG);
            let int = self.a.jump_if(C::Hs);
            self.a.test(true, rx, TAG);
            from.push(self.a.jump_if(C::Ne));
            self.here(int);
        }
        self.a.imm(S0, 1);
        let done = self.a.jump();
        self.here(differ);
        // Different words can be equal numbers, strings or BigInts.
        self.a.cmp(true, rx, TAG);
        self.a.ccmp(true, ry, TAG, 0, C::Hs);
        from.push(self.a.jump_if(C::Lo));
        self.a.imm(S0, 0);
        self.here(done);
        self.equal_by_stub(from, inst);
    }

    // --- Memory ------------------------------------------------------------------------------------------

    /// May use `S0` and `S1`.
    fn indexed(&mut self, base: V, index: V, scale: u8, disp: i32) -> Mem {
        let base = self.get(base, S0);
        match self.constant(index) {
            Some(n) if (n as i64) < 1 << 24 => Mem::at(base, disp + n as i32 * scale as i32),
            _ => {
                let index = self.get(index, S1);
                Mem::idx(base, index, scale, disp)
            }
        }
    }
    fn load(&mut self, inst: &Inst, width: Width, m: Mem) {
        let what = move_of(width);
        if matches!(width, Width::F64 | Width::F32) {
            let d = self.dst_float(inst.res);
            self.a.load_as(what, d, m);
            if width == Width::F32 {
                self.a.widen(d, d);
            }
            return self.put_float(inst.res, d);
        }
        let d = self.dst(inst.res);
        self.a.load_as(what, d, m);
        self.put(inst.res, d);
    }
    fn store(&mut self, width: Width, m: Mem, v: V) {
        let what = move_of(width);
        let r = match width {
            Width::F64 => self.get_float(v, 0),
            Width::F32 => {
                let x = self.get_float(v, 0);
                self.a.float1(F1::ToF32, 1, x);
                1
            }
            Width::B8 | Width::B4 | Width::U8 | Width::I8 | Width::U16 | Width::I16 => {
                self.get_or_zero(v, S2)
            }
        };
        self.a.store_as(what, m, r);
    }

    fn alloc(&mut self, inst: &Inst, size: u32, header: u64) {
        let mut from = Vec::new();
        if let Some(list) = (self.free_list)(size as usize) {
            self.a.imm(S1, list as u64);
            self.a.load(S0, Mem::at(S1, 0));
            from.push(self.a.jump_if(If::Zero(true, S0)));
            self.a.load(S2, Mem::at(S0, 8));
            self.a.store(Mem::at(S1, 0), S2);
            self.a.imm(S2, header);
            self.a.store(Mem::at(S0, 0), S2);
        } else {
            from.push(self.a.jump());
        }
        let back = self.a.pos();
        let saved = self.live_registers();
        self.slow.push(Slow::Call {
            from,
            args: vec![Arg::Runtime, Arg::Imm(size as u64), Arg::Imm(header)],
            address: Address::of3(native::alloc),
            saved,
            back,
        });
        self.put(inst.res, S0);
    }

    // --- Calls ------------------------------------------------------------------------------------------------

    /// Registers that a call made now has to leave as they are, those of a sort
    /// together.
    fn live_registers(&self) -> Vec<Loc> {
        let mut live = self.al.live_across(self.index);
        live.retain(|l| !is_preserved(l));
        live.sort_by_key(|l| matches!(l, Loc::Xmm(_)));
        live
    }
    /// Moves registers to or from the slots after the spilled values.
    fn save_or_restore(&mut self, regs: &[Loc], save: bool) {
        let mut i = 0;
        while i < regs.len() {
            let slot = self.al.slots + i as u32;
            let at = slot as i32 * 8;
            let near = at <= 504;
            match (regs[i], regs.get(i + 1)) {
                (Loc::Reg(a), Some(&Loc::Reg(b))) if near => {
                    if save {
                        self.a.store_pair(SP, at, a, b);
                    } else {
                        self.a.load_pair(a, b, SP, at);
                    }
                    i += 2;
                }
                (Loc::Xmm(a), Some(&Loc::Xmm(b))) if near => {
                    if save {
                        self.a.store_pair_float(SP, at, a, b);
                    } else {
                        self.a.load_pair_float(a, b, SP, at);
                    }
                    i += 2;
                }
                (r, _) => {
                    let slot = Loc::Spill(slot);
                    let (from, to) = if save { (r, slot) } else { (slot, r) };
                    self.move_one(from, to);
                    i += 1;
                }
            }
        }
    }

    /// Calls a function with values. The result is in `x0` or `d0`.
    fn call(&mut self, address: Address, args: &[Arg]) {
        let (mut general, mut float) = (0, 0);
        let mut moves = Vec::new();
        let mut fixed = Vec::new();
        for arg in args {
            match *arg {
                Arg::Value(v) if self.f.repr(v) == Repr::F64 => {
                    moves.push((self.loc(v), Loc::Xmm(float)));
                    float += 1;
                    continue;
                }
                Arg::Value(v) => moves.push((self.loc(v), Loc::Reg(general))),
                Arg::Imm(bits) => fixed.push((general, bits)),
                Arg::Runtime => moves.push((Loc::Reg(RT), Loc::Reg(general))),
            }
            general += 1;
        }
        debug_assert!(general <= 8 && float <= 8);
        self.moves(moves);
        fixed.into_iter().for_each(|(r, bits)| self.a.imm(r, bits));
        self.call_rust(address);
    }

    fn leaf(&mut self, inst: &Inst, leaf: Leaf) {
        let saved = self.live_registers();
        self.save_or_restore(&saved, true);
        let mut args = Vec::new();
        if !leaf.pure {
            args.push(Arg::Runtime);
        }
        args.extend(inst.args.iter().map(|&a| Arg::Value(a)));
        self.call(leaf.address, &args);
        // What is restored does not include the result's register.
        if inst.res == NO_VALUE {
        } else if self.f.repr(inst.res) == Repr::F64 {
            self.put_float(inst.res, 0);
        } else {
            self.put(inst.res, 0);
        }
        self.save_or_restore(&saved, false);
    }

    /// Calls a helper of `opon_vm::native` for an instruction. Its second
    /// answer is in `S1` afterwards.
    fn helper(&mut self, inst: &Inst, address: Address) {
        let state = &self.f.states[inst.state.expect("says where") as usize];
        let code = self.graph.contexts[state.context as usize].code;
        // SAFETY: an instruction of the code.
        let pc = unsafe { code.instructions.as_ptr().add(state.pc as usize) } as u64;
        let saved = self.live_registers();
        self.save_or_restore(&saved, true);
        self.a.mov(0, RT);
        self.a.imm(1, pc);
        self.call_rust(address);
        let tail = self.a.jump_if(If::NonZero(true, 0));
        self.tails.push(tail);
        self.a.mov(S1, 1);
        self.save_or_restore(&saved, false);
    }

    /// `x19` for the newest frame.
    fn load_base(&mut self) {
        self.a.load(BASE, rt(at::RT_FRAME));
        self.a.load(BASE, Mem::at(BASE, at::FRAME_BASE as i32));
    }

    /// Nothing is in registers but what never changes, so all are free here.
    fn call_js(&mut self, inst: &Inst, site: u32) {
        let site = self.graph.sites[site as usize];
        let code = self.graph.contexts[site.context as usize].code;
        let after = super::bytecode::next_pc(&code, site.pc);
        // SAFETY: instructions of the code: a call is never the last.
        let (pc, next) = unsafe {
            let first = code.instructions.as_ptr();
            (first.add(site.pc) as u64, first.add(after) as u64)
        };
        let result = code.instructions[site.pc].a() as i32;
        let place = self.graph.contexts[site.context as usize].base + result;
        let mut bail = Vec::new();
        let helper = match code.instructions[site.pc].op() {
            _ if site.iterates => self.shared.iterate,
            opon_bytecode::isa::Op::CallSpread => Address::of3(native::call_spread),
            _ if !site.is_new => Address::of4(native::call_at),
            opon_bytecode::isa::Op::SuperCall => Address::of3(native::super_call),
            _ => Address::of3(native::construct),
        };
        let base = self.graph.contexts[site.context as usize].base;
        let window = ((site.window - base) as u64) << 32 | site.argc as u64;
        // Any plain function of this realm with no more parameters than there
        // are arguments, where feedback says no more than that.
        let is_any = site.callee.is_none()
            && !site.is_new
            && !site.iterates
            && matches!(
                code.instructions[site.pc].op(),
                opon_bytecode::isa::Op::Call | opon_bytecode::isa::Op::TailCall
            )
            && Callees::read(code.instructions[site.pc + 1]) == Callees::Many;
        let is_direct = site.callee.is_some() || is_any;
        if is_direct {
            // `x1` the caller's frame, `x2` the callee's code, `x3` the end of
            // its registers, `x4` its frame.
            let window = site.window + 2;
            if let Some(callee) = site.callee {
                self.a.imm(2, callee.to_value().0);
                self.a
                    .lea(3, frame_reg(window + callee.register_count as i32));
            } else {
                self.a.load(0, frame_reg(site.window));
                self.need_cell(0, Ty::ALL, &mut bail);
                let kind = Mem::at(0, at::CELL_KIND as i32);
                let fails = self.compare_byte(kind, Kind::Function as u8);
                bail.push(self.a.jump_if(fails));
                self.a.load(2, Mem::at(0, at::FUNCTION_CODE as i32));
                self.a.load32(3, Mem::at(2, at::CODE_PLAIN as i32));
                self.a.cmp_imm(false, 3, site.argc as i64);
                bail.push(self.a.jump_if(C::Hi));
                self.a.load(3, Mem::at(2, at::CODE_REALM as i32));
                self.a.cmp_imm(true, 3, code.realm.to_value().0 as i64);
                bail.push(self.a.jump_if(C::Ne));
                self.a.load32(3, Mem::at(2, at::CODE_REGISTERS as i32));
                self.a.lea(3, Mem::idx(BASE, 3, 8, window * 8));
            }
            self.a.load(5, rt(at::RT_TOP_LIMIT));
            self.a.cmp(true, 3, 5);
            bail.push(self.a.jump_if(C::Hs));
            self.a.load(1, rt(at::RT_FRAME));
            self.a.lea(4, Mem::at(1, at::FRAME_SIZE as i32));
            self.a.load(5, rt(at::RT_FRAME_LIMIT));
            self.a.cmp(true, 4, 5);
            bail.push(self.a.jump_if(C::Hs));
            self.a.load32(5, rt(at::RT_FUEL));
            self.a.add_imm(false, 5, 5, -1);
            self.a.store32(rt(at::RT_FUEL), 5);
            bail.push(self.a.jump_if(If::Zero(false, 5)));
            let missing = site.argc..site.callee.map_or(0, |c| c.param_count as usize);
            self.fill_undefined(window, missing);
            self.a.imm(5, next);
            self.a.store(Mem::at(1, at::FRAME_PC as i32), 5);
            let returned = self.a.lea_code(5);
            self.a.store(Mem::at(1, at::FRAME_NATIVE_PC as i32), 5);
            self.a.lea(BASE, frame_reg(window));
            self.a.store(Mem::at(4, at::FRAME_CODE as i32), 2);
            self.a.store(Mem::at(4, at::FRAME_BASE as i32), BASE);
            let is_async = |c: Internal<Code>| c.flags.is_async && !c.flags.is_generator;
            let is_async = site.callee.is_some_and(is_async);
            let flags = if is_async { frame_flag::ASYNC } else { 0 };
            self.store_result_and_flags(5, Mem::at(4, at::FRAME_RESULT as i32), result, flags);
            self.a.store(rt(at::RT_FRAME), 4);
            self.a.store(rt(at::RT_TOP), 3);
            self.a.load(S0, Mem::at(2, at::CODE_ENTRY as i32));
            self.a.call_reg(S0);
            self.here(returned);
        } else {
            self.a.mov(0, RT);
            self.a.imm(1, pc);
            let returned = self.a.lea_code(2);
            self.a.imm(3, window);
            self.call_rust(helper);
            bail.push(self.a.jump_if(If::Zero(true, 0)));
            let tail = self.a.jump_if(If::Zero(true, 1));
            self.tails.push(tail);
            self.load_base();
            self.a.call_reg(0);
            self.here(returned);
        }
        // Back from the callee: the result is in `x0`, and `x1` is the frame
        // that made the call, now the newest.
        let back = self.a.pos();
        self.slow.push(if is_direct {
            Slow::CallJs {
                from: bail,
                helper,
                pc,
                window,
                place,
                back,
            }
        } else if site.iterates {
            Slow::Iterated { from: bail, back }
        } else {
            Slow::Done {
                from: bail,
                place,
                back,
            }
        });
        let context = &self.graph.contexts[site.context as usize];
        self.a.load(BASE, Mem::at(1, at::FRAME_BASE as i32));
        if context.base != 0 {
            self.a.add_imm(true, BASE, BASE, -(context.base as i64 * 8));
        } else {
            self.raise_top();
        }
        if site.callee.is_none() {
            self.a.imm(S1, context.code.realm.to_value().0);
            self.a.store(rt(at::RT_REALM), S1);
        }
        self.put(inst.res, 0);
    }

    /// Makes arguments that were not given undefined. Clobbers `S1`.
    fn fill_undefined(&mut self, window: i32, missing: std::ops::Range<usize>) {
        if !missing.is_empty() {
            self.a.imm(S1, Value::UNDEFINED.0);
        }
        for k in missing {
            self.a.store(frame_reg(window + k as i32), S1);
        }
    }
    /// Writes both halves of a word of a frame, by way of `r`.
    fn store_result_and_flags(&mut self, r: u8, m: Mem, result: i32, flags: u32) {
        self.a.imm(r, result as u32 as u64 | (flags as u64) << 32);
        self.a.store(m, r);
    }

    /// The window is in place, and there is room.
    fn tail_call(&mut self, site: u32) {
        let site = self.graph.sites[site as usize];
        let callee = site.callee.expect("others are left to the runtime");
        self.fill_undefined(0, site.argc..callee.param_count as usize);
        self.a.imm(2, callee.to_value().0);
        self.a.load(1, rt(at::RT_FRAME));
        self.a.store(Mem::at(1, at::FRAME_CODE as i32), 2);
        self.a.lea(3, frame_reg(callee.register_count as i32));
        self.a.store(rt(at::RT_TOP), 3);
        self.a.load(S0, Mem::at(2, at::CODE_ENTRY as i32));
        self.a.jump_reg(S0);
    }

    /// Pushes frames for the inlined activations down to `context`, as the
    /// calls would have. Registers are in memory.
    fn push_frames(&mut self, context: u32) {
        let mut chain = self.chain(context);
        self.a.load(S1, rt(at::RT_FRAME));
        // Tail calls come first: only the outermost frame is taken over so.
        let own = chain
            .iter()
            .take_while(|&&c| self.graph.contexts[c as usize].replaces)
            .count();
        if own > 0 {
            let code = self.graph.contexts[chain[own - 1] as usize].code;
            // The function's own code is running: keep it in sight.
            self.a.imm(S0, self.graph.contexts[0].code.to_value().0);
            self.a.store(spill(SPILL_SLOTS as u32 - 1), S0);
            self.a.imm(S0, code.to_value().0);
            self.a.store(Mem::at(S1, at::FRAME_CODE as i32), S0);
            chain.drain(..own);
        }
        for (i, &c) in chain.iter().enumerate() {
            let c = &self.graph.contexts[c as usize];
            let parent = &self.graph.contexts[c.parent.expect("inlined") as usize];
            let (above, own) = (
                i as i32 * at::FRAME_SIZE as i32,
                (i as i32 + 1) * at::FRAME_SIZE as i32,
            );
            let field = |frame: i32, offset: usize| Mem::at(S1, frame + offset as i32);
            let next = super::bytecode::next_pc(&parent.code, c.call_pc as usize);
            // SAFETY: something follows every call.
            let pc = unsafe { parent.code.instructions.as_ptr().add(next) } as u64;
            let native_pc = native::continuation(parent.code, c.call_pc as usize) as u64;
            for (place, word) in [
                (field(above, at::FRAME_PC), pc),
                (field(above, at::FRAME_NATIVE_PC), native_pc),
                (field(own, at::FRAME_CODE), c.code.to_value().0),
            ] {
                self.a.imm(S0, word);
                self.a.store(place, S0);
            }
            self.a.lea(S0, frame_reg(c.base));
            self.a.store(field(own, at::FRAME_BASE), S0);
            self.store_result_and_flags(S0, field(own, at::FRAME_RESULT), c.result, c.flags);
            if c.code.flags.needs_arguments {
                // They have been made into an array already.
                self.a.lea(S0, frame_reg(c.base));
                self.a.store(field(own, at::FRAME_ARGS), S0);
                self.a.store32(field(own, at::FRAME_ARGC), ZR);
            }
            if c.flags & (frame_flag::CONSTRUCT | frame_flag::RESUMED) != 0 {
                self.a.imm(S0, c.new_target.0);
                self.a.store(field(own, at::FRAME_NEW_TARGET), S0);
            }
            if c.flags & frame_flag::RESUMED != 0 {
                // That of the generator that the instruction steps.
                let step = parent.code.instructions[c.call_pc as usize];
                self.a.load(
                    S0,
                    frame_reg(parent.base + (step.b() + native::stepped_by(c.flags)) as i32),
                );
                let offset = at::GENERATOR_COROUTINE as i32;
                self.a.load(S0, Mem::at(S0, offset));
                self.a.store(field(own, at::FRAME_COROUTINE), S0);
            }
        }
        let by = chain.len() as i64 * at::FRAME_SIZE as i64;
        self.a.add_imm(true, S1, S1, by);
        self.a.store(rt(at::RT_FRAME), S1);
        let last = &self.graph.contexts[context as usize];
        self.a
            .lea(S0, frame_reg(last.base + last.code.register_count as i32));
        self.a.store(rt(at::RT_TOP), S0);
    }
    fn pop_frames(&mut self, context: u32) {
        let chain = self.chain(context);
        let own = chain
            .iter()
            .filter(|&&c| self.graph.contexts[c as usize].replaces)
            .count();
        self.a.load(S1, rt(at::RT_FRAME));
        let by = (chain.len() - own) as i64 * at::FRAME_SIZE as i64;
        self.a.add_imm(true, S1, S1, -by);
        self.a.store(rt(at::RT_FRAME), S1);
        if own > 0 {
            self.a.imm(S0, self.graph.contexts[0].code.to_value().0);
            self.a.store(Mem::at(S1, at::FRAME_CODE as i32), S0);
        }
        self.raise_top();
    }
    /// Keeps the registers of inlined calls in the collector's sight, whose
    /// frames are not there most of the time. Clobbers `S1`.
    fn raise_top(&mut self) {
        self.a.lea(S1, frame_reg(self.graph.extent()));
        self.a.store(rt(at::RT_TOP), S1);
    }
    /// The inlined activations around and with `context`, outermost first.
    fn chain(&self, context: u32) -> Vec<u32> {
        super::exit::chain(&self.graph.contexts, context)
    }

    fn ret(&mut self, inst: &Inst) {
        let v = inst.args[0];
        let flags = Mem::at(S1, at::FRAME_FLAGS as i32);
        self.a.load(S1, rt(at::RT_FRAME));
        self.a.load32(S2, flags);
        let special = self.a.jump_if(If::NonZero(false, S2));
        self.value_to(v, 0);
        let pop = self.a.pos();
        self.a.add_imm(true, 1, S1, -(at::FRAME_SIZE as i64));
        self.a.store(rt(at::RT_FRAME), 1);
        self.a.load(2, Mem::at(1, at::FRAME_NATIVE_PC as i32));
        let interpreted = self.a.jump_if(If::Zero(true, 2));
        self.interpreted.push(interpreted);
        self.a.ret(2);
        self.here(special);
        // Frames that callbacks and constructors run in.
        let constructs = frame_flag::CONSTRUCT | frame_flag::DERIVED;
        let others = !(frame_flag::ENTRY | constructs);
        self.a.test_imm(false, S2, others as u64);
        let state = &self.f.states[inst.state.expect("says where") as usize];
        let code = self.graph.contexts[state.context as usize].code;
        let i = code.instructions[state.pc as usize];
        if state.context == 0 && matches!(i.op(), Bc::Ret | Bc::RetUndefined) {
            // Async functions and generators: the runtime returns from those,
            // with the value where the instruction has it.
            let usual = self.a.jump_if(C::Eq);
            if i.op() == Bc::Ret {
                self.store_boxed(frame_reg(i.a() as i32), v);
            }
            // SAFETY: an instruction of the code.
            let pc = unsafe { code.instructions.as_ptr().add(state.pc as usize) } as u64;
            self.a.mov(0, RT);
            self.a.imm(1, pc);
            self.call_rust(Address::of2(native::return_special));
            let tail = self.a.jump();
            self.tails.push(tail);
            self.here(usual);
        } else {
            self.exit_if(C::Ne, inst);
        }
        self.value_to(v, 0);
        let bit = frame_flag::CONSTRUCT.trailing_zeros() as u8;
        let called = self.a.jump_if(If::Clear(S2, bit));
        // A constructor's result counts only when it is an object. For a
        // derived one the builder has seen to that.
        let (yes, no) = self.has_type(0, self.f.ty(v), Ty::OBJECT);
        yes.into_iter().for_each(|at| self.here(at));
        let object = self.a.jump();
        no.into_iter().for_each(|at| self.here(at));
        self.a.load(0, frame_reg(-1));
        self.here(called);
        self.here(object);
        self.a.load32(S2, flags);
        let bit = frame_flag::ENTRY.trailing_zeros() as u8;
        let nested = self.a.jump_if(If::Clear(S2, bit));
        self.a.patch(nested, pop);
        self.a.mov(1, S1);
        self.jump_to(self.shared.entry_ret);
    }
    /// Copies a word to a register.
    fn value_to(&mut self, v: V, d: u8) {
        let r = self.get(v, d);
        self.a.mov(d, r);
    }

    fn slow_case(&mut self, slow: Slow) {
        match slow {
            Slow::Nan { from, dst, back } => {
                self.here(from);
                self.a.imm(dst, Value::NAN.0);
                self.jump_back(back);
            }
            Slow::Call {
                from,
                args,
                address,
                saved,
                back,
            } => {
                from.into_iter().for_each(|at| self.here(at));
                self.save_or_restore(&saved, true);
                self.call(address, &args);
                self.a.mov(S1, 0);
                self.save_or_restore(&saved, false);
                self.a.mov(S0, S1);
                self.jump_back(back);
            }
            Slow::LowestBit { from, back } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.logic_imm(Logic::And, false, S0, S0, 1);
                self.jump_back(back);
            }
            Slow::Stub {
                from,
                args,
                stub,
                dst,
                back,
            } => {
                from.into_iter().for_each(|at| self.here(at));
                for (v, r) in args.into_iter().zip([S0, S1]) {
                    if let Some(v) = v {
                        self.value_to(v, r);
                    }
                }
                stubs::call(&mut self.a, stub);
                self.a.mov(dst, S0);
                self.jump_back(back);
            }
            Slow::Fuel {
                from,
                state,
                dst,
                back,
            } => {
                self.here(from);
                let n = self.exit_number(state);
                self.a.imm(TMP, n as u64);
                self.save_all();
                self.call_rust(Address::of4(super::exit::refuel));
                let more = self.a.jump_if(If::Zero(true, 0));
                self.a.add_imm(true, SP, SP, SAVE_BYTES as i64);
                let tail = self.a.jump();
                self.tails.push(tail);
                self.here(more);
                self.restore_all();
                self.a.imm(dst, super::build::FUEL as u64);
                self.jump_back(back);
            }
            Slow::CallJs {
                from,
                helper,
                pc,
                window,
                place,
                back,
            } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.mov(0, RT);
                self.a.imm(1, pc);
                let returned = self.a.lea_code(2);
                self.a.imm(3, window);
                self.call_rust(helper);
                let done = self.a.jump_if(If::Zero(true, 0));
                let tail = self.a.jump_if(If::Zero(true, 1));
                self.tails.push(tail);
                self.load_base();
                // It returns to here, which is what the processor expects.
                self.a.call_reg(0);
                self.here(returned);
                self.jump_back(back);
                self.slow.push(Slow::Done {
                    from: vec![done],
                    place,
                    back,
                });
            }
            Slow::Iterated { from, back } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.load(0, rt(at::RT_NATIVE_VALUE));
                self.a.load(1, rt(at::RT_FRAME));
                self.jump_back(back);
            }
            Slow::Done { from, place, back } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.load(0, frame_reg(place));
                self.a.load(1, rt(at::RT_FRAME));
                self.jump_back(back);
            }
        }
    }
    fn jump_back(&mut self, back: usize) {
        let at = self.a.jump();
        self.a.patch(at, back);
    }

    /// Calls the verifier for a state, changing nothing.
    fn verify(&mut self, s: S) {
        let n = self.exit_number(s);
        self.a.imm(TMP, n as u64);
        self.save_all();
        self.call_rust(Address::of4(super::exit::verify));
        self.restore_all();
    }
}

/// Tests that a branch or check can use without making a boolean.
fn is_test(op: &Op) -> bool {
    use Op::*;
    matches!(
        op,
        Cmp(_) | CmpWord(_) | CmpFloat(_) | IsTy(_) | HasShape(_)
    )
}

fn condition(cc: Cc) -> C {
    match cc {
        Cc::Eq => C::Eq,
        Cc::Ne => C::Ne,
        Cc::Lt => C::Lt,
        Cc::Le => C::Le,
        Cc::Gt => C::Gt,
        Cc::Ge => C::Ge,
        Cc::Ult => C::Lo,
        Cc::Uge => C::Hs,
    }
}

fn move_of(width: Width) -> Move {
    match width {
        Width::B8 => Move::B8,
        Width::B4 => Move::B4,
        Width::U8 => Move::U8,
        Width::I8 => Move::I8,
        Width::U16 => Move::U16,
        Width::I16 => Move::I16,
        Width::F64 => Move::F64,
        Width::F32 => Move::F32,
    }
}

/// The type of cells of a kind, given as a number.
fn kind_ty(kind: u8) -> Option<Ty> {
    const FUNCTION: u8 = Kind::Function as u8;
    const LAST: u8 = Kind::CallableProxy as u8;
    match kind {
        k if k == Kind::String as u8 => Some(Ty::STRING),
        k if k == Kind::Symbol as u8 || k == Kind::BigInt as u8 => Some(Ty::OTHER_CELL),
        k if k == Kind::Array as u8 => Some(Ty::ARRAY),
        FUNCTION..=LAST => Some(Ty::FUNCTION),
        k if (Kind::Object as u8..FUNCTION).contains(&k) => Some(Ty::OTHER_OBJECT),
        _ => None,
    }
}
