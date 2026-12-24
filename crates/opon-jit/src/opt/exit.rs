//! Leaving optimized code.
//!
//! Every place where code can leave has a number. Its description says which
//! of the frame's registers memory does not hold yet and where their values
//! are, and which inlined calls are going on. [`leave`] puts everything where
//! baseline code expects it, frames of inlined calls included, and answers
//! where to go on.

use super::alloc::Loc;
use super::build::Context;
use super::emit::{SAVED_FLOATS, SAVED_SPILLS};
use super::ir::*;
use opon_bytecode::isa::Instr;
use opon_vm::code::Code;
use opon_vm::machine::machine;
use opon_vm::native::{self, Inlined};
use opon_vm::object::Internal;
use opon_vm::{Runtime, Value};

type Place = (i32, Loc, Repr);

struct Exit {
    context: u32,
    pc: u32,
    reason: Reason,
    regs: Box<[Place]>,
    clean: Box<[Place]>,
    /// Cells that were not allocated. Fields come by offset.
    cells: Box<[Made]>,
    count: u32,
    /// Leaving here has shown the instruction's cache another shape.
    taught: bool,
}

/// A cell to make on the way out.
pub struct Made {
    pub size: u32,
    pub header: u64,
    pub fields: Vec<Place>,
}

/// The exits of one piece of machine code, which holds this one's address.
pub struct Exits {
    /// The outermost function.
    pub code: Internal<Code>,
    list: Vec<Exit>,
    /// For each activation, the inlined ones around and with it.
    chains: Vec<Box<[Inlined]>>,
    /// Checks at every exit that memory holds what the builder thinks.
    pub verify: bool,
    /// Exits at one place before the guess is given up.
    limit: u32,
    /// Prints every exit.
    trace: bool,
}

/// The inlined activations around and with `context`, outermost first.
pub fn chain(contexts: &[Context], context: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut next = context;
    while let Some(parent) = contexts[next as usize].parent {
        out.push(next);
        next = parent;
    }
    out.reverse();
    out
}

impl Exits {
    pub fn new(contexts: &[Context], verify: bool, limit: u32, trace: bool) -> Box<Exits> {
        let inlined = |c: u32| {
            let c = &contexts[c as usize];
            Inlined {
                code: c.code,
                base: c.base as isize,
                result: c.result as u32,
                call_pc: c.call_pc as usize,
                flags: c.flags,
                new_target: c.new_target,
                replaces: c.replaces,
            }
        };
        let chains = (0..contexts.len() as u32)
            .map(|c| chain(contexts, c).into_iter().map(inlined).collect())
            .collect();
        Box::new(Exits {
            code: contexts[0].code,
            list: Vec::new(),
            chains,
            verify,
            limit,
            trace,
        })
    }
    pub fn address(&self) -> u64 {
        self as *const Exits as u64
    }
    pub fn add(
        &mut self,
        state: &State,
        regs: Vec<Place>,
        clean: Vec<Place>,
        cells: Vec<Made>,
    ) -> u32 {
        self.list.push(Exit {
            context: state.context,
            pc: state.pc,
            reason: state.reason,
            regs: regs.into(),
            clean: clean.into(),
            cells: cells.into(),
            count: 0,
            taught: false,
        });
        self.list.len() as u32 - 1
    }
    /// The code an exit is in.
    fn code_of(&self, exit: &Exit) -> Internal<Code> {
        self.chains[exit.context as usize]
            .last()
            .map_or(self.code, |i| i.code)
    }
}

/// The value that bits stand for.
pub fn boxed(bits: u64, repr: Repr) -> Value {
    match repr {
        Repr::Word | Repr::Raw => Value(bits),
        Repr::I32 => Value::int(bits as i32),
        Repr::Bool => Value::bool(bits & 1 != 0),
        Repr::F64 => Value::double(f64::from_bits(bits)),
    }
}

/// # Safety
/// `save` is what the exit code saved.
unsafe fn read(place: &Place, save: *const u64, cells: &[*mut u8]) -> Value {
    // SAFETY: by the contract; the address of the spill slots is one word of it.
    let bits = unsafe {
        match place.1 {
            Loc::Reg(r) => *save.add(r as usize),
            Loc::Xmm(x) => *save.add(SAVED_FLOATS + x as usize),
            Loc::Spill(s) => *(*save.add(SAVED_SPILLS) as *const u64).add(s as usize),
            Loc::Const(bits) => bits,
            Loc::Cell(n, by) => cells[n as usize] as u64 + by as u64,
            Loc::None => return Value::UNDEFINED,
        }
    };
    boxed(bits, place.2)
}

/// Puts the frame's registers in memory. The verifier goes first.
///
/// # Safety
/// Called from optimized code with what it saved.
unsafe fn materialize(rt: &mut Runtime, save: *const u64, exits: &Exits, exit: &Exit) {
    let base = rt.frame_base();
    // SAFETY: by the contract; the registers are inside the frame, or above it
    // where inlined calls have theirs.
    unsafe {
        if exits.verify {
            check(base, save, exits, exit);
        }
        let mut cells = Vec::new();
        for made in &exit.cells {
            cells.push(rt.make_cell(made.size as usize, made.header));
        }
        for (made, &cell) in exit.cells.iter().zip(&cells) {
            for field in &made.fields {
                let word = read(field, save, &cells);
                if field.0 == 0 {
                    (cell as *mut u32).write(word.0 as u32); // The shape.
                } else {
                    (cell.add(field.0 as usize) as *mut Value).write(word);
                }
            }
        }
        for place in &exit.regs {
            *base.offset(place.0 as isize) = read(place, save, &cells);
        }
    }
}

/// # Safety
/// As `materialize`.
unsafe fn check(base: *mut Value, save: *const u64, exits: &Exits, exit: &Exit) {
    for place in &exit.clean {
        // SAFETY: by the contract.
        let (have, want) = unsafe { (*base.offset(place.0 as isize), read(place, save, &[])) };
        let same = have == want
            || have.is_number() && want.is_number() && {
                let (a, b) = (have.as_number(), want.as_number());
                a == b || a.is_nan() && b.is_nan()
            };
        if !same {
            let name = exits.code_of(exit).name_text();
            eprintln!(
                "optimizer: in {name:?} at {} register {} holds {have:?}, not {want:?} ({:?})",
                exit.pc, place.0, exit.reason
            );
            std::process::abort();
        }
    }
}

/// Leaves at exit `n`. Returns where to go on.
///
/// # Safety
/// Called from the exit code of the machine code that `exits` belongs to.
#[machine]
pub unsafe fn leave(rt: &mut Runtime, save: *const u64, n: u64, exits: *mut Exits) -> *const u8 {
    // SAFETY: machine code keeps its exits; nothing else looks at them now.
    unsafe {
        let exits = &mut *exits;
        exits.list[n as usize].count += 1;
        let exit = &exits.list[n as usize];
        if exits.trace {
            let code = exits.code_of(exit);
            let place = code.position(exit.pc as usize);
            eprintln!(
                "exit {:?} {place:?} at {} {:?}",
                code.name_text(),
                exit.pc,
                exit.reason
            );
        }
        materialize(rt, save, exits, exit);
        let base = rt.frame_base();
        // Which also takes `top` back to where the frame's registers end.
        rt.pop_inlined(&[], exits.code);
        rt.push_inlined(base, &exits.chains[exit.context as usize]);
        let next = rt.resume_at(exit.pc as usize);
        let taught = exit.reason == Reason::Shape && rt.teach(exit.pc as usize);
        if exit.reason == Reason::Callee {
            rt.teach_call(exit.pc as usize);
        }
        if exit.reason != Reason::Unsupported && exit.count >= exits.limit {
            let (code, pc, mut reason) = (exits.code_of(exit), exit.pc, exit.reason);
            if exit.taught || taught {
                // The place's cache knows more shapes now, and maybe all. It is
                // still the best guess.
                reason = Reason::Unsupported;
            }
            super::give_up(exits.code, code, pc, reason);
        } else {
            super::left(exits.code, exit.reason);
        }
        exits.list[n as usize].taught |= taught;
        next
    }
}

/// Lets the runtime do what is due now and then. Returns 0 to go on, or where
/// an exception goes.
///
/// # Safety
/// As `leave`.
#[machine]
pub unsafe fn refuel(rt: &mut Runtime, save: *const u64, n: u64, exits: *const Exits) -> *const u8 {
    // SAFETY: as `leave`.
    unsafe {
        let exits = &*exits;
        let exit = &exits.list[n as usize];
        materialize(rt, save, exits, exit);
        let base = rt.frame_base();
        let chain = &exits.chains[exit.context as usize];
        let top = rt.registers_top();
        rt.push_inlined(base, chain);
        let pc: *const Instr = exits
            .code_of(exit)
            .instructions
            .as_ptr()
            .add(exit.pc as usize);
        let next = native::fuel(rt, pc);
        if next.is_null() {
            rt.pop_inlined(chain, exits.code);
            rt.set_registers_top(top);
        }
        next
    }
}

/// Checks a state without leaving.
///
/// # Safety
/// As `leave`.
#[machine]
pub unsafe fn verify(rt: &mut Runtime, save: *const u64, n: u64, exits: *const Exits) {
    // SAFETY: as `leave`.
    unsafe {
        let exits = &*exits;
        check(rt.frame_base(), save, exits, &exits.list[n as usize]);
    }
}
