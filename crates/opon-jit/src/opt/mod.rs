//! The optimizing tier: hot functions compiled from SSA built with what
//! baseline code has learned about their types.
//!
//! See `docs/architecture.md` for an overview, `build` for how the graph is
//! made, `exit` for how code gives up a guess. A function can have several
//! pieces of optimized code: one for calls, and one for each loop it was
//! running when it became hot.

mod access;
mod alloc;
mod build;
mod bytecode;
mod calls;
mod create;
#[cfg(target_arch = "x86_64")]
mod emit;
#[cfg(target_arch = "aarch64")]
#[path = "../a64/emit.rs"]
mod emit;
mod env;
mod escape;
mod exit;
mod hosted;
mod ir;
mod iterate;
mod ops;
mod pass;
mod text;

use crate::clock::{Clock, thread_time};
use crate::memory::{Block, CodeMemory};
use crate::tiers::{Compiled, Shared};
use build::{Builder, Failures, Refs, Refusal};
pub use bytecode::jump_target;
use ir::Reason;
use opon_bytecode::isa::{Instr, Op};
use opon_vm::Runtime;
use opon_vm::cell::Kind;
use opon_vm::code::{Callees, Code};
use opon_vm::function::js;
use opon_vm::heap::Marker;
use opon_vm::object::Internal;
use std::cell::RefCell;
use std::rc::Rc;

/// Rounds of a loop in baseline code before a function that has been optimized
/// before is again, times ten.
const HOT: u32 = 1500;
/// What compiling one instruction takes, in instructions that baseline code runs
/// in the same time. A function is optimized when its baseline code has taken
/// about as long as optimizing it will: whether it goes on being hot is not
/// known, and so nothing ever costs more than twice what was best.
const COST: u32 = 4000;
/// Times a guess may fail before the code is made again without it.
const EXITS: u32 = 20;
/// Pieces of code made for one function, ever.
const MAX_COMPILES: usize = 14;
/// Processor time that compiling may take: this much, in microseconds, and one
/// part in `SHARE` of all the time used so far. What is refused asks again after
/// as many calls or rounds, so that the hottest functions ask most often. Large
/// programs run many functions a little, which is not worth what it costs.
const ALLOWANCE: u64 = 3_000;
const SHARE: u64 = 4;
/// Larger functions stay in baseline code.
const MAX_INSTRUCTIONS: usize = 3000;

#[derive(Clone, Copy)]
pub struct Config {
    pub enabled: bool,
    pub hot: u32,
    exits: u32,
    verify: bool,
    dump: bool,
    trace: bool,
    pub time: bool,
    map: bool,
    /// Compile everything this many times: to find out what compiling costs.
    repeat: u32,
    /// Compile whatever is hot: the threshold was asked for.
    unlimited: bool,
    cost: u32,
}

impl Config {
    /// `OPON_JIT_OPT=0` turns the tier off, `OPON_JIT_OPT_HOT=n` optimizes
    /// after `n` calls and loop rounds, `OPON_JIT_EXITS=n` gives up a guess
    /// after `n` failures, `OPON_JIT_VERIFY=1` checks the frame at every
    /// check, `OPON_JIT_MAP=file` lists all code, `OPON_JIT_DUMP=1` prints what is compiled, `OPON_JIT_TRACE=1` every
    /// exit, `OPON_JIT_REPEAT=n` compiles everything `n` times over.
    pub fn from_env() -> Config {
        let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u32>().ok());
        Config {
            enabled: number("OPON_JIT_OPT") != Some(0),
            hot: number("OPON_JIT_OPT_HOT").unwrap_or(HOT).max(1),
            exits: number("OPON_JIT_EXITS").unwrap_or(EXITS).max(1),
            verify: number("OPON_JIT_VERIFY").is_some_and(|n| n != 0),
            dump: number("OPON_JIT_DUMP").is_some_and(|n| n != 0),
            trace: number("OPON_JIT_TRACE").is_some_and(|n| n != 0),
            time: number("OPON_JIT_TIME").is_some_and(|n| n != 0),
            map: std::env::var_os("OPON_JIT_MAP").is_some(),
            repeat: number("OPON_JIT_REPEAT").unwrap_or(1),
            cost: number("OPON_JIT_COST").unwrap_or(COST),
            unlimited: number("OPON_JIT_OPT_HOT").is_some(),
        }
    }
}

impl Config {
    /// Adds a line to the file `OPON_JIT_MAP` about new code: its address and size
    /// in hexadecimal, the tier, and what it was made from. For profilers.
    pub fn note_code(&self, code: &Code, tier: &str, address: *const u8, size: usize) {
        use std::io::Write;
        if !self.map {
            return;
        }
        let path = std::env::var_os("OPON_JIT_MAP").expect("asked before");
        let file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(path);
        let (line, column) = code.position(0);
        let n = code.instructions.len();
        if let Ok(mut file) = file {
            let name = code.name_text();
            let at = address as usize;
            let _ = writeln!(file, "{at:x} {size:x} {tier} {name:?} {line}:{column} {n}");
        }
    }
}

/// More than a counter ever gets through.
const NEVER: u32 = u32::MAX;

impl Config {
    /// Calls, or rounds of the loop that starts at `pc`, before optimizing.
    pub fn heat(&self, code: &Code, pc: usize) -> u32 {
        self.heat_for(code, pc, code.instructions.len())
    }

    /// The same for a function that compiling makes `size` instructions of.
    fn heat_for(&self, code: &Code, pc: usize, size: usize) -> u32 {
        if !self.enabled {
            return NEVER;
        }
        if self.unlimited {
            return if pc == 0 { calls(self.hot) } else { self.hot };
        }
        let all = &code.instructions;
        let end = if pc == 0 {
            all.len()
        } else {
            // Up to the last jump back.
            let back = |i: usize| jump_target(all[i], i) == Some(pc);
            (pc..all.len()).rev().find(|&i| back(i)).unwrap_or(pc) + 1
        };
        // How long one time takes: calls and new objects are more than others.
        // What stops there would do little else than enter the code and leave it
        // again. Loops inside that do not stop are worth it.
        let stops = |i: &Instr| matches!(i.op(), Op::Yield | Op::Await | Op::InitialYield);
        if all[pc..end].iter().any(stops) {
            return NEVER;
        }
        let round: usize = all[pc..end]
            .iter()
            .map(|i| if is_slow(i.op()) { 8 } else { 1 })
            .sum();
        let cost = self.cost as u64 * size as u64;
        (cost / round.max(1) as u64).clamp(300, 100_000) as u32
    }
}

/// What the tier knows about a function. Part of `Compiled`.
#[derive(Default)]
pub struct Optimized {
    pieces: Vec<Piece>,
    /// Given up, but maybe still running.
    dead: Vec<Piece>,
    failures: Failures,
    /// Entries for which there will be no code.
    refused: Vec<usize>,
    /// Entries for which `expected_size` has been asked.
    weighed: Vec<usize>,
    compiles: usize,
}

/// Machine code for one entry.
struct Piece {
    entry: usize,
    address: *const u8,
    refs: Refs,
    _exits: Box<exit::Exits>,
    _block: Block,
}

impl Optimized {
    pub fn trace(&self, marker: &mut Marker) {
        self.pieces
            .iter()
            .chain(&self.dead)
            .for_each(|p| p.refs.trace(marker));
    }
}

/// Whether baseline code takes several times longer for an instruction than for
/// most: it calls something, or makes an object.
fn is_slow(op: Op) -> bool {
    use Op::*;
    matches!(
        op,
        Call | TailCall
            | CallSpread
            | New
            | NewSpread
            | SuperCall
            | NewObject
            | NewObjectLiteral
            | NewArray
            | NewClosure
            | NewClass
            | NewScope
            | CopyScope
            | Concat
            | Runtime
            | GetIterator
            | IterNext
            | ForInStart
            | ForInNext
            | InstanceOf
            | In
    )
}

/// About how many instructions compiling a function reads, with the callees that
/// `calls` will build in place, going by what its calls have seen so far.
/// `calls` counts those looked at, which are not many.
fn expected_size(code: Internal<Code>, depth: u32, calls: &mut u32) -> usize {
    let mut size = code.instructions.len();
    if depth >= calls::MAX_DEPTH {
        return size;
    }
    for (pc, i) in code.instructions.iter().enumerate() {
        if !matches!(i.op(), Op::Call | Op::TailCall | Op::New) || *calls >= 60 {
            continue;
        }
        let callee = match Callees::read(code.instructions[pc + 1]) {
            Callees::One(f) if f.kind() == Kind::Function => Some(js(f).code),
            Callees::Closures(code) if !code.is_hosted() => Some(code),
            _ => None,
        };
        if let Some(callee) = callee
            && callee.instructions.len() <= calls::MAX_INLINE
            && callee != code
        {
            *calls += 1;
            size += expected_size(callee, depth + 1, calls);
        }
    }
    size
}

fn compiled(code: &mut Code) -> Option<&mut Compiled> {
    code.jit.as_mut()?.as_any().downcast_mut::<Compiled>()
}

/// Optimizes a function for entry at `pc`, unless that has been done. Returns
/// the address to go on at, or null.
pub fn optimize(
    rt: &mut Runtime,
    mut code: Internal<Code>,
    pc: usize,
    config: Config,
    memory: &Rc<RefCell<CodeMemory>>,
    shared: Shared,
) -> *const u8 {
    let this = code;
    let Some(state) = compiled(&mut code) else {
        return std::ptr::null();
    };
    let counter = state.counters.of(pc);
    if let Some(piece) = state.optimized.pieces.iter().find(|p| p.entry == pc) {
        if pc != 0 {
            // Entered at once whenever the loop is, but for one that throws all
            // the time: baseline code goes on after an exception.
            let throws = rt.take_unwound();
            counter.set(if throws { config.hot / 10 + 1 } else { 1 });
        }
        return piece.address;
    }
    counter.set(config.heat(&state.code, pc));
    let o = &mut state.optimized;
    let is_hopeless = o.refused.contains(&pc)
        || o.compiles >= MAX_COMPILES
        || code_is_large(&state.code)
        || memory.borrow().is_refused();
    if is_hopeless {
        counter.set(NEVER);
        return std::ptr::null();
    }
    if !config.unlimited && !o.weighed.contains(&pc) {
        // Callees that are built in place take time to compile, too. Which they
        // are is known only now.
        o.weighed.push(pc);
        let own = config.heat(&state.code, pc);
        let size = expected_size(this, 0, &mut 0);
        let all = config.heat_for(&state.code, pc, size);
        if all > own + own / 4 {
            counter.set(all - own);
            return std::ptr::null();
        }
    }
    if !config.unlimited && is_over_budget() {
        counter.set(counter.get() / 4 + 1);
        return std::ptr::null();
    }
    o.compiles += 1;
    // Taken out, as compiling looks at the code's caches.
    let failures = std::mem::take(&mut o.failures);
    let started = Clock::new();
    let mut piece = compile(rt, code, pc, &failures, config, memory, shared);
    for _ in 1..config.repeat {
        piece = compile(rt, code, pc, &failures, config, memory, shared);
    }
    SPENT.set(SPENT.get() + started.elapsed().as_micros() as u64);
    let state = compiled(&mut code).expect("there was some");
    state.optimized.failures = failures;
    match piece {
        Some(piece) => {
            let address = piece.address;
            state.optimized.pieces.push(piece);
            if pc == 0 {
                code.entry = address;
            } else {
                state.counters.of(pc).set(1);
            }
            address
        }
        None => {
            state.optimized.refused.push(pc);
            std::ptr::null()
        }
    }
}

thread_local! {
    /// Microseconds of compiling on this thread.
    static SPENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn is_over_budget() -> bool {
    let spent = SPENT.get();
    spent > ALLOWANCE && spent - ALLOWANCE > thread_time().as_micros() as u64 / SHARE
}

fn code_is_large(code: &Internal<Code>) -> bool {
    code.instructions.len() > MAX_INSTRUCTIONS
}

fn compile(
    rt: &mut Runtime,
    code: Internal<Code>,
    pc: usize,
    failures: &Failures,
    config: Config,
    memory: &Rc<RefCell<CodeMemory>>,
    shared: Shared,
) -> Option<Piece> {
    let started = config.time.then(Clock::new);
    let elapsed = || {
        started
            .as_ref()
            .map_or(std::time::Duration::ZERO, Clock::elapsed)
    };
    let mut no_inline = Vec::new();
    let mut graph = loop {
        match Builder::build(rt, code, pc, failures, &no_inline, config.verify) {
            Ok(graph) => break graph,
            Err(Refusal::Inlined(callee)) if no_inline.len() < 20 => no_inline.push(callee),
            Err(why) => {
                if config.dump {
                    eprintln!("-- {:?} at {pc}: not optimized: {why:?}", code.name_text());
                }
                return None;
            }
        }
    };
    if config.dump {
        let (line, column) = code.position(0);
        eprintln!("-- {:?} at {pc} ({line}:{column})", code.name_text());
        code.instructions
            .iter()
            .enumerate()
            .for_each(|(i, x)| eprintln!("{i:5} {x:?}"));
    }
    if config.dump && std::env::var("OPON_JIT_DUMP").is_ok_and(|v| v == "2") {
        eprintln!("as built:\n{}", graph.f);
    }
    let built = elapsed();
    pass::optimize(&mut graph.f);
    let improved = elapsed();
    if config.dump {
        eprintln!("{}", graph.f);
    }
    let allocation = alloc::allocate(&graph.f)?;
    let allocated = elapsed();
    let mut exits = exit::Exits::new(&graph.contexts, config.verify, config.exits, config.trace);
    let free_list = |size: usize| rt.free_list(size);
    let emitted = emit::emit(&graph, &allocation, &mut exits, shared, &free_list)?;
    let block = CodeMemory::install(memory, &emitted.code)?;
    // SAFETY: an offset inside the block.
    let address = unsafe { block.ptr.add(emitted.entry) } as *const u8;
    config.note_code(&code, "opt", address, emitted.code.len());
    if config.time {
        let us = |d: std::time::Duration| d.as_micros();
        let (values, blocks) = (graph.f.values.len(), graph.f.blocks.len());
        eprintln!(
            "optimized {:?} at {pc}: {values} values, {blocks} blocks, {} bytes, us: build {} improve {} allocate {} emit {}",
            code.name_text(),
            emitted.code.len(),
            us(built),
            us(improved - built),
            us(allocated - improved),
            us(elapsed() - allocated),
        );
    }
    if config.dump {
        let values = graph.f.values.len();
        let (bytes, time) = (emitted.code.len(), elapsed());
        eprintln!("-- {bytes} bytes at {address:p}, {values} values, {time:?}");
        if let Ok(path) = std::env::var("OPON_JIT_DUMP_CODE") {
            let _ = std::fs::write(path, &emitted.code);
        }
    }
    Some(Piece {
        entry: pc,
        address,
        refs: graph.refs,
        _exits: exits,
        _block: block,
    })
}

/// Calls before a function is optimized, given the rounds of loops. What is
/// called does more than one round.
pub fn calls(hot: u32) -> u32 {
    hot / 5 + 1
}

/// Lets baseline code ask sooner than if the function had not been optimized
/// before. `again` are loops that are not to be entered at once.
fn ask_soon(state: &Compiled, again: bool) {
    let counters = &state.counters;
    let soon = state.hot / 10 + 1;
    for (_, rounds) in &counters.loops {
        let left = rounds.get();
        if left > soon && left < NEVER / 2 || left == 1 && again {
            rounds.set(soon);
        }
    }
    if counters.calls.get() < NEVER / 2 {
        let calls = counters.calls.get().min(calls(state.hot) / 10 + 1);
        counters.calls.set(calls);
    }
}

/// Code left at a place that is not worth compiling again for. If it was not
/// for a guess, a loop may do the same in every round.
fn left(mut code: Internal<Code>, reason: Reason) {
    if let Some(state) = compiled(&mut code) {
        ask_soon(state, reason == Reason::Unsupported);
    }
}

/// A guess at instruction `pc` of `place`, inlined into `code` or `code`
/// itself, failed too often: forgets the code made with it.
fn give_up(mut code: Internal<Code>, place: Internal<Code>, pc: u32, reason: Reason) {
    let entry = {
        let Some(state) = compiled(&mut code) else {
            return;
        };
        let key = (place.as_cell().as_ptr() as usize, pc);
        *state.optimized.failures.entry(key).or_default() |= reason as u8;
        let pieces = std::mem::take(&mut state.optimized.pieces);
        // They may be running, further down the stack or right now.
        state.optimized.dead.extend(pieces);
        ask_soon(state, true);
        state.entry
    };
    code.entry = entry;
}
