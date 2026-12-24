//! What the optimizer needs to know about bytecode before it reads it: which
//! registers instructions use and set, basic blocks, loops and liveness.

use opon_bytecode::isa::{Instr, Op};
use opon_bytecode::unit::ThisPlace;
use opon_vm::code::Code;
use opon_vm::object::Internal;

/// Registers by number; the two below the window are -1 (`this`) and -2 (the
/// callee).
pub type Reg = i32;
pub const THIS: Reg = -1;
pub const CALLEE: Reg = -2;

/// How an instruction touches a register.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Use,
    Def,
    /// Written on some paths only.
    MayDef,
}

/// Reports the registers of the instruction at `pc`, uses before definitions.
/// Returns false for instructions that may touch any register.
pub fn operands(code: &Code, pc: usize, f: &mut dyn FnMut(Reg, Access)) -> bool {
    use Access::{Def, MayDef, Use};
    let i = code.instructions[pc];
    let (a, b, c) = (i.a() as Reg, i.b() as Reg, i.c() as Reg);
    let mut span = |from: Reg, count: usize, access: Access| {
        (from..from + count as Reg).for_each(|r| f(r, access));
    };
    match i.op() {
        Op::Mov | Op::Neg | Op::BitNot | Op::Inc | Op::Dec | Op::ToNumber | Op::ToNumeric => {
            span(b, 1, Use);
            span(a, 1, Def);
        }
        Op::AddI
        | Op::SubI
        | Op::MulI
        | Op::BitAndI
        | Op::BitOrI
        | Op::ShlI
        | Op::ShrI
        | Op::UShrI
        | Op::Not
        | Op::Typeof
        | Op::ToString
        | Op::ToObject
        | Op::LoadSuperConstructor
        | Op::NewScope
        | Op::CopyScope
        | Op::GetScoped
        | Op::GetScopedCheck
        | Op::ScopeUp
        | Op::GetImport
        | Op::GetDynamic
        | Op::GetDynamicOrUndefined
        | Op::ResolveDynamic
        | Op::GetResolved
        | Op::DeleteDynamic
        | Op::GetProp
        | Op::NewClosure => {
            span(b, 1, Use);
            span(a, 1, Def);
        }
        Op::LoadInt
        | Op::LoadConst
        | Op::GetGlobal
        | Op::GetGlobalOrUndefined
        | Op::NewObject
        | Op::CopyArray
        | Op::Catch
        | Op::LoadNewTarget
        | Op::LoadRest
        | Op::IterDone => {
            span(a, 1, Def);
        }
        Op::LoadSpecial => span(a, i.x() as usize + 1, Def),
        Op::LoadThis => {
            span(THIS, 1, Use);
            span(a, 1, Def);
        }
        Op::CoerceThis => {
            span(THIS, 1, Use);
            span(THIS, 1, Def);
        }
        Op::LoadCallee | Op::LoadScope | Op::LoadHome => {
            span(CALLEE, 1, Use);
            span(a, 1, Def);
        }
        Op::LoadArguments => {
            span(CALLEE, 1, Use);
            if i.x() == 1 {
                span(b, 1, Use);
            }
            span(a, 1, Def);
        }
        Op::Add
        | Op::Sub
        | Op::Mul
        | Op::Div
        | Op::Mod
        | Op::Exp
        | Op::BitAnd
        | Op::BitOr
        | Op::BitXor
        | Op::Shl
        | Op::Shr
        | Op::UShr
        | Op::Eq
        | Op::Ne
        | Op::StrictEq
        | Op::StrictNe
        | Op::Lt
        | Op::Le
        | Op::Gt
        | Op::Ge
        | Op::In
        | Op::InstanceOf
        | Op::ToKey
        | Op::WithScope
        | Op::GetIndex
        | Op::Delete
        | Op::GetPrivate
        | Op::HasPrivate => {
            span(b, 1, Use);
            span(c, 1, Use);
            span(a, 1, Def);
        }
        Op::Jmp | Op::ThrowError | Op::Debugger | Op::Extra => {}
        Op::RetUndefined | Op::Ret => {
            if i.op() == Op::Ret {
                span(a, 1, Use);
            }
            // A constructor's `this` is read when it returns.
            span(THIS, 1, Use);
            match code.function().this_place {
                ThisPlace::None => {}
                ThisPlace::Register(r) | ThisPlace::Scope(r, _) => span(r as Reg, 1, Use),
            }
        }
        Op::JTrue
        | Op::JFalse
        | Op::JNullish
        | Op::JNotNullish
        | Op::JUndefined
        | Op::JNotUndefined
        | Op::JLtI
        | Op::JLeI
        | Op::JGtI
        | Op::JGeI
        | Op::JNotLtI
        | Op::JNotLeI
        | Op::JNotGtI
        | Op::JNotGeI
        | Op::JStrictEqI
        | Op::JStrictNeI
        | Op::Switch
        | Op::CheckInit
        | Op::CheckThis
        | Op::CheckThisUnset
        | Op::PutGlobal
        | Op::InitGlobal
        | Op::Throw => span(a, 1, Use),
        Op::JLt
        | Op::JLe
        | Op::JGt
        | Op::JGe
        | Op::JNotLt
        | Op::JNotLe
        | Op::JNotGt
        | Op::JNotGe
        | Op::JEq
        | Op::JNe
        | Op::JStrictEq
        | Op::JStrictNe
        | Op::PutScoped
        | Op::PutResolved
        | Op::PutProp
        | Op::DefineProp
        | Op::SetProto
        | Op::ArrayPush
        | Op::ArraySpread
        | Op::SetHome
        | Op::SetName => {
            span(a, 1, Use);
            span(b, 1, Use);
        }
        Op::PutIndex | Op::DefineIndex | Op::DefineMethod | Op::PutPrivate | Op::DefinePrivate => {
            span(a, 1, Use);
            span(b, 1, Use);
            span(c, 1, Use);
        }
        Op::GetMethod | Op::GetDynamicCallee => {
            span(b, 1, Use);
            span(a, 2, Def);
        }
        Op::GetIndexMethod => {
            span(b, 1, Use);
            span(c, 1, Use);
            span(a, 2, Def);
        }
        Op::GetSuper => {
            span(b, 2, Use);
            span(c, 1, Use);
            span(a, 1, Def);
        }
        Op::PutSuper => {
            span(a, 1, Use);
            span(b, 2, Use);
            span(c, 1, Use);
        }
        Op::Concat | Op::NewArray => {
            span(b, i.c(), Use);
            span(a, 1, Def);
        }
        Op::NewObjectLiteral => {
            span(b, code.literals[i.index()].keys.len(), Use);
            span(a, 1, Def);
        }
        Op::NewClass => {
            span(b, 1, Use);
            span(a + 2, 1, Use);
            span(a, 2, Def);
        }
        Op::Call | Op::TailCall | Op::New | Op::SuperCall => {
            let count = if i.op() == Op::SuperCall && i.x() == 1 {
                3
            } else {
                2 + i.c()
            };
            span(b, count, Use);
            span(a, 1, Def);
        }
        Op::CallSpread if i.x() > 0 => return false,
        Op::CallSpread | Op::NewSpread => {
            span(b, 3, Use);
            span(a, 1, Def);
        }
        Op::GetIterator => {
            span(b, 1, Use);
            span(a, 2, Def);
            span(a + 2, 1, MayDef);
        }
        Op::IterNext => {
            // The register between holds the `next` method and never changes.
            span(b, 3, Use);
            span(b, 1, MayDef);
            span(b + 2, 1, MayDef);
            span(a, 1, MayDef);
        }
        Op::IterClose => {
            span(a, 2, Use);
            span(a, 1, Def);
        }
        Op::IterCall => {
            span(b, 2, Use);
            span(a, 1, Def);
        }
        Op::IterUnwrap => {
            span(b, 1, Use);
            span(a, 1, MayDef);
        }
        Op::IterReturn => {
            span(b, 1, Use);
            span(b, 1, Def);
            span(a, 1, MayDef);
        }
        Op::IterResume => {
            span(b, 2, Use);
            span(c, 2, Use);
            span(a, 1, Def);
        }
        Op::ForInStart => {
            span(b, 1, Use);
            span(a, 1, Def);
            span(a + 1, 1, MayDef);
        }
        Op::ForInNext => {
            span(b, 2, Use);
            span(a, 1, MayDef);
        }
        Op::Yield => {
            span(b, 1, Use);
            span(a, 2, MayDef);
        }
        Op::Await => {
            span(b, 1, Use);
            span(a, 1, MayDef);
        }
        Op::Runtime => {
            span(b, i.c(), Use);
            span(b, i.c(), MayDef);
            span(a, 1, Def);
        }
        Op::InitialYield | Op::CallEval => return false,
    }
    true
}

/// Where a jump at `pc` goes, if the instruction is one.
pub fn jump_target(i: Instr, pc: usize) -> Option<usize> {
    let offset = if i.op().jumps_by_imm() {
        i.imm()
    } else if i.op().jumps_by_c() {
        i.c_signed()
    } else {
        return None;
    };
    Some((pc as i64 + 1 + offset as i64) as usize)
}

/// Where the function itself goes on after the `Throw` at `pc`, if it has a
/// handler for it: past the handler's `Catch`, whose register is the second.
pub fn caught_at(code: &Code, pc: usize) -> Option<(usize, Reg)> {
    if code.instructions[pc].op() != Op::Throw {
        return None;
    }
    // What `finally` throws again is reported as from where it was first thrown,
    // which only the runtime notes.
    let again = |i: &Instr| i.op() == Op::Throw && i.x() == 0;
    if code.instructions.iter().any(again) {
        return None;
    }
    let covers = |h: &&opon_bytecode::unit::Handler| (h.start..h.end).contains(&(pc as u32));
    let target = code.function().handlers.iter().find(covers)?.target as usize;
    let catch = code.instructions[target];
    (catch.op() == Op::Catch).then_some((target + 1, catch.a() as Reg))
}

/// Whether control never reaches the next instruction.
fn ends_flow(op: Op) -> bool {
    matches!(
        op,
        Op::Jmp | Op::Ret | Op::RetUndefined | Op::Throw | Op::ThrowError
    )
}

/// The instruction after the one at `pc`.
pub fn next_pc(code: &Code, pc: usize) -> usize {
    pc + 1 + code.instructions[pc].op().has_extra() as usize
}

#[derive(Debug, Default)]
pub struct BasicBlock {
    pub start: usize,
    /// One past the last instruction.
    pub end: usize,
    pub succs: Vec<usize>,
    pub preds: Vec<usize>,
    /// The innermost loop it is in.
    pub in_loop: Option<usize>,
}

#[derive(Debug)]
pub struct Loop {
    /// The block all entries go to.
    pub header: usize,
    pub parent: Option<usize>,
    /// Its blocks, those of inner loops included.
    pub blocks: Vec<bool>,
    /// Registers it may write.
    pub writes: Bits,
    pub has_inner: bool,
    /// Instructions in it.
    pub size: usize,
}

/// A set of registers, `this` and the callee included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bits(Vec<u64>);
impl Bits {
    pub fn new(registers: usize) -> Bits {
        Bits(vec![0; (registers + 2).div_ceil(64)])
    }
    pub fn has(&self, r: Reg) -> bool {
        let i = (r + 2) as usize;
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0)
    }
    pub fn insert(&mut self, r: Reg) {
        let i = (r + 2) as usize;
        self.0[i / 64] |= 1 << (i % 64);
    }
    pub fn remove(&mut self, r: Reg) {
        let i = (r + 2) as usize;
        self.0[i / 64] &= !(1 << (i % 64));
    }
    /// Adds all of `other`. Returns whether that changed anything.
    pub fn union(&mut self, other: &Bits) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            changed |= *b & !*a != 0;
            *a |= b;
        }
        changed
    }
    fn fill(&mut self) {
        self.0.iter_mut().for_each(|w| *w = !0);
    }
}

/// A function, analysed.
pub struct Analysis {
    pub code: Internal<Code>,
    pub blocks: Vec<BasicBlock>,
    /// The block that starts at an instruction, or `usize::MAX`.
    pub block_at: Vec<usize>,
    /// Position of each block in reverse postorder from the entry;
    /// `usize::MAX` for blocks that are not reached without an exception.
    pub rank: Vec<usize>,
    pub loops: Vec<Loop>,
    /// Reachable blocks by rank.
    pub by_rank: Vec<usize>,
    /// Sets of the registers live before each instruction, one after another.
    live: Vec<u64>,
    /// Words in each.
    words: usize,
}

/// A set of registers that is part of something larger.
#[derive(Clone, Copy)]
pub struct BitsOf<'a>(&'a [u64]);
impl BitsOf<'_> {
    #[inline]
    pub fn has(self, r: Reg) -> bool {
        let i = (r + 2) as usize;
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0)
    }
}

impl Analysis {
    /// Analyses a function for being entered at instruction `entry`. `None` if
    /// the control flow is of a sort the compiler does not make or that is not
    /// worth handling.
    pub fn new(code: Internal<Code>, entry: usize) -> Option<Analysis> {
        let n = code.instructions.len();
        let mut leader = vec![false; n + 1];
        leader[0] = true;
        let mut pc = 0;
        while pc < n {
            let i = code.instructions[pc];
            let next = next_pc(&code, pc);
            for target in targets(&code, pc) {
                *leader.get_mut(target)? = true;
                leader[next] = true;
            }
            // A generator can be entered behind a `yield`.
            if ends_flow(i.op()) || matches!(i.op(), Op::InitialYield | Op::Yield) {
                leader[next] = true;
            }
            pc = next;
        }
        for h in &code.function().handlers {
            leader[h.target as usize] = true;
        }
        let reached = |pc: usize| Some(caught_at(&code, pc)?.0);
        for pc in (0..n).filter_map(reached) {
            leader[pc] = true;
        }
        let mut block_at = vec![usize::MAX; n + 1];
        let mut blocks: Vec<BasicBlock> = Vec::new();
        for (pc, _) in leader.iter().enumerate().take(n).filter(|l| *l.1) {
            if let Some(last) = blocks.last_mut() {
                last.end = pc;
            }
            block_at[pc] = blocks.len();
            blocks.push(BasicBlock {
                start: pc,
                end: n,
                ..BasicBlock::default()
            });
        }
        for b in 0..blocks.len() {
            let last = last_instruction(&code, &blocks[b]);
            let mut succs: Vec<usize> = targets(&code, last).iter().map(|&t| block_at[t]).collect();
            if !ends_flow(code.instructions[last].op()) && blocks[b].end < n {
                succs.insert(0, block_at[blocks[b].end]);
            }
            succs.extend(caught_at(&code, last).map(|c| block_at[c.0]));
            succs.dedup();
            for &s in &succs {
                if !blocks[s].preds.contains(&b) {
                    blocks[s].preds.push(b);
                }
            }
            blocks[b].succs = succs;
        }
        let mut analysis = Analysis {
            code,
            rank: vec![usize::MAX; blocks.len()],
            blocks,
            block_at,
            loops: Vec::new(),
            by_rank: Vec::new(),
            live: Vec::new(),
            words: 0,
        };
        analysis.order(0);
        let entry = analysis.block_at[entry];
        if entry == usize::MAX {
            return None; // In the middle of a block.
        }
        if !analysis.is_reachable(entry) {
            // Only an exception leads there. What can be reached from there is
            // all that counts.
            analysis.order(entry);
        }
        analysis.find_loops()?;
        let mut by_rank: Vec<usize> = (0..analysis.blocks.len())
            .filter(|&b| analysis.is_reachable(b))
            .collect();
        by_rank.sort_unstable_by_key(|&b| analysis.rank[b]);
        analysis.by_rank = by_rank;
        analysis.find_live();
        Some(analysis)
    }

    fn order(&mut self, root: usize) {
        self.rank.fill(usize::MAX);
        let mut post = Vec::new();
        let mut seen = vec![false; self.blocks.len()];
        let mut stack = vec![(root, 0usize)];
        seen[root] = true;
        while let Some(top) = stack.last_mut() {
            let (b, i) = *top;
            top.1 += 1;
            match self.blocks[b].succs.get(i) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        for (rank, &b) in post.iter().rev().enumerate() {
            self.rank[b] = rank;
        }
    }

    fn is_reachable(&self, b: usize) -> bool {
        self.rank[b] != usize::MAX
    }

    fn find_loops(&mut self) -> Option<()> {
        let n = self.blocks.len();
        let mut headers: Vec<usize> = Vec::new();
        for b in (0..n).filter(|&b| self.is_reachable(b)) {
            for &s in &self.blocks[b].succs {
                if self.rank[s] <= self.rank[b] && !headers.contains(&s) {
                    headers.push(s);
                }
            }
        }
        // Outer loops first.
        headers.sort_by_key(|&h| self.rank[h]);
        for &header in &headers {
            let mut blocks = vec![false; n];
            blocks[header] = true;
            let mut work: Vec<usize> = self.blocks[header]
                .preds
                .iter()
                .copied()
                .filter(|&p| self.is_reachable(p) && self.rank[p] >= self.rank[header])
                .collect();
            while let Some(b) = work.pop() {
                if std::mem::replace(&mut blocks[b], true) {
                    continue;
                }
                if self.rank[b] < self.rank[header] {
                    return None; // Entered past its header.
                }
                let preds = self.blocks[b].preds.iter().copied();
                work.extend(preds.filter(|&p| self.is_reachable(p)));
            }
            let index = self.loops.len();
            // Only a full search may leave a loop that is entered elsewhere.
            let mut writes = Bits::new(self.code.register_count as usize);
            let mut size = 0;
            let mut parent = None;
            for b in (0..n).filter(|&b| blocks[b]) {
                if b == header {
                    parent = self.blocks[b].in_loop;
                }
                self.blocks[b].in_loop = Some(index);
                let mut pc = self.blocks[b].start;
                while pc < self.blocks[b].end {
                    let known = operands(&self.code, pc, &mut |r, access| {
                        if access != Access::Use {
                            writes.insert(r);
                        }
                    });
                    if !known {
                        writes.fill();
                    }
                    if let Some((_, caught)) = caught_at(&self.code, pc) {
                        writes.insert(caught);
                    }
                    let i = self.code.instructions[pc];
                    if matches!(i.op(), Op::Call | Op::New | Op::TailCall) {
                        // The callee has its registers there.
                        let window = i.b() as Reg..self.code.register_count as Reg;
                        window.for_each(|r| writes.insert(r));
                    }
                    size += 1;
                    pc = next_pc(&self.code, pc);
                }
            }
            if let Some(p) = parent {
                self.loops[p].has_inner = true;
            }
            self.loops.push(Loop {
                header,
                parent,
                blocks,
                writes,
                has_inner: false,
                size,
            });
        }
        Some(())
    }

    fn find_live(&mut self) {
        let code = self.code;
        let n = code.instructions.len();
        let registers = code.register_count as usize;
        self.words = (registers + 2).div_ceil(64);
        let handlers = &code.function().handlers;
        let mut order: Vec<usize> = Vec::with_capacity(n);
        // What is live into each block, until it no longer changes. Then once
        // more for every instruction.
        let mut into: Vec<Bits> = vec![Bits::new(registers); self.blocks.len()];
        let mut last_round = false;
        loop {
            let mut changed = false;
            for b in (0..self.blocks.len()).rev() {
                let block = &self.blocks[b];
                let mut live = Bits::new(registers);
                for &s in &block.succs {
                    live.union(&into[s]);
                }
                if let Some((value, body)) = self.step_at_end(block) {
                    // What it held before matters only if the loop ends.
                    live.remove(value);
                    for &s in block.succs.iter().filter(|&&s| s != body) {
                        live.union(&into[s]);
                    }
                }
                order.clear();
                let mut pc = block.start;
                while pc < block.end {
                    order.push(pc);
                    pc = next_pc(&code, pc);
                }
                for &pc in order.iter().rev() {
                    step_live(&code, pc, &mut live);
                    // What the handlers of an instruction need is live before it.
                    for h in handlers {
                        if h.start as usize <= pc && pc < h.end as usize {
                            live.union(&into[self.block_at[h.target as usize]]);
                        }
                    }
                    if last_round {
                        self.live[pc * self.words..][..self.words].copy_from_slice(&live.0);
                    }
                }
                changed |= into[b].union(&live);
            }
            if last_round {
                return;
            }
            if !changed {
                last_round = true;
                self.live = vec![0; (n + 1) * self.words];
            }
        }
    }

    /// If a block ends in a step of an iteration: the register that gets the value,
    /// and the block where it has it. `operands` can only say that it may.
    fn step_at_end(&self, block: &BasicBlock) -> Option<(Reg, usize)> {
        let last = last_instruction(&self.code, block);
        let i = self.code.instructions[last];
        let steps = matches!(i.op(), Op::IterNext | Op::ForInNext);
        let next = next_pc(&self.code, last);
        // Both ways can lead to one place, too.
        let forks = block.succs.len() > 1;
        (steps && forks && next == block.end).then(|| (i.a() as Reg, self.block_at[next]))
    }

    /// Registers that matter if the instruction at `pc` throws.
    pub fn live_in_handlers(&self, pc: usize) -> Bits {
        let mut live = Bits::new(self.code.register_count as usize);
        for h in &self.code.function().handlers {
            if (h.start as usize..h.end as usize).contains(&pc) {
                let handler = self.live(h.target as usize);
                live.0.iter_mut().zip(handler.0).for_each(|(a, b)| *a |= b);
            }
        }
        live
    }

    /// Registers whose value matters before the instruction at `pc`.
    #[inline]
    pub fn live(&self, pc: usize) -> BitsOf<'_> {
        BitsOf(&self.live[pc * self.words..][..self.words])
    }
}

fn step_live(code: &Code, pc: usize, live: &mut Bits) {
    let known = operands(code, pc, &mut |r, access| {
        if access == Access::Def {
            live.remove(r);
        }
    });
    if !known {
        live.fill();
    }
    operands(code, pc, &mut |r, access| {
        if access == Access::Use {
            live.insert(r);
        }
    });
}

/// The last instruction of a block.
pub fn last_instruction(code: &Code, block: &BasicBlock) -> usize {
    let mut pc = block.start;
    loop {
        let next = next_pc(code, pc);
        if next >= block.end {
            return pc;
        }
        pc = next;
    }
}

/// Where control can go from `pc` besides the next instruction.
pub fn targets(code: &Code, pc: usize) -> Vec<usize> {
    use opon_bytecode::unit::Constant;
    let i = code.instructions[pc];
    if i.op() == Op::Switch {
        let Constant::JumpTable { offsets, .. } = &code.function().constants[i.imm() as usize]
        else {
            return Vec::new();
        };
        let mut out: Vec<usize> = offsets
            .iter()
            .map(|&o| (pc as i64 + 1 + o as i64) as usize)
            .collect();
        out.sort_unstable();
        out.dedup();
        return out;
    }
    jump_target(i, pc).into_iter().collect()
}
