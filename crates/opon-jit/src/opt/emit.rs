//! x86-64 code for the optimizer's graph.
//!
//! Fixed registers are those of the baseline tier: `rbx` the outermost frame's
//! registers, `r12` the runtime, `r13` the number tag, `r15` the bits no cell
//! pointer has, `rbp` the spill slots. `rax`, `rcx`, `xmm0` and `xmm1` are
//! scratch inside one instruction. The rest is the allocator's.
//!
//! A failed check jumps to a stub that pushes the exit's number and goes to
//! the function's common exit, which saves all registers and calls
//! [`super::exit::leave`].

use super::alloc::*;
use super::build::Graph;
use super::exit::Exits;
use super::ir::*;
use crate::asm::*;
use crate::baseline::SPILL_SLOTS;
use crate::tiers::Shared;
use opon_bytecode::isa::Op as Bc;
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::code::{Callees, Code};
use opon_vm::interp::frame_flag;
use opon_vm::iterate::Stepper;
use opon_vm::native::{self, layout as at};
use opon_vm::object::Internal;
use opon_vm::string::{JsString, str_flag};

const BASE: u8 = RBX;
const RT: u8 = R12;
const TAG: u8 = R13;
const NOT_CELL: u8 = R15;

/// General registers for values. `rax` and `rcx` are for the emitter.
pub const GENERAL: [u8; 8] = [RDX, RSI, RDI, R8, R9, R10, R11, R14];
/// Those of them that Rust functions preserve.
const PRESERVED: [u8; 1] = [R14];
/// Float registers for values. The first two are for the emitter.
pub const FLOATS: [u8; 14] = [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
/// Whether Rust functions preserve the last of them.
pub const FLOATS_PRESERVED: bool = false;
/// `StringCell::len`
const STRING_LEN: i32 = 8;

/// Slots after the spilled values where registers wait out a call.
const SAVED: usize = 32;

/// Bytes that the general and float registers take when saved, in this order.
const SAVE_BYTES: i32 = 256;
/// Of the words saved, which is the first float register...
pub const SAVED_FLOATS: usize = 16;
/// ...and which has the address of the spill slots: `rbp`.
pub const SAVED_SPILLS: usize = 5;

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
    let mut e = Emitter {
        a: Asm::default(),
        f,
        graph,
        al,
        exits,
        shared,
        free_list,
        uses,
        labels: vec![usize::MAX; f.blocks.len()],
        jumps: Vec::new(),
        stubs: Vec::new(),
        stub_of: HashMap::default(),
        tails: Vec::new(),
        slow: Vec::new(),
        pool: Vec::new(),
        index: 0,
    };
    e.run();
    Some(Emitted {
        code: e.a.code,
        entry: 0,
    })
}

/// Code for a rare case, placed after everything else.
enum Slow {
    /// A step of an iterator that needed no frame.
    Iterated { from: Vec<usize>, back: usize },
    /// Boxing a NaN: the scratch or result register to fill, and back.
    Nan { from: usize, dst: u8, back: usize },
    /// A call of a Rust function.
    Call {
        from: Vec<usize>,
        args: Vec<Arg>,
        address: Address,
        saved: Vec<Loc>,
        dst: u8,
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
    /// `rax` holds a value whose lowest bit is the answer.
    LowestBit { from: Vec<usize>, back: usize },
    /// Out of fuel at a state.
    Fuel {
        from: usize,
        state: S,
        dst: u8,
        back: usize,
    },
    /// A call the runtime has to look at. The callee returns to `returned`.
    CallJs {
        from: Vec<usize>,
        helper: Address,
        pc: u64,
        /// See `native::call_at`.
        window: u64,
        returned: usize,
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

struct Emitter<'a> {
    a: Asm,
    f: &'a Func,
    graph: &'a Graph,
    al: &'a Allocation,
    exits: &'a mut Exits,
    shared: Shared,
    free_list: &'a dyn Fn(usize) -> Option<*const u8>,
    uses: Vec<u32>,
    labels: Vec<usize>,
    jumps: Vec<(usize, B)>,
    /// Jumps to exits: patch position and exit number.
    stubs: Vec<(usize, u32)>,
    stub_of: HashMap<S, u32>,
    /// Jumps to the code that goes on at the address in `rax`.
    tails: Vec<usize>,
    slow: Vec<Slow>,
    /// Constants after the code, and what refers to each.
    pool: Vec<(u64, Vec<usize>)>,
    /// Number of the instruction being emitted.
    index: u32,
}

fn frame_reg(s: i32) -> Mem {
    Mem::at(BASE, s * 8)
}
fn spill(slot: u32) -> Mem {
    Mem::at(RBP, slot as i32 * 8)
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
                let pad = self.a.pos().next_multiple_of(16) - self.a.pos();
                self.a.nop(pad);
            }
            self.labels[b as usize] = self.a.pos();
            self.block(b, order.get(i + 1).copied());
        }
        while let Some(slow) = self.slow.pop() {
            self.slow_case(slow);
        }
        let tail = self.a.pos();
        for at in std::mem::take(&mut self.tails) {
            self.a.patch(at, tail);
        }
        self.a.imm(RCX, self.shared.resume as u64);
        self.a.jmp_reg(RCX);
        self.exit_stubs();
        for (at, b) in std::mem::take(&mut self.jumps) {
            self.a.patch(at, self.labels[b as usize]);
        }
        // Aligned for the packed operations that read constants.
        let pad = self.a.pos().next_multiple_of(16) - self.a.pos();
        self.a.nop(pad);
        for (bits, at) in std::mem::take(&mut self.pool) {
            let here = self.a.pos();
            self.a.code.extend_from_slice(&bits.to_le_bytes());
            at.into_iter().for_each(|at| self.a.patch(at, here));
        }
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
    /// A constant that fits a sign-extended 32-bit operand.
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
            Loc::Const(bits) => self.a.imm_keep_flags(scratch, bits),
            loc => panic!("v{v} is in no general register: {loc:?}"),
        }
        scratch
    }
    /// The same for a double.
    fn get_float(&mut self, v: V, scratch: u8) -> u8 {
        match self.loc(v) {
            Loc::Xmm(x) => return x,
            Loc::Spill(s) => self.a.loadsd(scratch, spill(s)),
            Loc::Const(bits) => self.load_pool(scratch, bits),
            loc => panic!("v{v} is in no float register: {loc:?}"),
        }
        scratch
    }
    fn load_pool(&mut self, xmm: u8, bits: u64) {
        if bits == 0 {
            return self.a.xorpd(xmm, xmm);
        }
        let at = self.a.sse_pool(0xF2, 0x10, xmm);
        self.in_pool(at, bits);
    }
    fn in_pool(&mut self, at: usize, bits: u64) {
        match self.pool.iter_mut().find(|p| p.0 == bits) {
            Some(p) => p.1.push(at),
            None => self.pool.push((bits, vec![at])),
        }
    }
    /// The register to compute a result in.
    fn dst(&self, v: V) -> u8 {
        if let Loc::Reg(r) = self.loc(v) {
            r
        } else {
            RAX
        }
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
            Loc::Xmm(d) => self.a.movapd(d, x),
            Loc::Spill(s) => self.a.storesd(spill(s), x),
            _ => {}
        }
    }
    fn here(&mut self, at: usize) {
        let here = self.a.pos();
        self.a.patch(at, here);
    }

    /// Moves values to places all at once. `spare` is a register that is none of
    /// them.
    fn moves(&mut self, mut moves: Vec<(Loc, Loc)>, spare: u8) {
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
                Loc::Reg(spare)
            };
            self.move_one(from, park);
            moves
                .iter_mut()
                .filter(|m| m.0 == from)
                .for_each(|m| m.0 = park);
        }
    }
    fn move_one(&mut self, from: Loc, to: Loc) {
        match (from, to) {
            (Loc::Reg(a), Loc::Reg(b)) => self.a.mov(b, a),
            (Loc::Spill(a), Loc::Reg(b)) => self.a.load(b, spill(a)),
            (Loc::Const(bits), Loc::Reg(b)) => self.a.imm(b, bits),
            (Loc::Reg(a), Loc::Spill(b)) => self.a.store(spill(b), a),
            (Loc::Spill(a), Loc::Spill(b)) => {
                self.a.load(RAX, spill(a));
                self.a.store(spill(b), RAX);
            }
            (Loc::Const(bits), Loc::Spill(b)) => {
                self.a.imm(RAX, bits);
                self.a.store(spill(b), RAX);
            }
            (Loc::Xmm(a), Loc::Xmm(b)) => self.a.movapd(b, a),
            (Loc::Spill(a), Loc::Xmm(b)) => self.a.loadsd(b, spill(a)),
            (Loc::Xmm(a), Loc::Spill(b)) => self.a.storesd(spill(b), a),
            (Loc::Const(bits), Loc::Xmm(b)) => self.load_pool(b, bits),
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
    fn exit_if(&mut self, cc: C, inst: &Inst) {
        let at = self.a.jcc(cc);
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
                self.a.push_imm(n as i32);
                to_common.push(self.a.jmp());
                last = n;
            }
            self.a.patch(at, here);
        }
        let common = self.a.pos();
        to_common
            .into_iter()
            .for_each(|at| self.a.patch(at, common));
        self.save_all(8);
        self.a.imm(RAX, Address::of4(super::exit::leave).word());
        self.a.call_reg(RAX);
        self.a.imm(RCX, self.shared.resume as u64);
        self.a.jmp_reg(RCX);
    }

    /// Saves every register below the exit's number and sets up the call that
    /// looks at them. `odd` keeps the stack aligned.
    fn save_all(&mut self, odd: i32) {
        self.a.alu_imm(Alu::Sub, true, RSP, SAVE_BYTES + odd);
        for r in (0..16u8).filter(|&r| r != RSP) {
            self.a.store(Mem::at(RSP, r as i32 * 8), r);
        }
        for x in 0..16u8 {
            self.a.storesd(Mem::at(RSP, 128 + x as i32 * 8), x);
        }
        self.a.mov(RDI, RT);
        self.a.mov(RSI, RSP);
        self.a.load(RDX, Mem::at(RSP, SAVE_BYTES + odd));
        self.a.imm(RCX, self.exits.address());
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
                    let at = self.a.jmp();
                    self.jumps.push((at, to));
                }
            }
            Term::Branch(v, yes, no) => {
                let r = self.get(v, RAX);
                self.a.test(false, r, r);
                let (cc, to, other) = if Some(yes) == next {
                    (C::E, no, yes)
                } else {
                    (C::Ne, yes, no)
                };
                let at = self.a.jcc(cc);
                self.jumps.push((at, to));
                if Some(other) != next {
                    let at = self.a.jmp();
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
        self.moves(moves, RCX);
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
            let at = self.a.jmp();
            self.jumps.push((at, other));
        }
    }

    /// Jumps, to be patched, when the test comes out as `when`; falls through
    /// otherwise.
    fn test(&mut self, inst: &Inst, when: bool) -> Vec<usize> {
        match inst.op {
            Op::Cmp(cc) => {
                self.compare(false, inst.args[0], inst.args[1]);
                let cc = condition(cc);
                vec![self.a.jcc(if when { cc } else { cc.negate() })]
            }
            Op::CmpWord(cc) => {
                self.compare(true, inst.args[0], inst.args[1]);
                let cc = condition(cc);
                vec![self.a.jcc(if when { cc } else { cc.negate() })]
            }
            Op::CmpFloat(cc) => {
                // "Above" is false for NaN, so less is tested turned around.
                let turned = matches!(cc, FloatCc::Lt | FloatCc::Le);
                let (x, y) = if turned {
                    (inst.args[1], inst.args[0])
                } else {
                    (inst.args[0], inst.args[1])
                };
                let x = self.get_float(x, 0);
                self.float_operand(0x66, 0x2E, x, y);
                match (cc, when) {
                    (FloatCc::Eq, true) => {
                        let nan = self.a.jcc(C::P);
                        let equal = self.a.jcc(C::E);
                        self.here(nan);
                        vec![equal]
                    }
                    (FloatCc::Eq, false) => {
                        vec![self.a.jcc(C::P), self.a.jcc(C::Ne)]
                    }
                    (cc, when) => {
                        let above = if matches!(cc, FloatCc::Lt | FloatCc::Gt) {
                            C::A
                        } else {
                            C::Ae
                        };
                        vec![self.a.jcc(if when { above } else { above.negate() })]
                    }
                }
            }
            Op::HasShape(id) => {
                let r = self.get(inst.args[0], RAX);
                self.a.cmp_mem32_imm(Mem::at(r, 0), id as i32);
                vec![self.a.jcc(if when { C::E } else { C::Ne })]
            }
            Op::IsTy(ty) => {
                let has = self.f.ty(inst.args[0]);
                let r = self.get(inst.args[0], RCX);
                let (yes, no) = self.has_type(r, has, ty);
                if when {
                    // Falling through means yes.
                    yes.into_iter().for_each(|at| self.here(at));
                    let jump = self.a.jmp();
                    no.into_iter().for_each(|at| self.here(at));
                    vec![jump]
                } else {
                    yes.into_iter().for_each(|at| self.here(at));
                    no
                }
            }
            _ => unreachable!("{:?} is no test", inst.op),
        }
    }

    fn compare(&mut self, wide: bool, x: V, y: V) {
        let x = self.get(x, RAX);
        match self.small(y) {
            // The flags are those of a comparison with zero.
            Some(0) => self.a.test(wide, x, x),
            Some(n) => self.a.alu_imm(Alu::Cmp, wide, x, n),
            None => match self.loc(y) {
                Loc::Spill(s) => self.a.alu_mem(Alu::Cmp, wide, x, spill(s)),
                _ => {
                    let y = self.get(y, RCX);
                    self.a.alu(Alu::Cmp, wide, x, y);
                }
            },
        }
    }

    /// Tests whether the word in `r`, of a type in `has`, is of one in `ty`.
    /// Returns jumps for yes and for no; falling through means yes. Clobbers
    /// `rax`, which `r` may not be.
    fn has_type(&mut self, r: u8, has: Ty, ty: Ty) -> (Vec<usize>, Vec<usize>) {
        let wanted = has.and(ty);
        let (mut yes, mut no) = (Vec::new(), Vec::new());
        if wanted == has {
            return (yes, no);
        }
        if wanted == Ty::NONE {
            no.push(self.a.jmp());
            return (yes, no);
        }
        // All but the empty value.
        if has.is(Ty::ALL) && wanted == Ty(has.0 & !Ty::INTERNAL.0) {
            self.a.test(true, r, r);
            no.push(self.a.jcc(C::E));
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
                yes.push(self.a.jmp());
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
                no.push(self.a.jcc(C::E));
            } else if part == Ty::INT {
                self.a.alu(Alu::Cmp, true, r, TAG);
                no.push(self.a.jcc(C::B));
            } else {
                self.a.alu(Alu::Cmp, true, r, TAG);
                no.push(self.a.jcc(C::Ae));
                self.a.test(true, r, TAG);
                no.push(self.a.jcc(C::E));
            }
        } else if part.is(Ty::NULLISH) {
            if part == Ty::NULLISH {
                self.a.mov(RAX, r);
                self.a.alu_imm(Alu::And, true, RAX, !8);
                self.a.alu_imm(Alu::Cmp, true, RAX, Value::NULL.0 as i32);
            } else {
                let value = if part == Ty::NULL {
                    Value::NULL
                } else {
                    Value::UNDEFINED
                };
                self.a.alu_imm(Alu::Cmp, true, r, value.0 as i32);
            }
            no.push(self.a.jcc(C::Ne));
        } else if part == Ty::BOOL {
            self.a.mov(RAX, r);
            self.a.alu_imm(Alu::And, true, RAX, !1);
            self.a.alu_imm(Alu::Cmp, true, RAX, Value::FALSE.0 as i32);
            no.push(self.a.jcc(C::Ne));
        } else {
            self.need_cell(r, has, no);
            let cells = has.and(Ty::CELL);
            if part == cells {
                return;
            }
            let kind = Mem::at(r, at::CELL_KIND as i32);
            let mut check = |e: &mut Self, kind_of: Kind, fails: C| {
                e.a.cmp_mem8_imm(kind, kind_of as u8);
                no.push(e.a.jcc(fails));
            };
            match part {
                Ty::STRING => check(self, Kind::String, C::Ne),
                Ty::ARRAY => check(self, Kind::Array, C::Ne),
                Ty::FUNCTION => check(self, Kind::Function, C::B),
                Ty::OBJECT => check(self, Kind::Object, C::B),
                _ => {
                    // Rare mixtures: look each kind up in a set of them.
                    let mut set = 0u64;
                    for k in 1..64u8 {
                        if kind_ty(k).is_some_and(|t| part.may(t)) {
                            set |= 1 << k;
                        }
                    }
                    self.a.load8(RAX, kind);
                    self.a.push(RCX);
                    self.a.mov(RCX, RAX);
                    self.a.imm(RAX, set);
                    self.a.shift_cl(5, RAX);
                    self.a.pop(RCX);
                    self.a.test_imm8(RAX, 1);
                    no.push(self.a.jcc(C::E));
                }
            }
        }
    }

    /// Jumps to `no` unless the word is a cell.
    fn need_cell(&mut self, r: u8, has: Ty, no: &mut Vec<usize>) {
        if has.may(Ty(!(Ty::CELL.0 | Ty::INTERNAL.0))) {
            self.a.test(true, r, NOT_CELL);
            no.push(self.a.jcc(C::Ne));
        }
        if has.may(Ty::INTERNAL) {
            self.a.test(true, r, r);
            no.push(self.a.jcc(C::E));
        }
    }

    // --- Instructions ------------------------------------------------------------------------------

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
                let r = self.get(args[0], RAX);
                let d = self.dst(res);
                self.a.mov32(d, r);
                self.put(res, d);
            }
            Op::Refine => self.same(args[0], res),
            Op::AddRaw(by) => {
                let r = self.get(args[0], RAX);
                let d = self.dst(res);
                self.a.lea(d, Mem::at(r, by));
                self.put(res, d);
            }
            Op::UnboxBool => {
                let r = self.get(args[0], RAX);
                let d = self.dst(res);
                self.a.mov32(d, r);
                self.a.alu_imm(Alu::And, false, d, 1);
                self.put(res, d);
            }
            Op::ToF64 | Op::CheckNumber => self.number_to_float(inst),
            Op::TruncF64 => self.truncate(inst),
            Op::U32ToF64 => {
                let r = self.get(args[0], RAX);
                self.a.mov32(RAX, r);
                let d = self.dst_float(res);
                self.a.xorpd(d, d);
                self.a.cvtsi2sd64(d, RAX);
                self.put_float(res, d);
            }
            Op::ClampU8 => {
                let r = self.get(args[0], RAX);
                self.a.mov32(RAX, r);
                self.a.imm(RCX, 0);
                self.a.test(false, RAX, RAX);
                self.a.cmov(C::L, RAX, RCX);
                self.a.imm(RCX, 255);
                self.a.alu(Alu::Cmp, false, RAX, RCX);
                self.a.cmov(C::G, RAX, RCX);
                self.put(res, RAX);
            }

            Op::FromSwapped(width) => {
                let r = self.get(args[0], RAX);
                self.a.mov(RAX, r);
                self.swap(width);
                if !matches!(width, Width::F64 | Width::F32) {
                    return self.put(res, RAX);
                }
                let d = self.dst_float(res);
                self.a.movq_to_xmm(d, RAX);
                if width == Width::F32 {
                    self.a.sse(0xF3, 0x5A, d, d);
                }
                self.put_float(res, d);
            }
            Op::ToSwapped(width) => {
                if matches!(width, Width::F64 | Width::F32) {
                    let mut x = self.get_float(args[0], 0);
                    if width == Width::F32 {
                        self.a.sse(0xF2, 0x5A, 1, x);
                        x = 1;
                    }
                    self.a.movq_from_xmm(RAX, x);
                } else {
                    let r = self.get(args[0], RAX);
                    self.a.mov(RAX, r);
                }
                self.swap(width);
                self.put(res, RAX);
            }

            Op::CheckInt { zero_sign } => self.check_int(inst, zero_sign),
            Op::CheckTy(ty) => {
                let has = self.f.ty(args[0]);
                let r = self.get(args[0], RCX);
                let (yes, no) = self.has_type(r, has, ty);
                yes.into_iter().for_each(|at| self.here(at));
                no.into_iter().for_each(|at| self.exit_from(at, inst));
                self.put(res, r);
            }
            Op::CheckShape(id) => {
                let has = self.f.ty(args[0]);
                let r = self.get(args[0], RAX);
                let mut no = Vec::new();
                self.need_cell(r, has, &mut no);
                self.a.cmp_mem32_imm(Mem::at(r, 0), id as i32);
                no.push(self.a.jcc(C::Ne));
                no.into_iter().for_each(|at| self.exit_from(at, inst));
                self.put(res, r);
            }
            Op::CheckWord(bits) => {
                let r = self.get(args[0], RAX);
                self.a.imm(RCX, bits);
                self.a.alu(Alu::Cmp, true, r, RCX);
                self.exit_if(C::Ne, inst);
            }
            Op::CheckCode(bits) => {
                let has = self.f.ty(args[0]);
                let r = self.get(args[0], RAX);
                let mut no = Vec::new();
                self.need_cell(r, has, &mut no);
                self.a
                    .cmp_mem8_imm(Mem::at(r, at::CELL_KIND as i32), Kind::Function as u8);
                no.push(self.a.jcc(C::Ne));
                self.a.imm(RCX, bits);
                self.a.cmp_mem(RCX, Mem::at(r, at::FUNCTION_CODE as i32));
                no.push(self.a.jcc(C::Ne));
                no.into_iter().for_each(|at| self.exit_from(at, inst));
                self.put(res, r);
            }
            Op::Guard(wanted) => {
                let r = self.get(args[0], RAX);
                self.a.test(false, r, r);
                self.exit_if(if wanted { C::E } else { C::Ne }, inst);
            }
            Op::CheckIndex => {
                self.compare_index(args[0], args[1]);
                self.exit_if(C::Ae, inst);
            }
            Op::CheckRuntime32(offset, value) => {
                self.a.cmp_mem32_imm(rt(offset as usize), value as i32);
                self.exit_if(C::Ne, inst);
            }
            Op::CheckRuntime8(offset, value) => {
                self.a.cmp_mem8_imm(rt(offset as usize), value);
                self.exit_if(C::Ne, inst);
            }
            Op::CheckHeader(mask, value) => {
                let r = self.get(args[0], RAX);
                let word = Mem::at(r, at::CELL_KIND as i32);
                if mask == 0xFF {
                    self.a.cmp_mem8_imm(word, value as u8);
                } else if value == 0 {
                    self.a.test_mem32_imm(word, mask as i32);
                } else {
                    self.a.load32(RCX, word);
                    self.a.alu_imm(Alu::And, false, RCX, mask as i32);
                    self.a.alu_imm(Alu::Cmp, false, RCX, value as i32);
                }
                self.exit_if(C::Ne, inst);
            }
            Op::Exit => {
                let at = self.a.jmp();
                self.exit_from(at, inst);
            }

            Op::Int(op) => self.int(op, inst),
            Op::IntChecked(op) => self.int_checked(op, inst),
            Op::IntMod => self.int_mod(inst),
            Op::IntDivExact => self.int_div(inst),
            Op::Float(op) => {
                let d = self.dst_float(res);
                let x = self.get_float(args[0], d);
                self.a.movapd(d, x);
                let code = match op {
                    FloatOp::Add => 0x58,
                    FloatOp::Sub => 0x5C,
                    FloatOp::Mul => 0x59,
                    FloatOp::Div => 0x5E,
                };
                self.float_operand(0xF2, code, d, args[1]);
                self.put_float(res, d);
            }
            Op::FloatFn(op) => {
                let d = self.dst_float(res);
                let x = self.get_float(args[0], d);
                match op {
                    FloatFn::Neg | FloatFn::Abs => {
                        self.a.movapd(d, x);
                        let (mask, code) = match op {
                            FloatFn::Neg => (1 << 63, 0x57),
                            _ => (!(1u64 << 63), 0x54),
                        };
                        self.load_pool(1, mask);
                        self.a.sse(0x66, code, d, 1);
                    }
                    FloatFn::Sqrt => self.a.sd(0x51, d, x),
                    FloatFn::Floor => self.a.roundsd(d, x, 9),
                    FloatFn::Ceil => self.a.roundsd(d, x, 10),
                    FloatFn::Trunc => self.a.roundsd(d, x, 11),
                }
                self.put_float(res, d);
            }

            Op::IntMin | Op::IntMax => {
                self.load_int(RAX, args[0]);
                let y = self.get(args[1], RCX);
                self.a.alu(Alu::Cmp, false, RAX, y);
                self.a
                    .cmov(if inst.op == Op::IntMax { C::L } else { C::G }, RAX, y);
                self.put(res, RAX);
            }
            Op::FloatMin | Op::FloatMax => {
                let x = self.get_float(args[0], 0);
                self.a.movapd(0, x);
                let y = self.get_float(args[1], 1);
                let max = inst.op == Op::FloatMax;
                self.a.ucomisd(0, y);
                let differ = self.a.jcc(C::Ne);
                // Equal, which may be zeros of either sign, or NaN.
                let nan = self.a.jcc(C::P);
                self.a.sse(0x66, if max { 0x54 } else { 0x56 }, 0, y);
                let done = self.a.jmp();
                self.here(nan);
                self.a.sd(0x58, 0, y);
                let still_nan = self.a.jmp();
                self.here(differ);
                self.a.sd(if max { 0x5F } else { 0x5D }, 0, y);
                self.here(done);
                self.here(still_nan);
                self.put_float(res, 0);
            }
            Op::Cmp(cc) | Op::CmpWord(cc) => {
                self.compare(matches!(inst.op, Op::CmpWord(_)), args[0], args[1]);
                let d = self.dst(res);
                self.a.setcc(condition(cc), d);
                self.put(res, d);
            }
            Op::CmpFloat(_) | Op::IsTy(_) | Op::HasShape(_) => {
                let yes = self.test(inst, true);
                let d = self.dst(res);
                self.a.imm(d, 0);
                let done = self.a.jmp();
                yes.into_iter().for_each(|at| self.here(at));
                self.a.imm(d, 1);
                self.here(done);
                self.put(res, d);
            }
            Op::Not => {
                let r = self.get(args[0], RAX);
                let d = self.dst(res);
                self.a.mov(d, r);
                self.a.alu_imm(Alu::Xor, false, d, 1);
                self.put(res, d);
            }
            Op::Truthy => self.truthy(inst),
            Op::StrictEq => self.strict_equal(inst),
            Op::ObjectOr => {
                let r = self.get(args[0], RCX);
                let has = self.f.ty(args[0]);
                let (yes, no) = self.has_type(r, has, Ty::OBJECT);
                yes.into_iter().for_each(|at| self.here(at));
                self.a.mov(RAX, r);
                let done = self.a.jmp();
                no.into_iter().for_each(|at| self.here(at));
                let other = self.get(args[1], RAX);
                self.a.mov(RAX, other);
                self.here(done);
                self.put(res, RAX);
            }

            Op::Load(width, disp) => {
                let base = self.get(args[0], RAX);
                self.load(inst, width, Mem::at(base, disp));
            }
            Op::LoadIndexed(width, scale, disp) => {
                let m = self.indexed(args[0], args[1], scale, disp);
                self.load(inst, width, m);
            }
            Op::ElementOrUndefined => {
                let elements = self.get(args[0], RAX);
                let index = self.get(args[1], RCX);
                // Nothing else of the operands is in the result's register.
                let d = self.dst(res);
                let work = if d == RAX { None } else { Some(d) };
                match self.loc(args[2]) {
                    Loc::Reg(len) => self.a.alu(Alu::Cmp, false, index, len),
                    Loc::Spill(s) => self.a.alu_mem(Alu::Cmp, false, index, spill(s)),
                    Loc::Const(n) => self.a.alu_imm(Alu::Cmp, false, index, n as i32),
                    _ => unreachable!("a length is an int"),
                }
                let work = work.unwrap_or(RAX);
                let outside = self.a.jcc(C::Ae);
                self.a
                    .load(work, Mem::idx(elements, index, 8, at::ELEMENTS_DATA as i32));
                self.a.test(true, work, work);
                let found = self.a.jcc(C::Ne);
                self.here(outside);
                self.a.imm(work, Value::UNDEFINED.0);
                self.here(found);
                self.put(res, work);
            }
            Op::Store(width, disp) => {
                let base = self.get(args[0], RAX);
                self.store(width, Mem::at(base, disp), args[1]);
            }
            Op::StoreIndexed(width, scale, disp) => {
                let m = self.indexed(args[0], args[1], scale, disp);
                self.store(width, m, args[2]);
            }
            Op::StoreImm32(disp, value) => {
                let base = self.get(args[0], RAX);
                self.a.store32_imm(Mem::at(base, disp), value as i32);
            }

            Op::Alloc { size, header } => self.alloc(inst, size, header),
            Op::CallLeaf(leaf) | Op::PureLeaf(leaf) => self.leaf(inst, leaf),
            Op::CharCode => {
                let s = self.get(args[0], RAX);
                let special = str_flag::ROPE | str_flag::SLICE | str_flag::TWO_BYTE;
                self.a
                    .test_mem32_imm(Mem::at(s, at::CELL_KIND as i32), (special as i32) << 16);
                let from = vec![self.a.jcc(C::Ne)];
                let d = self.dst(res);
                let data = opon_vm::string::STRING_DATA as i32;
                let m = match self.constant(args[1]) {
                    Some(n) if n < 1 << 24 => Mem::at(s, data + n as i32),
                    _ => {
                        let index = self.get(args[1], RCX);
                        Mem::idx(s, index, 1, data)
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
                let r = self.get(args[0], RAX);
                self.a.mov(RAX, r);
                let mut no = Vec::new();
                self.need_cell(RAX, self.f.ty(args[0]), &mut no);
                self.a.imm(RCX, pairs as u64);
                self.a.call_mem(rt(if of_map {
                    at::RT_NEXT_IN_MAP
                } else {
                    at::RT_NEXT_IN_SET
                }));
                self.a.test(true, RAX, RAX);
                no.push(self.a.jcc(C::E));
                let back = self.a.pos();
                let saved = self.live_registers();
                let stepper = if of_map { Stepper::Map } else { Stepper::Set };
                self.slow.push(Slow::Call {
                    from: no,
                    args: vec![Arg::Runtime, Arg::Value(args[0]), Arg::Imm(pairs as u64)],
                    address: native::stepper(stepper).0,
                    saved,
                    dst: RAX,
                    back,
                });
                self.put(res, RAX);
            }
            Op::Concat => {
                for (&v, r) in args.iter().zip([RAX, RCX]) {
                    let from = self.get(v, r);
                    self.a.mov(r, from);
                }
                self.a.call_mem(rt(at::RT_CONCAT));
                self.a.test(true, RAX, RAX);
                let from = vec![self.a.jcc(C::E)];
                let back = self.a.pos();
                let saved = self.live_registers();
                self.slow.push(Slow::Call {
                    from,
                    args: vec![Arg::Runtime, Arg::Value(args[0]), Arg::Value(args[1])],
                    address: Address::of3(native::concat),
                    saved,
                    dst: RAX,
                    back,
                });
                self.put(res, RAX);
            }
            Op::CharString => {
                let unit = self.get(args[0], RAX);
                let mut from = Vec::new();
                if self.f.values[args[0] as usize].range.1 > 0xFF {
                    self.a.alu_imm(Alu::Cmp, false, unit, 0x100);
                    from.push(self.a.jcc(C::Ae));
                }
                self.a.load(RCX, rt(at::RT_CHARS));
                self.a.load(RAX, Mem::idx(RCX, unit, 8, 0));
                let back = self.a.pos();
                if !from.is_empty() {
                    let saved = self.live_registers();
                    self.slow.push(Slow::Call {
                        from,
                        args: vec![Arg::Runtime, Arg::Value(args[0])],
                        address: Address::of2(native::char_string),
                        saved,
                        dst: RAX,
                        back,
                    });
                }
                self.put(res, RAX);
            }
            Op::GetShared(key) => {
                self.shared_operands(args[0], (key == 0).then(|| args[1]), key);
                let has = self.f.ty(args[0]);
                let mut no = Vec::new();
                self.need_cell(RAX, has, &mut no);
                self.a.call_mem(rt(if key == 0 {
                    at::RT_GET_KEYED
                } else {
                    at::RT_GET
                }));
                let done = self.a.jmp();
                no.into_iter().for_each(|at| self.here(at));
                self.a.imm(RAX, 0);
                self.here(done);
                self.put(res, RAX);
            }
            Op::PutShared(key) => {
                let r = self.get(args[1], RAX);
                self.a.store(rt(at::RT_NATIVE_VALUE), r);
                self.shared_operands(args[0], args.get(2).copied(), key);
                let has = self.f.ty(args[0]);
                let mut no = Vec::new();
                self.need_cell(RAX, has, &mut no);
                self.a.call_mem(rt(if args.len() > 2 {
                    at::RT_PUT_KEYED
                } else {
                    at::RT_PUT
                }));
                let done = self.a.jmp();
                no.into_iter().for_each(|at| self.here(at));
                self.a.imm(RAX, 0);
                self.here(done);
                self.put(res, RAX);
            }
            Op::CallHelper(address, _) => {
                self.helper(inst, address);
            }
            Op::CallTest(address, _) => {
                self.helper(inst, address);
                // The restored registers do not include the answer's.
                let d = self.dst(res);
                self.a.mov(d, RCX);
                self.put(res, d);
            }
            Op::CallJs(site) => self.call_js(inst, site),
            Op::CheckTail(registers) => {
                self.a.load(RCX, rt(at::RT_FRAME));
                let special = !frame_flag::ENTRY as i32;
                self.a
                    .test_mem32_imm(Mem::at(RCX, at::FRAME_FLAGS as i32), special);
                self.exit_if(C::Ne, inst);
                self.a.lea(RAX, frame_reg(registers as i32));
                self.a.cmp_mem(RAX, rt(at::RT_TOP_LIMIT));
                self.exit_if(C::Ae, inst);
                self.a.cmp_mem32_imm(rt(at::RT_FUEL), 1);
                self.exit_if(C::Be, inst);
                self.a.dec_mem32(rt(at::RT_FUEL));
            }
            Op::TailCallJs(site) => self.tail_call(site),
            Op::TailCallAny => {
                let state = &self.f.states[inst.state.expect("says where") as usize];
                let code = self.graph.contexts[state.context as usize].code;
                // SAFETY: an instruction of the code.
                let pc = unsafe { code.instructions.as_ptr().add(state.pc as usize) };
                self.a.mov(RDI, RT);
                self.a.imm(RSI, pc as u64);
                self.a.imm(RAX, Address::of2(native::tail_call).word());
                self.a.call_reg(RAX);
                self.a.test(true, RAX, RAX);
                let done = self.a.jcc(C::E);
                self.a.test(true, RDX, RDX);
                let tail = self.a.jcc(C::E);
                self.tails.push(tail);
                self.a.load(BASE, rt(at::RT_FRAME));
                self.a.load(BASE, Mem::at(BASE, at::FRAME_BASE as i32));
                self.a.jmp_reg(RAX);
                self.here(done);
                // SAFETY: as above.
                self.a.load(RAX, frame_reg(unsafe { *pc }.a() as i32));
                self.put(res, RAX);
            }
            Op::PushFrames(context) => self.push_frames(context),
            Op::PopFrames(context) => self.pop_frames(context),
            Op::Fuel => {
                let r = self.get(args[0], RAX);
                let d = self.dst(res);
                self.a.mov(d, r);
                self.a.alu_imm(Alu::Sub, false, d, 1);
                let from = self.a.jcc(C::E);
                let back = self.a.pos();
                self.slow.push(Slow::Fuel {
                    from,
                    state: inst.state.unwrap(),
                    dst: d,
                    back,
                });
                self.put(res, d);
            }
            Op::Return => self.ret(inst),
        }
    }

    /// The object in `rax` and the key in `rcx`, for a stub.
    fn shared_operands(&mut self, object: V, key: Option<V>, known: u64) {
        let r = self.get(object, RAX);
        self.a.mov(RAX, r);
        match key {
            Some(key) => {
                let r = self.get(key, RCX);
                self.a.mov(RCX, r);
            }
            None => self.a.imm(RCX, known),
        }
    }

    /// A value under a new name.
    fn same(&mut self, from: V, to: V) {
        if self.f.repr(to) == Repr::F64 {
            let x = self.get_float(from, 0);
            self.put_float(to, x);
        } else {
            let r = self.get(from, RAX);
            self.put(to, r);
        }
    }

    /// `op xmm, value` with the value from wherever it is.
    fn float_operand(&mut self, prefix: u8, op: u8, x: u8, v: V) {
        match self.loc(v) {
            Loc::Xmm(y) => self.a.sse(prefix, op, x, y),
            Loc::Spill(s) => self.a.sse_mem(prefix, op, x, spill(s)),
            Loc::Const(bits) => {
                let at = self.a.sse_pool(prefix, op, x);
                self.in_pool(at, bits);
            }
            loc => unreachable!("v{v} is no double: {loc:?}"),
        }
    }

    fn compare_index(&mut self, index: V, len: V) {
        // Lengths of typed arrays have 64 bits; ints are zero-extended.
        self.compare(self.f.repr(len) == Repr::Raw, index, len);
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
                self.a.lea(d, Mem::idx(TAG, r, 1, 0));
            }
            Repr::Bool => {
                let r = self.get(v, d);
                self.a.lea(d, Mem::at(r, Value::FALSE.0 as i32));
            }
            Repr::F64 => {
                let x = self.get_float(v, 0);
                self.a.ucomisd(x, x);
                let nan = self.a.jcc(C::P);
                self.a.movq_from_xmm(d, x);
                self.a.alu(Alu::Sub, true, d, TAG);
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
        if let Some(bits) = self.constant(v) {
            let word = super::exit::boxed(bits, self.f.repr(v)).0;
            if let Ok(n) = i32::try_from(word as i64) {
                return self.a.store_imm(m, n);
            }
        }
        let r = match (self.f.repr(v), self.loc(v)) {
            (Repr::Word, Loc::Reg(r)) => r,
            _ => {
                self.boxed(v, RAX);
                RAX
            }
        };
        self.a.store(m, r);
    }

    fn number_to_float(&mut self, inst: &Inst) {
        let (v, d) = (inst.args[0], self.dst_float(inst.res));
        let ty = self.f.ty(v);
        let int = |e: &mut Self, r: u8| {
            // Not to wait for what was in the register.
            e.a.xorpd(d, d);
            e.a.cvtsi2sd32(d, r);
        };
        let r = self.get(v, RAX);
        if self.f.repr(v) == Repr::I32 || ty.is(Ty::INT) {
            int(self, r);
        } else {
            let mut done = Vec::new();
            if ty.may(Ty::INT) {
                self.a.alu(Alu::Cmp, true, r, TAG);
                let double = self.a.jcc(C::B);
                int(self, r);
                done.push(self.a.jmp());
                self.here(double);
            }
            if !ty.is(Ty::NUMBER) {
                self.a.test(true, r, TAG);
                self.exit_if(C::E, inst);
            }
            // Adding the tag takes off the double offset, modulo 2^64.
            self.a.lea(RAX, Mem::idx(TAG, r, 1, 0));
            self.a.movq_to_xmm(d, RAX);
            done.into_iter().for_each(|at| self.here(at));
        }
        self.put_float(inst.res, d);
    }

    fn truncate(&mut self, inst: &Inst) {
        let x = self.get_float(inst.args[0], 0);
        self.a.cvttsd2si(true, RAX, x);
        // Out of range gives the smallest integer.
        self.a.imm_keep_flags(RCX, 1 << 63);
        self.a.alu(Alu::Cmp, true, RAX, RCX);
        let from = vec![self.a.jcc(C::E)];
        let back = self.a.pos();
        let saved = self.live_registers();
        self.slow.push(Slow::Call {
            from,
            args: vec![Arg::Value(inst.args[0])],
            address: Address::of1(native::to_int32),
            saved,
            dst: RAX,
            back,
        });
        let d = self.dst(inst.res);
        self.a.mov32(d, RAX);
        self.put(inst.res, d);
    }

    fn check_int(&mut self, inst: &Inst, zero_sign: bool) {
        let v = inst.args[0];
        if self.f.repr(v) == Repr::F64 {
            let x = self.get_float(v, 0);
            self.a.cvttsd2si(false, RAX, x);
            self.a.xorpd(1, 1);
            self.a.cvtsi2sd32(1, RAX);
            self.a.ucomisd(1, x);
            self.exit_if(C::P, inst);
            self.exit_if(C::Ne, inst);
            if zero_sign {
                self.a.test(false, RAX, RAX);
                let nonzero = self.a.jcc(C::Ne);
                self.a.movmskpd(RCX, x);
                self.a.test_imm8(RCX, 1);
                self.exit_if(C::Ne, inst);
                self.here(nonzero);
            }
            let d = self.dst(inst.res);
            self.a.mov32(d, RAX);
            return self.put(inst.res, d);
        }
        let r = self.get(v, RAX);
        self.a.alu(Alu::Cmp, true, r, TAG);
        let d = self.dst(inst.res);
        if zero_sign || !self.f.ty(v).may(Ty::DOUBLE) {
            self.exit_if(C::B, inst);
            self.a.mov32(d, r);
            return self.put(inst.res, d);
        }
        // An index may be held as a double.
        let int = self.a.jcc(C::Ae);
        self.a.test(true, r, TAG);
        self.exit_if(C::E, inst);
        self.a.lea(RCX, Mem::idx(TAG, r, 1, 0));
        self.a.movq_to_xmm(0, RCX);
        self.a.cvttsd2si(false, RCX, 0);
        self.a.xorpd(1, 1);
        self.a.cvtsi2sd32(1, RCX);
        self.a.ucomisd(1, 0);
        self.exit_if(C::P, inst);
        self.exit_if(C::Ne, inst);
        self.a.mov32(d, RCX);
        let done = self.a.jmp();
        self.here(int);
        self.a.mov32(d, r);
        self.here(done);
        self.put(inst.res, d);
    }

    // --- Integers ----------------------------------------------------------------------------------

    fn int(&mut self, op: IntOp, inst: &Inst) {
        let (x, y) = (inst.args[0], inst.args[1]);
        let d = self.dst(inst.res);
        let small = self.small(y);
        match (op, small) {
            (IntOp::Add, Some(n)) if self.loc(x) != Loc::Reg(d) => {
                let x = self.get(x, RAX);
                self.a.lea32(d, Mem::at(x, n));
            }
            (IntOp::Add, None) if self.loc(x) != Loc::Reg(d) => {
                let x = self.get(x, RAX);
                let y = self.get(y, RCX);
                self.a.lea32(d, Mem::idx(x, y, 1, 0));
            }
            (IntOp::Mul, Some(n)) => {
                let x = self.get(x, RAX);
                match n {
                    3 | 5 | 9 => self.a.lea32(d, Mem::idx(x, x, n as u8 - 1, 0)),
                    n if n > 0 && (n as u32).is_power_of_two() => {
                        self.a.mov32(d, x);
                        self.a.shift32(4, d, n.trailing_zeros() as u8);
                    }
                    n => self.a.imul32_imm(d, x, n),
                }
            }
            (IntOp::Shl | IntOp::Sar | IntOp::Shr, Some(n)) => {
                let x = self.get(x, RAX);
                self.a.mov32(d, x);
                self.a.shift32(shift_digit(op), d, n as u8 & 31);
            }
            (IntOp::Shl | IntOp::Sar | IntOp::Shr, None) => {
                let count = self.get(y, RCX);
                self.a.mov(RCX, count);
                let x = self.get(x, RAX);
                self.a.mov32(d, x);
                self.a.shift32_cl(shift_digit(op), d);
                // A shift by zero leaves the upper half as it was, which is zero.
            }
            _ => {
                let x = self.get(x, RAX);
                if x != d {
                    self.a.mov32(d, x);
                }
                self.int_operand(op, d, y);
            }
        }
        self.put(inst.res, d);
    }
    /// `op d, value`
    fn int_operand(&mut self, op: IntOp, d: u8, y: V) {
        let alu = match op {
            IntOp::Add => Alu::Add,
            IntOp::Sub => Alu::Sub,
            IntOp::And => Alu::And,
            IntOp::Or => Alu::Or,
            IntOp::Xor => Alu::Xor,
            _ => {
                match self.small(y) {
                    Some(n) => self.a.imul32_imm(d, d, n),
                    None => {
                        let y = self.get(y, RCX);
                        self.a.imul32(d, y);
                    }
                }
                return;
            }
        };
        match (self.small(y), self.loc(y)) {
            (Some(n), _) => self.a.alu_imm(alu, false, d, n),
            (_, Loc::Spill(s)) => self.a.alu_mem(alu, false, d, spill(s)),
            _ => {
                let y = self.get(y, RCX);
                self.a.alu(alu, false, d, y);
            }
        }
    }

    fn int_checked(&mut self, op: IntOp, inst: &Inst) {
        let (x, y) = (inst.args[0], inst.args[1]);
        let d = self.dst(inst.res);
        let from = self.get(x, RAX);
        self.a.mov32(d, from);
        self.int_operand(op, d, y);
        self.exit_if(C::O, inst);
        let range = |v: V| self.f.values[v as usize].range;
        let (rx, ry) = (range(x), range(y));
        if op == IntOp::Mul
            && (rx.0 < 0 && ry.0 <= 0 && ry.1 >= 0 || ry.0 < 0 && rx.0 <= 0 && rx.1 >= 0)
        {
            // A zero is -0 when one factor is negative.
            self.a.test(false, d, d);
            let nonzero = self.a.jcc(C::Ne);
            self.load_int(RCX, x);
            match (self.small(y), self.loc(y)) {
                (Some(n), _) => self.a.alu_imm(Alu::Or, false, RCX, n),
                (_, Loc::Spill(s)) => self.a.alu_mem(Alu::Or, false, RCX, spill(s)),
                (_, Loc::Reg(y)) => self.a.alu(Alu::Or, false, RCX, y),
                _ => unreachable!("an int is in a register or slot"),
            }
            self.exit_if(C::L, inst);
            self.here(nonzero);
        }
        self.put(inst.res, d);
    }
    fn load_int(&mut self, r: u8, v: V) {
        let from = self.get(v, r);
        self.a.mov32(r, from);
    }

    /// Whether `rdx` holds something that is needed after the instruction.
    fn keep_rdx(&self, inst: &Inst) -> bool {
        self.loc(inst.res) != Loc::Reg(RDX)
            && (self.al.live_across(self.index).contains(&Loc::Reg(RDX)) || inst.state.is_some())
    }

    fn int_mod(&mut self, inst: &Inst) {
        self.load_int(RCX, inst.args[1]);
        self.load_int(RAX, inst.args[0]);
        let keep = self.keep_rdx(inst);
        if keep {
            self.a.push(RDX);
        }
        self.a.imm(RDX, 0);
        self.a.div32(RCX);
        self.a.mov32(RAX, RDX);
        if keep {
            self.a.pop(RDX);
        }
        self.put(inst.res, RAX);
    }

    fn int_div(&mut self, inst: &Inst) {
        self.load_int(RCX, inst.args[1]);
        self.load_int(RAX, inst.args[0]);
        // By 0, and by -1, which can overflow.
        self.a.lea32(RCX, Mem::at(RCX, 1));
        self.a.alu_imm(Alu::Cmp, false, RCX, 1);
        self.exit_if(C::Be, inst);
        self.a.lea32(RCX, Mem::at(RCX, -1));
        self.a.test(false, RAX, RAX);
        let nonzero = self.a.jcc(C::Ne);
        self.a.test(false, RCX, RCX);
        self.exit_if(C::L, inst);
        self.here(nonzero);
        self.a.push(RDX);
        self.a.cdq();
        self.a.idiv32(RCX);
        self.a.test(false, RDX, RDX);
        // Restored whether or not this leaves; the flags stay.
        self.a.pop(RDX);
        self.exit_if(C::Ne, inst);
        let d = self.dst(inst.res);
        self.a.mov32(d, RAX);
        self.put(inst.res, d);
    }

    // --- Tests with rare cases elsewhere -------------------------------------------------------------

    fn truthy(&mut self, inst: &Inst) {
        let v = inst.args[0];
        let has = self.f.ty(v);
        let r = self.get(v, RCX);
        self.a.mov(RAX, r);
        let special = Ty::NULLISH.or(Ty::BOOL).or(Ty::INTERNAL);
        if has.is(special) {
            // The lowest bit of these tells.
            self.a.alu_imm(Alu::And, false, RAX, 1);
            return self.put(inst.res, RAX);
        }
        let mut low = Vec::new();
        if has.may(special) {
            self.a.alu_imm(Alu::Cmp, true, r, 16);
            low.push(self.a.jcc(C::B));
        }
        // What the stub has to look at.
        let mut from = Vec::new();
        if has.may(Ty::NUMBER) {
            self.a.test(true, r, NOT_CELL);
            from.push(self.a.jcc(C::Ne));
        }
        let kind = Mem::at(r, at::CELL_KIND as i32);
        if has.may(Ty::OBJECT) {
            if has.may(Ty::STRING.or(Ty::OTHER_CELL)) {
                self.a.cmp_mem8_imm(kind, Kind::Object as u8);
                from.push(self.a.jcc(C::B));
            }
            self.a.test_mem32_imm(kind, (flag::IS_HTMLDDA as i32) << 16);
            from.push(self.a.jcc(C::Ne));
            self.a.imm(RAX, 1);
        } else if has.may(Ty::STRING) {
            if has.may(Ty::OTHER_CELL) {
                self.a.cmp_mem8_imm(kind, Kind::String as u8);
                from.push(self.a.jcc(C::Ne));
            }
            self.a.cmp_mem32_imm(Mem::at(r, STRING_LEN), 0);
            self.a.setcc(C::Ne, RAX);
        } else {
            from.push(self.a.jmp());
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
                dst: RAX,
                back,
            });
        }
        self.put(inst.res, RAX);
    }

    /// `===` with a string that is known and interned: another interned one is
    /// not equal, and mostly nor is one of another length.
    fn equals_name(&mut self, inst: &Inst, v: V, name: u64) {
        let has = self.f.ty(v);
        let r = self.get(v, RAX);
        self.a.imm(RCX, name);
        self.a.alu(Alu::Cmp, true, r, RCX);
        let yes = self.a.jcc(C::E);
        let mut no = Vec::new();
        let kind = Mem::at(r, at::CELL_KIND as i32);
        if !has.is(Ty::STRING) {
            self.need_cell(r, has, &mut no);
            self.a.cmp_mem8_imm(kind, Kind::String as u8);
            no.push(self.a.jcc(C::Ne));
        }
        self.a
            .test_mem32_imm(kind, (str_flag::INTERNED as i32) << 16);
        no.push(self.a.jcc(C::Ne));
        // SAFETY: a string, which the code keeps alive.
        let len = unsafe { JsString::from_cell(name) }.len();
        self.a.cmp_mem32_imm(Mem::at(r, STRING_LEN), len as i32);
        let from = vec![self.a.jcc(C::E)];
        no.into_iter().for_each(|at| self.here(at));
        self.a.imm(RAX, 0);
        let done = self.a.jmp();
        self.here(yes);
        self.a.imm(RAX, 1);
        self.here(done);
        let back = self.a.pos();
        self.slow.push(Slow::Stub {
            from,
            args: [Some(inst.args[0]), Some(inst.args[1])],
            stub: at::RT_EQUAL,
            dst: RAX,
            back,
        });
        self.put(inst.res, RAX);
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
        let rx = self.get(x, RAX);
        let ry = self.get(y, RCX);
        self.a.alu(Alu::Cmp, true, rx, ry);
        let differ = self.a.jcc(C::Ne);
        // The same word is the same value, unless it is NaN.
        let mut from = Vec::new();
        if self.f.ty(x).may(Ty::DOUBLE) {
            self.a.alu(Alu::Cmp, true, rx, TAG);
            let int = self.a.jcc(C::Ae);
            self.a.test(true, rx, TAG);
            from.push(self.a.jcc(C::Ne));
            self.here(int);
        }
        self.a.imm(RAX, 1);
        let done = self.a.jmp();
        self.here(differ);
        // Different words can be equal numbers, strings or BigInts.
        self.a.lea(RAX, Mem::at(rx, 0));
        self.a.alu(Alu::And, true, RAX, ry);
        self.a.alu(Alu::Cmp, true, RAX, TAG);
        from.push(self.a.jcc(C::B));
        self.a.imm(RAX, 0);
        self.here(done);
        let back = self.a.pos();
        self.slow.push(Slow::Stub {
            from,
            args: [Some(x), Some(y)],
            stub: at::RT_EQUAL,
            dst: RAX,
            back,
        });
        self.put(inst.res, RAX);
    }

    // --- Memory ------------------------------------------------------------------------------------------

    fn indexed(&mut self, base: V, index: V, scale: u8, disp: i32) -> Mem {
        let base = self.get(base, RAX);
        match self.constant(index) {
            Some(n) if (n as i64) < 1 << 24 => Mem::at(base, disp + n as i32 * scale as i32),
            _ => {
                let index = self.get(index, RCX);
                Mem::idx(base, index, scale, disp)
            }
        }
    }
    /// Reverses the bytes of a number of this width in `rax`.
    fn swap(&mut self, width: Width) {
        self.a.bswap(matches!(width, Width::F64 | Width::B8), RAX);
        // Those that were the last two are the first two now.
        match width {
            Width::U16 => self.a.shift32(5, RAX, 16),
            Width::I16 => self.a.shift32(7, RAX, 16),
            _ => {}
        }
    }
    fn load(&mut self, inst: &Inst, width: Width, m: Mem) {
        if matches!(width, Width::F64 | Width::F32) {
            let d = self.dst_float(inst.res);
            if width == Width::F64 {
                self.a.loadsd(d, m);
            } else {
                self.a.xorpd(d, d);
                self.a.sse_mem(0xF3, 0x5A, d, m);
            }
            return self.put_float(inst.res, d);
        }
        let d = self.dst(inst.res);
        match width {
            Width::B8 => self.a.load(d, m),
            Width::B4 => self.a.load32(d, m),
            Width::U8 => self.a.load8(d, m),
            Width::I8 => self.a.load_small(0xBE, d, m),
            Width::U16 => self.a.load_small(0xB7, d, m),
            _ => self.a.load_small(0xBF, d, m),
        }
        self.put(inst.res, d);
    }
    /// `m` may use both scratch registers.
    fn store(&mut self, width: Width, m: Mem, v: V) {
        if matches!(width, Width::F64 | Width::F32) {
            let x = self.get_float(v, 0);
            if width == Width::F64 {
                self.a.storesd(m, x);
            } else {
                self.a.sse(0xF2, 0x5A, 1, x);
                self.a.sse_mem(0xF3, 0x11, 1, m);
            }
            return;
        }
        if width == Width::B8
            && let Some(n) = self
                .constant(v)
                .and_then(|bits| i32::try_from(bits as i64).ok())
        {
            return self.a.store_imm(m, n);
        }
        let scratch = if m.base == RAX || m.index.is_some_and(|i| i.0 == RAX) {
            RCX
        } else {
            RAX
        };
        let busy = scratch == RCX && m.index.is_some_and(|i| i.0 == RCX);
        let r = if busy && !matches!(self.loc(v), Loc::Reg(_)) {
            // Base, index and value are all in memory.
            self.a.lea(RAX, m);
            let r = self.get(v, RCX);
            return self.store_narrow(width, Mem::at(RAX, 0), r);
        } else {
            self.get(v, scratch)
        };
        self.store_narrow(width, m, r);
    }
    fn store_narrow(&mut self, width: Width, m: Mem, r: u8) {
        match width {
            Width::B8 => self.a.store(m, r),
            Width::B4 => self.a.store32(m, r),
            Width::U8 | Width::I8 => self.a.store8(m, r),
            _ => self.a.store16(m, r),
        }
    }

    fn alloc(&mut self, inst: &Inst, size: u32, header: u64) {
        let mut from = Vec::new();
        if let Some(list) = (self.free_list)(size as usize) {
            self.a.imm(RCX, list as u64);
            self.a.load(RAX, Mem::at(RCX, 0));
            self.a.test(true, RAX, RAX);
            from.push(self.a.jcc(C::E));
            self.a.loadsd(0, Mem::at(RAX, 8));
            self.a.storesd(Mem::at(RCX, 0), 0);
            self.a.imm(RCX, header);
            self.a.store(Mem::at(RAX, 0), RCX);
        } else {
            from.push(self.a.jmp());
        }
        let back = self.a.pos();
        let saved = self.live_registers();
        self.slow.push(Slow::Call {
            from,
            args: vec![Arg::Runtime, Arg::Imm(size as u64), Arg::Imm(header)],
            address: Address::of3(native::alloc),
            saved,
            dst: RAX,
            back,
        });
        self.put(inst.res, RAX);
    }

    // --- Calls ------------------------------------------------------------------------------------------------

    /// Registers that a call made now has to leave as they are.
    fn live_registers(&self) -> Vec<Loc> {
        let mut live = self.al.live_across(self.index);
        live.retain(|l| !matches!(l, Loc::Reg(r) if PRESERVED.contains(r)));
        live
    }
    fn saved_slot(&self, i: usize) -> u32 {
        self.al.slots + i as u32
    }
    fn save(&mut self, regs: &[Loc]) {
        for (i, &r) in regs.iter().enumerate() {
            self.move_one(r, Loc::Spill(self.saved_slot(i)));
        }
    }
    fn restore(&mut self, regs: &[Loc]) {
        for (i, &r) in regs.iter().enumerate() {
            self.move_one(Loc::Spill(self.saved_slot(i)), r);
        }
    }

    /// Calls a function with values. The result is in `rax` or `xmm0`.
    fn call(&mut self, address: Address, args: &[Arg]) {
        const GENERAL_ARGS: [u8; 6] = [RDI, RSI, RDX, RCX, R8, R9];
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
                Arg::Value(v) => moves.push((self.loc(v), Loc::Reg(GENERAL_ARGS[general]))),
                Arg::Imm(bits) => fixed.push((GENERAL_ARGS[general], bits)),
                Arg::Runtime => moves.push((Loc::Reg(RT), Loc::Reg(GENERAL_ARGS[general]))),
            }
            general += 1;
        }
        // `rcx` takes an argument, and nothing goes to memory here.
        self.moves(moves, RAX);
        fixed.into_iter().for_each(|(r, bits)| self.a.imm(r, bits));
        self.a.imm(RAX, address.word());
        self.a.call_reg(RAX);
    }

    fn leaf(&mut self, inst: &Inst, leaf: Leaf) {
        let saved = self.live_registers();
        self.save(&saved);
        let mut args = Vec::new();
        if !leaf.pure {
            args.push(Arg::Runtime);
        }
        args.extend(inst.args.iter().map(|&a| Arg::Value(a)));
        self.call(leaf.address, &args);
        self.restore(&saved);
        if inst.res == NO_VALUE {
        } else if self.f.repr(inst.res) == Repr::F64 {
            self.put_float(inst.res, 0);
        } else {
            self.put(inst.res, RAX);
        }
    }

    /// Calls a helper of `opon_vm::native` for an instruction. Its second
    /// answer is in `rcx` afterwards.
    fn helper(&mut self, inst: &Inst, address: Address) {
        let state = &self.f.states[inst.state.expect("says where") as usize];
        let code = self.graph.contexts[state.context as usize].code;
        // SAFETY: an instruction of the code.
        let pc = unsafe { code.instructions.as_ptr().add(state.pc as usize) } as u64;
        let saved = self.live_registers();
        self.save(&saved);
        self.a.mov(RDI, RT);
        self.a.imm(RSI, pc);
        self.a.imm(RAX, address.word());
        self.a.call_reg(RAX);
        self.a.test(true, RAX, RAX);
        let tail = self.a.jcc(C::Ne);
        self.tails.push(tail);
        self.a.mov(RCX, RDX);
        self.restore(&saved);
    }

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
        let mut returns = Vec::new();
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
        if site.callee.is_some() || is_any {
            let window = site.window + 2;
            if let Some(callee) = site.callee {
                self.a.imm(RDX, callee.to_value().0);
                self.a
                    .lea(RDI, frame_reg(window + callee.register_count as i32));
            } else {
                self.a.load(RAX, frame_reg(site.window));
                self.need_cell(RAX, Ty::ALL, &mut bail);
                self.a
                    .cmp_mem8_imm(Mem::at(RAX, at::CELL_KIND as i32), Kind::Function as u8);
                bail.push(self.a.jcc(C::Ne));
                self.a.load(RDX, Mem::at(RAX, at::FUNCTION_CODE as i32));
                self.a
                    .cmp_mem32_imm(Mem::at(RDX, at::CODE_PLAIN as i32), site.argc as i32);
                bail.push(self.a.jcc(C::A));
                self.a.imm(RCX, code.realm.to_value().0);
                self.a.cmp_mem(RCX, Mem::at(RDX, at::CODE_REALM as i32));
                bail.push(self.a.jcc(C::Ne));
                self.a.load32(RDI, Mem::at(RDX, at::CODE_REGISTERS as i32));
                self.a.lea(RDI, Mem::idx(BASE, RDI, 8, window * 8));
            }
            self.a.cmp_mem(RDI, rt(at::RT_TOP_LIMIT));
            bail.push(self.a.jcc(C::Ae));
            self.a.load(RCX, rt(at::RT_FRAME));
            self.a.lea(R8, Mem::at(RCX, at::FRAME_SIZE as i32));
            self.a.cmp_mem(R8, rt(at::RT_FRAME_LIMIT));
            bail.push(self.a.jcc(C::Ae));
            self.a.dec_mem32(rt(at::RT_FUEL));
            bail.push(self.a.jcc(C::E));
            for missing in site.argc..site.callee.map_or(0, |c| c.param_count as usize) {
                self.a.store_imm(
                    frame_reg(window + missing as i32),
                    Value::UNDEFINED.0 as i32,
                );
            }
            self.a.imm(RSI, next);
            self.a.store(Mem::at(RCX, at::FRAME_PC as i32), RSI);
            returns.push(self.a.lea_code(RSI));
            self.a.store(Mem::at(RCX, at::FRAME_NATIVE_PC as i32), RSI);
            self.a.lea(BASE, frame_reg(window));
            self.a.store(Mem::at(R8, at::FRAME_CODE as i32), RDX);
            self.a.store(Mem::at(R8, at::FRAME_BASE as i32), BASE);
            let is_async = |c: Internal<Code>| c.flags.is_async && !c.flags.is_generator;
            let is_async = site.callee.is_some_and(is_async);
            let flags = if is_async { frame_flag::ASYNC } else { 0 };
            self.a
                .store32_imm(Mem::at(R8, at::FRAME_RESULT as i32), result);
            self.a
                .store32_imm(Mem::at(R8, at::FRAME_FLAGS as i32), flags as i32);
            self.a.store(rt(at::RT_FRAME), R8);
            self.a.store(rt(at::RT_TOP), RDI);
            self.a.alu_imm(Alu::Sub, true, RSP, 8);
            self.a.call_mem(Mem::at(RDX, at::CODE_ENTRY as i32));
        } else {
            self.a.mov(RDI, RT);
            self.a.imm(RSI, pc);
            returns.push(self.a.lea_code(RDX));
            self.a.imm(RCX, window);
            self.a.imm(RAX, helper.word());
            self.a.call_reg(RAX);
            self.a.test(true, RAX, RAX);
            bail.push(self.a.jcc(C::E));
            self.a.test(true, RDX, RDX);
            let tail = self.a.jcc(C::E);
            self.tails.push(tail);
            self.a.load(BASE, rt(at::RT_FRAME));
            self.a.load(BASE, Mem::at(BASE, at::FRAME_BASE as i32));
            self.a.alu_imm(Alu::Sub, true, RSP, 8);
            self.a.call_reg(RAX);
        }
        // Back from the callee: the result is in `rax`, and `rcx` is the frame
        // that made the call, now the newest.
        let returned = self.a.pos();
        returns
            .into_iter()
            .for_each(|at| self.a.patch(at, returned));
        self.a.alu_imm(Alu::Add, true, RSP, 8);
        let back = self.a.pos();
        self.slow.push(match site.callee {
            _ if site.callee.is_some() || is_any => Slow::CallJs {
                from: bail,
                helper,
                pc,
                window,
                returned,
                place,
                back,
            },
            None if site.iterates => Slow::Iterated { from: bail, back },
            _ => Slow::Done {
                from: bail,
                place,
                back,
            },
        });
        let context = &self.graph.contexts[site.context as usize];
        self.a.load(BASE, Mem::at(RCX, at::FRAME_BASE as i32));
        if context.base != 0 {
            self.a.alu_imm(Alu::Sub, true, BASE, context.base * 8);
        } else {
            self.raise_top();
        }
        if site.callee.is_none() {
            self.a.imm(RDX, context.code.realm.to_value().0);
            self.a.store(rt(at::RT_REALM), RDX);
        }
        self.put(inst.res, RAX);
    }

    /// The window is in place, and there is room.
    fn tail_call(&mut self, site: u32) {
        let site = self.graph.sites[site as usize];
        let callee = site.callee.expect("others are left to the runtime");
        for missing in site.argc..callee.param_count as usize {
            self.a
                .store_imm(frame_reg(missing as i32), Value::UNDEFINED.0 as i32);
        }
        self.a.imm(RDX, callee.to_value().0);
        self.a.load(RCX, rt(at::RT_FRAME));
        self.a.store(Mem::at(RCX, at::FRAME_CODE as i32), RDX);
        self.a.lea(RDI, frame_reg(callee.register_count as i32));
        self.a.store(rt(at::RT_TOP), RDI);
        self.a.jmp_mem(Mem::at(RDX, at::CODE_ENTRY as i32));
    }

    /// Pushes frames for the inlined activations down to `context`, as the
    /// calls would have. Registers are in memory.
    fn push_frames(&mut self, context: u32) {
        let mut chain = self.chain(context);
        self.a.load(RCX, rt(at::RT_FRAME));
        // Tail calls come first: only the outermost frame is taken over so.
        let own = chain
            .iter()
            .take_while(|&&c| self.graph.contexts[c as usize].replaces)
            .count();
        if own > 0 {
            let code = self.graph.contexts[chain[own - 1] as usize].code;
            // The function's own code is running: keep it in sight.
            self.a.imm(RAX, self.graph.contexts[0].code.to_value().0);
            self.a.store(spill(SPILL_SLOTS as u32 - 1), RAX);
            self.a.imm(RAX, code.to_value().0);
            self.a.store(Mem::at(RCX, at::FRAME_CODE as i32), RAX);
            chain.drain(..own);
        }
        for (i, &c) in chain.iter().enumerate() {
            let c = &self.graph.contexts[c as usize];
            let parent = &self.graph.contexts[c.parent.expect("inlined") as usize];
            let (above, own) = (
                i as i32 * at::FRAME_SIZE as i32,
                (i as i32 + 1) * at::FRAME_SIZE as i32,
            );
            let field = |frame: i32, offset: usize| Mem::at(RCX, frame + offset as i32);
            let next = super::bytecode::next_pc(&parent.code, c.call_pc as usize);
            // SAFETY: something follows every call.
            let pc = unsafe { parent.code.instructions.as_ptr().add(next) } as u64;
            self.a.imm(RAX, pc);
            self.a.store(field(above, at::FRAME_PC), RAX);
            self.a.imm(
                RAX,
                native::continuation(parent.code, c.call_pc as usize) as u64,
            );
            self.a.store(field(above, at::FRAME_NATIVE_PC), RAX);
            self.a.imm(RAX, c.code.to_value().0);
            self.a.store(field(own, at::FRAME_CODE), RAX);
            self.a.lea(RAX, frame_reg(c.base));
            self.a.store(field(own, at::FRAME_BASE), RAX);
            self.a.store32_imm(field(own, at::FRAME_RESULT), c.result);
            self.a
                .store32_imm(field(own, at::FRAME_FLAGS), c.flags as i32);
            if c.code.flags.needs_arguments {
                // They have been made into an array already.
                self.a.lea(RAX, frame_reg(c.base));
                self.a.store(field(own, at::FRAME_ARGS), RAX);
                self.a.store32_imm(field(own, at::FRAME_ARGC), 0);
            }
            if c.flags & (frame_flag::CONSTRUCT | frame_flag::RESUMED) != 0 {
                self.a.imm(RAX, c.new_target.0);
                self.a.store(field(own, at::FRAME_NEW_TARGET), RAX);
            }
            if c.flags & frame_flag::RESUMED != 0 {
                // That of the generator that the instruction steps.
                let step = parent.code.instructions[c.call_pc as usize];
                self.a.load(
                    RAX,
                    frame_reg(parent.base + (step.b() + native::stepped_by(c.flags)) as i32),
                );
                let offset = at::GENERATOR_COROUTINE as i32;
                self.a.load(RAX, Mem::at(RAX, offset));
                self.a.store(field(own, at::FRAME_COROUTINE), RAX);
            }
        }
        self.a.alu_imm(
            Alu::Add,
            true,
            RCX,
            chain.len() as i32 * at::FRAME_SIZE as i32,
        );
        self.a.store(rt(at::RT_FRAME), RCX);
        let last = &self.graph.contexts[context as usize];
        self.a
            .lea(RAX, frame_reg(last.base + last.code.register_count as i32));
        self.a.store(rt(at::RT_TOP), RAX);
    }
    fn pop_frames(&mut self, context: u32) {
        let chain = self.chain(context);
        let own = chain
            .iter()
            .filter(|&&c| self.graph.contexts[c as usize].replaces)
            .count();
        self.a.load(RCX, rt(at::RT_FRAME));
        self.a.alu_imm(
            Alu::Sub,
            true,
            RCX,
            (chain.len() - own) as i32 * at::FRAME_SIZE as i32,
        );
        self.a.store(rt(at::RT_FRAME), RCX);
        if own > 0 {
            self.a.imm(RAX, self.graph.contexts[0].code.to_value().0);
            self.a.store(Mem::at(RCX, at::FRAME_CODE as i32), RAX);
        }
        self.raise_top();
    }
    /// Keeps the registers of inlined calls in the collector's sight, whose
    /// frames are not there most of the time. Clobbers `rcx`.
    fn raise_top(&mut self) {
        self.a.lea(RCX, frame_reg(self.graph.extent()));
        self.a.store(rt(at::RT_TOP), RCX);
    }
    /// The inlined activations around and with `context`, outermost first.
    fn chain(&self, context: u32) -> Vec<u32> {
        super::exit::chain(&self.graph.contexts, context)
    }

    fn ret(&mut self, inst: &Inst) {
        let v = inst.args[0];
        self.a.load(RCX, rt(at::RT_FRAME));
        self.a
            .cmp_mem32_imm(Mem::at(RCX, at::FRAME_FLAGS as i32), 0);
        let special = self.a.jcc(C::Ne);
        let r = self.get(v, RAX);
        self.a.mov(RAX, r);
        let pop = self.a.pos();
        self.a.alu_imm(Alu::Sub, true, RCX, at::FRAME_SIZE as i32);
        self.a.store(rt(at::RT_FRAME), RCX);
        self.a.load(RDX, Mem::at(RCX, at::FRAME_NATIVE_PC as i32));
        self.a.cmp_mem(RDX, Mem::at(RSP, 0));
        let unlinked = self.a.jcc(C::Ne);
        self.a.ret();
        self.here(unlinked);
        self.a.imm(RSI, self.shared.ret as u64);
        self.a.jmp_reg(RSI);
        self.here(special);
        // Frames that callbacks and constructors run in.
        let flags = Mem::at(RCX, at::FRAME_FLAGS as i32);
        let constructs = frame_flag::CONSTRUCT | frame_flag::DERIVED;
        self.a
            .test_mem32_imm(flags, !(frame_flag::ENTRY | constructs) as i32);
        let state = &self.f.states[inst.state.expect("says where") as usize];
        let code = self.graph.contexts[state.context as usize].code;
        let i = code.instructions[state.pc as usize];
        if state.context == 0 && matches!(i.op(), Bc::Ret | Bc::RetUndefined) {
            // Async functions and generators: the runtime returns from those,
            // with the value where the instruction has it.
            let usual = self.a.jcc(C::E);
            if i.op() == Bc::Ret {
                self.store_boxed(frame_reg(i.a() as i32), v);
            }
            // SAFETY: an instruction of the code.
            let pc = unsafe { code.instructions.as_ptr().add(state.pc as usize) } as u64;
            self.a.mov(RDI, RT);
            self.a.imm(RSI, pc);
            self.a.imm(RAX, Address::of2(native::return_special).word());
            self.a.call_reg(RAX);
            let tail = self.a.jmp();
            self.tails.push(tail);
            self.here(usual);
        } else {
            self.exit_if(C::Ne, inst);
        }
        self.a.test_mem32_imm(flags, frame_flag::CONSTRUCT as i32);
        let called = self.a.jcc(C::E);
        // A constructor's result counts only when it is an object. For a
        // derived one the builder has seen to that.
        let has = self.f.ty(v);
        let r = self.get(v, RDX);
        self.a.mov(RDX, r);
        let (yes, no) = self.has_type(RDX, has, Ty::OBJECT);
        yes.into_iter().for_each(|at| self.here(at));
        self.a.mov(RAX, RDX);
        let object = self.a.jmp();
        no.into_iter().for_each(|at| self.here(at));
        self.a.load(RAX, frame_reg(-1));
        let this = self.a.jmp();
        self.here(called);
        let r = self.get(v, RAX);
        self.a.mov(RAX, r);
        self.here(object);
        self.here(this);
        self.a.test_mem32_imm(flags, frame_flag::ENTRY as i32);
        let nested = self.a.jcc(C::E);
        self.a.patch(nested, pop);
        self.a.imm(RSI, self.shared.entry_ret as u64);
        self.a.jmp_reg(RSI);
    }

    fn slow_case(&mut self, slow: Slow) {
        match slow {
            Slow::Nan { from, dst, back } => {
                self.here(from);
                self.a.imm(dst, Value::NAN.0);
                let at = self.a.jmp();
                self.a.patch(at, back);
            }
            Slow::Call {
                from,
                args,
                address,
                saved,
                dst,
                back,
            } => {
                from.into_iter().for_each(|at| self.here(at));
                self.save(&saved);
                self.call(address, &args);
                self.a.mov(dst, RAX);
                self.restore(&saved);
                let at = self.a.jmp();
                self.a.patch(at, back);
            }
            Slow::LowestBit { from, back } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.alu_imm(Alu::And, false, RAX, 1);
                let at = self.a.jmp();
                self.a.patch(at, back);
            }
            Slow::Stub {
                from,
                args,
                stub,
                dst,
                back,
            } => {
                from.into_iter().for_each(|at| self.here(at));
                for (v, r) in args.into_iter().zip([RAX, RCX]) {
                    if let Some(v) = v {
                        let from = self.get(v, r);
                        self.a.mov(r, from);
                    }
                }
                self.a.call_mem(rt(stub));
                self.a.mov(dst, RAX);
                let at = self.a.jmp();
                self.a.patch(at, back);
            }
            Slow::Fuel {
                from,
                state,
                dst,
                back,
            } => {
                self.here(from);
                let n = self.exit_number(state);
                self.a.push_imm(n as i32);
                self.save_all(8);
                self.a.imm(RAX, Address::of4(super::exit::refuel).word());
                self.a.call_reg(RAX);
                self.a.test(true, RAX, RAX);
                let tail = self.a.jcc(C::Ne);
                self.tails.push(tail);
                for r in (0..16u8).filter(|&r| r != RSP) {
                    self.a.load(r, Mem::at(RSP, r as i32 * 8));
                }
                for x in 0..16u8 {
                    self.a.loadsd(x, Mem::at(RSP, 128 + x as i32 * 8));
                }
                // The exit's number goes, too.
                self.a.alu_imm(Alu::Add, true, RSP, SAVE_BYTES + 16);
                self.a.imm(dst, super::build::FUEL as u64);
                let at = self.a.jmp();
                self.a.patch(at, back);
            }
            Slow::CallJs {
                from,
                helper,
                pc,
                window,
                returned,
                place,
                back,
            } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.mov(RDI, RT);
                self.a.imm(RSI, pc);
                let at = self.a.lea_code(RDX);
                self.a.patch(at, returned);
                self.a.imm(RCX, window);
                self.a.imm(RAX, helper.word());
                self.a.call_reg(RAX);
                self.a.test(true, RAX, RAX);
                let done = self.a.jcc(C::E);
                self.a.test(true, RDX, RDX);
                let tail = self.a.jcc(C::E);
                self.tails.push(tail);
                self.a.load(BASE, rt(at::RT_FRAME));
                self.a.load(BASE, Mem::at(BASE, at::FRAME_BASE as i32));
                self.a.alu_imm(Alu::Sub, true, RSP, 8);
                let at = self.a.lea_code(RDX);
                self.a.patch(at, returned);
                self.a.push(RDX);
                self.a.jmp_reg(RAX);
                self.slow.push(Slow::Done {
                    from: vec![done],
                    place,
                    back,
                });
            }
            Slow::Iterated { from, back } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.load(RAX, rt(at::RT_NATIVE_VALUE));
                self.a.load(RCX, rt(at::RT_FRAME));
                let at = self.a.jmp();
                self.a.patch(at, back);
            }
            Slow::Done { from, place, back } => {
                from.into_iter().for_each(|at| self.here(at));
                self.a.load(RAX, frame_reg(place));
                self.a.load(RCX, rt(at::RT_FRAME));
                let at = self.a.jmp();
                self.a.patch(at, back);
            }
        }
    }

    /// Calls the verifier for a state, changing nothing.
    fn verify(&mut self, s: S) {
        let n = self.exit_number(s);
        self.a.push_imm(n as i32);
        self.save_all(8);
        self.a.imm(RAX, Address::of4(super::exit::verify).word());
        self.a.call_reg(RAX);
        for r in (0..16u8).filter(|&r| r != RSP) {
            self.a.load(r, Mem::at(RSP, r as i32 * 8));
        }
        for x in 0..16u8 {
            self.a.loadsd(x, Mem::at(RSP, 128 + x as i32 * 8));
        }
        self.a.alu_imm(Alu::Add, true, RSP, SAVE_BYTES + 16);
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
        Cc::Eq => C::E,
        Cc::Ne => C::Ne,
        Cc::Lt => C::L,
        Cc::Le => C::Le,
        Cc::Gt => C::G,
        Cc::Ge => C::Ge,
        Cc::Ult => C::B,
        Cc::Uge => C::Ae,
    }
}

fn shift_digit(op: IntOp) -> u8 {
    match op {
        IntOp::Shl => 4,
        IntOp::Shr => 5,
        _ => 7,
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
