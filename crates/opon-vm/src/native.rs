//! The interface between the interpreter and machine code.
//!
//! Machine code works on interpreter frames: every value is in the frame's
//! registers whenever an instruction starts, so control can pass between the
//! two at any instruction. One Rust call into machine code (`Stubs::enter`)
//! runs any number of frames: compiled calls and returns push and pop
//! interpreter frames and *jump*. It ends by jumping to one of two exits.
//!
//! Helpers called from machine code are declared with `#[machine]` (see
//! `crate::machine`). They return 0 to go on with the next
//! instruction, or an address to jump to, after which the register base is
//! reloaded from the newest frame.
//!
//! **Returns.** Everything a return needs is in the caller's frame: machine
//! code pops its frame and goes on at `Frame::native_pc`, with the result in
//! `rax`. The native stack only helps the processor guess that address. Calls
//! are made with `call`, and a return uses `ret` if the address on the native
//! stack is the one in the frame, which it is unless something unusual
//! happened: an exception, a generator, a part run by the interpreter. Then
//! the native stack is reset, which loses nothing but the guesses. How deep it
//! grows is bounded by `Runtime::frame_limit`, which moves with the resets.
//! On ARM64 calls take no native stack, any address can be returned to, and the
//! limit stays where the frames end.

use crate::builtins;
use crate::cell::{Kind, flag};
use crate::code::{Callees, Code, Ic};
use crate::function::js;
use crate::hosted::Method;
use crate::interp::{Frame, LINKAGE, frame_flag};
use crate::iterate::Stepper;
use crate::machine::{Address, Fn2, machine};
use crate::object::{Internal, Object};
use crate::promise::{Coroutine, CoroutineState, GeneratorData};
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::value::Value;
use opon_bytecode::isa::{Instr, Op, seen};
use std::mem::offset_of;

/// Calls plus backward jumps after which code is compiled.
pub const HOT: u32 = 200;

/// Calls between resets of the native stack; each takes 16 bytes of it.
pub const LINKED_CALLS: usize = 4096;

/// Inlined calls inside each other in optimized code, and registers they may
/// use past the end of the frame they are part of.
pub const MAX_INLINED: usize = 8;
pub const SPARE_REGISTERS: usize = 1024;

/// What the JIT keeps with a function's code.
pub trait JitData {
    /// Visits every cell that machine code refers to.
    fn trace(&self, marker: &mut crate::heap::Marker);
    fn as_any(&mut self) -> &mut dyn std::any::Any;
}

/// Compiles code. Implemented by `opon-jit`.
pub trait Jit {
    /// Sets `native`, `native_entries` and `jit` of `code`. Returns false if
    /// it cannot be compiled.
    fn compile(&mut self, rt: &mut Runtime, code: Internal<Code>) -> bool;
    /// Makes better machine code for a hot function from what baseline code
    /// has learned, to be entered at `pc`. Returns where, or null. The newest
    /// frame runs the code and all its registers are in memory.
    fn optimize(&mut self, rt: &mut Runtime, code: Internal<Code>, pc: usize) -> *const u8;
}

/// Entry and exits of machine code.
#[derive(Clone, Copy)]
pub struct Stubs {
    /// Sets up the fixed registers and jumps to the address. Returns 0 after
    /// `go_on`, 1 after `returned` and 2 if the entry frame returned the value
    /// in `Runtime::native_value`.
    pub enter: Option<Fn2<*mut Runtime, *const u8, u64>>,
    /// Leaves for the interpreter to go on with the newest frame.
    pub go_on: *const u8,
    /// Leaves because the entry frame is gone; see `native_result`.
    pub returned: *const u8,
    /// The first `Code::entry`. Calls `cold_entry`.
    pub cold: *const u8,
    /// Gives `Runtime::native_value` to the newest frame, as if a callee had
    /// returned it to `Frame::native_pc`.
    pub deliver: *const u8,
    // Routines for machine code to call; see `stubs` in `opon-jit`.
    pub truth: *const u8,
    pub equal: *const u8,
    pub get: *const u8,
    pub get_keyed: *const u8,
    pub put: *const u8,
    pub put_keyed: *const u8,
    pub unit: *const u8,
    pub concat: *const u8,
    pub next_in_map: *const u8,
    pub next_in_set: *const u8,
    /// Where the free lists for cells of 32 and of 48 bytes start, for `concat`.
    pub cells_32: *const u8,
    pub cells_48: *const u8,
}
impl Default for Stubs {
    fn default() -> Stubs {
        let null = std::ptr::null();
        Stubs {
            enter: None,
            go_on: null,
            returned: null,
            deliver: null,
            cold: null,
            truth: null,
            equal: null,
            get: null,
            get_keyed: null,
            put: null,
            put_keyed: null,
            unit: null,
            concat: null,
            next_in_map: null,
            next_in_set: null,
            cells_32: null,
            cells_48: null,
        }
    }
}

/// Offsets that machine code uses.
pub mod layout {
    use super::*;
    pub const RT_FRAME: usize = offset_of!(Runtime, frame);
    pub const RT_TOP: usize = offset_of!(Runtime, top);
    pub const RT_REALM: usize = offset_of!(Runtime, realm);
    pub const RT_FUEL: usize = offset_of!(Runtime, fuel);
    /// `Shared::entries`, its only field.
    pub const RT_SHARED: usize = offset_of!(Runtime, shared);
    const STUBS: usize = offset_of!(Runtime, stubs);
    pub const RT_TRUTH: usize = STUBS + offset_of!(Stubs, truth);
    pub const RT_EQUAL: usize = STUBS + offset_of!(Stubs, equal);
    pub const RT_GET: usize = STUBS + offset_of!(Stubs, get);
    pub const RT_GET_KEYED: usize = STUBS + offset_of!(Stubs, get_keyed);
    pub const RT_PUT: usize = STUBS + offset_of!(Stubs, put);
    pub const RT_PUT_KEYED: usize = STUBS + offset_of!(Stubs, put_keyed);
    pub const RT_UNIT: usize = STUBS + offset_of!(Stubs, unit);
    pub const RT_CONCAT: usize = STUBS + offset_of!(Stubs, concat);
    pub const RT_NEXT_IN_MAP: usize = STUBS + offset_of!(Stubs, next_in_map);
    pub const RT_NEXT_IN_SET: usize = STUBS + offset_of!(Stubs, next_in_set);
    pub const RT_CELLS_32: usize = STUBS + offset_of!(Stubs, cells_32);
    pub const RT_CELLS_48: usize = STUBS + offset_of!(Stubs, cells_48);
    /// A pointer to the strings of one Latin-1 character each.
    pub const RT_CHARS: usize = offset_of!(Runtime, char_strings);
    pub const RT_EPOCH: usize = offset_of!(Runtime, proto_epoch);
    pub const RT_FRAME_LIMIT: usize = offset_of!(Runtime, frame_limit);
    pub const RT_FRAMES_END: usize = offset_of!(Runtime, frames_end);
    pub const RT_TOP_LIMIT: usize = offset_of!(Runtime, top_limit);
    pub const RT_NATIVE_VALUE: usize = offset_of!(Runtime, native_value);
    pub const RT_INDEXED: usize = offset_of!(Runtime, indexed_prototypes);
    pub const RT_ITERATION: usize = offset_of!(Runtime, array_iteration_patched);
    pub const VIEW: usize = crate::typed_array::VIEW_OFFSET;
    pub const FRAME_SIZE: usize = size_of::<Frame>();
    pub const FRAME_CODE: usize = offset_of!(Frame, code);
    pub const FRAME_BASE: usize = offset_of!(Frame, base);
    pub const FRAME_FLAGS: usize = offset_of!(Frame, flags);
    pub const FRAME_RESULT: usize = offset_of!(Frame, result);
    pub const FRAME_NATIVE_PC: usize = offset_of!(Frame, native_pc);
    pub const FRAME_PC: usize = offset_of!(Frame, pc);
    pub const FRAME_NEW_TARGET: usize = offset_of!(Frame, new_target);
    pub const FRAME_ARGS: usize = offset_of!(Frame, args);
    pub const FRAME_ARGC: usize = offset_of!(Frame, argc);
    const _: () = assert!(FRAME_FLAGS == FRAME_RESULT + 4 && FRAME_RESULT.is_multiple_of(8));
    const DATA: usize = crate::object::INTERNAL_DATA;
    pub const FRAME_COROUTINE: usize = offset_of!(Frame, coroutine);
    /// From a generator object: its coroutine.
    pub const GENERATOR_COROUTINE: usize =
        crate::object::NATIVE_DATA + offset_of!(GeneratorData, coroutine);
    /// From the address of a coroutine.
    pub const COROUTINE_STATE: usize = DATA + offset_of!(Coroutine, state);
    pub const COROUTINE_CODE: usize = DATA + offset_of!(Coroutine, code);
    pub const COROUTINE_PC: usize = DATA + offset_of!(Coroutine, pc);
    pub const COROUTINE_NEW_TARGET: usize = DATA + offset_of!(Coroutine, new_target);
    pub const COROUTINE_RESUME: usize = DATA + offset_of!(Coroutine, resume_register);
    pub const COROUTINE_RAW_THROW: usize = DATA + offset_of!(Coroutine, raw_throw);
    pub const COROUTINE_RAW_RESULT: usize = DATA + offset_of!(Coroutine, raw_result);
    /// The address of the first saved register: the callee, `LINKAGE` before the
    /// frame's own.
    pub const COROUTINE_REGISTERS: usize = DATA + offset_of!(Coroutine, registers);
    pub const COROUTINE_ARG_COUNT: usize = DATA + offset_of!(Coroutine, args) + 8;
    // A boxed slice is its address, then its length.
    const _: () = {
        let slice = std::ptr::slice_from_raw_parts(std::ptr::without_provenance::<Value>(8), 3);
        // SAFETY: two words, and the first is no address of anything.
        let words = unsafe { std::mem::transmute::<*const [Value], [usize; 2]>(slice) };
        assert!(words[0] == 8 && words[1] == 3 && size_of::<Box<[Value]>>() == 16);
    };
    pub const YIELDED: u8 = CoroutineState::Yielded as u8;
    pub const RUNNING: u8 = CoroutineState::Running as u8;
    pub const LINKAGE: usize = crate::interp::LINKAGE;
    /// What a `yield` gets in its second register when `next` goes on with it.
    pub const RESUMED_BY_NEXT: Value = Value::int(opon_bytecode::isa::resume::NEXT);
    /// From the address in `Runtime::realm`: `next` of generators.
    pub const REALM_GENERATOR_NEXT: usize =
        DATA + crate::realm::intrinsic_offset(crate::realm::Intrinsic::GeneratorNext);
    pub const CODE_NATIVE: usize = DATA + offset_of!(Code, native);
    pub const CODE_NATIVE_ENTRIES: usize = DATA + offset_of!(Code, native_entries);
    /// From the address in `Frame::code`.
    pub const CODE_REGISTERS: usize = DATA + offset_of!(Code, register_count);
    pub const CODE_PLAIN: usize = DATA + offset_of!(Code, plain_params);
    pub const CODE_REALM: usize = DATA + offset_of!(Code, realm);
    pub const CODE_ENTRY: usize = DATA + offset_of!(Code, entry);
    pub const FUNCTION_CODE: usize = offset_of!(crate::function::FunctionCell, code);
    pub const FUNCTION_SCOPE: usize = offset_of!(crate::function::FunctionCell, scope);
    pub const FUNCTION_HOME: usize = offset_of!(crate::function::FunctionCell, home);
    pub const FUNCTION_SIZE: usize = size_of::<crate::function::FunctionCell>();
    pub const ARRAY_SIZE: usize = size_of::<crate::object::ArrayCell>();
    pub const SCOPE_INFO: usize = offset_of!(crate::scope::ScopeCell, info);
    pub const IC_SHAPE: usize = offset_of!(Ic, shape);
    pub const IC_OFFSET: usize = offset_of!(Ic, offset);
    pub const IC_EPOCH: usize = offset_of!(Ic, epoch);
    pub const IC_KIND: usize = offset_of!(Ic, kind);
    pub const IC_HOLDER: usize = offset_of!(Ic, holder);
    pub const IC_MISSES: usize = offset_of!(Ic, misses);
    pub const IC_SEEN: usize = offset_of!(Ic, seen);
    pub const IC_NEW_SHAPE: usize = offset_of!(Ic, new_shape);
    pub const CELL_KIND: usize = offset_of!(crate::cell::Cell, kind);
    pub const OBJECT_SLOTS: usize = offset_of!(crate::object::ObjectCell, slots);
    pub const OBJECT_ELEMENTS: usize = offset_of!(crate::object::ObjectCell, elements);
    pub const ELEMENTS_LEN: usize = offset_of!(crate::object::ElementsCell, len);
    pub const ELEMENTS_CAP: usize = offset_of!(crate::object::ElementsCell, cap);
    pub const ELEMENTS_DATA: usize = crate::object::ELEMENTS_DATA;
    pub const ARRAY_LENGTH: usize = offset_of!(crate::object::ArrayCell, length);
    pub const SCOPE_PARENT: usize = offset_of!(crate::scope::ScopeCell, parent);
    pub const SCOPE_DATA: usize = crate::scope::SCOPE_DATA;
}

impl Runtime {
    /// Of the stubs, only `cold` has to be there before `Jit::compile` has
    /// succeeded for the first time. See `set_stubs`.
    pub fn set_jit(&mut self, jit: Box<dyn Jit>, stubs: Stubs) {
        self.jit = Some(jit);
        self.stubs = stubs;
        if self.hot == u32::MAX {
            self.hot = HOT;
        }
        // Without a compiler the interpreter leaves this unset, and a program may
        // be running: nobody waits in machine code yet.
        // SAFETY: frames up to the running one are initialised.
        unsafe {
            let bottom = self.frames.base();
            let count = self.frame.offset_from(bottom) as usize;
            (0..=count).for_each(|i| (*bottom.add(i)).native_pc = std::ptr::null());
        }
        self.note_free_lists();
    }

    /// Tells `concat` where it can get cells. Nowhere if every allocation has to
    /// be counted.
    pub(crate) fn note_free_lists(&mut self) {
        let list = |size| self.heap.free_list(size).unwrap_or(std::ptr::null());
        (self.stubs.cells_32, self.stubs.cells_48) = (list(32), list(48));
    }
    /// For a compiler that makes its stubs when it first compiles something.
    /// `cold` stays what it was.
    pub fn set_stubs(&mut self, stubs: Stubs) {
        debug_assert!(self.stubs.cold == stubs.cold);
        self.stubs = stubs;
        self.heap.machine_code = true;
        self.note_free_lists();
    }

    /// Whether something may use what the interpreter notes about types, and
    /// there may be machine code. False once it is known that no compiler is.
    #[inline(always)]
    pub(crate) fn takes_notes(&self) -> bool {
        self.hot != u32::MAX
    }

    /// Lets regular expressions become machine code when they are used a lot.
    pub fn set_regexp_compiler(&mut self, compiler: Box<dyn opon_regexp::native::Compiler>) {
        self.regexp.compiler = Some(compiler);
    }

    pub(crate) fn has_jit(&self) -> bool {
        self.jit.is_some()
    }

    pub fn set_jit_threshold(&mut self, hot: u32) {
        // The largest means that there is no compiler.
        self.hot = hot.clamp(1, u32::MAX - 1);
        self.regexp.set_threshold(self.hot);
    }

    #[cold]
    fn try_compile(&mut self, mut code: Internal<Code>) {
        code.heat = 0;
        if code.no_jit {
            return;
        }
        // Taken out while it runs, as it must not be entered twice.
        let Some(mut jit) = self.jit.take() else {
            // Nothing will ever be compiled: stop counting and taking notes.
            self.hot = u32::MAX;
            return;
        };
        self.shared.turn_on();
        self.gc_off += 1;
        code.no_jit = !jit.compile(self, code);
        self.gc_off -= 1;
        self.jit = Some(jit);
    }

    /// Runs machine code for the newest frame, whose code is `code`, compiling
    /// it first if need be. `None` means the interpreter goes on with the
    /// newest frame, `Some` that the entry frame returned.
    pub(crate) fn run_native(&mut self, code: Internal<Code>) -> Option<Result> {
        if code.native.is_null() {
            self.try_compile(code);
            if code.native.is_null() {
                return None;
            }
        }
        let target = self.native_address();
        let enter = self.stubs.enter.expect("there is code, so there are stubs");
        let saved = self.frame_limit;
        // SAFETY: the address is an entry for the newest frame's `pc`.
        let left = unsafe { enter(self, target) };
        self.frame_limit = saved;
        match left {
            0 => None,
            2 => Some(Ok(self.native_value)),
            _ => Some(self.native_result),
        }
    }

    /// Where to go on with the newest frame.
    #[inline]
    fn native_address(&mut self) -> *const u8 {
        // SAFETY: the newest frame runs a function; `pc` is in its code.
        unsafe {
            let frame = &*self.frame;
            let code = frame.code.unwrap_unchecked();
            if code.native.is_null() {
                return self.stubs.go_on;
            }
            let index = frame.pc.offset_from(code.instructions.as_ptr()) as usize;
            if index == 0 {
                return code.entry;
            }
            code.native.add(code.native_entries[index] as usize)
        }
    }

    /// Where to go on after an exception.
    #[cold]
    fn native_unwind(&mut self) -> *const u8 {
        if self.unwind() {
            self.unwound = true;
            return self.native_address();
        }
        self.native_result = self.finish_unwind();
        self.stubs.returned
    }
}

/// The code of a function counted down its calls and loops: optimizes it.
/// `pc` is where the newest frame is. Returns where to go on, or null.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn tier_up(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let code = (*rt.frame).code.unwrap_unchecked();
        (*rt.frame).pc = pc;
        let index = pc.offset_from(code.instructions.as_ptr()) as usize;
        let Some(mut jit) = rt.jit.take() else {
            return NEXT;
        };
        // What the compiler has found, shapes above all, is only in its own
        // memory until the code is done, and it can make shapes itself.
        rt.gc_off += 1;
        let target = jit.optimize(rt, code, index);
        rt.gc_off -= 1;
        rt.jit = Some(jit);
        target
    }
}

const NEXT: *const u8 = std::ptr::null();

macro_rules! helper_try {
    ($rt:expr, $e:expr) => {
        match $e {
            Ok(value) => value,
            Err(_) => return $rt.native_unwind(),
        }
    };
}

/// The instruction at `pc`, the frame's registers, and `pc` recorded as past
/// it, as the interpreter does.
///
/// # Safety
/// Called from machine code of the newest frame.
#[inline(always)]
unsafe fn fetch(rt: &mut Runtime, pc: *const Instr) -> (Instr, *mut Value, Internal<Code>) {
    // SAFETY: by the contract.
    unsafe {
        let frame = &mut *rt.frame;
        frame.pc = pc.add(1);
        (*pc, frame.base, frame.code.unwrap_unchecked())
    }
}

/// Runs the instruction at `pc` in the interpreter.
///
/// # Safety
/// As for every helper here: called from machine code of the newest frame,
/// with `pc` in its code.
#[machine]
pub unsafe fn step(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let frame = rt.frame;
        (*frame).pc = pc;
        let next = pc.add(1 + (*pc).op().has_extra() as usize);
        rt.step_done = false;
        let result = rt.run_loop::<true>();
        if !std::mem::take(&mut rt.step_done) {
            rt.native_result = result;
            return rt.stubs.returned;
        }
        if rt.frame == frame && (*frame).pc == next {
            NEXT
        } else {
            rt.native_address()
        }
    }
}

/// Spends the fuel a backward jump found used up. `pc` is the jump's target.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn fuel(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract. An exception belongs to the instruction before.
    unsafe { (*rt.frame).pc = pc.add(1) };
    helper_try!(rt, rt.out_of_fuel());
    NEXT
}

/// What a call helper answers: an address as other helpers do and, when it
/// pushed the frame of compiled code, that the address is to be *called*.
#[repr(C)]
pub struct Go {
    address: *const u8,
    is_call: u64,
}
impl From<*const u8> for Go {
    fn from(address: *const u8) -> Go {
        Go {
            address,
            is_call: 0,
        }
    }
}
const DONE: Go = Go {
    address: NEXT,
    is_call: 0,
};

macro_rules! call_try {
    ($rt:expr, $e:expr) => {
        match $e {
            Ok(value) => value,
            Err(_) => return $rt.native_unwind().into(),
        }
    };
}

/// Where a call goes whose callee may have no code yet. The newest frame has
/// just been pushed by compiled code.
///
/// # Safety
/// Called from machine code.
#[machine]
pub unsafe fn cold_entry(rt: &mut Runtime) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let mut code = (*rt.frame).code.unwrap_unchecked();
        let ready = rt.ready_code(code);
        debug_assert!(ready.is_ok(), "compiled code does not call late functions");
        (*rt.frame).pc = code.instructions.as_ptr();
        (*rt.frame).native_pc = std::ptr::null();
        code.heat = code.heat.wrapping_add(1);
        if code.native.is_null() && code.heat >= rt.hot {
            rt.try_compile(code);
        }
        if code.native.is_null() {
            rt.stubs.go_on
        } else {
            code.entry
        }
    }
}

/// `Call`. `next` is where machine code goes on after the callee returns.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn call(rt: &mut Runtime, pc: *const Instr, next: *const u8) -> Go {
    // SAFETY: by the contract.
    unsafe { make_call::<false>(rt, pc, next, *pc) }
}

/// Whether calling `f` is only a way to call another function, which can then
/// take the call over.
pub fn forwards(f: Object) -> bool {
    f.kind() == Kind::BoundFunction
        || f.kind() == Kind::NativeFunction
            && builtins::function::forwards(crate::function::native(f).function).is_some()
}

/// How a function calls another one.
pub enum Forwarding {
    /// `Function.prototype.call`
    Call,
    /// `Function.prototype.apply`
    Apply,
    Bound {
        target: Object,
        this: Value,
        args: Vec<Value>,
    },
}
pub fn forwarding(f: Object) -> Option<Forwarding> {
    use builtins::function::Forwards;
    match f.kind() {
        Kind::BoundFunction => {
            let bound = crate::function::bound(f);
            Some(Forwarding::Bound {
                target: bound.target,
                this: bound.this,
                args: bound.args.to_vec(),
            })
        }
        Kind::NativeFunction => {
            let f = crate::function::native(f).function;
            Some(match builtins::function::forwards(f)? {
                Forwards::Call => Forwarding::Call,
                Forwards::Apply => Forwarding::Apply,
            })
        }
        _ => None,
    }
}

/// Looks through `Function.prototype.call` and `apply` and bound functions: the
/// JavaScript function that a call ends up with, its first argument in a window
/// of its own, and how many there are. `None`, with nothing done that counts,
/// when it is no such call, or an unusual one.
///
/// # Safety
/// `window` holds callee, `this` and `argc` arguments, all below `Runtime::top`
/// or in registers that nothing else needs.
unsafe fn forward(
    rt: &mut Runtime,
    mut window: *mut Value,
    mut argc: usize,
) -> Option<(Object, *mut Value, usize)> {
    use builtins::function::Forwards;
    // SAFETY: by the contract; the room for a new window is checked.
    unsafe {
        // Where values that are not in the window already go.
        let room = |rt: &Runtime, window: *mut Value, argc: usize, n: usize| {
            let to = rt.top.max(window.add(LINKAGE + argc));
            (n < 1 << 16 && to.add(LINKAGE + n) < rt.top_limit).then_some(to)
        };
        for _ in 0..4 {
            let f = (*window).as_object()?;
            let this = window.add(1);
            match f.kind() {
                Kind::Function => return Some((f, window.add(LINKAGE), argc)),
                Kind::BoundFunction => {
                    let bound = crate::function::bound(f);
                    let to = room(rt, window, argc, bound.args.len() + argc)?;
                    *to = bound.target.into();
                    *to.add(1) = bound.this;
                    let args = to.add(LINKAGE);
                    args.copy_from_nonoverlapping(bound.args.as_ptr(), bound.args.len());
                    let rest = args.add(bound.args.len());
                    rest.copy_from_nonoverlapping(window.add(LINKAGE), argc);
                    argc += bound.args.len();
                    window = to;
                }
                Kind::NativeFunction => {
                    match builtins::function::forwards(crate::function::native(f).function)? {
                        Forwards::Call if argc > 0 => {
                            window = this;
                            argc -= 1;
                        }
                        Forwards::Call => {
                            let to = room(rt, window, argc, 0)?;
                            *to = *this;
                            *to.add(1) = Value::UNDEFINED;
                            window = to;
                        }
                        Forwards::Apply => {
                            let given = |i: usize| {
                                if i < argc {
                                    *window.add(LINKAGE + i)
                                } else {
                                    Value::UNDEFINED
                                }
                            };
                            let list: &[Value] = if given(1).is_nullish() {
                                &[]
                            } else {
                                plain_elements(given(1))?
                            };
                            let to = room(rt, window, argc, list.len())?;
                            *to.add(1) = given(0);
                            *to = *this;
                            to.add(LINKAGE)
                                .copy_from_nonoverlapping(list.as_ptr(), list.len());
                            argc = list.len();
                            window = to;
                        }
                    }
                }
                _ => return None,
            }
        }
        None
    }
}

/// The elements of an array without holes.
fn plain_elements<'a>(list: Value) -> Option<&'a [Value]> {
    let array = list.as_object().filter(|o| o.is_array_kind())?;
    let elements = array.elements();
    let plain =
        elements.len() == array.array_length() as usize && !elements.contains(&Value::EMPTY);
    plain.then_some(elements)
}

/// `CallSpread`, but for direct `eval`.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn call_spread(rt: &mut Runtime, pc: *const Instr, next: *const u8) -> Go {
    // SAFETY: by the contract; the window is in the frame's registers.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let window = base.add(i.b());
        let (callee, to) = (*window, rt.top);
        if i.x() == 0
            && callee
                .as_object()
                .is_some_and(|f| f.kind() == Kind::Function || forwards(f))
            && let Some(list) = plain_elements(*window.add(LINKAGE))
            && list.len() < 1 << 16
            && to.add(LINKAGE + list.len()) < rt.top_limit
        {
            *to = callee;
            *to.add(1) = *window.add(1);
            to.add(LINKAGE)
                .copy_from_nonoverlapping(list.as_ptr(), list.len());
            if let Some((f, args, argc)) = forward(rt, to, list.len()) {
                rt.forwarded.note(pc as usize, js(f).code);
                rt.fuel = rt.fuel.saturating_sub(1);
                if rt.fuel == 0 {
                    call_try!(rt, rt.out_of_fuel());
                }
                let caller = rt.frame;
                let result = i.a() as u32;
                let entered = rt.enter_function(f, args, argc as u32, Value::UNDEFINED, result);
                call_try!(rt, entered);
                return enter_callee(rt, caller, next, js(f).code);
            }
        }
        step(rt, pc).into()
    }
}

/// Makes the call at `pc` with the operands of `i`. A generator goes on
/// in a frame of its own. The caller then is entered again after the call or,
/// if it `WAITS`, gets the result at `next`.
///
/// # Safety
/// As `step`.
#[inline(always)]
unsafe fn make_call<const WAITS: bool>(
    rt: &mut Runtime,
    pc: *const Instr,
    next: *const u8,
    i: Instr,
) -> Go {
    // SAFETY: by the contract; the window is in the frame's registers.
    unsafe {
        let base = (*rt.frame).base;
        (*rt.frame).pc = pc.add(2);
        // Compiled code may have counted this call already.
        rt.fuel = rt.fuel.saturating_sub(1);
        if rt.fuel == 0 {
            call_try!(rt, rt.out_of_fuel());
        }
        let window = base.add(i.b());
        let callee = *window;
        let Some(f) = callee.as_object() else {
            call_try!(rt, rt.throw_not_callable_at::<()>(callee));
            return DONE;
        };
        Callees::note(pc.add(1), f);
        let argc = i.c();
        // Only the last of a chain gets a frame.
        let target = match f.kind() {
            Kind::Function => Some((f, window.add(LINKAGE), argc)),
            _ => forward(rt, window, argc),
        };
        if let Some((f, args, argc)) = target {
            if args != window.add(LINKAGE) {
                rt.forwarded.note(pc as usize, js(f).code);
            }
            let caller = rt.frame;
            let result = i.a() as u32;
            let entered = rt.enter_function(f, args, argc as u32, Value::UNDEFINED, result);
            call_try!(rt, entered);
            return enter_callee(rt, caller, next, js(f).code);
        }
        if let Some(key) = builtins::object::asks_own(f, argc) {
            // The object is what comes before the key.
            rt.note_question(pc, *window.add(key - 1), *window.add(key));
        }
        if argc == 1 && builtins::object::is_create(f) && (*window.add(LINKAGE)).is_object() {
            rt.prototypes.note(pc as usize, 0, (*window.add(LINKAGE)).0);
        }
        if f.kind() == Kind::NativeFunction
            && let Some(copy) = rt.hosted_call(window, argc)
        {
            Callees::note_copy(pc.add(1), copy);
            let caller = rt.frame;
            let entered = rt.enter_copy(copy, window.add(LINKAGE), i.a() as u32, 0);
            call_try!(rt, entered);
            return enter_callee(rt, caller, next, copy);
        }
        let this = *window.add(1);
        let args = std::slice::from_raw_parts(window.add(LINKAGE), argc);
        if f.kind() == Kind::NativeFunction {
            let caller = rt.frame;
            let value = args.first().copied().unwrap_or(Value::UNDEFINED);
            if rt.enter_generator(this, callee, value, frame_flag::BY_CALL, i.a()) {
                let code = (*rt.frame).code.unwrap_unchecked();
                rt.forwarded.note(pc as usize, code);
                if WAITS {
                    return enter_waiting(rt, caller, next);
                }
                return rt.native_address().into();
            }
        }
        let result = if f.kind() == Kind::NativeFunction {
            call_try!(rt, rt.check_stack());
            rt.call_native(f, this, args, Value::UNDEFINED)
        } else if f.is_callable() {
            rt.call_object(f, this, args, Value::UNDEFINED)
        } else {
            rt.throw_not_callable_at(callee)
        };
        *base.add(i.a()) = call_try!(rt, result);
        DONE
    }
}

/// `Call` as optimized code makes it: `window` has the number of arguments in
/// its low half and the window's distance from the frame's registers in its
/// high half. The result goes to the register `result` of the frame.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn call_at(rt: &mut Runtime, pc: *const Instr, next: *const u8, window: u64) -> Go {
    // SAFETY: by the contract.
    unsafe {
        let i = Instr::abc(
            Op::Call,
            0,
            (*pc).a() as u16,
            (window >> 32) as u16,
            window as u16,
        );
        make_call::<true>(rt, pc, next, i)
    }
}

/// `TailCall`. If the answer says so, the callee has taken over the frame and
/// is to be *jumped* to: it returns to where this function would have.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn tail_call(rt: &mut Runtime, pc: *const Instr) -> Go {
    use crate::interp::frame_flag::*;
    // SAFETY: by the contract; the window is in the frame's registers.
    unsafe {
        let (i, base, code) = fetch(rt, pc);
        (*rt.frame).pc = pc.add(2);
        rt.fuel = rt.fuel.saturating_sub(1);
        if rt.fuel == 0 {
            call_try!(rt, rt.out_of_fuel());
        }
        let window = base.add(i.b());
        let callee = *window;
        if let Some(f) = callee.as_object() {
            Callees::note(pc.add(1), f);
            let flags = (*rt.frame).flags;
            if f.kind() == Kind::Function
                && !f.has_flag(flag::CLASS)
                && flags & (CONSTRUCT | ASYNC | RESUMED | ITERATED) == 0
            {
                let frame = *rt.frame;
                let args = if code.flags.needs_arguments {
                    frame.args
                } else {
                    frame.base
                };
                let start = (args as *mut Value).sub(LINKAGE);
                window.copy_to(start, i.c() + LINKAGE);
                rt.frame = rt.frame.sub(1);
                let back = (*rt.frame).native_pc;
                let argc = i.c() as u32;
                let start = start.add(LINKAGE);
                if rt
                    .enter_function(f, start, argc, Value::UNDEFINED, frame.result)
                    .is_err()
                {
                    // Reported from the frame that made the call.
                    rt.frame = rt.frame.add(1);
                    return rt.native_unwind().into();
                }
                (*rt.frame.sub(1)).native_pc = back;
                (*rt.frame).flags |= flags & ENTRY;
                if code.realm != rt.realm || flags & FOREIGN != 0 {
                    rt.settle_foreign();
                }
                let callee = js(f).code;
                if callee.native.is_null() && callee.heat >= rt.hot {
                    rt.try_compile(callee);
                }
                if callee.native.is_null() {
                    return rt.stubs.go_on.into();
                }
                return Go {
                    address: callee.entry,
                    is_call: 1,
                };
            }
        }
        let Some(f) = callee.as_object().filter(|f| f.is_callable()) else {
            call_try!(rt, rt.throw_not_callable_at::<()>(callee));
            return DONE;
        };
        if f.kind() == Kind::NativeFunction
            && let Some(copy) = rt.hosted_call(window, i.c())
        {
            // Stack traces show this function, so its frame stays. Optimized
            // code calls the copy directly.
            Callees::note_copy(pc.add(1), copy);
            let args = std::slice::from_raw_parts(window.add(LINKAGE), copy.param_count as usize);
            let args: [Value; crate::hosted::MAX_PARAMS] =
                std::array::from_fn(|k| args.get(k).copied().unwrap_or(Value::UNDEFINED));
            let args = &args[..copy.param_count as usize];
            let result = rt.run_copy(copy, f, *window.add(1), args);
            *base.add(i.a()) = call_try!(rt, result);
            return DONE;
        }
        let args = std::slice::from_raw_parts(window.add(LINKAGE), i.c());
        let result = rt.call_object(f, *window.add(1), args, Value::UNDEFINED);
        *base.add(i.a()) = call_try!(rt, result);
        DONE
    }
}

/// `New`
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn construct(rt: &mut Runtime, pc: *const Instr, next: *const u8) -> Go {
    // SAFETY: by the contract.
    unsafe {
        if let Some(f) = (*(*rt.frame).base.add((*pc).b())).as_object() {
            Callees::note(pc.add(1), f);
            // Built-in ones have no frame, and take less time than the way to them
            // through the interpreter.
            if f.kind() == Kind::NativeFunction && f.has_flag(flag::CONSTRUCTOR) {
                let (i, base, _) = fetch(rt, pc);
                (*rt.frame).pc = pc.add(2);
                call_try!(rt, rt.check_stack());
                let window = base.add(i.b());
                let args = std::slice::from_raw_parts(window.add(LINKAGE), i.c());
                let result = rt.call_native(f, Value::EMPTY, args, *window.add(1));
                *base.add(i.a()) = call_try!(rt, result);
                return DONE;
            }
        }
        make_construct(rt, pc, next, pc.add(2))
    }
}

/// `SuperCall` without spread arguments, whose window is that of `New`.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn super_call(rt: &mut Runtime, pc: *const Instr, next: *const u8) -> Go {
    // SAFETY: by the contract.
    unsafe { make_construct(rt, pc, next, pc.add(1)) }
}

/// # Safety
/// As `step`. `after` is the next instruction.
#[inline(always)]
unsafe fn make_construct(
    rt: &mut Runtime,
    pc: *const Instr,
    next: *const u8,
    after: *const Instr,
) -> Go {
    // SAFETY: as `call`.
    unsafe {
        let (i, base, code) = fetch(rt, pc);
        let window = base.add(i.b());
        if let Some(f) = (*window).as_object()
            && f.kind() == Kind::Function
            && f.has_flag(flag::CONSTRUCTOR)
        {
            (*rt.frame).pc = after;
            let caller = rt.frame;
            let new_target = *window.add(1);
            *window.add(1) = Value::EMPTY;
            let entered = rt.enter_function(
                f,
                window.add(LINKAGE),
                i.c() as u32,
                new_target,
                i.a() as u32,
            );
            if entered.is_err() {
                rt.top = base.add(code.register_count as usize);
            }
            call_try!(rt, entered);
            return enter_callee(rt, caller, next, js(f).code);
        }
        step(rt, pc).into()
    }
}

/// After pushing a callee's frame: records where the caller goes on, and
/// returns where the callee starts.
///
/// # Safety
/// `caller` is the frame below the newest and runs machine code.
#[inline(always)]
unsafe fn enter_callee(
    rt: &mut Runtime,
    caller: *mut Frame,
    next: *const u8,
    callee: Internal<Code>,
) -> Go {
    // SAFETY: by the contract.
    unsafe {
        (*caller).native_pc = next;
        if callee.native.is_null() && callee.heat >= rt.hot {
            rt.try_compile(callee);
        }
        if callee.native.is_null() {
            return rt.stubs.go_on.into();
        }
        // Past the limit the native stack is reset, by not using `call`.
        Go {
            address: callee.entry,
            is_call: (rt.frame < rt.frame_limit) as u64,
        }
    }
}

/// `GetProp`, `GetMethod`, `PutProp`, `DefineProp` and the globals.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn named(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract; the cache index is one of the code's.
    unsafe {
        let (i, base, code) = fetch(rt, pc);
        let ic = (*code.data().as_ptr()).ics.as_mut_ptr().add(i.index());
        let (a, b) = (base.add(i.a()), base.add(i.b()));
        let object = match i.op() {
            Op::GetProp | Op::GetMethod => *b,
            Op::PutProp => *a,
            _ => Value::UNDEFINED,
        };
        if object.is_cell() {
            // Every cell starts with its shape.
            (*ic).seen |= 1u32.wrapping_shl(*(object.0 as *const u32));
        }
        match i.op() {
            Op::GetProp => *a = helper_try!(rt, rt.get_named(*b, ic)),
            Op::GetMethod => {
                let object = *b;
                let method = helper_try!(rt, rt.get_named(object, ic));
                *a.add(1) = object;
                *a = method;
            }
            Op::PutProp => helper_try!(rt, rt.put_named(*a, *b, ic, code.is_strict(pc.add(1)))),
            Op::DefineProp => helper_try!(rt, rt.define_named(*a, *b, ic)),
            Op::GetGlobal => *a = helper_try!(rt, rt.get_global(ic, false)),
            Op::PutGlobal => helper_try!(rt, rt.put_global(*a, ic, code.is_strict(pc.add(1)))),
            op => unreachable!("{op:?} has no inline cache"),
        }
        NEXT
    }
}

/// `GetPrivate`, `PutPrivate` and `DefinePrivate`
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn private(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract; the extra word has the index of a cache.
    unsafe {
        let (i, base, code) = fetch(rt, pc);
        let index = (*pc.add(1)).imm() as usize;
        let ic = (*code.data().as_ptr()).ics.as_mut_ptr().add(index);
        let (a, b, c) = (base.add(i.a()), base.add(i.b()), base.add(i.c()));
        match i.op() {
            Op::GetPrivate => *a = helper_try!(rt, rt.get_private(*b, *c, ic)),
            Op::PutPrivate => helper_try!(rt, rt.put_private(*a, *b, *c, ic)),
            _ => {
                let kind = i.x() & opon_bytecode::isa::method_flag::KIND;
                helper_try!(rt, rt.define_private(*a, *b, *c, kind, ic));
            }
        }
        NEXT
    }
}

/// `GetIndex` and `PutIndex`
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn indexed(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let (i, base, code) = fetch(rt, pc);
        let (a, b, c) = (base.add(i.a()), base.add(i.b()), base.add(i.c()));
        if i.op() == Op::GetIndex {
            note_index(pc, *b, *c);
            rt.note_key(pc, *b, *c);
            // Arguments that share nothing with parameters are plain elements.
            if let (Some(o), Some(at)) = ((*b).as_object(), (*c).as_index())
                && o.kind() == Kind::Arguments
                && !o.has_flag(flag::EXOTIC)
                && !o.is_sparse()
                && let Some(value) = o.dense(at)
            {
                *a = value;
                return NEXT;
            }
            *a = helper_try!(rt, rt.get_indexed(*b, *c));
        } else {
            note_index(pc, *a, *b);
            rt.note_key(pc, *a, *b);
            helper_try!(rt, rt.put_indexed(*a, *b, *c, code.is_strict(pc.add(1))));
        }
        NEXT
    }
}

/// Truth of a value. Does not allocate.
#[machine]
pub fn truthy(value: Value) -> u64 {
    crate::convert::to_boolean(value) as u64
}
/// `===`. Never collects.
#[machine]
pub fn strict_equals(a: Value, b: Value) -> u64 {
    crate::convert::strict_equals(a, b) as u64
}

/// Records what an indexed access works on.
///
/// # Safety
/// `pc` points at a `GetIndex` or `PutIndex` of live code.
#[inline(always)]
pub unsafe fn note_index(pc: *const Instr, target: Value, key: Value) {
    // SAFETY: feedback lives in the instruction; nothing holds a reference.
    unsafe {
        let old = (*pc).x();
        let new = index_feedback(old, target, key);
        if new != old {
            *(pc as *mut u8).add(1) = new;
        }
    }
}

#[inline]
fn index_feedback(old: u8, target: Value, key: Value) -> u8 {
    use opon_bytecode::isa::seen_index::*;
    let index = key.as_index().or_else(|| {
        if !key.is_double() {
            return None;
        }
        let n = key.as_double();
        let i = n as i32;
        (i >= 0 && i as f64 == n).then_some(i as u32)
    });
    let Some(i) = index else {
        let named = target.is_object() && (key.is_string() || key.is_symbol());
        return match old >> TYPED_SHIFT {
            0 | NAMED if named => old | NAMED << TYPED_SHIFT,
            _ => old | OTHER,
        };
    };
    let Some(o) = target.as_object() else {
        let in_string = target.as_string().is_some_and(|s| (i as usize) < s.len());
        return old | if in_string { STRING } else { OTHER };
    };
    match o.kind() {
        Kind::Array if !o.is_sparse() => old | if o.dense(i).is_some() { ARRAY } else { HOLE },
        Kind::TypedArray => {
            let view = crate::typed_array::view(o).expect("the kind says so");
            if i as usize >= view.length {
                return old | OTHER;
            }
            let element = view.element as u8 + 1;
            match old >> TYPED_SHIFT {
                0 => old | element << TYPED_SHIFT,
                same if same == element => old,
                _ => old | TYPED_MANY << TYPED_SHIFT,
            }
        }
        _ if !o.has_flag(flag::EXOTIC) && o.dense(i).is_some() => match old >> TYPED_SHIFT {
            0 | ARGUMENTS => old | ARGUMENTS << TYPED_SHIFT,
            _ => old | OTHER,
        },
        _ => old | OTHER,
    }
}

// --- For the optimizing tier ---------------------------------------------------------

/// `<` and its like for the jump or comparison at `pc`, whose operands are of
/// any type. The answer is in `is_call`.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn compare(rt: &mut Runtime, pc: *const Instr) -> Go {
    use std::cmp::Ordering::*;
    // SAFETY: by the contract.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let a = *base.add(i.a());
        let b = if i.op() as u8 >= Op::JLtI as u8 {
            Value::int(i.b_signed())
        } else {
            *base.add(i.b())
        };
        let holds = match i.op() {
            Op::JEq | Op::JNe => call_try!(rt, rt.loose_equals(a, b)),
            op => {
                // Notes strings, which are worth a path of their own.
                let both = if a.is_string() && b.is_string() {
                    seen::STRING
                } else {
                    seen::OTHER
                };
                *(pc as *mut u8).add(1) |= both;
                let order = call_try!(rt, rt.compare(a, b));
                match op {
                    Op::JLt | Op::JNotLt | Op::JLtI | Op::JNotLtI => order == Some(Less),
                    Op::JLe | Op::JNotLe | Op::JLeI | Op::JNotLeI => {
                        matches!(order, Some(Less | Equal))
                    }
                    Op::JGt | Op::JNotGt | Op::JGtI | Op::JNotGtI => order == Some(Greater),
                    _ => matches!(order, Some(Greater | Equal)),
                }
            }
        };
        Go {
            address: NEXT,
            is_call: holds as u64,
        }
    }
}

/// `IterNext` and `ForInNext` but for the jump: whether it is due is in
/// `is_call`.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn iterate(rt: &mut Runtime, pc: *const Instr) -> Go {
    // SAFETY: by the contract; the iterator is in the frame's registers.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let slots = base.add(i.b());
        let next = if i.op() == Op::ForInNext {
            let state = Internal::<crate::interp::ForIn>::from_value(*slots);
            call_try!(rt, rt.for_in_next(state.expect("an enumerator")))
        } else {
            let (iterator, next) = (*slots, *slots.add(1));
            if iterator.is_undefined() {
                None
            } else if next.is_empty() {
                let array = iterator.as_object().expect("a plain array");
                let at = (*slots.add(2)).as_int() as u32;
                if at < array.array_length() {
                    *slots.add(2) = Value::int(at as i32 + 1);
                    Some(match array.dense(at) {
                        Some(value) => value,
                        None => call_try!(rt, rt.get_index(array, at as u64)),
                    })
                } else {
                    *slots = Value::UNDEFINED;
                    None
                }
            } else {
                // Whatever goes wrong, the iterator is done with.
                *slots = Value::UNDEFINED;
                let next = call_try!(rt, rt.step(iterator, next));
                if next.is_some() {
                    *slots = iterator;
                }
                next
            }
        };
        if let Some(value) = next {
            *base.add(i.a()) = value;
        }
        Go {
            address: NEXT,
            is_call: next.is_none() as u64,
        }
    }
}

/// `Yield`: the generator's frame goes to the heap, and whoever resumed it
/// gets the bare value.
///
/// # Safety
/// As `step`, in a generator.
#[machine]
pub unsafe fn suspend_yield(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract. The frame is one that `resume` or
    // `enter_generator` made, as a generator stops at `InitialYield` first.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let value = *base.add(i.b());
        let mut coroutine = rt.suspend(pc.add(1), i.a());
        coroutine.state = CoroutineState::Yielded;
        coroutine.raw_throw = i.x() & 1 != 0;
        coroutine.raw_result = i.x() & 2 != 0;
        let frame = rt.pop_frame();
        if frame.flags & frame_flag::ENTRY != 0 {
            rt.native_result = Ok(value);
            return rt.stubs.returned;
        }
        deliver(rt, &frame, value, false)
    }
}

/// `InitialYield`: the call that made the frame returns the generator. As for
/// `suspend_yield`, `Stubs::deliver` means that optimized code waits for it.
///
/// # Safety
/// As `step`, in a generator that starts.
#[machine]
pub unsafe fn start_generator(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        if (*rt.frame).flags & frame_flag::ENTRY != 0 {
            return step(rt, pc);
        }
        (*rt.frame).pc = pc.add(1);
        let generator = helper_try!(rt, rt.new_generator(pc.add(1)));
        let frame = rt.pop_frame();
        let caller = &*rt.frame;
        if caller.native_pc.is_null() {
            *caller.base.add(frame.result as usize) = generator;
            return rt.native_address();
        }
        rt.native_value = generator;
        rt.stubs.deliver
    }
}

/// Gives what a generator, whose frame has been popped, yielded or returned to
/// the code that resumed it.
///
/// # Safety
/// `frame` was made by `enter_generator`, and the newest frame resumed it.
unsafe fn deliver(rt: &mut Runtime, frame: &Frame, value: Value, done: bool) -> *const u8 {
    // SAFETY: by the contract: `pc` is past the caller's instruction, until it
    // jumps at the end of the iteration.
    let resumed_by = unsafe { *(*rt.frame).pc.sub(1) };
    helper_try!(rt, rt.deliver(frame, value, done));
    // SAFETY: by the contract.
    unsafe {
        let caller = &*rt.frame;
        if caller.native_pc.is_null() {
            return rt.native_address();
        }
        // Optimized code waits for a value, as `iterate_at` gives it.
        rt.native_value = if frame.flags & frame_flag::BY_CALL != 0 {
            *caller.base.add(frame.result as usize)
        } else {
            // Not only a return ends it: `yield*` can hand on a result object
            // that says so.
            let ended = (*caller.base.add(resumed_by.b())).is_undefined();
            if ended {
                Value::EMPTY
            } else {
                *caller.base.add(resumed_by.a())
            }
        };
        rt.stubs.deliver
    }
}

/// `Ret` and `RetUndefined` of frames of a special sort.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn return_special(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let special = frame_flag::RESUMED | frame_flag::ITERATED | frame_flag::ENTRY;
        let sort = (*rt.frame).flags & special;
        // `give_promise` puts the caller's realm back, so it may be another.
        let also = frame_flag::ENTRY | frame_flag::FOREIGN;
        if (*rt.frame).flags & !also == frame_flag::ASYNC {
            // An async function that never had to wait.
            let (i, base, _) = fetch(rt, pc);
            let value = if i.op() == Op::Ret {
                *base.add(i.a())
            } else {
                Value::UNDEFINED
            };
            let promise = rt.promise_of(value);
            return give_promise(rt, promise);
        }
        if sort != frame_flag::RESUMED && sort != frame_flag::ITERATED {
            return step(rt, pc);
        }
        let (i, base, _) = fetch(rt, pc);
        let value = if i.op() == Op::Ret {
            *base.add(i.a())
        } else {
            Value::UNDEFINED
        };
        if sort == frame_flag::ITERATED {
            rt.note_step(pc, value);
        }
        let frame = rt.pop_frame();
        deliver(rt, &frame, value, true)
    }
}

/// `IterNext` as optimized code makes it: gives the value, or empty when there
/// is no more. As with calls, the registers are read again after it.
///
/// # Safety
/// As `call`.
#[machine]
pub unsafe fn iterate_at(rt: &mut Runtime, pc: *const Instr, next: *const u8) -> Go {
    // SAFETY: by the contract; the iterator is in the frame's registers.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let slots = base.add(i.b());
        // Loops leave it to calls to use up fuel.
        call_try!(rt, rt.tick());
        let caller = rt.frame;
        if rt.enter_generator(*slots, *slots.add(1), Value::UNDEFINED, 0, i.a()) {
            return enter_waiting(rt, caller, next);
        }
        if call_try!(rt, rt.enter_next(slots, i.a())) {
            let callee = (*rt.frame).code.unwrap_unchecked();
            return enter_callee(rt, caller, next, callee);
        }
        let go = iterate(rt, pc);
        if !go.address.is_null() {
            return go;
        }
        rt.native_value = if go.is_call != 0 {
            Value::EMPTY
        } else {
            *base.add(i.a())
        };
        DONE
    }
}

/// Where the generator goes on that `enter_generator` has just made the newest
/// frame for, when `caller` waits for its value at `next`.
///
/// # Safety
/// As `enter_callee`.
#[inline(always)]
unsafe fn enter_waiting(rt: &mut Runtime, caller: *mut Frame, next: *const u8) -> Go {
    // SAFETY: by the contract.
    unsafe {
        (*caller).native_pc = next;
        let address = rt.native_address();
        // Called, so that the processor knows where `Yield` returns to.
        let linked = address != rt.stubs.go_on && rt.frame < rt.frame_limit;
        Go {
            address,
            is_call: linked as u64,
        }
    }
}

/// Ends a generator that was built into the loop that steps it.
#[machine]
pub fn finish_generator(rt: &mut Runtime, coroutine: Value) -> u64 {
    // SAFETY: optimized code has the coroutine from a generator.
    let mut coroutine = unsafe { Internal::<Coroutine>::from_known(coroutine) };
    let freed = coroutine.finish();
    rt.heap.sub_bytes(freed);
    0
}

/// Whether this is `next` of generators.
pub fn is_generator_next(rt: &Runtime, f: Object) -> bool {
    rt.realm.try_get(crate::realm::Intrinsic::GeneratorNext) == Some(f)
}

/// What `IterNext` has seen, in its `x`.
pub mod iterated {
    pub const GENERATOR: u8 = 1;
    /// A built-in iterator that a `stepper` can step, of single values or...
    pub const SINGLE: u8 = 2;
    /// ...of entries.
    pub const PAIRS: u8 = 4;
    pub const OTHER: u8 = 8;
    /// Above these bits is the place of the sort in `Stepper::ALL`, of two bits.
    pub const SORT: u8 = 4;
    /// An iterator with a `next` in JavaScript. `Runtime::forwarded_at` says which.
    pub const USER: u8 = 64;
}

/// Functions that step a sort of built-in iterators: of entries if `pairs`, else
/// of single values. They answer 0, with nothing done, if it is something else,
/// 1 at the end, and otherwise where the value, or key and value, are.
macro_rules! steppers {
    ($($name:ident: $stepper:ident,)*) => {
        $(#[machine]
            fn $name(rt: &mut Runtime, iterator: Value, pairs: u64) -> u64 {
            step_builtin(rt, Stepper::$stepper, iterator, pairs as u32 != 0)
        })*
        /// The one for a sort, with its name.
        pub fn stepper(of: Stepper) -> (Address, &'static str) {
            match of {
                $(Stepper::$stepper => (Address::of3($name), stringify!($name)),)*
            }
        }
    };
}
steppers! { step_map: Map, step_set: Set, step_array: Array, step_string: String, }

#[inline(always)]
fn step_builtin(rt: &mut Runtime, stepper: Stepper, iterator: Value, pairs: bool) -> u64 {
    match rt.step_parts(stepper, iterator, pairs) {
        None => 0,
        Some(None) => 1,
        Some(Some(parts)) => {
            rt.iterated = parts;
            &raw const rt.iterated as u64
        }
    }
}

/// `IterNext`
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn iter_next(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract; the iterator is in the frame's registers.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let slots = base.add(i.b());
        if rt.enter_generator(*slots, *slots.add(1), Value::UNDEFINED, 0, i.a()) {
            // Feedback lives in the instruction.
            *(pc as *mut u8).add(1) |= iterated::GENERATOR;
            let code = (*rt.frame).code.unwrap_unchecked();
            rt.forwarded.note(pc as usize, code);
            return rt.native_address();
        }
        if helper_try!(rt, rt.enter_next(slots, i.a())) {
            let callee = (*rt.frame).code.unwrap_unchecked();
            *(pc as *mut u8).add(1) |= iterated::USER;
            rt.forwarded.note(pc as usize, callee);
            if callee.native.is_null() && callee.heat >= rt.hot {
                rt.try_compile(callee);
            }
            return rt.native_address();
        }
        if (*pc).x() & (iterated::SINGLE | iterated::PAIRS | iterated::OTHER) == 0
            && !(*slots.add(1)).is_empty()
        {
            // Also feedback, by trying what optimized code would do.
            let stepper = rt.stepper(*slots.add(1));
            for (bit, pairs) in [(iterated::SINGLE, false), (iterated::PAIRS, true)] {
                let Some(stepper) = stepper else { break };
                let Some(step) = rt.step_parts(stepper, *slots, pairs) else {
                    continue;
                };
                *(pc as *mut u8).add(1) |= bit | (stepper as u8) << iterated::SORT;
                if let Some(parts) = step {
                    *base.add(i.a()) = if pairs {
                        rt.new_array_from(&parts).into()
                    } else {
                        parts[0]
                    };
                    return NEXT;
                }
                *slots = Value::UNDEFINED;
                (*rt.frame).pc = pc.add(1).offset(i.c_signed() as isize);
                return rt.native_address();
            }
            *(pc as *mut u8).add(1) |= iterated::OTHER;
        }
        let go = iterate(rt, pc);
        if !go.address.is_null() || go.is_call == 0 {
            return go.address;
        }
        (*rt.frame).pc = pc.add(1).offset(i.c_signed() as isize);
        rt.native_address()
    }
}

/// `IterResume`, the step of `yield*`: a generator that is gone on with runs on a
/// frame of its own, and its result object goes to the register of the result.
///
/// # Safety
/// As `step`.
#[machine]
pub unsafe fn iter_resume(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract; iterator, `next`, value and mode are in the
    // frame's registers.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let (iterator, next) = (*base.add(i.b()), *base.add(i.b() + 1));
        let (value, mode) = (*base.add(i.c()), *base.add(i.c() + 1));
        if mode.as_int() == opon_bytecode::isa::resume::NEXT
            && rt.enter_generator(iterator, next, value, frame_flag::BY_CALL, i.a())
        {
            return rt.native_address();
        }
        step(rt, pc)
    }
}

/// `IterUnwrap`
///
/// # Safety
/// As `step`. What is unwrapped is an object.
#[machine]
pub unsafe fn iter_unwrap(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let result = (*base.add(i.b())).as_object().expect("checked before");
        // Mostly one that the runtime has made, and nobody has changed.
        let own = rt.realm.iter_result_shape;
        let is_own = result.shape_id() == own.id();
        let done = if is_own {
            result.slot(own, 1)
        } else {
            helper_try!(rt, rt.get(result, rt.names.done))
        };
        let done = crate::convert::to_boolean(done);
        if done || i.x() == 0 {
            *base.add(i.a()) = if is_own {
                result.slot(own, 0)
            } else {
                helper_try!(rt, rt.get(result, rt.names.value))
            };
        }
        if !done {
            return NEXT;
        }
        (*rt.frame).pc = pc.add(1).offset(i.c_signed() as isize);
        rt.native_address()
    }
}

/// `Await`
///
/// # Safety
/// As `step`, in an async function.
#[machine]
pub unsafe fn suspend_await(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        let value = *base.add(i.b());
        let mut coroutine = rt.suspend(pc.add(1), i.a());
        if rt.await_value(coroutine, value).is_err() {
            let _: Result<()> = rt.throw_again();
            return rt.native_unwind();
        }
        coroutine.state = CoroutineState::Awaiting;
        if (*rt.frame).flags & frame_flag::RESUMED != 0 {
            rt.pop_frame();
            rt.native_result = Ok(Value::UNDEFINED);
            return rt.stubs.returned;
        }
        // The first stop: the caller gets the promise.
        let promise = rt.new_promise();
        coroutine.promise = promise.into();
        give_promise(rt, promise)
    }
}

/// Ends the frame of an async function, whose call gives its promise.
///
/// # Safety
/// The newest frame is one, with `ASYNC`.
unsafe fn give_promise(rt: &mut Runtime, promise: Object) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let frame = rt.pop_frame();
        if frame.flags & frame_flag::ENTRY != 0 {
            rt.native_result = Ok(promise.into());
            return rt.stubs.returned;
        }
        let caller = &*rt.frame;
        if caller.native_pc.is_null() {
            *caller.base.add(frame.result as usize) = promise.into();
            return rt.native_address();
        }
        rt.native_value = promise.into();
        rt.stubs.deliver
    }
}

/// Operators whose operands are of any type, without the interpreter: its
/// frame is large.
///
/// # Safety
/// As `step`. The instruction is one of those below.
#[machine]
pub unsafe fn operate(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract.
    unsafe {
        let (i, base, code) = fetch(rt, pc);
        // For `LoadRest` this is a number, but still one below the registers.
        let a = *base.add(i.b());
        if i.op() == Op::Runtime {
            let args = std::slice::from_raw_parts_mut(base.add(i.b()), i.c());
            let result = helper_try!(rt, rt.runtime_function(i.x(), code, args));
            *base.add(i.a()) = result;
            return NEXT;
        }
        // Not all have a second register.
        let b = || *base.add(i.c());
        let result: Value = match i.op() {
            Op::Add | Op::AddI => {
                let b = if i.op() == Op::Add {
                    b()
                } else {
                    Value::int(i.c_signed())
                };
                if a.is_number() && b.is_number() {
                    // Which also tells of results that are no int.
                    return step(rt, pc);
                }
                let bits = crate::ops::feedback(a, b);
                if (*pc).x() & bits == 0 {
                    // Feedback lives in the instruction.
                    *(pc as *mut u8).add(1) |= bits;
                }
                helper_try!(rt, rt.add(a, b))
            }
            Op::Concat => {
                let parts = std::slice::from_raw_parts(base.add(i.b()), i.c());
                helper_try!(rt, rt.concat_values(parts))
            }
            Op::In => match has_key(rt, a, b()) {
                2 => helper_try!(rt, rt.in_operator(a, b())).into(),
                has => {
                    rt.note_question(pc, b(), a);
                    (has != 0).into()
                }
            },
            Op::InstanceOf => match instance_of(rt, a, b()) {
                is @ (0 | 1) => {
                    rt.note_instance(pc, a, b());
                    (is != 0).into()
                }
                2 => helper_try!(rt, rt.instance_of(a, b())).into(),
                is => (is != 0).into(),
            },
            Op::ToObject => helper_try!(rt, rt.to_object(a)).into(),
            Op::ToString if a.is_object() || a.is_symbol() => {
                helper_try!(rt, rt.to_string(a)).into()
            }
            Op::ToString => a,
            Op::Typeof => rt.type_of(a).into(),
            Op::LoadArguments => {
                let frame = *rt.frame;
                rt.arguments_of(&frame, i.x(), a).into()
            }
            Op::LoadRest => {
                let frame = &*rt.frame;
                let args = std::slice::from_raw_parts(frame.args, frame.argc as usize);
                rt.new_array_from(args.get(i.b()..).unwrap_or(&[])).into()
            }
            Op::ToKey => {
                if i.b() != i.c() && b().is_nullish() {
                    helper_try!(rt, rt.get_indexed(b(), a));
                }
                if a.as_index().is_some() || a.is_string() || a.is_symbol() {
                    a
                } else {
                    helper_try!(rt, rt.to_property_key(a)).to_value(rt)
                }
            }
            _ => return step(rt, pc),
        };
        *base.add(i.a()) = result;
        NEXT
    }
}

/// What the last constructor on the right of `instanceof` was found to have: the
/// usual `Symbol.hasInstance`, and `prototype` as a plain property.
pub(crate) struct InstanceOf {
    constructor: Value,
    shape: u32,
    epoch: u32,
    /// Of `prototype`.
    slot: usize,
}
impl Default for InstanceOf {
    fn default() -> InstanceOf {
        InstanceOf {
            constructor: Value::EMPTY,
            shape: 0,
            epoch: 0,
            slot: 0,
        }
    }
}

/// `value instanceof constructor`: 0 or 1, or 2 if finding out could run code.
#[machine]
pub fn instance_of(rt: &mut Runtime, value: Value, constructor: Value) -> u64 {
    const UNKNOWN: u64 = 2;
    let last = &rt.last_instance_of;
    let Some(f) = constructor.as_object() else {
        return UNKNOWN;
    };
    if last.constructor != constructor || last.shape != f.shape_id() || last.epoch != rt.proto_epoch
    {
        if f.kind() != Kind::Function || f.has_flag(flag::LAZY_FUNCTION) {
            return UNKNOWN;
        }
        let shape = f.shape(rt);
        let key = crate::symbol::PropertyKey::symbol(rt.symbols.has_instance);
        let Some(Some(found)) = rt.find_from(shape, key) else {
            return UNKNOWN;
        };
        let usual = found.holder.is_some_and(|holder| {
            let method = holder.slot(holder.shape(rt), found.slot);
            // One that may be written or defined again could become another
            // without a sign.
            found.attrs & (attr::ACCESSOR | attr::WRITABLE | attr::CONFIGURABLE) == 0
                && builtins::function::is_default_has_instance(method)
        });
        let own = shape.lookup(rt.names.prototype);
        let Some((slot, attrs)) = own.filter(|_| usual) else {
            return UNKNOWN;
        };
        if attrs & attr::ACCESSOR != 0 {
            return UNKNOWN;
        }
        rt.last_instance_of = InstanceOf {
            constructor,
            shape: shape.cache_id(),
            epoch: rt.proto_epoch,
            slot,
        };
    }
    let Some(mut o) = value.as_object() else {
        return 0;
    };
    let Some(proto) = f.slot(f.shape(rt), rt.last_instance_of.slot).as_object() else {
        return UNKNOWN;
    };
    loop {
        if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) {
            return UNKNOWN;
        }
        match o.shape(rt).proto() {
            Some(next) if next == proto => return 1,
            Some(next) => o = next,
            None => return 0,
        }
    }
}

/// `key in object`, likewise.
#[machine]
pub fn has_key(rt: &mut Runtime, key: Value, object: Value) -> u64 {
    use crate::shared::how;
    let Some(o) = object.as_object() else {
        return 2;
    };
    let name = match key.as_string() {
        Some(s) => s.known_interned().filter(|s| !s.is_index_name()),
        None => None,
    };
    let Some(name) = name else {
        return 2;
    };
    if let Some(entry) = rt.shared.find(o.shape_id(), name.addr(), rt.proto_epoch) {
        return (entry.how != how::ABSENT) as u64;
    }
    match rt.learn_key(o, crate::symbol::PropertyKey(name.addr())) {
        Some(has) => has as u64,
        None => 2,
    }
}

/// `Call` of a native function: keeps to one frame.
///
/// # Safety
/// As `step`, and the callee is a native function.
#[machine]
pub unsafe fn call_native(rt: &mut Runtime, pc: *const Instr) -> *const u8 {
    // SAFETY: by the contract; the window is in the frame's registers.
    unsafe {
        let (i, base, _) = fetch(rt, pc);
        (*rt.frame).pc = pc.add(2);
        helper_try!(rt, rt.check_stack());
        let window = base.add(i.b());
        let f = crate::object::Object::from_cell((*window).0);
        let args = std::slice::from_raw_parts(window.add(LINKAGE), i.c());
        let result = rt.call_native(f, *window.add(1), args, Value::UNDEFINED);
        *base.add(i.a()) = helper_try!(rt, result);
        NEXT
    }
}

/// The array that a copy of the method, by its number, fills.
#[machine]
pub fn hosted_list(rt: &mut Runtime, method: u64, length: u64) -> Value {
    let method = Method::numbered(method as u32 as usize).expect("from `Method`");
    rt.hosted_list(method, length as u32 as usize).into()
}
/// Copies the properties of an object to a new one, if that is copying slots.
/// Answers whether it was. Nullish values have none.
#[machine]
pub fn copy_plain(rt: &mut Runtime, to: Value, from: Value) -> u64 {
    match (to.as_object(), from.as_object()) {
        (Some(to), Some(from)) => rt.copy_plain_object(to, from) as u64,
        _ => from.is_nullish() as u64,
    }
}
/// How many elements `ArraySpread` was given each time, from what it noted in
/// its `x`, if they were always as many and few.
pub fn spread_length(x: u8) -> Option<usize> {
    (1..=SPREAD_MAX + 1).contains(&x).then(|| x as usize - 1)
}
const SPREAD_MAX: u8 = 8;
/// Notes it.
///
/// # Safety
/// `pc` is an `ArraySpread` of live code.
pub(crate) unsafe fn note_spread(pc: *const Instr, from: Value) {
    let count = from.as_object().filter(|o| o.is_array_kind());
    let count = count.map_or(u32::MAX, |a| a.array_length());
    let now = if count <= SPREAD_MAX as u32 {
        count as u8 + 1
    } else {
        u8::MAX
    };
    // SAFETY: by the contract; feedback lives in the instruction.
    unsafe {
        let x = (pc as *mut u8).add(1);
        *x = if matches!(*x, 0) || *x == now {
            now
        } else {
            u8::MAX
        };
    }
}
/// `ArraySpread` of a plain array. Answers whether it was one.
#[machine]
pub fn spread_array(rt: &mut Runtime, array: Value, from: Value) -> u64 {
    let source = rt
        .is_plain_array(from)
        .filter(|a| !a.is_sparse() && !rt.indexed_prototypes);
    let Some(source) = source else { return 0 };
    let array = array.as_object().expect("an array literal");
    rt.work_unchecked(source.array_length() as usize);
    rt.spread_plain(array, source);
    1
}
/// `ArrayPush` of a value.
#[machine]
pub fn push_new(rt: &mut Runtime, array: Value, value: Value) {
    let array = array.as_object().expect("an array literal");
    rt.push_element(array, value);
    array.set_array_length(array.array_length() + 1);
}

/// `typeof v`
#[machine]
pub fn type_of(rt: &mut Runtime, v: Value) -> Value {
    rt.type_of(v).into()
}

/// `a % b`
#[machine]
pub fn remainder(a: f64, b: f64) -> f64 {
    crate::ops::remainder(a, b)
}
/// `a ** b`
#[machine]
pub fn power(a: f64, b: f64) -> f64 {
    crate::ops::power(a, b)
}
/// `ToInt32`
#[machine]
pub fn to_int32(a: f64) -> u64 {
    crate::convert::double_to_int32(a) as u32 as u64
}

/// The two strings joined, or empty if that would be too long.
///
/// # Safety
/// Both are strings.
#[machine]
pub unsafe fn concat(rt: &mut Runtime, a: Value, b: Value) -> Value {
    let (Some(x), Some(y)) = (a.as_string(), b.as_string()) else {
        return Value::EMPTY;
    };
    if x.len() + y.len() > crate::string::MAX_LENGTH {
        return Value::EMPTY;
    }
    rt.concat_strings(x, y).into()
}

/// Values that `concat_parts` takes.
pub const MAX_PARTS: usize = 5;

/// The `count` characters of a string from `from` on, all of which it has.
///
/// # Safety
/// That is so.
#[machine]
pub unsafe fn substring(rt: &mut Runtime, s: Value, from: u64, count: u64) -> Value {
    let (from, count) = (from as u32 as usize, count as u32 as usize);
    // SAFETY: by the contract.
    let s = unsafe { s.as_string().unwrap_unchecked() };
    debug_assert!(from + count <= s.len());
    rt.substring(s, from, from + count).into()
}

/// Primitive values, none of them a symbol, as one string. Those after the last
/// are empty, and so is the answer if it would be too long.
#[machine]
pub fn concat_parts(rt: &mut Runtime, a: Value, b: Value, c: Value, d: Value, e: Value) -> Value {
    let all = [a, b, c, d, e];
    let count = all.iter().position(|v| v.is_empty()).unwrap_or(MAX_PARTS);
    let parts = &all[..count];
    if let Some(s) = rt.concat_short(parts) {
        return s.into();
    }
    let mut joined = rt.empty_string();
    for &part in parts {
        let Ok(s) = rt.to_string(part) else {
            return Value::EMPTY;
        };
        if joined.len() + s.len() > crate::string::MAX_LENGTH {
            return Value::EMPTY;
        }
        joined = rt.concat_strings(joined, s);
    }
    joined.into()
}

/// The value of a regular expression literal, or empty if it was not one of the
/// last.
#[machine]
pub fn regexp_literal(rt: &mut Runtime, pattern: Value, flags: Value) -> Value {
    builtins::regexp::known_literal(rt, pattern, flags).unwrap_or(Value::EMPTY)
}

/// The string of one code unit.
#[machine]
pub fn char_string(rt: &mut Runtime, unit: u64) -> Value {
    rt.char_string(unit as u16).into()
}

/// Appends to a plain array if nothing can notice; answers whether it did.
///
/// # Safety
/// `array` is an array.
#[machine]
pub unsafe fn append(rt: &mut Runtime, array: Value, i: u64, value: Value) -> u64 {
    let Some(o) = array.as_object() else { return 0 };
    let refuses = flag::ELEMENTS_READONLY | flag::NON_EXTENSIBLE | flag::LENGTH_READONLY;
    let idx = i as i32;
    let len = o.elements().len();
    if o.has_flag(refuses)
        || rt.indexed_prototypes
        || o.is_sparse()
        || idx < 0
        || (idx as usize) >= crate::object::MAX_ELEMENTS
    {
        return 0;
    }
    let idx = idx as u32;
    if idx as usize == len {
        rt.push_element(o, value);
    } else if idx as usize > len && rt.stays_dense(o, idx as usize) {
        rt.put_element(o, idx, value, crate::shape::attr::ALL);
    } else {
        return 0;
    }
    // `new Array(n)` has a length before it has elements.
    if o.array_length() <= idx {
        o.set_array_length(idx + 1);
    }
    1
}

/// Native functions that the optimizer does itself or calls directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    Abs,
    Floor,
    Ceil,
    Trunc,
    Sqrt,
    Min,
    Max,
    Imul,
    Random,
    /// A machine function `f64 -> f64`.
    Unary(Address, &'static str),
    /// A machine function `(f64, f64) -> f64`.
    Binary(Address, &'static str),
    CharCodeAt,
    CodePointAt,
    CharAt,
    FromCharCode,
    /// `slice` and `substring` of strings.
    Slice,
    Substring,
    Push,
    Pop,
    ArrayAt,
    MapGet,
    MapHas,
    MapSet,
    SetHas,
    SetAdd,
    ObjectCreate,
    ReflectGet,
    ReflectHas,
    /// `Object.hasOwn`
    HasOwn,
    /// `Object.prototype.hasOwnProperty`
    HasOwnProperty,
    /// Of a `DataView`.
    ViewGet(crate::typed_array::Element),
    ViewSet(crate::typed_array::Element),
}

/// Which of them a function is.
pub fn builtin(f: Object) -> Option<Builtin> {
    let native = crate::function::native(f);
    let f = native.function;
    builtins::math::identify(f)
        .or_else(|| builtins::string::identify(f))
        .or_else(|| builtins::array::identify(f))
        .or_else(|| builtins::collections::identify(f))
        .or_else(|| builtins::data_view::identify(f, native.magic))
        .or_else(|| builtins::reflect::identify(f))
        .or_else(|| builtins::object::identify(f))
}

/// `map.get(key)`, or empty if this is no map.
#[machine]
pub fn map_get(_: &mut Runtime, map: Value, key: Value) -> Value {
    builtins::collections::get_of(map, key)
}
/// `map.has(key)`: 0 or 1, or 2 if this is no map.
#[machine]
pub fn map_has(_: &mut Runtime, map: Value, key: Value) -> u64 {
    builtins::collections::has_in(map, key, false).map_or(2, |has| has as u64)
}
/// `set.has(value)`, likewise.
#[machine]
pub fn set_has(_: &mut Runtime, set: Value, key: Value) -> u64 {
    builtins::collections::has_in(set, key, true).map_or(2, |has| has as u64)
}
/// `map.set(key, value)`. Answers whether this is a map.
#[machine]
pub fn map_set(rt: &mut Runtime, map: Value, key: Value, value: Value) -> u64 {
    builtins::collections::set_in(rt, map, key, value) as u64
}
/// `set.add(value)`. Answers whether this is a set.
#[machine]
pub fn set_add(rt: &mut Runtime, set: Value, value: Value) -> u64 {
    builtins::collections::add_to(rt, set, value) as u64
}

#[machine]
pub fn round(x: f64) -> f64 {
    opon_num::math::round(x)
}
#[machine]
pub fn atan2(y: f64, x: f64) -> f64 {
    opon_num::math::atan2(y, x)
}
/// `Math.random()`
#[machine]
pub fn random(rt: &mut Runtime) -> f64 {
    rt.realm.random.next_f64()
}
/// The code unit at an index, or -1 past the end. Not for anything but a
/// string.
#[machine]
pub fn char_code_at(s: Value, i: u64) -> u64 {
    let unit = s.as_string().and_then(|s| s.text().get(i as u32 as usize));
    unit.map_or(u32::MAX as u64, |unit| unit as u64)
}
/// How two strings order: -1, 0 or 1.
#[machine]
pub fn string_order(a: Value, b: Value) -> u64 {
    let order = match (a.as_string(), b.as_string()) {
        (Some(a), Some(b)) => a.text().order(b.text()),
        _ => std::cmp::Ordering::Equal,
    };
    order as i32 as u32 as u64
}
/// `array.push(value)`: the new length, or 0 if this is no plain case.
///
/// # Safety
/// `array` is an array.
#[machine]
pub unsafe fn push(rt: &mut Runtime, array: Value, value: Value) -> u64 {
    let Some(o) = array.as_object() else { return 0 };
    let len = o.array_length();
    // SAFETY: by the contract.
    if unsafe { append(rt, array, len as u64, value) } != 0 {
        len as u64 + 1
    } else {
        0
    }
}
/// `array.pop()`, or empty if this is no plain case.
///
/// # Safety
/// `array` is an array.
#[machine]
pub unsafe fn pop(_: &mut Runtime, array: Value) -> Value {
    let Some(o) = array.as_object() else {
        return Value::EMPTY;
    };
    let refuses = flag::ELEMENTS_READONLY | flag::NON_EXTENSIBLE | flag::LENGTH_READONLY;
    let len = o.elements().len();
    if len == 0 || o.has_flag(refuses) || o.is_sparse() || o.array_length() as usize != len {
        return Value::EMPTY;
    }
    let last = o.elements()[len - 1];
    if !last.is_empty() {
        o.truncate_dense(len - 1);
        o.set_array_length(len as u32 - 1);
    }
    last
}

/// A cell of memory for an object that machine code fills in at once.
///
/// # Safety
/// The header is a `Cell`'s and fits the size.
#[machine]
pub unsafe fn alloc(rt: &mut Runtime, size: u64, header: u64) -> *mut u8 {
    // SAFETY: by the contract.
    let header = unsafe { std::mem::transmute::<u64, crate::cell::Cell>(header) };
    rt.alloc_cell(size as usize, header).as_ptr() as *mut u8
}

/// Where baseline code goes on after the call at `pc` when its callee returns.
/// Null if it has no such place, which leaves it to the interpreter.
pub fn continuation(code: Internal<Code>, pc: usize) -> *const u8 {
    match code
        .native_returns
        .binary_search_by_key(&(pc as u32), |r| r.0)
    {
        // SAFETY: an offset in the code.
        Ok(i) => unsafe { code.native.add(code.native_returns[i].1 as usize) },
        Err(_) => std::ptr::null(),
    }
}

/// Where the generator is that an instruction steps, from its register `b`: the
/// iterator of an `IterNext`, or `this` of a call of `next`.
pub fn stepped_by(flags: u32) -> usize {
    (flags & frame_flag::BY_CALL != 0) as usize
}

/// An activation that was inlined, for `Runtime::push_inlined`.
#[derive(Clone, Copy)]
pub struct Inlined {
    pub code: Internal<Code>,
    /// Its register 0, from the outermost frame's.
    pub base: isize,
    /// The call's result register and instruction in the caller.
    pub result: u32,
    pub call_pc: usize,
    pub flags: u32,
    pub new_target: Value,
    /// A tail call from the function itself: takes over its frame.
    pub replaces: bool,
}

/// A property as compiled code reaches it.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    /// The prototype that has it; `None` for the object itself.
    pub holder: Option<crate::object::Object>,
    /// In the object, not in its slots cell.
    pub inline: bool,
    /// In bytes, there.
    pub offset: u32,
    pub slot: usize,
    pub attrs: u8,
}

impl Runtime {
    /// The first register nothing uses.
    pub fn registers_top(&self) -> *mut Value {
        self.top
    }
    pub fn set_registers_top(&mut self, top: *mut Value) {
        self.top = top;
    }
    /// A cell that optimized code did without so far, for its caller to fill in
    /// before anything can collect. Making it collects nothing.
    pub fn make_cell(&mut self, size: usize, header: u64) -> *mut u8 {
        // SAFETY: a cell header is any word its maker says is one.
        let header = unsafe { std::mem::transmute::<u64, crate::cell::Cell>(header) };
        self.heap.alloc_no_gc(size, header).as_ptr() as *mut u8
    }
    /// The registers of the newest frame.
    pub fn frame_base(&self) -> *mut Value {
        // SAFETY: the newest frame is initialised.
        unsafe { (*self.frame).base }
    }

    /// Makes the frames that inlined calls did without. `base` is the
    /// outermost frame's; registers are in place.
    ///
    /// # Safety
    /// The newest frame runs optimized code that `chain` was inlined into, and
    /// their baseline code exists.
    pub unsafe fn push_inlined(&mut self, base: *mut Value, chain: &[Inlined]) {
        for inlined in chain {
            if inlined.replaces {
                // SAFETY: the newest frame is the function's own.
                unsafe {
                    (*self.frame).code = Some(inlined.code);
                    self.top = base.add(inlined.code.register_count as usize);
                }
                continue;
            }
            // SAFETY: by the contract. Optimized code never needs more frames
            // than are left; see `Runtime::frame_limit`.
            unsafe {
                let caller = &mut *self.frame;
                let code = caller.code.unwrap_unchecked();
                let call = code.instructions[inlined.call_pc].op();
                let after = inlined.call_pc + 1 + call.has_extra() as usize;
                caller.pc = code.instructions.as_ptr().add(after);
                caller.native_pc = continuation(code, inlined.call_pc);
                // A generator's frame has the coroutine of the one being stepped.
                let coroutine = if inlined.flags & frame_flag::RESUMED != 0 {
                    let step = code.instructions[inlined.call_pc];
                    let place = step.b() + stepped_by(inlined.flags);
                    let iterator = *caller.base.add(place);
                    let data = iterator.as_object().and_then(|o| o.data::<GeneratorData>());
                    data.expect("a generator is stepped").coroutine.to_value()
                } else {
                    Value::EMPTY
                };
                let frame = self.frame.add(1);
                let window = base.offset(inlined.base);
                frame.write(Frame {
                    code: Some(inlined.code),
                    base: window,
                    pc: inlined.code.instructions.as_ptr(),
                    result: inlined.result,
                    flags: inlined.flags,
                    native_pc: std::ptr::null(),
                    args: window,
                    argc: 0,
                    new_target: inlined.new_target,
                    coroutine,
                });
                self.frame = frame;
                self.top = window.add(inlined.code.register_count as usize);
            }
        }
    }

    /// Takes back `push_inlined` of a chain above a frame of `code`.
    pub fn pop_inlined(&mut self, chain: &[Inlined], code: Internal<Code>) {
        // SAFETY: the frames were pushed above one that runs the code.
        unsafe {
            self.frame = self.frame.sub(chain.iter().filter(|i| !i.replaces).count());
            (*self.frame).code = Some(code);
            let frame = &*self.frame;
            let code = frame.code.unwrap_unchecked();
            self.top = frame.base.add(code.register_count as usize);
        }
    }

    /// Goes on with the newest frame at an instruction in baseline code or,
    /// without any, in the interpreter. Returns where.
    ///
    /// # Safety
    /// `pc` is in the frame's code and the registers are what it expects.
    pub unsafe fn resume_at(&mut self, pc: usize) -> *const u8 {
        // SAFETY: by the contract.
        unsafe {
            let frame = &mut *self.frame;
            let code = frame.code.unwrap_unchecked();
            frame.pc = code.instructions.as_ptr().add(pc);
            if code.native.is_null() {
                return self.stubs.go_on;
            }
            code.native.add(code.native_entries[pc] as usize)
        }
    }

    /// Two things that decide whether `map` makes a plain array, if it does now:
    /// where a prototype has `constructor`, which is found on arrays, and where
    /// that has `Symbol.species`.
    pub fn default_species(&self) -> Option<[Found; 2]> {
        use crate::realm::Intrinsic::{ArrayConstructor, ArrayPrototype};
        if !builtins::array::makes_default_arrays(self) {
            return None;
        }
        let species = crate::symbol::PropertyKey::symbol(self.symbols.species);
        let wanted = [
            (ArrayPrototype, self.names.constructor),
            (ArrayConstructor, species),
        ];
        let mut all = wanted.iter().filter_map(|&(which, key)| {
            let holder = self.realm.try_get(which)?;
            let found = self.find_from(holder.shape(self), key)??;
            let own = found.holder.is_none();
            own.then_some(Found {
                holder: Some(holder),
                ..found
            })
        });
        Some([all.next()?, all.next()?])
    }

    /// Whether machine code has caught an exception since this was last asked.
    pub fn take_unwound(&mut self) -> bool {
        std::mem::take(&mut self.unwound)
    }

    /// Lets the cache of the instruction at `pc` learn about the object it is
    /// about to read a property of. Returns whether that was news to it, and it
    /// still holds all it has seen.
    ///
    /// # Safety
    /// `pc` is in the code of the newest frame, whose registers are in memory.
    pub unsafe fn teach(&mut self, pc: usize) -> bool {
        // SAFETY: by the contract.
        unsafe {
            let frame = &*self.frame;
            let code = frame.code.unwrap_unchecked();
            let i = code.instructions[pc];
            if !matches!(i.op(), Op::GetProp | Op::GetMethod) {
                return false;
            }
            let object = *frame.base.add(i.b());
            let ic = (*code.data().as_ptr()).ics.as_mut_ptr().add(i.index());
            let known = (*ic).others().len();
            self.learn_get(object, ic, (*ic).key);
            (*ic).others().len() > known && (*ic).misses < Ic::MANY
        }
    }

    /// Tells the call at `pc` of the newest frame what it is about to call: the
    /// baseline tier has quick ways that do not, and what is compiled next would
    /// go by a function that is no longer called.
    ///
    /// # Safety
    /// The frame's registers are in memory, as before the instruction.
    pub unsafe fn teach_call(&mut self, pc: usize) {
        // SAFETY: by the contract; the extra word follows these instructions.
        unsafe {
            let frame = &*self.frame;
            let code = frame.code.unwrap_unchecked();
            let i = code.instructions[pc];
            if matches!(i.op(), Op::Call | Op::TailCall | Op::New)
                && let Some(f) = (*frame.base.add(i.b())).as_object()
            {
                Callees::note(&raw const code.instructions[pc + 1], f);
            }
        }
    }

    /// The function whose frame is the newest.
    pub fn running_function(&self) -> crate::object::Object {
        // SAFETY: the newest frame runs a function.
        unsafe { (*self.frame).callee() }
    }
    /// The function that the call at `pc` has ended up with, if it was always
    /// the same one: see `Forwarded`.
    pub fn forwarded_at(&self, code: &Code, pc: usize) -> Option<Internal<Code>> {
        self.forwarded.at(&raw const code.instructions[pc] as usize)
    }
    /// Notes the shape and name of an access with a computed name.
    fn note_key(&mut self, pc: *const Instr, target: Value, key: Value) {
        let name = match key.as_string() {
            Some(s) => s.known_interned().filter(|s| !s.is_index_name()),
            None => None,
        };
        let name = name.map_or(0, |s| s.addr());
        let name = if key.is_symbol() { key.0 } else { name };
        if let Some(o) = target.as_object()
            && name != 0
        {
            self.keyed.note(pc as usize, o.shape_id(), name);
        }
    }
    /// Notes the shape of a result that a user's `next` returns at `pc`.
    fn note_step(&mut self, pc: *const Instr, result: Value) {
        if let Some(o) = result.as_object()
            && o.kind() == Kind::Object
        {
            // Any name that is always there will do.
            self.keyed
                .note(pc as usize, o.shape_id(), self.names.done.0);
        }
    }
    /// `Number.prototype`, if it has been made, for code that is going to rely on
    /// what it has for as long as the prototype epoch stays the same. No shape
    /// names it as the prototype of numbers, so this has to say that it is one.
    pub fn prototype_of_numbers(&mut self) -> Option<crate::object::Object> {
        let proto = self
            .realm
            .try_get(crate::realm::Intrinsic::NumberPrototype)?;
        self.mark_string_prototype(proto);
        Some(proto)
    }
    /// Notes that an object was asked for a property of this name.
    fn note_question(&mut self, pc: *const Instr, target: Value, key: Value) {
        let name = key.as_string().and_then(|s| s.known_interned());
        if let Some(name) = name.filter(|s| !s.is_index_name())
            && let Some(o) = target.as_object()
        {
            self.asked.note(pc as usize, name.addr(), o.shape_id());
        }
    }
    fn note_instance(&mut self, pc: *const Instr, value: Value, constructor: Value) {
        let shape = value.as_object().map_or(0, |o| o.shape_id());
        self.asked.note(pc as usize, constructor.0, shape);
    }
    /// What the instruction at `pc` has always been asked, and the shapes of the
    /// objects it was asked about: none if there were too many.
    pub fn asked_at(&self, code: &Code, pc: usize) -> Option<(Value, Vec<crate::shape::Shape>)> {
        let question = self.asked.at(&raw const code.instructions[pc] as usize)?;
        let shapes = question.shapes().map(|id| self.cached_shape(id));
        Some((Value(question.what), shapes.collect::<Option<_>>()?))
    }
    /// Whether objects with a shape have a property of this name, themselves or
    /// from a prototype. `None` if the shape does not tell. The answer is good
    /// for as long as the prototype epoch is.
    pub fn shape_has(
        &self,
        shape: crate::shape::Shape,
        key: crate::symbol::PropertyKey,
        own: bool,
    ) -> Option<bool> {
        if !shape.tells_of(key == self.names.length) {
            return None;
        }
        let found = self.find_from(shape, key)?;
        Some(found.is_some_and(|f| !own || f.holder.is_none()))
    }
    /// Whether a prototype of objects with a shape is `proto`, likewise.
    pub fn shape_inherits(
        &self,
        shape: crate::shape::Shape,
        proto: crate::object::Object,
    ) -> Option<bool> {
        let is_proxy = |o: crate::object::Object| crate::shape::Sort::of_object(o).is_proxy();
        if shape.sort().is_proxy() {
            return None;
        }
        let mut next = shape.proto();
        while let Some(o) = next {
            if o == proto {
                return Some(true);
            }
            if is_proxy(o) {
                return None;
            }
            next = o.shape(self).proto();
        }
        Some(false)
    }
    /// What `value instanceof f` looks for, if that is all it does.
    pub fn instances_have(&self, f: crate::object::Object) -> Option<crate::object::Object> {
        if f.kind() != Kind::Function || f.has_flag(flag::LAZY_FUNCTION) {
            return None;
        }
        let shape = f.shape(self);
        let key = crate::symbol::PropertyKey::symbol(self.symbols.has_instance);
        let found = self.find_from(shape, key)??;
        let method = found.holder?.slot(found.holder?.shape(self), found.slot);
        // One that may be written or defined again could become another
        // without a sign.
        let usual = found.attrs & (attr::ACCESSOR | attr::WRITABLE | attr::CONFIGURABLE) == 0
            && builtins::function::is_default_has_instance(method);
        let (slot, attrs) = shape.lookup(self.names.prototype).filter(|_| usual)?;
        (attrs & attr::ACCESSOR == 0)
            .then(|| f.slot(shape, slot).as_object())
            .flatten()
    }
    /// Makes an object's type "undefined", as that of `document.all` is.
    pub fn set_html_dda(&mut self, o: crate::object::Object) {
        o.set_flag(flag::IS_HTMLDDA);
        self.html_dda = true;
        // Compiled code that knows of none looks at this.
        self.proto_epoch += 1;
    }
    pub fn has_html_dda(&self) -> bool {
        self.html_dda
    }
    /// The prototype that the call of `Object.create` at `pc` has always had.
    pub fn prototype_at(&self, code: &Code, pc: usize) -> Option<Value> {
        let (_, proto) = self
            .prototypes
            .at(&raw const code.instructions[pc] as usize)?;
        Some(Value(proto))
    }
    /// The shape of `{ value, done }`.
    pub fn result_shape(&self) -> crate::shape::Shape {
        self.realm.iter_result_shape
    }
    /// The shape and name that the access at `pc` has always seen.
    pub fn key_at(&self, code: &Code, pc: usize) -> Option<(crate::shape::Shape, Value)> {
        let (shape, key) = self.keyed.at(&raw const code.instructions[pc] as usize)?;
        Some((self.cached_shape(shape)?, Value(key)))
    }
    pub fn proto_epoch(&self) -> u32 {
        self.proto_epoch
    }
    pub fn has_indexed_prototypes(&self) -> bool {
        self.indexed_prototypes
    }
    /// The shape an inline cache names, if there still is one.
    pub fn cached_shape(&self, id: u32) -> Option<crate::shape::Shape> {
        self.shapes.is_live(id).then(|| self.shapes.get(id))
    }
    /// Looks a property up from a shape, through its prototypes. `None` when
    /// something on the way is not to be relied upon; `Some(None)` when there
    /// is no such property.
    pub fn find_from(
        &self,
        shape: crate::shape::Shape,
        key: crate::symbol::PropertyKey,
    ) -> Option<Option<Found>> {
        let (mut shape, mut holder) = (shape, None);
        loop {
            if let Some((slot, attrs)) = shape.lookup(key) {
                let (inline, offset) = crate::access::place(shape, slot);
                return Some(Some(Found {
                    holder,
                    inline,
                    offset,
                    slot,
                    attrs,
                }));
            }
            let Some(proto) = shape.proto() else {
                return Some(None);
            };
            if !crate::access::is_cacheable(self, proto, key) || proto.has_flag(flag::LAZY_FUNCTION)
            {
                return None;
            }
            holder = Some(proto);
            shape = proto.shape(self);
        }
    }
    /// The shape `new` gives an object whose prototype is this one.
    pub fn shape_of_instances(&mut self, proto: crate::object::Object) -> crate::shape::Shape {
        self.root_shape(Some(proto), crate::object::DEFAULT_INLINE)
    }
    /// The shape `NewObject` starts with, given its hint.
    pub fn shape_of_new_object(&mut self, hint: usize) -> crate::shape::Shape {
        use crate::object::{DEFAULT_INLINE, MAX_INLINE};
        let inline = if hint <= DEFAULT_INLINE {
            DEFAULT_INLINE
        } else {
            (hint | 1).min(MAX_INLINE)
        };
        let proto = self.intrinsic(crate::realm::Intrinsic::ObjectPrototype);
        self.root_shape(Some(proto), inline)
    }
    /// The shapes of the running realm's new arrays and functions.
    pub fn root_shapes(&self) -> (crate::shape::Shape, crate::shape::Shape) {
        (self.realm.array_shape, self.realm.function_shape)
    }
    /// The address of the free list for cells of a size, if there is one.
    pub fn free_list(&self, size: usize) -> Option<*const u8> {
        self.heap.free_list(size)
    }
}
