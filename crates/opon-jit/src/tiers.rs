//! The two compiling tiers as the runtime sees them, on any processor. What
//! depends on it is in `crate::machine`.

use crate::clock::Clock;
use crate::machine;
use crate::memory::{Block, CodeMemory};
use crate::opt::{self, Config, Optimized};
use opon_vm::Runtime;
use opon_vm::code::Code;
use opon_vm::machine::Address;
use opon_vm::native::{Jit, JitData, Stubs};
use opon_vm::object::{Internal, Object};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Larger functions stay in the interpreter.
const MAX_INSTRUCTIONS: usize = 50_000;

/// Code shared by all functions, jumped to with addresses in registers.
#[derive(Clone, Copy)]
pub struct Shared {
    /// Goes on at an address with the newest frame. Back ends say where these
    /// expect what they are given.
    pub resume: *const u8,
    /// Returns a value to the caller's frame, which is the newest, when the
    /// usual way does not do.
    pub ret: *const u8,
    /// Leaves with a value as the result of the entry frame, the newest.
    pub entry_ret: *const u8,
    /// See `Stubs::deliver`.
    pub deliver: *const u8,
    /// Does what `native::iterate_at` does, but quicker for most steps of a
    /// generator. May be that function itself.
    pub iterate: Address,
}

pub struct Baseline {
    config: Config,
    memory: Rc<RefCell<CodeMemory>>,
    /// Made with the first function: executable memory takes longer to set up
    /// than many a program to run. The block keeps the stubs mapped.
    entry: Option<(Shared, Block)>,
}

impl Baseline {
    /// Also returns the stubs that are there from the start.
    pub fn new() -> (Baseline, Stubs) {
        let baseline = Baseline {
            config: Config::from_env(),
            memory: Rc::new(RefCell::new(CodeMemory::new(machine::UNWIND_INFO))),
            entry: None,
        };
        let stubs = Stubs {
            cold: machine::cold as *const () as *const u8,
            ..Stubs::default()
        };
        (baseline, stubs)
    }

    /// The shared code, which is made now if it is not there yet.
    fn shared(&mut self, rt: &mut Runtime) -> Option<Shared> {
        if self.entry.is_none() {
            let (shared, stubs, block) = machine::make_stubs(&self.memory)?;
            rt.set_stubs(stubs);
            self.entry = Some((shared, block));
        }
        self.entry.as_ref().map(|e| e.0)
    }
}

/// A function compiled by the baseline tier.
pub struct Made {
    pub code: Vec<u8>,
    /// Where each instruction starts.
    pub entries: Vec<u32>,
    /// Where callees return to, by the call.
    pub returns: Vec<(u32, u32)>,
    /// Code whose address the machine code contains.
    pub callees: Vec<Internal<Code>>,
    /// Native functions that it compares callees with.
    pub natives: Vec<Object>,
}

impl Jit for Baseline {
    fn compile(&mut self, rt: &mut Runtime, mut code: Internal<Code>) -> bool {
        if code.instructions.len() > MAX_INSTRUCTIONS {
            return false;
        }
        if self.memory.borrow().is_refused() {
            return false;
        }
        let Some(shared) = self.shared(rt) else {
            return false;
        };
        let hot = self.config.hot;
        let started = self.config.time.then(Clock::new);
        let counters = Counters::new(&code, &self.config);
        let Some(made) = machine::compile(code, shared, &counters) else {
            return false;
        };
        let Some(block) = CodeMemory::install(&self.memory, &made.code) else {
            return false;
        };
        if let Some(started) = started {
            let (n, bytes) = (code.instructions.len(), made.code.len());
            let us = started.elapsed().as_micros();
            eprintln!(
                "compiled {:?}: {n} instructions, {bytes} bytes, {us} us",
                code.name_text()
            );
        }
        self.config
            .note_code(&code, "base", block.ptr, made.code.len());
        code.native = block.ptr;
        code.entry = block.ptr;
        code.native_entries = made.entries.into_boxed_slice();
        code.native_returns = made.returns.into_boxed_slice();
        code.jit = Some(Box::new(Compiled {
            code,
            entry: block.ptr,
            _block: block,
            callees: made.callees,
            natives: made.natives,
            counters,
            hot,
            optimized: Optimized::default(),
        }));
        true
    }

    fn optimize(&mut self, rt: &mut Runtime, code: Internal<Code>, pc: usize) -> *const u8 {
        if !self.config.enabled {
            return std::ptr::null();
        }
        let Some(shared) = self.shared(rt) else {
            return std::ptr::null();
        };
        opt::optimize(rt, code, pc, self.config, &self.memory, shared)
    }
}

/// What is left before a function is optimized: calls, and for each loop, by
/// the instruction it starts at, rounds. They are apart so that none always
/// gets there first. A loop that has optimized code has one round left at all
/// times, so that the code is entered whenever the loop is.
pub struct Counters {
    pub calls: Box<Cell<u32>>,
    pub loops: Box<[(u32, Cell<u32>)]>,
}
impl Counters {
    fn new(code: &Code, config: &Config) -> Counters {
        let back = code.instructions.iter().enumerate().filter_map(|(pc, &i)| {
            let target = opt::jump_target(i, pc)?;
            (target <= pc).then_some(target as u32)
        });
        let mut starts: Vec<u32> = back.collect();
        starts.sort_unstable();
        starts.dedup();
        Counters {
            calls: Box::new(Cell::new(config.heat(code, 0))),
            loops: starts
                .into_iter()
                .map(|pc| (pc, Cell::new(config.heat(code, pc as usize))))
                .collect(),
        }
    }
    /// The one for entering at an instruction: the start or a loop.
    pub fn of(&self, pc: usize) -> &Cell<u32> {
        let found = self.loops.binary_search_by_key(&(pc as u32), |l| l.0);
        found.map_or(&self.calls, |i| &self.loops[i].1)
    }
}

/// What `Code::jit` holds.
pub struct Compiled {
    pub code: Internal<Code>,
    /// Where baseline code is called.
    pub entry: *const u8,
    _block: Block,
    /// Code whose address the machine code contains.
    callees: Vec<Internal<Code>>,
    /// Native functions that it compares callees with.
    natives: Vec<Object>,
    pub counters: Counters,
    pub hot: u32,
    pub optimized: Optimized,
}
impl JitData for Compiled {
    fn trace(&self, marker: &mut opon_vm::heap::Marker) {
        self.callees.iter().for_each(|c| marker.mark(c.as_cell()));
        self.natives.iter().for_each(|&f| marker.value(f.into()));
        self.optimized.trace(marker);
    }
    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
