//! Bytecode and feedback to SSA.
//!
//! The builder walks the bytecode in reverse postorder and keeps, for the
//! point it is at, an [`Env`]: values of the frame's registers and facts about
//! memory. What feedback suggests is checked once, by an instruction that
//! leaves for the baseline code when the guess is wrong, and is a fact from
//! then on.
//!
//! **Loops.** The first round of an innermost loop is built apart, before the
//! loop, so that the loop is entered with everything its body checks and loads
//! already known. A loop's own header is built on guesses: how its variables
//! are represented and what its body leaves alone. When the end of the body
//! contradicts a guess, the loop is thrown away and built again with a weaker
//! one ([`LoopGuess`]).
//!
//! **State.** Checks come before anything their instruction does, so leaving
//! means doing the instruction again elsewhere. An [`State`] lists registers
//! that memory does not hold yet.

use super::bytecode::*;
use super::calls::CallSite;
use super::env::*;
use super::ir::*;
use opon_bytecode::isa::Op as Bc;
use opon_vm::code::Code;
use opon_vm::heap::Marker;
use opon_vm::interp::frame_flag;
use opon_vm::native::{self, layout as at};
use opon_vm::object::Internal;
use opon_vm::shape::Shape;
use opon_vm::{Runtime, Value};
use std::collections::BTreeMap;
use std::rc::Rc;

/// Why a function is not compiled.
#[derive(Clone, Copy)]
pub enum Refusal {
    ControlFlow,
    TooBig,
    /// A loop being built does something that it was guessed not to do. Never
    /// leaves the builder: see `Builder::again`.
    Again,
    /// Something in an inlined function; try again without it.
    Inlined(Internal<Code>),
}
impl std::fmt::Debug for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::ControlFlow => "control flow",
            Refusal::TooBig => "too big",
            Refusal::Again => "again",
            Refusal::Inlined(_) => "inlined",
        })
    }
}
pub type Built<T = ()> = Result<T, Refusal>;

/// A function in the intermediate representation, with what goes with it.
pub struct Graph {
    pub f: Func,
    pub contexts: Vec<Context>,
    pub sites: Vec<CallSite>,
    pub refs: Refs,
}
impl Graph {
    /// Registers that the function and what is inlined into it use. While the
    /// code runs, `Runtime::top` is past all of them: the collector looks no
    /// further.
    pub fn extent(&self) -> i32 {
        self.contexts
            .iter()
            .map(|c| c.base + c.code.register_count as i32)
            .max()
            .unwrap_or(0)
    }
}

/// Guesses that failed before, by code and instruction: a set of `Reason`s.
pub type Failures = HashMap<(usize, u32), u8>;

/// Cells that machine code refers to.
#[derive(Default)]
pub struct Refs {
    pub values: Vec<Value>,
    pub shapes: Vec<Shape>,
}
impl Refs {
    pub fn trace(&self, marker: &mut Marker) {
        marker.values(&self.values);
        self.shapes.iter().for_each(|s| marker.mark(s.as_cell()));
    }
}

/// An activation: the function itself, or a call that was inlined.
pub struct Context {
    pub parent: Option<u32>,
    pub code: Internal<Code>,
    pub analysis: Rc<Analysis>,
    /// Its register 0, from the outermost frame's.
    pub base: i32,
    /// The call in the parent.
    pub call_pc: u32,
    /// The parent's register that takes the result.
    pub result: Reg,
    /// `Frame::flags` it would have.
    pub flags: u32,
    /// `Frame::new_target`
    pub new_target: Value,
    /// A tail call from the function itself, whose frame it has taken over.
    pub replaces: bool,
    /// The arguments of the call, for a rest parameter: there is no other trace
    /// of those past the parameters. Only good up to the first call.
    pub args: Vec<V>,
    /// Tells inlined copies of the same call apart from other calls.
    pub path: u64,
    pub depth: u32,
}

/// One way to get to a block: from the end of a block that is still open.
pub struct Edge {
    pub from: B,
    pub env: Env,
}

/// How a loop variable is thought to be all the time.
#[derive(Clone, Copy, Debug)]
struct SlotGuess {
    repr: Repr,
    ty: Ty,
    range: (i32, i32),
    dirty: bool,
    /// `Slot::ty`, unless dirty.
    memory: Ty,
    /// Objects keep the shape they are entered with.
    shaped: bool,
    /// The value it is entered with is checked to fit.
    check_entry: bool,
}

#[derive(Clone, Default)]
pub struct LoopGuess {
    slots: BTreeMap<i32, SlotGuess>,
    effects: Effects,
}
/// A loop whose body is being built.
struct Building {
    key: u64,
    /// Whether its guess allows for `Effects::calls` and `Effects::all`.
    calls: bool,
    all: bool,
}
/// Guesses about loops by path, kept while a function is compiled.
pub type Guesses = HashMap<u64, LoopGuess>;

/// Most bytecode instructions built, copies included.
const MAX_BUILT: usize = 6000;
/// Loops with larger bodies are not built twice.
const MAX_PEELED: usize = 250;
const MAX_ATTEMPTS: usize = 24;
/// Instructions between a method and its call that are built once per shape.
const MAX_SPLIT: usize = 14;

pub struct Builder<'a> {
    pub rt: &'a mut Runtime,
    pub f: Func,
    pub contexts: Vec<Context>,
    pub refs: Refs,
    failures: &'a Failures,
    guesses: Guesses,
    analyses: HashMap<usize, Rc<Analysis>>,
    /// The open block, if this point can be reached.
    pub cur: Option<B>,
    pub env: Env,
    pub context: u32,
    /// The instruction being built.
    pub pc: usize,
    state: [Option<(Reason, S)>; 3],
    constants: HashMap<(Repr, u64), V>,
    /// The value a value was made from by learning more about it.
    origins: PerValue<V>,
    /// The operation that made each value of interest.
    pub defs: PerValue<(Op, Args)>,
    /// Effects of the loops being built, innermost last.
    effects: Vec<Effects>,
    /// The loops being built, innermost last.
    building: Vec<Building>,
    /// One of them has to be built again, so there is no use in going on.
    again: bool,
    loop_depth: u8,
    pub built: usize,
    pub inlined: usize,
    verify: bool,
    pub sites: Vec<CallSite>,
    /// Variables of the scopes made here.
    pub scope_sizes: HashMap<V, usize>,
    /// Functions that cannot be inlined.
    no_inline: &'a [Internal<Code>],
    /// The arguments of the call about to be inlined.
    pub passing: Vec<V>,
    /// Where returns of the inlined call being built go.
    pub returns: Vec<Vec<Edge>>,
    /// The same for a user's `next` that says that there is no more.
    pub finished: Vec<Vec<Edge>>,
    /// About generators being built in place, by context.
    pub resumed: HashMap<u32, super::iterate::Resumed>,
}

/// Edges by target block, sorted by its position.
type Pending = BTreeMap<usize, Vec<Edge>>;

impl<'a> Builder<'a> {
    /// Builds `code` for entry at `entry`: its start or a loop header.
    pub fn build(
        rt: &'a mut Runtime,
        code: Internal<Code>,
        entry: usize,
        failures: &'a Failures,
        no_inline: &'a [Internal<Code>],
        verify: bool,
    ) -> Built<Graph> {
        let analysis = Rc::new(Analysis::new(code, entry).ok_or(Refusal::ControlFlow)?);
        let mut b = Builder {
            rt,
            f: Func::default(),
            contexts: Vec::new(),
            refs: Refs::default(),
            failures,
            guesses: Guesses::default(),
            analyses: HashMap::default(),
            cur: None,
            env: Env::default(),
            context: 0,
            pc: entry,
            state: [None; 3],
            constants: HashMap::default(),
            origins: PerValue::default(),
            defs: PerValue::default(),
            effects: Vec::new(),
            building: Vec::new(),
            again: false,
            loop_depth: 0,
            built: 0,
            inlined: 0,
            verify,
            sites: Vec::new(),
            scope_sizes: HashMap::default(),
            no_inline,
            passing: Vec::new(),
            returns: Vec::new(),
            finished: Vec::new(),
            resumed: HashMap::default(),
        };
        b.contexts.push(Context {
            parent: None,
            code,
            analysis: analysis.clone(),
            base: 0,
            call_pc: 0,
            result: 0,
            flags: 0,
            new_target: Value::UNDEFINED,
            replaces: false,
            args: Vec::new(),
            path: 0,
            depth: 0,
        });
        let first = b.f.block(false, 0);
        // Constants go to the start of the first block, which nothing else
        // uses, so that they are defined wherever they are needed.
        let start = b.f.block(false, 0);
        b.f.blocks[first as usize].term = Term::Jump(start);
        b.f.blocks[start as usize].preds.push(first);
        let mut env = Env::default();
        env.set(CALLEE, Slot::in_memory(Ty::FUNCTION));
        env.set(THIS, Slot::in_memory(Ty::ALL));
        let entered_at_start = entry == 0;
        for r in 0..code.register_count as i32 {
            let holds = if entered_at_start {
                r < code.param_count as i32
            } else {
                true
            };
            if holds && analysis.live(entry).has(r) {
                env.set(
                    r,
                    Slot::in_memory(if entered_at_start { Ty::ANY } else { Ty::ALL }),
                );
            }
        }
        env.fuel = b.constant(Repr::I32, FUEL as u64);
        b.function(entry, Edge { from: start, env })?;
        Ok(Graph {
            f: b.f,
            contexts: b.contexts,
            sites: b.sites,
            refs: b.refs,
        })
    }

    /// The whole function of the activation from one entry.
    pub fn function(&mut self, entry: usize, edge: Edge) -> Built {
        let analysis = self.contexts[self.context as usize].analysis.clone();
        let block = analysis.block_at[entry];
        // Entered inside loops, finish the round of each from the inside out;
        // what goes back to its header then enters the loop as a whole. What
        // leaves it is the start of the same around it.
        let mut scope = if entry == 0 {
            None
        } else {
            analysis.blocks[block].in_loop
        };
        let mut open = vec![(block, edge)];
        while let Some(index) = scope {
            let l = &analysis.loops[index];
            let mut inside = Pending::new();
            let mut outside = Vec::new();
            for (target, edge) in open {
                if l.blocks[target] {
                    inside.entry(analysis.rank[target]).or_default().push(edge);
                } else {
                    outside.push((target, edge));
                }
            }
            let mut latches = inside.remove(&analysis.rank[l.header]).unwrap_or_default();
            let (more, left) = self.walk(Some(index), inside, None)?;
            latches.extend(more);
            outside.extend(left);
            if !latches.is_empty() {
                outside.extend(self.build_loop(index, latches)?);
            }
            open = outside;
            scope = l.parent;
        }
        let mut pending = Pending::new();
        for (target, edge) in open {
            pending.entry(analysis.rank[target]).or_default().push(edge);
        }
        self.walk(None, pending, None)?;
        Ok(())
    }

    // --- Control flow -------------------------------------------------------------------

    /// Builds the blocks of a loop's body or, without one, of the function,
    /// from the pending ones on. Returns the edges back to the header and
    /// those that leave the loop. With `open`, that block is already begun.
    #[allow(clippy::type_complexity)]
    fn walk(
        &mut self,
        scope: Option<usize>,
        mut pending: Pending,
        open: Option<usize>,
    ) -> Built<(Vec<Edge>, Vec<(usize, Edge)>)> {
        let analysis = self.contexts[self.context as usize].analysis.clone();
        let header = scope.map(|l| analysis.loops[l].header);
        let (mut latches, mut exits) = (Vec::new(), Vec::new());
        let mut open = open;
        loop {
            let edges = if let Some(block) = open.take() {
                self.block(&analysis, block)?
            } else {
                let Some((rank, edges)) = pending.pop_first() else {
                    break;
                };
                let block = analysis.by_rank[rank];
                let child = analysis.blocks[block]
                    .in_loop
                    .filter(|&l| analysis.loops[l].header == block && Some(l) != scope);
                if let Some(child) = child {
                    self.build_loop(child, edges)?
                } else {
                    self.merge(edges, analysis.blocks[block].start);
                    self.block(&analysis, block)?
                }
            };
            for (target, edge) in edges {
                if Some(target) == header {
                    latches.push(edge);
                } else if scope.is_none_or(|l| analysis.loops[l].blocks[target]) {
                    pending.entry(analysis.rank[target]).or_default().push(edge);
                } else {
                    exits.push((target, edge));
                }
            }
        }
        Ok((latches, exits))
    }

    /// Builds the instructions of a block and returns where it goes.
    fn block(&mut self, analysis: &Analysis, block: usize) -> Built<Vec<(usize, Edge)>> {
        let (start, end) = (analysis.blocks[block].start, analysis.blocks[block].end);
        let mut out = Vec::new();
        let mut pc = start;
        while pc < end && self.cur.is_some() {
            self.pc = pc;
            self.state = [None; 3];
            self.built += 1;
            if self.built > MAX_BUILT {
                return Err(Refusal::TooBig);
            }
            if let Some(call) = self.method_call(pc, end)
                && self.split_method_call(analysis.code.instructions[pc], call)?
            {
                if self.again {
                    return Err(Refusal::Again);
                }
                pc = next_pc(&analysis.code, call);
                continue;
            }
            self.instruction(&mut out)?;
            if self.again {
                return Err(Refusal::Again);
            }
            pc = next_pc(&analysis.code, pc);
        }
        if self.cur.is_some() {
            let edge = self.leave();
            out.push((analysis.block_at[pc], edge));
        }
        Ok(out)
    }

    /// The call that the method looked up at `pc` is for, if it is near and in
    /// the same block.
    fn method_call(&self, pc: usize, end: usize) -> Option<usize> {
        let code = self.code();
        let i = code.instructions[pc];
        if i.op() != Bc::GetMethod || code.ics[i.index()].others().is_empty() {
            return None;
        }
        let mut at = next_pc(&code, pc);
        for _ in 0..MAX_SPLIT {
            if at >= end {
                return None;
            }
            let call = code.instructions[at];
            if matches!(call.op(), Bc::Call | Bc::TailCall) && call.b() == i.a() {
                return Some(at);
            }
            at = next_pc(&code, at);
        }
        None
    }

    /// Ends the open block. The edge says how it goes on.
    pub fn leave(&mut self) -> Edge {
        Edge {
            from: self.cur.take().expect("reachable"),
            env: std::mem::take(&mut self.env),
        }
    }

    /// Splits control on a boolean. The first edge is for true.
    pub fn split(&mut self, condition: V) -> (Edge, Edge) {
        let from = self.cur.take().expect("reachable");
        let cold = self.f.blocks[from as usize].cold;
        let (yes, no) = (self.new_block(cold), self.new_block(cold));
        self.f.blocks[from as usize].term = Term::Branch(condition, yes, no);
        self.f.blocks[yes as usize].preds.push(from);
        self.f.blocks[no as usize].preds.push(from);
        let env = std::mem::take(&mut self.env);
        (
            Edge {
                from: yes,
                env: env.clone(),
            },
            Edge { from: no, env },
        )
    }

    /// Goes on where an edge left off.
    pub fn enter(&mut self, edge: Edge) {
        self.cur = Some(edge.from);
        self.env = edge.env;
        self.state = [None; 3];
    }

    fn new_block(&mut self, cold: bool) -> B {
        self.f.block(cold, self.loop_depth)
    }

    /// Runs `f` at the end of the block of an edge.
    fn at_edge<T>(&mut self, edge: &mut Edge, f: impl FnOnce(&mut Self) -> T) -> T {
        let env = std::mem::replace(&mut self.env, std::mem::take(&mut edge.env));
        let cur = self.cur.replace(edge.from);
        let state = std::mem::take(&mut self.state);
        let result = f(self);
        self.state = state;
        edge.from = self.cur.expect("nothing here leaves");
        self.cur = cur;
        edge.env = std::mem::replace(&mut self.env, env);
        result
    }

    /// Joins edges into one point, before the instruction at `pc`.
    pub fn merge(&mut self, mut edges: Vec<Edge>, pc: usize) {
        for edge in &mut edges {
            self.prune(&mut edge.env, pc);
        }
        if edges.len() == 1 {
            return self.enter(edges.pop().unwrap());
        }
        let cold = edges.iter().all(|e| self.f.blocks[e.from as usize].cold);
        let count = edges.iter().map(|e| e.env.slots.len()).max().unwrap_or(0);
        let mut slots = vec![Slot::DEAD; count];
        // Phis to make: slot and arguments.
        let mut phis: Vec<(i32, Vec<V>)> = Vec::new();
        let one_list = edges[1..]
            .iter()
            .all(|e| e.env.slots.is_same(&edges[0].env.slots));
        for (i, out) in slots.iter_mut().enumerate() {
            let s = i as i32 - 2;
            // Most registers are the same on all ways, or dead.
            let first = edges[0].env.slot(s);
            if one_list || edges[1..].iter().all(|e| e.env.slot(s) == first) {
                *out = first;
                continue;
            }
            let mut ways: Vec<Slot> = edges.iter().map(|e| e.env.slot(s)).collect();
            if ways.iter().any(Slot::is_dead) {
                let Some(live) = ways.iter().find(|w| !w.is_dead()).copied() else {
                    continue;
                };
                // Set on some ways only, such as the value a `finally` block
                // returns if it was entered by a return. The code never reads
                // it after the others, so anything will do there.
                let repr = if live.v == NO_VALUE {
                    Repr::Word
                } else {
                    self.f.repr(live.v)
                };
                let filler = self.filler(repr);
                for (edge, way) in edges.iter_mut().zip(&mut ways).filter(|w| w.1.is_dead()) {
                    *way = Slot {
                        v: filler,
                        clean: false,
                        ty: Ty::ALL,
                    };
                    edge.env.set(s, *way);
                }
            }
            let clean = ways.iter().all(|w| w.clean);
            let ty = ways.iter().fold(Ty::NONE, |ty, w| ty.or(w.ty));
            if ways.iter().all(|w| w.v == ways[0].v && w.v != NO_VALUE) {
                *out = Slot {
                    v: ways[0].v,
                    clean,
                    ty,
                };
                continue;
            }
            // Reload a value lost on a rare path there, not on the usual one.
            let kept_hot = edges
                .iter()
                .zip(&ways)
                .any(|(e, w)| w.v != NO_VALUE && !self.f.blocks[e.from as usize].cold);
            let lost_hot = edges
                .iter()
                .zip(&ways)
                .any(|(e, w)| w.v == NO_VALUE && !self.f.blocks[e.from as usize].cold);
            if clean && (lost_hot || !kept_hot) && ways.iter().any(|w| w.v == NO_VALUE) {
                *out = Slot::in_memory(ty);
                continue;
            }
            // One value that was looked at more closely on some ways.
            let roots: Vec<V> = ways.iter().map(|w| self.origin(w.v)).collect();
            if roots[0] != NO_VALUE && roots.iter().all(|&r| r == roots[0]) {
                *out = Slot {
                    v: roots[0],
                    clean,
                    ty,
                };
                continue;
            }
            let args = edges
                .iter_mut()
                .map(|e| self.at_edge(e, |b| b.read(s)))
                .collect();
            *out = Slot {
                v: NO_VALUE,
                clean,
                ty,
            };
            phis.push((s, args));
        }
        let fuels: Vec<V> = edges.iter().map(|e| e.env.fuel).collect();
        let block = self.new_block(cold);
        let mut facts = edges[0].env.facts.clone();
        for e in &edges[1..] {
            if !facts.is_same(&e.env.facts) {
                facts.intersect(&e.env.facts);
            }
        }
        for (s, args) in phis {
            let shape = edges[0].env.facts.shape(args[0]).filter(|&shape| {
                edges
                    .iter()
                    .zip(&args)
                    .all(|(e, &a)| e.env.facts.shape(a) == Some(shape))
            });
            let phi = self.phi(block, &mut edges, args);
            slots[(s + 2) as usize].v = phi;
            if let Some(shape) = shape {
                facts.set_shape(phi, shape);
            }
        }
        let fuel = if fuels.iter().all(|&v| v == fuels[0]) {
            fuels[0]
        } else {
            self.phi(block, &mut edges, fuels)
        };
        for edge in edges {
            self.f.blocks[edge.from as usize].term = Term::Jump(block);
            self.f.blocks[block as usize].preds.push(edge.from);
        }
        self.cur = Some(block);
        self.env = Env {
            slots: slots.into(),
            facts,
            fuel,
        };
        self.state = [None; 3];
    }

    /// A phi in `block` for one value per edge, in the narrowest
    /// representation that holds all of them.
    fn phi(&mut self, block: B, edges: &mut [Edge], args: Vec<V>) -> V {
        let repr = args
            .iter()
            .map(|&a| self.f.repr(a))
            .reduce(join_repr)
            .unwrap();
        // Words that are numbers can join doubles.
        let numbers = args.iter().all(|&a| self.value_ty(a).is(Ty::NUMBER));
        let floats = args.iter().any(|&a| self.f.repr(a) == Repr::F64);
        let repr = if numbers && floats { Repr::F64 } else { repr };
        let args: Vec<V> = edges
            .iter_mut()
            .zip(args)
            .map(|(e, a)| self.at_edge(e, |b| b.convert(a, repr)))
            .collect();
        self.phi_of(block, repr, args)
    }

    fn phi_of(&mut self, block: B, repr: Repr, args: Vec<V>) -> V {
        let ty = args.iter().fold(Ty::NONE, |ty, &a| ty.or(self.f.ty(a)));
        let phi = self.f.value(repr, ty);
        if repr == Repr::I32 {
            let ranges = args.iter().map(|&a| self.f.values[a as usize].range);
            let range = ranges.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).unwrap();
            self.f.values[phi as usize].range = range;
        }
        self.f.blocks[block as usize].insts.push(Inst {
            op: Op::Phi,
            args: args.into(),
            res: phi,
            state: None,
        });
        phi
    }

    /// Some value of a representation.
    fn filler(&mut self, repr: Repr) -> V {
        let bits = if repr == Repr::Word {
            Value::UNDEFINED.0
        } else {
            0
        };
        self.constant(repr, bits)
    }

    /// Forgets registers whose value no longer matters at `pc`.
    fn prune(&self, env: &mut Env, pc: usize) {
        let context = &self.contexts[self.context as usize];
        let live = context.analysis.live(pc);
        for i in (context.base + 2) as usize..env.slots.len() {
            if !live.has(i as i32 - 2 - context.base) && !env.slots[i].is_dead() {
                env.slots[i] = Slot::DEAD;
            }
        }
    }

    // --- Loops -----------------------------------------------------------------------------

    fn build_loop(&mut self, index: usize, edges: Vec<Edge>) -> Built<Vec<(usize, Edge)>> {
        let analysis = self.contexts[self.context as usize].analysis.clone();
        let l = &analysis.loops[index];
        let pc = analysis.blocks[l.header].start;
        self.merge(edges, pc);
        let context = &self.contexts[self.context as usize];
        let key = context.path.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (pc as u64 + 1) << 1;
        let mut exits = Vec::new();
        if !l.has_inner && l.size <= MAX_PEELED {
            self.effects.push(Effects::default());
            let (latches, left) = self.walk(Some(index), Pending::new(), Some(l.header))?;
            // The other rounds will do the same.
            let effects = self.effects.pop().expect("pushed above");
            self.note_effects(&effects);
            (self.guesses.entry(key).or_default().effects).add(&effects);
            exits = left;
            if latches.is_empty() {
                return Ok(exits);
            }
            self.merge(latches, pc);
        }
        self.fill_unset(pc);
        let entry = self.leave();
        for attempt in 0.. {
            let mark = (
                self.f.blocks.len(),
                self.f.values.len(),
                self.f.states.len(),
            );
            let from = &self.f.blocks[entry.from as usize];
            let from_len = from.insts.len();
            let (contexts, sites) = (self.contexts.len(), self.sites.len());
            let returns = self.returns.last().map_or(0, Vec::len);
            let finished = self.finished.last().map_or(0, Vec::len);
            let again = Edge {
                from: entry.from,
                env: entry.env.clone(),
            };
            if let Some(left) = self.try_loop(&analysis, index, key, again, attempt)? {
                exits.extend(left);
                break;
            }
            // Take back everything since.
            self.f.blocks.truncate(mark.0);
            self.f.values.truncate(mark.1);
            self.f.states.truncate(mark.2);
            self.contexts.truncate(contexts);
            self.sites.truncate(sites);
            if let Some(list) = self.returns.last_mut() {
                list.truncate(returns);
            }
            if let Some(list) = self.finished.last_mut() {
                list.truncate(finished);
            }
            let from = &mut self.f.blocks[entry.from as usize];
            from.insts.truncate(from_len);
            from.term = Term::None;
            let gone = |v: &V| (*v as usize) < mark.1;
            let first = &mut self.f.blocks[0].insts;
            first.retain(|i| gone(&i.res));
            self.constants.retain(|_, v| gone(v));
            self.origins.truncate(mark.1 as V);
            self.defs.truncate(mark.1 as V);
            self.scope_sizes.retain(|v, _| gone(v));
        }
        Ok(exits)
    }

    /// Gives registers a value that the code at `pc` may read, by a way this
    /// point is not on, but that have none yet.
    fn fill_unset(&mut self, pc: usize) {
        let context = &self.contexts[self.context as usize];
        let (analysis, base) = (context.analysis.clone(), context.base);
        for r in 0..analysis.code.register_count as i32 {
            if analysis.live(pc).has(r) && self.env.slot(base + r).is_dead() {
                let filler = self.filler(Repr::Word);
                self.write(base + r, filler);
            }
        }
    }

    /// Builds a loop on the current guesses. `None` if the end of its body
    /// does not fit them; they are weaker then.
    fn try_loop(
        &mut self,
        analysis: &Analysis,
        index: usize,
        key: u64,
        mut entry: Edge,
        attempt: usize,
    ) -> Built<Option<Vec<(usize, Edge)>>> {
        let l = &analysis.loops[index];
        let pc = analysis.blocks[l.header].start;
        let mut guess = self.guesses.get(&key).cloned().unwrap_or_default();
        let base = self.contexts[self.context as usize].base;
        let written = |s: i32| s >= base - 2 && l.writes.has(s - base);
        self.pc = pc;

        // The header's registers.
        let live: Vec<(i32, Slot)> = entry.env.live().collect();
        let mut phis: Vec<(i32, V, V)> = Vec::new();
        let mut env = Env::default();
        for (s, slot) in live {
            if !written(s) {
                if guess.effects.calls {
                    // Lost at the first call, so read again in every round.
                    self.at_edge(&mut entry, |b| b.save(s));
                    let v = entry.env.slot(s).v;
                    let is_const = v != NO_VALUE && self.constant_of(v).is_some();
                    let kept = if is_const { v } else { NO_VALUE };
                    env.set(
                        s,
                        Slot {
                            v: kept,
                            clean: true,
                            ty: entry.env.slot(s).ty,
                        },
                    );
                } else {
                    env.set(s, slot);
                }
                continue;
            }
            let v = self.at_edge(&mut entry, |b| b.read(s));
            let info = self.f.values[v as usize];
            // Below -1 there is no bound that anything is made of.
            let low = match info.range.0 {
                -1.. => info.range.0,
                _ => i32::MIN,
            };
            // It is written in the loop, and calls are what mostly saves it.
            let saved = slot.clean && guess.effects.calls;
            let g = guess.slots.entry(s).or_insert_with(|| SlotGuess {
                repr: info.repr,
                ty: info.ty,
                range: (low, i32::MAX),
                dirty: !saved,
                memory: slot.ty,
                shaped: true,
                check_entry: false,
            });
            // The guess may be from when an outer loop was built on others, and
            // something else came in.
            g.dirty |= !slot.clean;
            g.memory = g.memory.or(slot.ty);
            if !(g.check_entry && fits_repr(info.ty, g.repr) != Some(true)) {
                widen(g, info, info.ty, info.ty, attempt);
            }
            let g = *g;
            let v = if !self.fits(v, g.repr) {
                self.at_edge(&mut entry, |b| b.checked(v, g.repr, Reason::LoopEntry))
            } else {
                self.at_edge(&mut entry, |b| b.convert(v, g.repr))
            };
            let phi = self.f.value(g.repr, g.ty);
            self.f.values[phi as usize].range = g.range;
            env.set(
                s,
                Slot {
                    v: phi,
                    clean: slot.clean && !g.dirty,
                    ty: g.memory,
                },
            );
            phis.push((s, phi, v));
        }
        let mut facts = entry.env.facts.clone();
        facts.apply(&guess.effects);
        let mut shaped = Vec::new();
        for &(s, phi, v) in &phis {
            let shape = facts.shape(v).or(facts.shape(self.origin(v)));
            if let Some(shape) = shape
                && guess.slots[&s].shaped
            {
                shaped.push((s, phi, shape));
            }
        }
        shaped
            .iter()
            .for_each(|&(_, phi, shape)| facts.set_shape(phi, shape));
        let fuel_in = entry.env.fuel;
        let fuel = self.f.value(Repr::I32, Ty::INT);
        env.fuel = fuel;
        env.facts = facts;

        self.loop_depth += 1;
        let cold = self.f.blocks[entry.from as usize].cold;
        let header = self.new_block(cold);
        self.f.blocks[entry.from as usize].term = Term::Jump(header);
        self.f.blocks[header as usize].preds.push(entry.from);
        for &(_, phi, v) in phis.iter().chain(&[(0, fuel, fuel_in)]) {
            let inst = Inst {
                op: Op::Phi,
                args: [v].into(),
                res: phi,
                state: None,
            };
            self.f.blocks[header as usize].insts.push(inst);
        }
        self.cur = Some(header);
        self.env = env;
        self.state = [None; 3];
        self.guesses.insert(key, guess.clone());
        let outside = (self.context, self.loop_depth, self.effects.len());
        let returns = self.returns.len();
        self.effects.push(Effects::default());
        self.building.push(Building {
            key,
            calls: guess.effects.calls,
            all: guess.effects.all,
        });
        let walked = self.walk(Some(index), Pending::new(), Some(l.header));
        if self.again {
            // Left in the middle, maybe of a call built in place.
            (self.context, self.loop_depth) = (outside.0, outside.1 - 1);
            self.effects.truncate(outside.2);
            self.returns.truncate(returns);
            self.building.pop();
            self.cur = None;
            let is_wrong = |b: &Building| {
                let now = &self.guesses[&b.key].effects;
                now.calls && !b.calls || now.all && !b.all
            };
            if self.building.iter().any(is_wrong) {
                return Err(Refusal::Again);
            }
            self.again = false;
            return Ok(None);
        }
        self.building.pop();
        let effects = self.effects.pop().expect("pushed above");
        self.loop_depth -= 1;
        let (latches, exits) = walked?;

        // What the body did also happened in the loops around it.
        self.note_effects(&effects);
        if latches.is_empty() {
            return Ok(Some(exits)); // It never goes round.
        }
        let mut fits = guess.effects.covers(&effects);
        guess.effects.add(&effects);
        self.loop_depth += 1;
        self.merge(latches, pc);
        self.pc = pc;
        self.state = [None; 3];
        let entry_facts_kept = fits;
        let mut args = Vec::new();
        for &(s, phi, entered) in &phis {
            let Slot {
                clean, ty: memory, ..
            } = self.env.slot(s);
            let v = self.read(s);
            let info = self.f.values[v as usize];
            let ty = self.value_ty(v);
            let g = guess.slots.get_mut(&s).expect("made above");
            if !clean && !g.dirty {
                g.dirty = true;
                fits = false;
            }
            if !g.dirty && !memory.is(g.memory) {
                g.memory = g.memory.or(memory);
                fits = false;
            }
            if v == phi {
                args.push(v);
                continue;
            }
            if let Some(&(_, _, shape)) = shaped.iter().find(|x| x.1 == phi)
                && self.env.facts.shape(v) != Some(shape)
                && entry_facts_kept
            {
                g.shaped = false;
                fits = false;
            }
            let g = guess.slots.get_mut(&s).expect("made above");
            let before = (g.repr, g.ty, g.range);
            let entry_ty = self.value_ty(entered);
            widen(g, info, ty, entry_ty, attempt);
            if g.repr == Repr::Word
                && matches!(info.repr, Repr::I32 | Repr::F64)
                && !g.check_entry
                && entry_ty.may(if info.repr == Repr::I32 {
                    Ty::INT
                } else {
                    Ty::NUMBER
                })
                && !self.failed(Reason::LoopEntry)
            {
                // Only the first value is not known to be a number.
                g.repr = info.repr;
                g.ty = info.ty;
                g.range = FULL;
                g.check_entry = true;
            }
            let g = guess.slots[&s];
            if before != (g.repr, g.ty, g.range) {
                fits = false;
                args.push(v);
            } else {
                args.push(self.convert(v, g.repr));
            }
        }
        self.guesses.insert(key, guess);
        if !fits {
            self.loop_depth -= 1;
            self.cur = None;
            if attempt + 1 >= MAX_ATTEMPTS {
                return Err(Refusal::ControlFlow);
            }
            return Ok(None);
        }
        let left = self.env.fuel;
        let fuel_out = if self.constant_of(left).is_some() {
            // The body makes calls, which count for themselves.
            left
        } else {
            let s = self.state(Reason::Type);
            self.add_at(Op::Fuel, [left], Repr::I32, Ty::INT, Some(s))
        };
        args.push(fuel_out);
        let latch = self.cur.take().expect("reachable");
        self.f.blocks[latch as usize].term = Term::Jump(header);
        self.f.blocks[header as usize].preds.push(latch);
        for (i, arg) in args.into_iter().enumerate() {
            self.f.blocks[header as usize].insts[i].args.push(arg);
        }
        self.loop_depth -= 1;
        Ok(Some(exits))
    }

    // --- Values ------------------------------------------------------------------------------

    /// Appends an instruction to the open block.
    pub fn add_at(
        &mut self,
        op: Op,
        args: impl Into<Args>,
        repr: Repr,
        ty: Ty,
        state: Option<S>,
    ) -> V {
        let args = args.into();
        let res = self.f.value(repr, ty);
        self.defs.insert(res, (op, args.clone()));
        let block = self.cur.expect("reachable");
        self.f.blocks[block as usize].insts.push(Inst {
            op,
            args,
            res,
            state,
        });
        res
    }
    pub fn add(&mut self, op: Op, args: &[V], repr: Repr, ty: Ty) -> V {
        self.add_at(op, args, repr, ty, None)
    }
    /// Appends an instruction without a result.
    pub fn effect(&mut self, op: Op, args: &[V], state: Option<S>) {
        let block = self.cur.expect("reachable");
        let inst = Inst {
            op,
            args: args.into(),
            res: NO_VALUE,
            state,
        };
        self.f.blocks[block as usize].insts.push(inst);
    }

    pub fn constant(&mut self, repr: Repr, bits: u64) -> V {
        if let Some(&v) = self.constants.get(&(repr, bits)) {
            return v;
        }
        let ty = match repr {
            Repr::I32 => Ty::INT,
            Repr::Bool => Ty::BOOL,
            Repr::F64 => Ty::DOUBLE,
            Repr::Raw => Ty::NONE,
            Repr::Word => ty_of(Value(bits)),
        };
        let v = self.f.value(repr, ty);
        if repr == Repr::I32 {
            self.f.values[v as usize].range = (bits as i32, bits as i32);
        }
        let inst = Inst {
            op: Op::Const(bits),
            args: Args::NONE,
            res: v,
            state: None,
        };
        self.f.blocks[0].insts.push(inst);
        self.constants.insert((repr, bits), v);
        self.defs.insert(v, (Op::Const(bits), Args::NONE));
        v
    }
    pub fn int(&mut self, n: i32) -> V {
        self.constant(Repr::I32, n as u32 as u64)
    }
    pub fn float(&mut self, n: f64) -> V {
        self.constant(Repr::F64, n.to_bits())
    }
    /// A JavaScript value known now. Cells are kept alive by the code.
    pub fn known(&mut self, value: Value) -> V {
        if value.is_int() {
            return self.int(value.as_int());
        }
        if value.is_number() {
            return self.float(value.as_double());
        }
        if value.is_bool() {
            return self.constant(Repr::Bool, value.as_bool() as u64);
        }
        if value.is_cell() && !self.refs.values.contains(&value) {
            self.refs.values.push(value);
        }
        self.constant(Repr::Word, value.0)
    }
    /// An int that was computed lies in this range. A constant keeps its own: the
    /// whole function shares it, also where nothing is known about it.
    pub fn set_range(&mut self, v: V, range: (i32, i32)) {
        if self.constant_of(v).is_none() {
            self.f.values[v as usize].range = range;
        }
    }
    pub fn constant_of(&self, v: V) -> Option<u64> {
        match self.defs.get(v) {
            Some((Op::Const(bits), _)) => Some(*bits),
            _ => None,
        }
    }

    /// The JavaScript value that a constant is. `constant_of` gives the bits,
    /// which for an unboxed one are no `Value`.
    pub fn constant_value(&self, v: V) -> Option<Value> {
        let bits = self.constant_of(v)?;
        match self.f.repr(v) {
            Repr::Raw => None,
            repr => Some(super::exit::boxed(bits, repr)),
        }
    }

    pub fn origin(&self, mut v: V) -> V {
        while let Some(&o) = self.origins.get(v) {
            v = o;
        }
        v
    }

    /// The types a value can have, whatever its representation.
    pub fn value_ty(&self, v: V) -> Ty {
        self.f.ty(v)
    }

    fn fits(&self, v: V, repr: Repr) -> bool {
        fits_repr(self.value_ty(v), repr) == Some(true)
    }

    /// Changes the representation of a value that certainly fits.
    pub fn convert(&mut self, v: V, repr: Repr) -> V {
        let from = self.f.repr(v);
        if from == repr {
            return v;
        }
        let ty = self.value_ty(v);
        if let Some(bits) = self.constant_of(v) {
            return self.convert_constant(bits, from, repr);
        }
        let range = self.f.values[v as usize].range;
        match repr {
            Repr::Word => self.add(Op::Box, &[v], Repr::Word, ty),
            Repr::I32 => {
                debug_assert!(ty.is(Ty::INT), "{ty:?} is no int");
                let new = self.add(Op::UnboxInt, &[v], Repr::I32, Ty::INT);
                self.f.values[new as usize].range = range;
                new
            }
            Repr::F64 => {
                debug_assert!(ty.is(Ty::NUMBER), "{ty:?} is no number");
                self.add(Op::ToF64, &[v], Repr::F64, Ty::DOUBLE)
            }
            Repr::Bool => self.add(Op::UnboxBool, &[v], Repr::Bool, Ty::BOOL),
            Repr::Raw => unreachable!("addresses are not converted"),
        }
    }

    fn convert_constant(&mut self, bits: u64, from: Repr, to: Repr) -> V {
        let value = match from {
            Repr::I32 => Value::int(bits as i32),
            Repr::Bool => Value::bool(bits != 0),
            Repr::F64 => Value::double(f64::from_bits(bits)),
            _ => Value(bits),
        };
        match to {
            Repr::Word => self.constant(Repr::Word, value.0),
            Repr::I32 => self.int(value.as_int()),
            Repr::F64 => self.float(value.as_number()),
            Repr::Bool => self.constant(Repr::Bool, value.as_bool() as u64),
            Repr::Raw => unreachable!("addresses are not converted"),
        }
    }

    /// Converts a value that may not fit, leaving if it does not.
    pub fn checked(&mut self, v: V, repr: Repr, reason: Reason) -> V {
        if self.fits(v, repr) {
            return self.convert(v, repr);
        }
        if repr == Repr::F64
            && let Some(known) = self.env.facts.float(v)
        {
            return known;
        }
        // A boolean never fits, but the check is made on words.
        let v = if self.f.repr(v) == Repr::Bool {
            self.convert(v, Repr::Word)
        } else {
            v
        };
        let from = self.f.repr(v);
        let ty = self.value_ty(v);
        let state = Some(self.state(reason));
        match repr {
            Repr::I32 => {
                let op = Op::CheckInt { zero_sign: true };
                let new = self.add_at(op, [v], Repr::I32, Ty::INT, state);
                self.refine(v, new);
                new
            }
            Repr::F64 => {
                debug_assert_eq!(from, Repr::Word);
                let new = self.add_at(Op::CheckNumber, [v], Repr::F64, Ty::DOUBLE, state);
                self.env.facts.learn_float(v, new);
                new
            }
            Repr::Bool => {
                let word = self.add_at(Op::CheckTy(Ty::BOOL), [v], Repr::Word, Ty::BOOL, state);
                let new = self.convert(word, Repr::Bool);
                self.refine(v, new);
                new
            }
            Repr::Word | Repr::Raw => unreachable!("{ty:?} always fits a word"),
        }
    }

    /// Makes sure a word has one of the types.
    pub fn check_ty(&mut self, v: V, ty: Ty, reason: Reason) -> V {
        let has = self.value_ty(v);
        if has.is(ty) {
            return v;
        }
        let word = self.convert(v, Repr::Word);
        let state = Some(self.state(reason));
        let new = self.add_at(Op::CheckTy(ty), [word], Repr::Word, has.and(ty), state);
        self.refine(v, new);
        new
    }

    /// `new` is what `v` turned out to be: use it wherever `v` is.
    pub fn refine(&mut self, v: V, new: V) {
        // What this says about the word in memory: the same if that is where it
        // came from. Otherwise a number may be there in the other encoding.
        let same_word = matches!(self.defs.get(self.origin(v)), Some((Op::LoadReg(_), _)))
            && self.f.repr(v) == Repr::Word;
        let mut ty = self.value_ty(new);
        if ty.may(Ty::NUMBER) && !(same_word && self.f.repr(new) != Repr::F64) {
            ty = ty.or(Ty::NUMBER);
        }
        if let Some((Op::CheckInt { zero_sign: false }, _)) = self.defs.get(new) {
            ty = Ty::NUMBER; // It accepts doubles.
        }
        for slot in self.env.slots.iter_mut() {
            if slot.v == v {
                slot.v = new;
                slot.ty = slot.ty.and(ty);
            }
        }
        self.env.facts.rename(v, new);
        self.origins.insert(new, v);
    }

    // --- Registers -----------------------------------------------------------------------------

    pub fn code(&self) -> Internal<Code> {
        self.contexts[self.context as usize].code
    }
    /// The slot of a register of the running activation.
    pub fn slot_of(&self, r: usize) -> i32 {
        self.contexts[self.context as usize].base + r as i32
    }
    pub fn read(&mut self, s: i32) -> V {
        let slot = self.env.slot(s);
        if slot.v != NO_VALUE {
            return slot.v;
        }
        if !slot.clean {
            // Never set on the way here, so never really read.
            return self.filler(Repr::Word);
        }
        let v = self.add(Op::LoadReg(s), &[], Repr::Word, slot.ty);
        self.env.set(s, Slot { v, ..slot });
        v
    }
    pub fn reg(&mut self, r: usize) -> V {
        let s = self.slot_of(r);
        self.read(s)
    }
    pub fn write(&mut self, s: i32, v: V) {
        self.env.set(
            s,
            Slot {
                v,
                clean: false,
                ty: Ty::ALL,
            },
        );
    }
    pub fn set_reg(&mut self, r: usize, v: V) {
        let s = self.slot_of(r);
        self.write(s, v);
    }
    /// Makes memory hold a register's value.
    pub fn save(&mut self, s: i32) {
        let slot = self.env.slot(s);
        if slot.v != NO_VALUE && !slot.clean {
            self.effect(Op::StoreReg(s), &[slot.v], None);
            self.env.set(
                s,
                Slot {
                    v: slot.v,
                    clean: true,
                    ty: self.value_ty(slot.v),
                },
            );
        }
    }

    // --- Leaving -----------------------------------------------------------------------------------

    /// Whether a guess at this instruction failed before.
    pub fn failed(&self, reason: Reason) -> bool {
        let key = (self.code().as_cell().as_ptr() as usize, self.pc as u32);
        self.failures
            .get(&key)
            .is_some_and(|f| f & reason as u8 != 0)
    }

    /// The state before this instruction.
    pub fn state(&mut self, reason: Reason) -> S {
        if let Some((_, s)) = self.state.iter().flatten().find(|s| s.0 == reason) {
            return *s;
        }
        let s = self.state_at(self.pc, reason);
        if let Some(free) = self.state.iter_mut().find(|s| s.is_none()) {
            *free = Some((reason, s));
        }
        s
    }

    /// The state with which the interpreter goes on at `pc`.
    fn state_at(&mut self, pc: usize, reason: Reason) -> S {
        let context = &self.contexts[self.context as usize];
        let live = context.analysis.live(pc);
        let (mut regs, mut clean) = (Vec::with_capacity(8), Vec::new());
        for (s, slot) in self.env.live() {
            // The callee and `this` say what an activation is.
            if s >= context.base && !live.has(s - context.base) || slot.v == NO_VALUE {
                continue;
            }
            if !slot.clean {
                regs.push((s, slot.v));
            } else if self.verify {
                clean.push((s, slot.v));
            }
        }
        let context = self.context;
        self.f.states.push(State {
            context,
            pc: pc as u32,
            regs,
            clean,
            fields: Vec::new(),
            reason,
        });
        self.f.states.len() as S - 1
    }

    /// A state that only says where this is.
    pub fn here(&mut self) -> S {
        let (context, pc) = (self.context, self.pc as u32);
        let reason = Reason::Unsupported;
        self.f.states.push(State {
            context,
            pc,
            regs: Vec::new(),
            clean: Vec::new(),
            fields: Vec::new(),
            reason,
        });
        self.f.states.len() as S - 1
    }

    /// Leaves at this instruction: it has never run, or cannot be compiled.
    pub fn exit(&mut self, reason: Reason) {
        let state = Some(self.state(reason));
        self.effect(Op::Exit, &[], state);
        let block = self.cur.take().expect("reachable");
        self.f.blocks[block as usize].cold = true;
        self.f.blocks[block as usize].term = Term::Stop;
    }

    // --- Effects ------------------------------------------------------------------------------------

    fn note_effects(&mut self, effects: &Effects) {
        if let Some(log) = self.effects.last_mut() {
            log.add(effects);
        }
        // This changes most of what is built, so there is no use in finishing a
        // loop that was thought not to do it.
        for b in &self.building {
            if effects.calls && !b.calls || effects.all && !b.all {
                let guess = self.guesses.entry(b.key).or_default();
                guess.effects.calls |= effects.calls;
                guess.effects.all |= effects.all;
                self.again = true;
            }
        }
    }
    /// JavaScript may run here. Values stay in registers.
    pub fn clobber(&mut self) {
        self.env.facts.clobber();
        self.note_effects(&Effects {
            all: true,
            ..Effects::default()
        });
    }
    /// Everything in machine registers is lost.
    pub fn lose_registers(&mut self) {
        self.env.facts = Default::default();
        self.env.fuel = self.constant(Repr::I32, FUEL as u64);
        for i in 0..self.env.slots.len() {
            let slot = self.env.slots[i];
            if slot.v != NO_VALUE && self.constant_of(slot.v).is_none() {
                // What was not saved for the call is not needed any more.
                self.env.slots[i] = if slot.clean {
                    Slot::in_memory(slot.ty)
                } else {
                    Slot::DEAD
                };
            }
        }
        self.note_effects(&Effects {
            calls: true,
            all: true,
            ..Effects::default()
        });
    }
    pub fn wrote(&mut self, base: V, place: Place) {
        let distinct = self.distinct_from(base);
        self.env.facts.wrote(place, distinct);
        let mut effects = Effects::default();
        effects.places.insert(place);
        self.note_effects(&effects);
    }
    /// Which values are certainly another cell than `base`.
    fn distinct_from(&self, base: V) -> impl Fn(V) -> bool + use<> {
        let a = self.constant_of(base);
        // Two new cells are two cells, and neither was there before.
        let is_new = |v: V| matches!(self.defs.get(self.origin(v)), Some((Op::Alloc { .. }, _)));
        let base = self.origin(base);
        let new = is_new(base);
        let others: Vec<V> = (self.env.facts.memory.iter().map(|k| k.base))
            .filter(|&v| {
                let v = self.origin(v);
                v != base && new && (is_new(v) || self.constant_of(v).is_some())
            })
            .collect();
        let constants: Vec<(V, u64)> = self
            .env
            .facts
            .memory
            .iter()
            .filter_map(|k| self.constant_of(k.base).map(|c| (k.base, c)))
            .collect();
        move |v| {
            others.contains(&v) || a.is_some_and(|a| constants.iter().any(|c| c.0 == v && c.1 != a))
        }
    }
    pub fn left_shape(&mut self, shape: u32) {
        self.env.facts.left_shape(shape);
        let mut effects = Effects::default();
        effects.shapes.insert(shape);
        self.note_effects(&effects);
    }

    /// Reads memory, unless what is there is known.
    pub fn load(
        &mut self,
        base: V,
        place: Place,
        width: Width,
        disp: i32,
        repr: Repr,
        ty: Ty,
    ) -> V {
        if let Some(v) = self.env.facts.load(base, NO_VALUE, place) {
            return v;
        }
        let v = self.add(Op::Load(width, disp), &[base], repr, ty);
        self.env.facts.learn(base, NO_VALUE, place, v);
        v
    }

    /// Checks that no prototype has changed since the code was compiled.
    pub fn check_epoch(&mut self) {
        if !self.env.facts.epoch {
            let state = Some(self.state(Reason::Epoch));
            let epoch = self.rt.proto_epoch();
            self.effect(Op::CheckRuntime32(at::RT_EPOCH as u32, epoch), &[], state);
            self.env.facts.epoch = true;
        }
    }

    // --- Calls out -------------------------------------------------------------------------------------

    /// Writes every register that something else may look at, and the frames
    /// of inlined calls. Registers in `extra` matter too.
    pub fn sync(&mut self, extra: &[i32]) {
        let context = &self.contexts[self.context as usize];
        let base = context.base;
        let analysis = context.analysis.clone();
        let next = next_pc(&analysis.code, self.pc);
        let live: Vec<i32> = self
            .env
            .live()
            .map(|(s, _)| s)
            .filter(|&s| {
                s < base
                    || analysis.live(self.pc).has(s - base)
                    || analysis.live(next).has(s - base)
                    || extra.contains(&s)
            })
            .collect();
        live.into_iter().for_each(|s| self.save(s));
        if self.context != 0 {
            self.effect(Op::PushFrames(self.context), &[], None);
        }
    }
    pub fn unsync(&mut self) {
        if self.context != 0 {
            self.effect(Op::PopFrames(self.context), &[], None);
        }
    }

    /// Does the instruction with a helper that may do anything but keeps
    /// machine registers.
    pub fn by_helper(&mut self, helper: Address, name: &'static str) {
        let code = self.code();
        let base = self.contexts[self.context as usize].base;
        let mut defs = Vec::new();
        operands(&code, self.pc, &mut |r, access| {
            if access != Access::Use {
                defs.push(base + r);
            }
        });
        self.sync(&[]);
        let state = Some(self.here());
        self.effect(Op::CallHelper(helper, name), &[], state);
        self.unsync();
        self.clobber();
        defs.into_iter()
            .for_each(|s| self.env.set(s, Slot::in_memory(Ty::ALL)));
    }
    pub fn by_step(&mut self) {
        self.by_helper(Address::of2(native::step), "step");
    }

    /// Ends a call whose callee ran on frames of its own. `result` is the
    /// register it goes to.
    pub fn after_call(&mut self, result: V, r: usize) {
        self.lose_registers();
        self.unsync();
        self.set_reg(r, result);
    }

    // --- Conditions -------------------------------------------------------------------------------------

    /// Goes to `target` when the boolean is `when`, else on.
    pub fn jump_if(
        &mut self,
        condition: V,
        when: bool,
        target: usize,
        out: &mut Vec<(usize, Edge)>,
    ) {
        let analysis = self.contexts[self.context as usize].analysis.clone();
        let target = analysis.block_at[target];
        if let Some(bits) = self.constant_of(condition) {
            if (bits != 0) == when {
                let edge = self.leave();
                out.push((target, edge));
            }
            return;
        }
        let known = self.defs.get(condition).cloned();
        let (yes, no) = self.split(condition);
        let (mut taken, mut on) = if when { (yes, no) } else { (no, yes) };
        if let Some((op, args)) = known {
            self.at_edge(&mut taken, |b| b.assume(&op, &args, when));
            self.at_edge(&mut on, |b| b.assume(&op, &args, !when));
        }
        out.push((target, taken));
        self.enter(on);
    }

    /// Learns from a test having come out as `holds`.
    fn assume(&mut self, op: &Op, args: &[V], holds: bool) {
        match *op {
            Op::Not => {
                if let Some((op, args)) = self.defs.get(args[0]).cloned() {
                    self.assume(&op, &args, !holds);
                }
            }
            Op::Cmp(cc)
                if self.f.repr(args[0]) == Repr::I32 && self.f.repr(args[1]) == Repr::I32 =>
            {
                let cc = if holds { cc } else { negate(cc) };
                let (a, b) = (args[0], args[1]);
                let (ra, rb) = (
                    self.f.values[a as usize].range,
                    self.f.values[b as usize].range,
                );
                let (na, nb) = narrow(cc, ra, rb);
                self.narrow(a, na);
                self.narrow(b, nb);
            }
            Op::IsTy(ty) if self.f.repr(args[0]) == Repr::Word => {
                let has = self.value_ty(args[0]);
                let new = if holds {
                    has.and(ty)
                } else {
                    Ty(has.0 & !ty.0)
                };
                if new != has && new != Ty::NONE && self.constant_of(args[0]).is_none() {
                    // The same bits with a better type.
                    let v = self.add(Op::Refine, &[args[0]], Repr::Word, new);
                    self.refine(args[0], v);
                }
            }
            _ => {}
        }
    }
    fn narrow(&mut self, v: V, range: (i32, i32)) {
        if range != self.f.values[v as usize].range
            && range.0 <= range.1
            && self.constant_of(v).is_none()
        {
            let new = self.add(Op::Refine, &[v], Repr::I32, Ty::INT);
            self.f.values[new as usize].range = range;
            self.refine(v, new);
        }
    }

    /// The function's analysis, for inlining it.
    pub fn analyse(&mut self, code: Internal<Code>) -> Option<Rc<Analysis>> {
        let key = code.as_cell().as_ptr() as usize;
        if let Some(analysis) = self.analyses.get(&key) {
            return Some(analysis.clone());
        }
        let analysis = Rc::new(Analysis::new(code, 0)?);
        self.analyses.insert(key, analysis.clone());
        Some(analysis)
    }
    /// The same for a generator that goes on at `entry`.
    pub fn analyse_from(&mut self, code: Internal<Code>, entry: usize) -> Option<Rc<Analysis>> {
        // No two instructions have the same address.
        let key = &raw const code.instructions[entry] as usize;
        if let Some(analysis) = self.analyses.get(&key) {
            return Some(analysis.clone());
        }
        let analysis = Rc::new(Analysis::new(code, entry)?);
        self.analyses.insert(key, analysis.clone());
        Some(analysis)
    }

    /// Builds the body of an inlined call, whose window is in place, and
    /// returns its result; `None` if it never returns.
    pub fn inline(
        &mut self,
        code: Internal<Code>,
        analysis: Rc<Analysis>,
        window: Reg,
        flags: u32,
        new_target: Value,
        result: Reg,
    ) -> Built<Option<V>> {
        let parent = self.context;
        let p = &self.contexts[parent as usize];
        let base = p.base + window + 2;
        let context = Context {
            parent: Some(parent),
            code,
            analysis,
            base,
            call_pc: self.pc as u32,
            result,
            flags,
            new_target,
            replaces: false,
            args: std::mem::take(&mut self.passing),
            path: path_of(p.path, self.pc, code),
            depth: p.depth + 1,
        };
        let pc = self.pc;
        // An iteration can also end there.
        let next = if flags & frame_flag::ITERATED != 0 {
            pc
        } else {
            next_pc(&p.code, pc)
        };
        self.keep_for_caller(next, base, result);
        self.env
            .slots
            .truncate((base + 2 + code.param_count as i32) as usize);
        self.contexts.push(context);
        self.context = self.contexts.len() as u32 - 1;
        self.returns.push(Vec::new());
        self.inlined += 1;
        let first = self.leave();
        let mut pending = Pending::new();
        pending.insert(
            self.contexts[self.context as usize].analysis.rank[0],
            vec![first],
        );
        self.walk(None, pending, None)?;
        let mut returns = self.returns.pop().expect("pushed above");
        self.context = parent;
        self.pc = pc;
        self.state = [None; 3];
        if returns.is_empty() {
            self.cur = None;
            return Ok(None);
        }
        // The results wait where the callee was.
        for edge in &mut returns {
            edge.env.slots.truncate((base + 1) as usize);
        }
        self.merge_results(returns);
        let v = self.read(base - 2);
        self.env.slots.truncate(base as usize);
        Ok(Some(v))
    }

    /// The caller keeps what it needs from `next` on, or if the call at this
    /// instruction throws. The callee's registers start at `base`.
    pub fn keep_for_caller(&mut self, next: usize, base: i32, result: Reg) {
        let p = &self.contexts[self.context as usize];
        let (own, live) = (p.base, p.analysis.clone());
        let handlers = live.live_in_handlers(self.pc);
        for i in (own + 2)..(base - 2).max(own) + 2 {
            let r = i - 2 - own;
            if (!live.live(next).has(r) || r == result)
                && !handlers.has(r)
                && let Some(slot) = self.env.slots.get_mut(i as usize)
            {
                *slot = Slot::DEAD;
            }
        }
    }

    /// Whether the running activation returns from the function's own frame.
    pub fn is_outermost(&self) -> bool {
        let mut next = self.context;
        while self.contexts[next as usize].replaces {
            next = self.contexts[next as usize]
                .parent
                .expect("made by a tail call");
        }
        next == 0
    }

    /// Goes on with the body of a function that takes over the outermost
    /// frame. Its window has been moved to where the frame's is.
    pub fn inline_tail(&mut self, code: Internal<Code>, analysis: Rc<Analysis>) -> Built {
        let parent = self.context;
        let p = &self.contexts[parent as usize];
        self.contexts.push(Context {
            parent: Some(parent),
            code,
            analysis: analysis.clone(),
            base: 0,
            call_pc: self.pc as u32,
            result: 0,
            flags: 0,
            new_target: Value::UNDEFINED,
            replaces: true,
            args: Vec::new(),
            path: path_of(p.path, self.pc, code),
            depth: p.depth + 1,
        });
        self.env.slots.truncate(2 + code.param_count as usize);
        self.context = self.contexts.len() as u32 - 1;
        self.inlined += 1;
        let first = self.leave();
        let mut pending = Pending::new();
        pending.insert(analysis.rank[0], vec![first]);
        self.walk(None, pending, None)?;
        self.context = parent;
        self.cur = None;
        Ok(())
    }

    pub fn merge_results(&mut self, edges: Vec<Edge>) {
        // Nothing is pruned: slots of callers were when the call began, and
        // the result is above all of the caller's own.
        let context = self.context;
        let bottom = Context {
            base: i32::MAX / 2,
            analysis: self.contexts[context as usize].analysis.clone(),
            code: self.contexts[context as usize].code,
            args: Vec::new(),
            ..*self.contexts.last().expect("the callee's")
        };
        self.contexts.push(bottom);
        self.context = self.contexts.len() as u32 - 1;
        self.merge(edges, 0);
        self.contexts.pop();
        self.context = context;
    }

    /// Goes on as if this were the instruction being built.
    pub fn move_to(&mut self, pc: usize) {
        self.pc = pc;
        self.state = [None; 3];
    }
    pub fn not_inlined(&self, code: Internal<Code>) -> bool {
        self.no_inline.contains(&code)
    }
    pub fn depth(&self) -> u32 {
        self.contexts[self.context as usize].depth
    }
    /// Whether an activation of `code` is being built already.
    pub fn is_active(&self, code: Internal<Code>) -> usize {
        let mut next = Some(self.context);
        let mut count = 0;
        while let Some(c) = next {
            count += (self.contexts[c as usize].code == code) as usize;
            next = self.contexts[c as usize].parent;
        }
        count
    }

    /// Where a derived constructor keeps `this`.
    fn derived_this(&mut self) -> Option<V> {
        use opon_bytecode::unit::ThisPlace;
        let code = self.code();
        match code.function().this_place {
            ThisPlace::Register(r) => Some(self.reg(r as usize)),
            _ => None,
        }
    }

    /// Returns from the activation.
    pub fn ret(&mut self, v: V) -> Built {
        let context = &self.contexts[self.context as usize];
        if self.is_outermost() {
            let derived = self.code().kind == opon_vm::code::FnKind::DerivedConstructor;
            let v = match derived && !self.value_ty(v).is(Ty::OBJECT) {
                true => match self.derived_this() {
                    // Without a result, `this` is it, if `super()` was called.
                    Some(this) if self.value_ty(v).is(Ty::UNDEFINED) => {
                        self.check_ty(this, Ty::ANY, Reason::Unsupported)
                    }
                    // What an implicit constructor got from `super(...)`.
                    _ if self.value_ty(v).may(Ty::OBJECT) => {
                        self.check_ty(v, Ty::OBJECT, Reason::Unsupported)
                    }
                    _ => {
                        self.exit(Reason::Unsupported);
                        return Ok(());
                    }
                },
                false => v,
            };
            let word = self.convert(v, Repr::Word);
            let state = Some(self.state(Reason::Unsupported));
            self.effect(Op::Return, &[word], state);
            let block = self.cur.take().expect("reachable");
            self.f.blocks[block as usize].term = Term::Stop;
            return Ok(());
        }
        let (place, flags) = (context.base - 2, context.flags);
        if flags & frame_flag::ITERATED != 0 {
            return self.end_step(v, place);
        }
        if flags & frame_flag::RESUMED != 0 {
            return self.end_generator(v);
        }
        // A constructor's result counts only when it is an object.
        let constructs = flags & frame_flag::CONSTRUCT != 0 && !self.value_ty(v).is(Ty::OBJECT);
        let v = if !constructs {
            v
        } else if flags & frame_flag::DERIVED != 0 {
            // Without a result, `this` is it, if `super()` was called.
            let this = self.derived_this();
            if !self.value_ty(v).is(Ty::UNDEFINED) || this.is_none() {
                return Err(Refusal::Inlined(self.code()));
            }
            self.check_ty(this.unwrap(), Ty::ANY, Reason::Type)
        } else {
            let this = self.read(place + 1);
            if self.value_ty(v).may(Ty::OBJECT) {
                let (v, this) = (self.convert(v, Repr::Word), self.convert(this, Repr::Word));
                self.add(Op::ObjectOr, &[v, this], Repr::Word, Ty::OBJECT)
            } else {
                this
            }
        };
        self.write(place, v);
        let edge = self.leave();
        self.returns.last_mut().expect("an inlined call").push(edge);
        Ok(())
    }
}

/// Tells a copy of `code` inlined at `pc` apart from all others.
pub fn path_of(path: u64, pc: usize, code: Internal<Code>) -> u64 {
    let callee = code.as_cell().as_ptr() as u64 >> 4;
    (path ^ (pc as u64 + 1) ^ callee << 20).wrapping_mul(0x0000_0100_0000_01B3)
}

/// Backward jumps between two looks at the runtime's fuel.
pub const FUEL: i32 = 10_000;

fn join_repr(a: Repr, b: Repr) -> Repr {
    match (a, b) {
        _ if a == b => a,
        (Repr::I32, Repr::F64) | (Repr::F64, Repr::I32) => Repr::F64,
        _ => Repr::Word,
    }
}

/// Whether every value of a type has a representation; `None` if none does.
fn fits_repr(ty: Ty, repr: Repr) -> Option<bool> {
    let all = match repr {
        Repr::Word => Ty::ALL,
        Repr::I32 => Ty::INT,
        Repr::F64 => Ty::NUMBER,
        Repr::Bool => Ty::BOOL,
        Repr::Raw => return Some(false),
    };
    if ty.is(all) {
        Some(true)
    } else {
        ty.may(all).then_some(false)
    }
}

/// Weakens a guess until a value from the end of the loop fits it.
fn widen(g: &mut SlotGuess, info: ValueInfo, ty: Ty, entry_ty: Ty, attempt: usize) {
    let fits = match g.repr {
        Repr::I32 => ty.is(Ty::INT),
        Repr::F64 => ty.is(Ty::NUMBER),
        Repr::Bool => ty.is(Ty::BOOL),
        Repr::Word | Repr::Raw => ty.is(g.ty),
    };
    if !fits {
        let all = g.ty.or(ty).or(entry_ty);
        g.repr = match g.repr {
            Repr::I32 | Repr::F64 if all.is(Ty::NUMBER) => Repr::F64,
            _ => Repr::Word,
        };
        // Words widen in few steps.
        g.ty = if g.repr == Repr::F64 {
            Ty::DOUBLE
        } else if attempt > 6 {
            Ty::ALL
        } else {
            all
        };
        g.check_entry &= g.repr == Repr::F64;
        g.range = FULL;
    } else if g.repr == Repr::I32 {
        let range = if info.repr == Repr::I32 {
            info.range
        } else {
            FULL
        };
        if range.0 < g.range.0 {
            g.range.0 = [0, -1, i32::MIN]
                .into_iter()
                .find(|&lo| lo <= range.0 && lo < g.range.0)
                .unwrap();
        }
        if range.1 > g.range.1 {
            g.range.1 = i32::MAX;
        }
    }
}

pub fn negate(cc: Cc) -> Cc {
    match cc {
        Cc::Eq => Cc::Ne,
        Cc::Ne => Cc::Eq,
        Cc::Lt => Cc::Ge,
        Cc::Le => Cc::Gt,
        Cc::Gt => Cc::Le,
        Cc::Ge => Cc::Lt,
        Cc::Ult => Cc::Uge,
        Cc::Uge => Cc::Ult,
    }
}

/// Bounds of two ints for which the condition holds.
fn narrow(cc: Cc, a: (i32, i32), b: (i32, i32)) -> ((i32, i32), (i32, i32)) {
    match cc {
        Cc::Lt => (
            (a.0, a.1.min(b.1.saturating_sub(1))),
            (b.0.max(a.0.saturating_add(1)), b.1),
        ),
        Cc::Le => ((a.0, a.1.min(b.1)), (b.0.max(a.0), b.1)),
        Cc::Gt => {
            let (b, a) = narrow(Cc::Lt, b, a);
            (a, b)
        }
        Cc::Ge => {
            let (b, a) = narrow(Cc::Le, b, a);
            (a, b)
        }
        Cc::Eq => {
            let both = (a.0.max(b.0), a.1.min(b.1));
            (both, both)
        }
        _ => (a, b),
    }
}

/// The type of a value at hand.
pub fn ty_of(value: Value) -> Ty {
    use opon_vm::cell::Kind;
    if value.is_int() {
        return Ty::INT;
    }
    if value.is_number() {
        return Ty::DOUBLE;
    }
    match value.kind() {
        Some(Kind::String) => Ty::STRING,
        Some(Kind::Symbol | Kind::BigInt) => Ty::OTHER_CELL,
        Some(Kind::Array) => Ty::ARRAY,
        Some(kind) if kind.is_callable() => Ty::FUNCTION,
        Some(kind) if kind.is_object() => Ty::OTHER_OBJECT,
        Some(_) => Ty::INTERNAL,
        None if value.is_bool() => Ty::BOOL,
        None if value.is_undefined() => Ty::UNDEFINED,
        None if value.is_null() => Ty::NULL,
        None => Ty::INTERNAL,
    }
}
