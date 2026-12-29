//! The interpreter.
//!
//! Registers live in one region that never moves; a call's window overlaps
//! the caller's outgoing arguments, so arguments are passed without copying.
//! Calls between JavaScript functions stay in one Rust frame.

use crate::cell::{Kind, flag};
use crate::code::{Callees, Code};
use crate::convert::{strict_equals, to_boolean};
use crate::error::{CallInfo, StackFrame};
use crate::function::{Args, bound, js, native};
use crate::heap::Marker;
use crate::native::note_index;
use crate::object::{Internal, List, Object};
use crate::ops;
use crate::promise::{Coroutine, CoroutineState, GeneratorData, Outcome};
use crate::props::Descriptor;
use crate::runtime::{FUEL, Result, Runtime};
use crate::scope::Scope;
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_bytecode::isa::{Instr, Op, method_flag, resume, seen, seen_index};
use opon_syntax::ast::FnKind;
use std::cmp::Ordering;

pub mod frame_flag {
    /// Returning leaves the Rust function that runs the frame.
    pub const ENTRY: u32 = 1;
    /// Called with `new`: a result that is no object is replaced by `this`.
    pub const CONSTRUCT: u32 = 2;
    /// A derived constructor, which must return an object or have set `this`.
    pub const DERIVED: u32 = 4;
    /// An async function that has not stopped yet.
    pub const ASYNC: u32 = 8;
    /// The frame of a resumed coroutine. Without `ENTRY` it is a generator's
    /// that the instruction before the caller's `pc` resumed; see `deliver`.
    pub const RESUMED: u32 = 16;
    /// Resumed by a call of `next`, which wants a result object.
    pub const BY_CALL: u32 = 32;
    /// With `ENTRY`: a callback that is called again when it returns; see
    /// `Caller::each`. The frame's `args` point to a `Repeat`.
    pub const REPEAT: u32 = 64;
    /// A call of a user's `next` by the `IterNext` before the caller's `pc`,
    /// which looks into the result; see `deliver`. Never with `ENTRY`.
    pub const ITERATED: u32 = 128;
    /// Took over, by a tail call, a frame whose caller is of another realm.
    /// Compiled code leaves the return from such a frame to the runtime, which
    /// puts the caller's realm back: a caller that knows its callee does not.
    pub const FOREIGN: u32 = 256;
}
use frame_flag::*;

/// An activation. Compiled code relies on this layout.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Frame {
    /// Empty for the frame below all others.
    pub code: Option<Internal<Code>>,
    pub base: *mut Value,
    /// Where to go on, while a callee runs. Kept current for errors too.
    pub pc: *const Instr,
    /// The caller's register that takes the result. Compiled code writes this
    /// and `flags` as one word.
    pub result: u32,
    pub flags: u32,
    /// Machine code that goes on after the call this frame is making, or null
    /// when the interpreter does.
    pub native_pc: *const u8,
    // Calls from compiled code leave the rest unset when it is not needed.
    /// The arguments, `argc` of them. Only for code that `needs_arguments`.
    pub args: *const Value,
    pub argc: u32,
    /// Only with `CONSTRUCT` or `RESUMED`; see `new_target()`.
    pub new_target: Value,
    /// The coroutine of a frame with `RESUMED`.
    pub coroutine: Value,
}

impl Frame {
    pub(crate) fn outermost(base: *mut Value) -> Frame {
        Frame {
            code: None,
            base,
            pc: std::ptr::null(),
            args: base,
            argc: 0,
            result: 0,
            flags: ENTRY,
            new_target: Value::UNDEFINED,
            coroutine: Value::EMPTY,
            native_pc: std::ptr::null(),
        }
    }
    pub(crate) fn trace(&self, marker: &mut Marker) {
        if let Some(code) = self.code {
            marker.mark(code.as_cell());
        }
        marker.value(self.new_target());
        if self.flags & RESUMED != 0 {
            marker.value(self.coroutine);
        }
    }
    #[inline(always)]
    pub(crate) fn new_target(&self) -> Value {
        if self.flags & (CONSTRUCT | RESUMED) != 0 {
            self.new_target
        } else {
            Value::UNDEFINED
        }
    }
    /// # Safety
    /// The frame runs a function.
    #[inline(always)]
    pub(crate) unsafe fn callee(&self) -> Object {
        // SAFETY: the callee is two registers below the window.
        unsafe { Object::from_cell((*self.base.sub(2)).0) }
    }
}

/// The instruction being interpreted. Its operands are read where they are, each
/// with one small load: cutting them out of a register takes the processor three
/// steps for each. The code outlives the instruction, as the frame holds it.
#[derive(Clone, Copy)]
struct Here(*const Instr);
impl Here {
    #[inline(always)]
    fn half(self, k: usize) -> u16 {
        // SAFETY: made from a `pc` that points at an instruction, a word that
        // is aligned for all its parts.
        unsafe {
            if cfg!(target_endian = "little") {
                *(self.0 as *const u16).add(k)
            } else {
                ((*self.0).0 >> (16 * k)) as u16
            }
        }
    }
    #[inline(always)]
    fn op(self) -> Op {
        // Not from the whole word: the compiler would then cut every operand
        // out of it again, before it even knows which ones are wanted.
        // SAFETY: as `half`.
        unsafe {
            if cfg!(target_endian = "little") {
                Op::from_u8(*(self.0 as *const u8))
            } else {
                (*self.0).op()
            }
        }
    }
    #[inline(always)]
    fn x(self) -> u8 {
        // SAFETY: as `half`.
        unsafe {
            if cfg!(target_endian = "little") {
                *(self.0 as *const u8).add(1)
            } else {
                (*self.0).x()
            }
        }
    }
    #[inline(always)]
    fn a(self) -> usize {
        self.half(1) as usize
    }
    #[inline(always)]
    fn b(self) -> usize {
        self.half(2) as usize
    }
    #[inline(always)]
    fn c(self) -> usize {
        self.half(3) as usize
    }
    #[inline(always)]
    fn b_signed(self) -> i32 {
        self.half(2) as i16 as i32
    }
    #[inline(always)]
    fn c_signed(self) -> i32 {
        self.half(3) as i16 as i32
    }
    #[inline(always)]
    fn imm(self) -> i32 {
        // SAFETY: as `half`.
        unsafe {
            if cfg!(target_endian = "little") {
                *(self.0 as *const i32).add(1)
            } else {
                (*self.0).imm()
            }
        }
    }
    #[inline(always)]
    fn index(self) -> usize {
        self.c() | (self.x() as usize) << 16
    }
}

/// Registers below a frame's window: callee and `this`.
pub const LINKAGE: usize = 2;

/// Elements or characters that take a built-in about as long as a call.
const PER_FUEL: usize = 16;

impl Runtime {
    // --- Calls from Rust ----------------------------------------------------------

    /// `Call(f, this, args)`
    pub fn call(&mut self, f: Value, this: Value, args: &[Value]) -> Result {
        let Some(f) = f.as_object() else {
            return self.throw_not_callable(f, None);
        };
        self.call_object(f, this, args, Value::UNDEFINED)
    }

    /// `Construct(f, args, newTarget)`
    pub fn construct(&mut self, f: Value, args: &[Value], new_target: Value) -> Result {
        match f.as_object() {
            Some(o) if crate::function::is_constructor(f) => {
                self.call_object(o, Value::EMPTY, args, new_target)
            }
            Some(o) if o.is_callable() => {
                let name = self
                    .get(o, self.names.name)?
                    .as_string()
                    .filter(|n| !n.is_empty());
                let name = name.map_or("function".into(), |n| n.to_rust_string());
                self.throw_type(&format!("{name} is not a constructor"))
            }
            _ => {
                let what = self.describe(f);
                self.throw_type(&format!("{what} is not a constructor"))
            }
        }
    }

    /// Calls or, when `new_target` is an object, constructs.
    pub(crate) fn call_object(
        &mut self,
        f: Object,
        this: Value,
        args: &[Value],
        new_target: Value,
    ) -> Result {
        self.check_stack()?;
        match f.kind() {
            Kind::Function => {
                self.tick()?;
                let top = self.top;
                let realm = self.realm;
                let need = LINKAGE + args.len() + 1;
                // SAFETY: compares and writes inside the register region.
                unsafe {
                    if top.add(need) >= self.registers.end() {
                        self.stack_overflow()?;
                    }
                    *top = f.into();
                    *top.add(1) = this;
                    for (i, &arg) in args.iter().enumerate() {
                        *top.add(LINKAGE + i) = arg;
                    }
                    let entered =
                        self.enter_function(f, top.add(LINKAGE), args.len() as u32, new_target, 0);
                    if let Err(throw) = entered {
                        self.top = top;
                        return Err(throw);
                    }
                    (*self.frame).flags |= ENTRY;
                }
                let result = self.run();
                self.top = top;
                // Returning set the realm of the calling JavaScript frame, but
                // a native function of another realm may be in between.
                self.realm = realm;
                result
            }
            Kind::NativeFunction => self.call_native(f, this, args, new_target),
            Kind::BoundFunction => {
                let b = bound(f);
                let mut all = List::with_capacity(self, b.args.len() + args.len());
                b.args.iter().chain(args).for_each(|&v| all.push(self, v));
                let constructs = !new_target.is_undefined();
                let new_target = if new_target == f.into() {
                    b.target.into()
                } else {
                    new_target
                };
                let this = if constructs { Value::EMPTY } else { b.this };
                self.call_object(b.target, this, &all, new_target)
            }
            Kind::CallableProxy if new_target.is_undefined() => {
                crate::proxy::call(self, f, this, args)
            }
            Kind::CallableProxy => crate::proxy::construct(self, f, args, new_target),
            _ => self.throw_not_callable(f.into(), None),
        }
    }

    #[inline(always)]
    pub(crate) fn call_native(
        &mut self,
        f: Object,
        this: Value,
        args: &[Value],
        new_target: Value,
    ) -> Result {
        let cell = native(f);
        let saved = std::mem::replace(&mut self.realm, cell.realm);
        let args = Args {
            this,
            list: args,
            new_target,
            callee: f,
        };
        let result = (cell.function)(self, &args);
        self.realm = saved;
        result
    }

    /// Pushes the frame of a JavaScript function whose window, with `argc`
    /// arguments, is at `base`.
    ///
    /// # Safety
    /// `base` points into the register region, with callee and `this` below.
    #[inline(always)]
    pub(crate) unsafe fn enter_function(
        &mut self,
        f: Object,
        base: *mut Value,
        argc: u32,
        new_target: Value,
        result: u32,
    ) -> Result<()> {
        let mut code = js(f).code;
        self.ready_code(code)?;
        // SAFETY: writes stay below the end of both regions, checked first.
        unsafe {
            let mut window = base;
            if code.flags.needs_arguments {
                window = base.add(argc as usize + LINKAGE);
            }
            let top = window.add(code.register_count as usize);
            let frame = self.frame.add(1);
            if top >= self.top_limit || frame >= self.frames_end {
                self.stack_overflow()?;
            }
            if window != base {
                // The originals stay below for `arguments` and rest.
                let count = (argc.min(code.param_count)) as usize + LINKAGE;
                base.sub(LINKAGE)
                    .copy_to_nonoverlapping(window.sub(LINKAGE), count);
            }
            for i in argc..code.param_count {
                *window.add(i as usize) = Value::UNDEFINED;
            }
            let mut flags = if code.flags.is_async && !code.flags.is_generator {
                ASYNC
            } else {
                0
            };
            if !new_target.is_undefined() {
                flags |= CONSTRUCT;
                if code.kind == FnKind::DerivedConstructor {
                    flags |= DERIVED;
                } else {
                    // `OrdinaryCreateFromConstructor`, for `this`.
                    self.top = top;
                    let this = self.new_this(new_target)?;
                    *window.sub(1) = this.into();
                }
            } else if f.has_flag(flag::CLASS) {
                let name = code.name_text();
                let message = format!("Class constructor {name} cannot be invoked without 'new'");
                return self.in_realm(code.realm, |rt| rt.throw_type(&message));
            }
            frame.write(Frame {
                code: Some(code),
                base: window,
                pc: code.instructions.as_ptr(),
                args: base,
                argc,
                result,
                flags,
                new_target,
                coroutine: Value::EMPTY,
                native_pc: std::ptr::null(),
            });
            (*self.frame).native_pc = std::ptr::null();
            self.frame = frame;
            self.top = top;
            self.realm = code.realm;
            code.heat = code.heat.wrapping_add(1);
        }
        Ok(())
    }

    /// Finds out whether the newest frame, which has just taken over another, is
    /// `FOREIGN`. That needs a look only if the function that is left was, or is
    /// of another realm than the one that is called: a caller that relies on its
    /// callee's realm has called one of its own.
    ///
    /// # Safety
    /// The frame has just been pushed by `enter_function`, and has the `ENTRY` of
    /// the one it replaces.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn settle_foreign(&mut self) {
        // SAFETY: by the contract; there is always a frame below.
        unsafe {
            let caller = (*self.frame.sub(1)).code;
            let frame = &mut *self.frame;
            // Whoever runs an entry frame puts back the realm.
            if frame.flags & ENTRY == 0 && caller.is_some_and(|c| c.realm != self.realm) {
                frame.flags |= FOREIGN;
            }
        }
    }

    /// The object a base constructor starts with.
    fn new_this(&mut self, new_target: Value) -> Result<Object> {
        // `new F` with a plain `prototype` property is the usual case.
        let target = new_target.as_object().expect("constructors are objects");
        if target.kind() == Kind::Function {
            self.materialize_function(target);
            let shape = target.shape(self);
            if let Some((slot, attrs)) = shape.lookup(self.names.prototype)
                && attrs & attr::ACCESSOR == 0
                && let Some(proto) = target.slot(shape, slot).as_object()
            {
                return Ok(self.new_object_with_proto(Some(proto)));
            }
        }
        let proto = self.prototype_for(new_target, crate::realm::Intrinsic::ObjectPrototype)?;
        Ok(self.new_object_with_proto(Some(proto)))
    }

    /// Runs top-level code with a scope and `this`.
    pub fn run_code(&mut self, code: Internal<Code>, scope: Value, this: Value) -> Result {
        let f = self.new_closure(code, scope);
        self.call_object(f, this, &[], Value::UNDEFINED)
    }

    /// The JavaScript code that is running, if any.
    pub(crate) fn running_code(&self) -> Option<Internal<Code>> {
        // SAFETY: the running frame is initialised.
        unsafe { (*self.frame).code }
    }

    /// The call stack for an error. With `below`, only what called that
    /// function, if it is running.
    pub fn stack_frames(&self, below: Option<Object>) -> Vec<StackFrame> {
        let mut out = Vec::new();
        self.walk_stack(below, |call| out.push(call.frame));
        out
    }

    /// Remembers where the running code throws `value`.
    #[cold]
    fn note_throw(&mut self, value: Value) {
        // SAFETY: the running frame is initialised.
        let frame = unsafe { &*self.frame };
        if let Some(code) = frame.code {
            // SAFETY: `pc` points into the code, past the instruction.
            let pc = unsafe { frame.pc.offset_from(code.instructions.as_ptr()) } as u32 - 1;
            self.throw_site = Some((
                value,
                StackFrame {
                    code,
                    pc,
                    is_async: false,
                },
            ));
        }
    }
    /// Where a `throw` statement threw `value`, if one did and none threw
    /// anything else since.
    pub fn throw_site(&self, value: Value) -> Option<StackFrame> {
        self.throw_site
            .filter(|site| site.0 == value)
            .map(|site| site.1)
    }

    /// Visits the frames of the call stack, up to `Error.stackTraceLimit`:
    /// from the innermost one. Then the functions that await the outermost
    /// one.
    pub(crate) fn walk_stack(&self, below: Option<Object>, visit: impl FnMut(CallInfo)) {
        let limit = self.realm.stack_trace_limit;
        let limit = if limit.is_number() {
            limit.as_number().max(0.0) as usize
        } else {
            0
        };
        self.walk_calls(limit, below, visit);
    }
    /// The innermost `limit` calls. The values are only safe while the calls
    /// go on, or on the stack.
    pub fn call_stack(&self, limit: usize) -> Vec<CallInfo> {
        let mut calls = Vec::new();
        self.walk_calls(limit, None, |call| calls.push(call));
        calls
    }
    fn walk_calls(&self, limit: usize, below: Option<Object>, mut visit: impl FnMut(CallInfo)) {
        let mut count = 0;
        let mut coroutine = None;
        // SAFETY: frames up to the running one are initialised.
        unsafe {
            let bottom = self.frames.base().max(self.trace_barrier);
            let mut frame = self.frame;
            if let Some(below) = below {
                let mut f = frame;
                let hidden = |f: *mut Frame| (*f).code.is_some_and(|c| c.is_hosted());
                while f > bottom && ((*f).callee() != below || hidden(f)) {
                    f = f.sub(1);
                }
                if f > bottom {
                    frame = f.sub(1);
                }
            }
            while frame > bottom && count < limit {
                // Built-ins are not shown, whatever they are made of.
                if let Some(code) = (*frame).code.filter(|c| !c.is_hosted()) {
                    let pc = (*frame).pc.offset_from(code.instructions.as_ptr()) as u32;
                    let is_constructor = (*frame).flags & CONSTRUCT != 0;
                    let callee = (*frame).callee();
                    let pc = pc.saturating_sub(1);
                    // SAFETY: `this` is just below the window.
                    let this = *(*frame).base.sub(1);
                    visit(CallInfo {
                        frame: StackFrame {
                            code,
                            pc,
                            is_async: false,
                        },
                        function: callee.into(),
                        this: if this.is_empty() {
                            Value::UNDEFINED
                        } else {
                            this
                        },
                        is_constructor,
                    });
                    count += 1;
                }
                coroutine = ((*frame).flags & RESUMED != 0).then(|| (*frame).coroutine);
                frame = frame.sub(1);
            }
        }
        let mut waiting = coroutine.and_then(Internal::<Coroutine>::from_value);
        while count < limit
            && let Some(caller) = waiting.and_then(|c| c.awaited_by())
        {
            let pc = caller.pc.saturating_sub(1);
            let frame = StackFrame {
                code: caller.code,
                pc,
                is_async: true,
            };
            let [function, this] = [caller.registers[0], caller.registers[1]];
            visit(CallInfo {
                frame,
                function,
                this,
                is_constructor: false,
            });
            count += 1;
            waiting = Some(caller);
        }
    }

    /// Whether the native stack is about to end.
    pub(crate) fn has_little_stack(&self) -> bool {
        const LITTLE: usize = 32 << 10;
        self.stack_limit == 0 || crate::runtime::stack_address() < self.stack_limit + LITTLE
    }

    // --- Coroutines --------------------------------------------------------------------

    /// Copies the registers of a frame, of which there are few: a call to
    /// `memcpy` takes longer than the copying.
    ///
    /// # Safety
    /// As for `copy_to_nonoverlapping`.
    #[inline(always)]
    unsafe fn copy_registers(from: *const Value, to: *mut Value, count: usize) {
        const MANY: usize = 32;
        // SAFETY: by the contract; every access is inside.
        unsafe {
            if count > MANY {
                return from.copy_to_nonoverlapping(to, count);
            }
            let mut at = 0;
            while at + 2 <= count {
                let pair = from.add(at).cast::<[u64; 2]>().read();
                to.add(at).cast::<[u64; 2]>().write(pair);
                at += 2;
            }
            if at < count {
                to.add(at).write(from.add(at).read());
            }
        }
    }

    /// Moves the running frame to the heap. `pc` is where it goes on.
    ///
    /// # Safety
    /// The running frame runs a function and `pc` is in its code.
    pub(crate) unsafe fn suspend(
        &mut self,
        pc: *const Instr,
        resume_register: usize,
    ) -> Internal<Coroutine> {
        // SAFETY: by the contract.
        unsafe {
            let frame = *self.frame;
            let code = frame.code.expect("a running function");
            let count = code.register_count as usize + LINKAGE;
            let registers = std::slice::from_raw_parts(frame.base.sub(LINKAGE), count);
            let pc = pc.offset_from(code.instructions.as_ptr()) as u32;
            if frame.flags & RESUMED != 0 {
                // Such a frame holds the coroutine it was made from.
                let mut coroutine = Internal::<Coroutine>::from_known(frame.coroutine);
                debug_assert_eq!(coroutine.registers.len(), count);
                Self::copy_registers(registers.as_ptr(), coroutine.registers.as_mut_ptr(), count);
                coroutine.pc = pc;
                coroutine.resume_register = resume_register as u16;
                return coroutine;
            }
            let args = if code.flags.needs_arguments {
                std::slice::from_raw_parts(frame.args, frame.argc as usize).into()
            } else {
                Box::default()
            };
            let coroutine = Coroutine {
                state: CoroutineState::Start,
                code,
                pc,
                registers: registers.into(),
                new_target: frame.new_target(),
                args,
                resume_register: resume_register as u16,
                raw_throw: false,
                promise: Value::EMPTY,
                queue: Default::default(),
                raw_result: false,
            };
            self.heap.add_bytes(coroutine.outside());
            self.new_internal(coroutine)
        }
    }

    /// Runs a coroutine until it stops again. The error case is termination.
    pub(crate) fn resume(
        &mut self,
        mut coroutine: Internal<Coroutine>,
        mode: i32,
        value: Value,
    ) -> Result<Outcome> {
        if let Err(throw) = self.check_stack() {
            // The coroutine cannot run, which ends it.
            if self.uncatchable {
                return Err(throw);
            }
            let freed = coroutine.finish();
            self.heap.sub_bytes(freed);
            return Ok(Outcome::Threw(self.take_exception()));
        }
        let code = coroutine.code;
        let saved_top = self.top;
        let from_start = coroutine.state == CoroutineState::Start;
        // SAFETY: as `enter_function`; the registers were saved from a frame of
        // the same code.
        let result = unsafe {
            let args = saved_top;
            let base = args.add(coroutine.args.len() + LINKAGE);
            let top = base.add(code.register_count as usize);
            let frame = self.frame.add(1);
            if top >= self.top_limit || frame >= self.frames_end {
                let freed = coroutine.finish();
                self.heap.sub_bytes(freed);
                return match self.stack_overflow() {
                    Err(throw) if self.uncatchable => Err(throw),
                    _ => Ok(Outcome::Threw(self.take_exception())),
                };
            }
            args.copy_from_nonoverlapping(coroutine.args.as_ptr(), coroutine.args.len());
            base.sub(LINKAGE)
                .copy_from_nonoverlapping(coroutine.registers.as_ptr(), coroutine.registers.len());
            if !from_start {
                let at = coroutine.resume_register as usize;
                *base.add(at) = value;
                if coroutine.state == CoroutineState::Yielded {
                    *base.add(at + 1) = Value::int(mode);
                }
            }
            frame.write(Frame {
                code: Some(code),
                base,
                pc: code.instructions.as_ptr().add(coroutine.pc as usize),
                args,
                argc: coroutine.args.len() as u32,
                result: 0,
                flags: ENTRY | RESUMED,
                new_target: coroutine.new_target,
                coroutine: coroutine.to_value(),
                native_pc: std::ptr::null(),
            });
            self.frame = frame;
            self.top = top;
            let saved_realm = std::mem::replace(&mut self.realm, code.realm);
            let throws = mode == resume::THROW
                && !from_start
                && !(coroutine.raw_throw && coroutine.state == CoroutineState::Yielded);
            coroutine.state = CoroutineState::Running;
            let result = if throws {
                let _: Result<()> = self.throw(value);
                match self.unwind() {
                    true => self.run(),
                    false => self.throw_again(),
                }
            } else {
                self.run()
            };
            self.realm = saved_realm;
            self.top = saved_top;
            result
        };
        match result {
            Ok(value) => Ok(match coroutine.state {
                CoroutineState::Yielded => Outcome::Yielded(value),
                CoroutineState::Awaiting => Outcome::Awaiting,
                _ => {
                    let freed = coroutine.finish();
                    self.heap.sub_bytes(freed);
                    Outcome::Returned(value)
                }
            }),
            Err(throw) => {
                let freed = coroutine.finish();
                self.heap.sub_bytes(freed);
                if self.uncatchable {
                    return Err(throw);
                }
                Ok(Outcome::Threw(self.take_exception()))
            }
        }
    }

    /// Pushes the frame of a stopped generator that the instruction before the
    /// newest frame's `pc` resumes with `value`: no Rust function waits for it.
    /// `result` is the register that is to get what it yields. Returns false, with
    /// nothing done, if that is not possible.
    pub(crate) fn enter_generator(
        &mut self,
        iterator: Value,
        next: Value,
        value: Value,
        flags: u32,
        result: usize,
    ) -> bool {
        let known = |o: &Object| {
            let original = self.realm.try_get(crate::realm::Intrinsic::GeneratorNext);
            o.kind() == Kind::Generator && next.as_object().is_some_and(|f| original == Some(f))
        };
        let Some(generator) = iterator.as_object().filter(known) else {
            return false;
        };
        let mut coroutine = generator
            .data::<GeneratorData>()
            .expect("a generator")
            .coroutine;
        let from_start = coroutine.state == CoroutineState::Start;
        if !from_start && coroutine.state != CoroutineState::Yielded {
            return false;
        }
        let code = coroutine.code;
        // SAFETY: as `resume`.
        unsafe {
            let args = self.top;
            let base = args.add(coroutine.args.len() + LINKAGE);
            let top = base.add(code.register_count as usize);
            let frame = self.frame.add(1);
            if top >= self.top_limit || frame >= self.frames_end {
                return false;
            }
            if !coroutine.args.is_empty() {
                args.copy_from_nonoverlapping(coroutine.args.as_ptr(), coroutine.args.len());
            }
            let registers = &coroutine.registers;
            Self::copy_registers(registers.as_ptr(), base.sub(LINKAGE), registers.len());
            if !from_start {
                let at = coroutine.resume_register as usize;
                *base.add(at) = value;
                *base.add(at + 1) = Value::int(resume::NEXT);
            }
            frame.write(Frame {
                code: Some(code),
                base,
                pc: code.instructions.as_ptr().add(coroutine.pc as usize),
                args,
                argc: coroutine.args.len() as u32,
                result: result as u32,
                flags: RESUMED | flags,
                new_target: coroutine.new_target,
                coroutine: coroutine.to_value(),
                native_pc: std::ptr::null(),
            });
            (*self.frame).native_pc = std::ptr::null();
            self.frame = frame;
            self.top = top;
        }
        self.realm = code.realm;
        coroutine.state = CoroutineState::Running;
        true
    }

    /// Pushes the frame of a user's `next` for an `IterNext` whose iterator is in
    /// `slot`: no Rust function waits for it. `result` is the register that is to
    /// get the value. Returns false, with nothing done, if it is no such function.
    ///
    /// # Safety
    /// `slot` is a register of the newest frame, whose `pc` is past the instruction.
    pub(crate) unsafe fn enter_next(&mut self, slot: *mut Value, result: usize) -> Result<bool> {
        // SAFETY: by the contract. There is always room for the callee and `this`
        // above the top, and `enter_function` checks the rest.
        unsafe {
            let (iterator, next) = (*slot, *slot.add(1));
            let usual = |f: &Object| {
                f.kind() == Kind::Function && !f.has_flag(flag::CLASS) && {
                    let flags = &js(*f).code.flags;
                    !flags.is_async && !flags.is_generator
                }
            };
            let Some(f) = next.as_object().filter(usual) else {
                return Ok(false);
            };
            if iterator.is_undefined() {
                // It has ended, in a pattern with more elements.
                return Ok(false);
            }
            let window = self.top;
            if window.add(LINKAGE) >= self.top_limit {
                return Ok(false);
            }
            *window = next;
            *window.add(1) = iterator;
            let window = window.add(LINKAGE);
            if let Err(throw) = self.enter_function(f, window, 0, Value::UNDEFINED, result as u32) {
                // Whatever goes wrong, the iterator is done with.
                *slot = Value::UNDEFINED;
                return Err(throw);
            }
            (*self.frame).flags |= ITERATED;
        }
        Ok(true)
    }

    /// Gives what a generator yielded or returned to the instruction that
    /// resumed it, or what a user's `next` returned to the one that called it.
    /// `frame` was theirs and has been popped.
    pub(crate) fn deliver(&mut self, frame: &Frame, value: Value, done: bool) -> Result<()> {
        let raw = if frame.flags & ITERATED != 0 {
            true
        } else {
            // SAFETY: a resumed frame holds the coroutine it was made from.
            let mut coroutine = unsafe { Internal::<Coroutine>::from_known(frame.coroutine) };
            if done {
                let freed = coroutine.finish();
                self.heap.sub_bytes(freed);
            }
            !done && coroutine.raw_result
        };
        // SAFETY: the caller's frame is the newest; its `pc` is past the
        // instruction, whose registers are its own.
        unsafe {
            let base = (*self.frame).base;
            if frame.flags & BY_CALL != 0 {
                let result = if raw {
                    value
                } else {
                    self.iter_result(value, done).into()
                };
                *base.add(frame.result as usize) = result;
                return Ok(());
            }
            let i = *(*self.frame).pc.sub(1);
            let iterator = base.add(i.b());
            let value = if raw {
                // Reading the result object may fail, which ends the iteration.
                let generator = std::mem::replace(&mut *iterator, Value::UNDEFINED);
                let value = self.unwrap_result(value)?;
                *iterator = generator;
                value
            } else {
                (!done).then_some(value)
            };
            match value {
                Some(value) => *base.add(i.a()) = value,
                None => {
                    *iterator = Value::UNDEFINED;
                    (*self.frame).pc = (*self.frame).pc.offset(i.c_signed() as isize);
                }
            }
        }
        Ok(())
    }

    /// An exception ended a generator, whose frame has been popped.
    #[cold]
    fn generator_threw(&mut self, frame: &Frame) {
        let coroutine = Internal::<Coroutine>::from_value(frame.coroutine);
        let freed = coroutine.expect("a resumed frame").finish();
        self.heap.sub_bytes(freed);
        if frame.flags & BY_CALL == 0 {
            // SAFETY: as `deliver`. The iterator is done with.
            unsafe {
                let i = *(*self.frame).pc.sub(1);
                *(*self.frame).base.add(i.b()) = Value::UNDEFINED;
            }
        }
    }

    /// Repeats the `Throw` for an exception that is still pending.
    pub(crate) fn throw_again<T>(&mut self) -> Result<T> {
        let exception = self.take_exception();
        self.throw(exception)
    }

    /// `next`, `return` and `throw` of generators. The iterator result object
    /// is left to the caller: this returns the value and whether it is done.
    pub fn generator_resume(
        &mut self,
        this: Value,
        mode: i32,
        value: Value,
    ) -> Result<(Value, bool)> {
        let Some(data) = this.as_object().and_then(|o| o.data::<GeneratorData>()) else {
            return self.throw_type("Generator method called on an incompatible receiver");
        };
        let mut coroutine = data.coroutine;
        match coroutine.state {
            CoroutineState::Running => return self.throw_type("Generator is already running"),
            CoroutineState::Start if mode != resume::NEXT => {
                let freed = coroutine.finish();
                self.heap.sub_bytes(freed);
            }
            _ => {}
        }
        if coroutine.state == CoroutineState::Done {
            return match mode {
                resume::NEXT => Ok((Value::UNDEFINED, true)),
                resume::RETURN => Ok((value, true)),
                _ => self.throw(value),
            };
        }
        match self.resume(coroutine, mode, value)? {
            Outcome::Yielded(value) => Ok((value, false)),
            Outcome::Returned(value) => Ok((value, true)),
            Outcome::Threw(error) => self.throw(error),
            Outcome::Awaiting => unreachable!("generators do not await"),
        }
    }

    // --- Leaving frames ------------------------------------------------------------------

    /// Drops the running frame and restores its caller's state.
    #[inline(always)]
    pub(crate) fn pop_frame(&mut self) -> Frame {
        // SAFETY: the outermost frame is never popped.
        unsafe {
            let frame = *self.frame;
            self.frame = self.frame.sub(1);
            let caller = &*self.frame;
            if let Some(code) = caller.code {
                self.top = caller.base.add(code.register_count as usize);
                self.realm = code.realm;
            }
            frame
        }
    }

    /// Finds the handler for the pending exception, dropping frames without
    /// one. Returns whether there is one; if not, the entry frame is gone.
    pub(crate) fn unwind(&mut self) -> bool {
        loop {
            // SAFETY: the running frame is initialised.
            let frame = unsafe { &mut *self.frame };
            let code = frame.code.expect("unwinding starts in a function");
            if !self.uncatchable {
                // SAFETY: `pc` points into the code, past the instruction.
                let pc = unsafe { frame.pc.offset_from(code.instructions.as_ptr()) } as u32 - 1;
                let handlers = &code.function().handlers;
                if let Some(h) = handlers.iter().find(|h| h.start <= pc && pc < h.end) {
                    // SAFETY: targets are inside the code.
                    frame.pc = unsafe { code.instructions.as_ptr().add(h.target as usize) };
                    return true;
                }
            }
            let frame = self.pop_frame();
            if frame.flags & (RESUMED | ENTRY) == RESUMED {
                self.generator_threw(&frame);
                continue;
            }
            if frame.flags & ITERATED != 0 {
                // SAFETY: as `deliver`. The iterator is done with.
                unsafe {
                    let i = *(*self.frame).pc.sub(1);
                    *(*self.frame).base.add(i.b()) = Value::UNDEFINED;
                }
                continue;
            }
            if frame.flags & ASYNC != 0 && !self.uncatchable {
                // An async function that throws returns a rejected promise.
                let error = self.take_exception();
                let promise = self.new_promise();
                self.reject_promise(promise, error);
                if frame.flags & ENTRY != 0 {
                    // The entry's caller expects a value: hand it over through
                    // a frame that returns at once.
                    self.entry_result = Some(promise.into());
                    return false;
                }
                // SAFETY: the caller's frame is running again.
                unsafe {
                    let caller = &*self.frame;
                    *caller.base.add(frame.result as usize) = promise.into();
                }
                return true;
            }
            if frame.flags & ENTRY != 0 {
                return false;
            }
        }
    }

    /// What a constructor returns, given what its code returned.
    fn construct_result(&mut self, frame: &Frame, value: Value) -> Result {
        if value.is_object() {
            return Ok(value);
        }
        if frame.flags & DERIVED == 0 {
            // SAFETY: `this` is just below the window.
            let this = unsafe { *frame.base.sub(1) };
            return Ok(this);
        }
        if !value.is_undefined() {
            return self.throw_type("Derived constructors may only return object or undefined");
        }
        // The compiler returns `this` explicitly, so undefined means unset.
        self.throw_reference(
            "Must call super constructor in derived class before accessing 'this' or returning from derived constructor",
        )
    }

    /// Burns a little fuel, so that a long loop in Rust can be interrupted.
    #[inline(always)]
    pub(crate) fn tick(&mut self) -> Result<()> {
        self.fuel -= 1;
        if self.fuel == 0 {
            self.out_of_fuel()
        } else {
            Ok(())
        }
    }

    /// As `work` where nothing can be thrown: the next `tick` sees to it.
    #[inline]
    pub(crate) fn work_unchecked(&mut self, n: usize) {
        let used = u32::try_from(n / PER_FUEL).unwrap_or(u32::MAX);
        self.fuel = self.fuel.saturating_sub(used).max(1);
    }

    /// As `tick`, before a built-in does something to `n` elements or characters
    /// at once: compiled loops leave it to what they call to use up fuel.
    #[inline]
    pub(crate) fn work(&mut self, n: usize) -> Result<()> {
        let used = n / PER_FUEL;
        if used < self.fuel as usize {
            self.fuel -= used as u32;
            Ok(())
        } else if used == 0 {
            // Out of fuel already, which the next `tick` sees to.
            Ok(())
        } else {
            self.out_of_fuel()
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn out_of_fuel(&mut self) -> Result<()> {
        self.fuel = FUEL;
        if self.handles.needs_care() {
            self.drop_dead_hosts();
        }
        self.check_memory()?;
        if self.interrupted {
            return self.interrupt();
        }
        if let Some(mut interrupt) = self.hooks.interrupt.take() {
            let stop = interrupt();
            self.hooks.interrupt = Some(interrupt);
            if stop {
                return self.interrupt();
            }
        }
        Ok(())
    }
    /// Throws what ends a script that the interrupt handler wants stopped.
    #[cold]
    pub(crate) fn interrupt<T>(&mut self) -> Result<T> {
        self.interrupted = false;
        self.uncatchable = true;
        self.throw_error(crate::error::ErrorKind::Internal, "interrupted")
    }

    /// Makes the arguments object; `kind` is that of `Op::LoadArguments`.
    pub(crate) fn arguments_of(&mut self, frame: &Frame, kind: u8, scope: Value) -> Object {
        // SAFETY: the arguments are below the window.
        let args = unsafe { std::slice::from_raw_parts(frame.args, frame.argc as usize) };
        // SAFETY: the frame runs a function.
        let callee = unsafe { frame.callee() };
        let mapping = (kind == 1).then(|| {
            let code = frame.code.expect("a function");
            // SAFETY: the compiler passes the function's scope.
            let scope = unsafe { Scope::from_value(scope) };
            (scope, code.function().mapped_params.clone())
        });
        self.new_arguments(args, (kind != 0).then_some(callee), mapping)
    }

    // --- The loop ------------------------------------------------------------------------

    /// Runs the newest frame until it returns. The caller has to put back `top`
    /// and `realm`.
    #[inline]
    pub(crate) fn run(&mut self) -> Result {
        // SAFETY: the newest frame runs a function.
        let code = unsafe { (*self.frame).code.unwrap_unchecked() };
        // Callbacks mostly are compiled and never need the interpreter, whose
        // own frame is large.
        if !code.native.is_null()
            && let Some(result) = self.run_native(code)
        {
            return result;
        }
        self.run_loop::<false>()
    }

    /// The interpreter. With `STEP` it runs one instruction, sets `step_done`
    /// and leaves `pc` in the frame, unless the entry frame returned.
    // The macros below are also used inside `unsafe` blocks, and reload state
    // that some of their users leave alone.
    #[allow(unused_unsafe, unused_assignments)]
    #[inline(never)]
    pub(crate) fn run_loop<const STEP: bool>(&mut self) -> Result {
        let rt = self;
        let mut pc: *const Instr;
        let mut base: *mut Value;
        let mut code: Internal<Code>;

        /// Takes the state of the newest frame.
        macro_rules! load_frame {
            () => {{
                // SAFETY: the newest frame runs a function.
                unsafe {
                    let frame = &*rt.frame;
                    pc = frame.pc;
                    base = frame.base;
                    code = frame.code.unwrap_unchecked();
                }
            }};
        }
        /// Goes on in machine code if there is any for the newest frame, and
        /// makes some when it is hot. Comes back when that code needs the
        /// interpreter.
        macro_rules! enter_native {
            () => {
                if !STEP && rt.takes_notes() && (!code.native.is_null() || code.heat >= rt.hot) {
                    if let Some(result) = rt.run_native(code) {
                        return result;
                    }
                    load_frame!();
                }
            };
        }
        load_frame!();
        enter_native!();
        let mut stepped = false;

        // SAFETY of the register, constant and cache accesses below: the
        // compiler only names registers below `register_count`, for which
        // `enter_function` made room, and indexes that exist in the code.
        macro_rules! r {
            ($i:expr) => {
                *unsafe { &mut *base.add($i) }
            };
        }
        macro_rules! constant {
            ($i:expr) => {
                *unsafe { code.constants.get_unchecked($i) }
            };
        }
        macro_rules! ic {
            ($i:expr) => {{
                let i = $i;
                // SAFETY: as above.
                unsafe {
                    (code.data().as_ptr())
                        .as_mut()
                        .unwrap_unchecked()
                        .ics
                        .as_mut_ptr()
                        .add(i)
                }
            }};
        }
        /// Jumps by a number of instructions from the next one. Going back
        /// costs fuel.
        macro_rules! jump {
            ($offset:expr) => {{
                let offset = $offset as isize;
                // SAFETY: jump targets are inside the code.
                pc = unsafe { pc.offset(offset) };
                if offset < 0 {
                    if rt.takes_notes() {
                        code.heat = code.heat.wrapping_add(1);
                        if !STEP && (!code.native.is_null() || code.heat >= rt.hot) {
                            // SAFETY: the newest frame is this one.
                            unsafe { (*rt.frame).pc = pc };
                            enter_native!();
                        }
                    }
                    rt.fuel -= 1;
                    if rt.fuel == 0 {
                        // SAFETY: the newest frame is this one.
                        unsafe { (*rt.frame).pc = pc.add(1) };
                        check!(rt.out_of_fuel());
                    }
                }
            }};
        }
        /// Unwraps a result or goes to the handler.
        macro_rules! check {
            ($e:expr) => {
                match $e {
                    Ok(value) => value,
                    Err(_) => {
                        if !rt.unwind() {
                            return rt.finish_unwind();
                        }
                        load_frame!();
                        enter_native!();
                        continue;
                    }
                }
            };
        }
        /// Records where we are, for errors, stack traces and calls.
        macro_rules! sync {
            () => {
                // SAFETY: the newest frame is this one.
                unsafe { (*rt.frame).pc = pc }
            };
        }
        /// Notes operand types for the optimizer.
        macro_rules! note {
            ($x:expr, $bits:expr) => {{
                let bits = $bits;
                if $x & bits != bits {
                    // SAFETY: feedback lives in the instruction just read.
                    // Nothing else holds a reference to it.
                    unsafe { *(pc.sub(1) as *mut u8).add(1) |= bits };
                }
            }};
        }

        loop {
            if STEP {
                if stepped {
                    rt.step_done = true;
                    // SAFETY: the newest frame is this one.
                    unsafe { (*rt.frame).pc = pc };
                    return Ok(Value::EMPTY);
                }
                stepped = true;
            }
            // SAFETY: `pc` points at an instruction of `code`: code ends with a
            // return.
            let i = Here(pc);
            pc = unsafe { pc.add(1) };

            macro_rules! arith {
                ($op:expr, $int:expr, $double:expr) => {{
                    let (a, b) = (r!(i.b()), r!(i.c()));
                    arith!($op, $int, $double, a, b)
                }};
                ($op:expr, $int:expr, $double:expr, $a:expr, $b:expr) => {{
                    let (a, b): (Value, Value) = ($a, $b);
                    if a.is_int() && b.is_int() {
                        note!(i.x(), seen::INT);
                        let f: fn(i32, i32) -> Option<i32> = $int;
                        if let Some(n) = f(a.as_int(), b.as_int()) {
                            r!(i.a()) = Value::int(n);
                            continue;
                        }
                        note!(i.x(), seen::OVERFLOW);
                        let f: fn(f64, f64) -> f64 = $double;
                        r!(i.a()) = Value::number(f(a.as_int() as f64, b.as_int() as f64));
                    } else if a.is_number() && b.is_number() {
                        note!(i.x(), seen::DOUBLE);
                        let f: fn(f64, f64) -> f64 = $double;
                        r!(i.a()) = Value::double(f(a.as_number(), b.as_number()));
                    } else {
                        note!(i.x(), seen::OTHER);
                        sync!();
                        r!(i.a()) = check!(rt.arithmetic($op, a, b));
                    }
                }};
            }
            macro_rules! bits {
                ($op:expr, $int:expr, $b:expr) => {{
                    let (a, b): (Value, Value) = (r!(i.b()), $b);
                    let f: fn(i32, i32) -> Value = $int;
                    if a.is_int() && b.is_int() {
                        note!(i.x(), seen::INT);
                        r!(i.a()) = f(a.as_int(), b.as_int());
                    } else if a.is_number() && b.is_number() {
                        note!(i.x(), seen::DOUBLE);
                        let int = crate::convert::double_to_int32;
                        r!(i.a()) = f(int(a.as_number()), int(b.as_number()));
                    } else {
                        note!(i.x(), seen::OTHER);
                        sync!();
                        r!(i.a()) = check!(rt.arithmetic($op, a, b));
                    }
                }};
            }
            macro_rules! compare {
                ($a:expr, $b:expr, $int:expr, $double:expr, $ordering:expr) => {{
                    let (a, b): (Value, Value) = ($a, $b);
                    if a.is_int() && b.is_int() {
                        note!(i.x(), seen::INT);
                        let f: fn(&i32, &i32) -> bool = $int;
                        f(&a.as_int(), &b.as_int())
                    } else if a.is_number() && b.is_number() {
                        note!(i.x(), seen::DOUBLE);
                        let f: fn(&f64, &f64) -> bool = $double;
                        f(&a.as_number(), &b.as_number())
                    } else {
                        note!(
                            i.x(),
                            if a.is_string() && b.is_string() {
                                seen::STRING
                            } else {
                                seen::OTHER
                            }
                        );
                        sync!();
                        let f: fn(Option<Ordering>) -> bool = $ordering;
                        f(check!(rt.compare(a, b)))
                    }
                }};
            }
            macro_rules! lt {
                ($a:expr, $b:expr) => {
                    compare!($a, $b, i32::lt, f64::lt, |o| o == Some(Ordering::Less))
                };
            }
            macro_rules! le {
                ($a:expr, $b:expr) => {
                    compare!($a, $b, i32::le, f64::le, |o| matches!(
                        o,
                        Some(Ordering::Less | Ordering::Equal)
                    ))
                };
            }
            macro_rules! gt {
                ($a:expr, $b:expr) => {
                    compare!($a, $b, i32::gt, f64::gt, |o| o == Some(Ordering::Greater))
                };
            }
            macro_rules! ge {
                ($a:expr, $b:expr) => {
                    compare!($a, $b, i32::ge, f64::ge, |o| matches!(
                        o,
                        Some(Ordering::Greater | Ordering::Equal)
                    ))
                };
            }
            macro_rules! loose {
                ($a:expr, $b:expr) => {{
                    let (a, b): (Value, Value) = ($a, $b);
                    if a.is_int() && b.is_int() {
                        note!(i.x(), seen::INT);
                        a == b
                    } else if a.is_number() && b.is_number() {
                        note!(i.x(), seen::DOUBLE);
                        a.as_number() == b.as_number()
                    } else if a.is_string() && b.is_string() {
                        note!(i.x(), seen::STRING);
                        strict_equals(a, b)
                    } else if a.is_object() && b.is_object() {
                        note!(i.x(), seen::OBJECT);
                        a == b
                    } else {
                        note!(i.x(), seen::OTHER);
                        sync!();
                        check!(rt.loose_equals(a, b))
                    }
                }};
            }
            macro_rules! branch {
                ($condition:expr) => {
                    if $condition {
                        jump!(i.c_signed());
                    }
                };
            }
            macro_rules! small {
                ($n:expr) => {
                    Value::int($n)
                };
            }

            match i.op() {
                Op::Mov => r!(i.a()) = r!(i.b()),
                Op::LoadInt => r!(i.a()) = Value::int(i.imm()),
                Op::LoadConst => r!(i.a()) = constant!(i.imm() as usize),
                Op::LoadSpecial => {
                    let value = Value(i.imm() as u64);
                    // One mostly: the `this` of a plain call.
                    r!(i.a()) = value;
                    if i.x() != 0 {
                        for k in 1..=i.x() as usize {
                            r!(i.a() + k) = value;
                        }
                    }
                }
                // SAFETY: `this` and the callee are below the window.
                Op::LoadThis => r!(i.a()) = unsafe { *base.sub(1) },
                Op::CoerceThis => {
                    let this = unsafe { *base.sub(1) };
                    if !this.is_object() {
                        let this = if this.is_nullish() {
                            code.realm.global_this
                        } else {
                            sync!();
                            check!(rt.to_object(this)).into()
                        };
                        unsafe { *base.sub(1) = this };
                    }
                }
                Op::LoadCallee => r!(i.a()) = unsafe { *base.sub(2) },
                // SAFETY: the callee is two registers below the window.
                Op::LoadScope => {
                    r!(i.a()) = js(unsafe { Object::from_cell((*base.sub(2)).0) }).scope;
                }
                Op::LoadHome => {
                    r!(i.a()) = js(unsafe { Object::from_cell((*base.sub(2)).0) }).home;
                }
                Op::LoadSuperConstructor => {
                    sync!();
                    let f = r!(i.b()).as_object().expect("the running constructor");
                    let parent = check!(rt.get_prototype_of(f));
                    r!(i.a()) = parent.into();
                }
                Op::LoadNewTarget => r!(i.a()) = unsafe { (*rt.frame).new_target() },
                Op::LoadArguments => {
                    let frame = unsafe { *rt.frame };
                    r!(i.a()) = rt.arguments_of(&frame, i.x(), r!(i.b())).into();
                }
                Op::LoadRest => {
                    let frame = unsafe { &*rt.frame };
                    // SAFETY: the arguments are below the window.
                    let args =
                        unsafe { std::slice::from_raw_parts(frame.args, frame.argc as usize) };
                    r!(i.a()) = rt.new_array_from(args.get(i.b()..).unwrap_or(&[])).into();
                }

                Op::Add => {
                    let (a, b) = (r!(i.b()), r!(i.c()));
                    if a.is_int() && b.is_int() || a.is_number() && b.is_number() {
                        arith!(Op::Add, i32::checked_add, |a, b| a + b, a, b);
                    } else {
                        note!(i.x(), ops::feedback(a, b));
                        sync!();
                        r!(i.a()) = check!(rt.add(a, b));
                    }
                }
                Op::AddI => {
                    let (a, b) = (r!(i.b()), small!(i.c_signed()));
                    if a.is_number() {
                        arith!(Op::Add, i32::checked_add, |a, b| a + b, a, b);
                    } else {
                        note!(i.x(), seen::OTHER);
                        sync!();
                        r!(i.a()) = check!(rt.add(a, b));
                    }
                }
                Op::Sub => arith!(Op::Sub, i32::checked_sub, |a, b| a - b),
                Op::SubI => {
                    arith!(
                        Op::Sub,
                        i32::checked_sub,
                        |a, b| a - b,
                        r!(i.b()),
                        small!(i.c_signed())
                    )
                }
                Op::Mul => arith!(Op::Mul, int_mul, |a, b| a * b),
                Op::MulI => {
                    arith!(
                        Op::Mul,
                        int_mul,
                        |a, b| a * b,
                        r!(i.b()),
                        small!(i.c_signed())
                    )
                }
                Op::Div => arith!(Op::Div, int_div, |a, b| a / b),
                Op::Mod => arith!(Op::Mod, int_mod, ops::remainder),
                Op::Exp => {
                    let (a, b) = (r!(i.b()), r!(i.c()));
                    if a.is_number() && b.is_number() {
                        note!(i.x(), seen::DOUBLE);
                        r!(i.a()) = Value::number(ops::power(a.as_number(), b.as_number()));
                    } else {
                        sync!();
                        r!(i.a()) = check!(rt.arithmetic(Op::Exp, a, b));
                    }
                }
                Op::BitAnd => bits!(Op::BitAnd, |a, b| Value::int(a & b), r!(i.c())),
                Op::BitAndI => bits!(Op::BitAnd, |a, b| Value::int(a & b), small!(i.c_signed())),
                Op::BitOr => bits!(Op::BitOr, |a, b| Value::int(a | b), r!(i.c())),
                Op::BitOrI => bits!(Op::BitOr, |a, b| Value::int(a | b), small!(i.c_signed())),
                Op::BitXor => bits!(Op::BitXor, |a, b| Value::int(a ^ b), r!(i.c())),
                Op::Shl => {
                    bits!(
                        Op::Shl,
                        |a, b| Value::int(a.wrapping_shl(b as u32)),
                        r!(i.c())
                    )
                }
                Op::ShlI => {
                    bits!(
                        Op::Shl,
                        |a, b| Value::int(a.wrapping_shl(b as u32)),
                        small!(i.c_signed())
                    )
                }
                Op::Shr => {
                    bits!(
                        Op::Shr,
                        |a, b| Value::int(a.wrapping_shr(b as u32)),
                        r!(i.c())
                    )
                }
                Op::ShrI => {
                    bits!(
                        Op::Shr,
                        |a, b| Value::int(a.wrapping_shr(b as u32)),
                        small!(i.c_signed())
                    )
                }
                Op::UShr => bits!(
                    Op::UShr,
                    |a, b| Value::from((a as u32).wrapping_shr(b as u32)),
                    r!(i.c())
                ),
                Op::UShrI => bits!(
                    Op::UShr,
                    |a, b| Value::from((a as u32).wrapping_shr(b as u32)),
                    small!(i.c_signed())
                ),
                Op::Neg => {
                    let a = r!(i.b());
                    r!(i.a()) = if a.is_int() && a.as_int() != 0 && a.as_int() != i32::MIN {
                        note!(i.x(), seen::INT);
                        Value::int(-a.as_int())
                    } else if a.is_number() {
                        note!(i.x(), seen::DOUBLE);
                        Value::double(-a.as_number())
                    } else {
                        sync!();
                        check!(rt.unary(Op::Neg, a))
                    };
                }
                Op::BitNot => {
                    let a = r!(i.b());
                    r!(i.a()) = if a.is_int() {
                        note!(i.x(), seen::INT);
                        Value::int(!a.as_int())
                    } else {
                        note!(
                            i.x(),
                            if a.is_number() {
                                seen::DOUBLE
                            } else {
                                seen::OTHER
                            }
                        );
                        sync!();
                        check!(rt.unary(Op::BitNot, a))
                    };
                }
                op @ (Op::Inc | Op::Dec) => {
                    let a = r!(i.b());
                    let step = if op == Op::Inc { 1 } else { -1 };
                    if a.is_int()
                        && let Some(n) = a.as_int().checked_add(step)
                    {
                        note!(i.x(), seen::INT);
                        r!(i.a()) = Value::int(n);
                    } else if a.is_number() {
                        note!(i.x(), seen::DOUBLE);
                        r!(i.a()) = Value::number(a.as_number() + step as f64);
                    } else {
                        note!(i.x(), seen::OTHER);
                        sync!();
                        r!(i.a()) = check!(rt.unary(op, a));
                    }
                }
                Op::ToNumber => {
                    let a = r!(i.b());
                    r!(i.a()) = if a.is_number() {
                        a
                    } else {
                        sync!();
                        check!(rt.to_number(a)).into()
                    };
                }
                Op::ToNumeric => {
                    let a = r!(i.b());
                    r!(i.a()) = if a.is_number() {
                        a
                    } else {
                        sync!();
                        check!(rt.to_numeric(a))
                    };
                }

                Op::Not => r!(i.a()) = Value::bool(!to_boolean(r!(i.b()))),
                Op::Typeof => r!(i.a()) = rt.type_of(r!(i.b())).into(),
                Op::Eq => r!(i.a()) = Value::bool(loose!(r!(i.b()), r!(i.c()))),
                Op::Ne => r!(i.a()) = Value::bool(!loose!(r!(i.b()), r!(i.c()))),
                Op::StrictEq => r!(i.a()) = Value::bool(strict_equals(r!(i.b()), r!(i.c()))),
                Op::StrictNe => r!(i.a()) = Value::bool(!strict_equals(r!(i.b()), r!(i.c()))),
                Op::Lt => r!(i.a()) = Value::bool(lt!(r!(i.b()), r!(i.c()))),
                Op::Le => r!(i.a()) = Value::bool(le!(r!(i.b()), r!(i.c()))),
                Op::Gt => r!(i.a()) = Value::bool(gt!(r!(i.b()), r!(i.c()))),
                Op::Ge => r!(i.a()) = Value::bool(ge!(r!(i.b()), r!(i.c()))),
                Op::In => {
                    sync!();
                    r!(i.a()) = check!(rt.in_operator(r!(i.b()), r!(i.c()))).into();
                }
                Op::InstanceOf => {
                    let (value, target) = (r!(i.b()), r!(i.c()));
                    r!(i.a()) = match crate::native::instance_of(rt, value, target) {
                        0 => Value::FALSE,
                        1 => Value::TRUE,
                        _ => {
                            sync!();
                            check!(rt.instance_of(value, target)).into()
                        }
                    };
                }

                Op::Jmp => jump!(i.imm()),
                Op::JTrue => {
                    if to_boolean(r!(i.a())) {
                        jump!(i.imm());
                    }
                }
                Op::JFalse => {
                    if !to_boolean(r!(i.a())) {
                        jump!(i.imm());
                    }
                }
                Op::JNullish => {
                    if r!(i.a()).is_nullish() {
                        jump!(i.imm());
                    }
                }
                Op::JNotNullish => {
                    if !r!(i.a()).is_nullish() {
                        jump!(i.imm());
                    }
                }
                Op::JUndefined => {
                    if r!(i.a()).is_undefined() {
                        jump!(i.imm());
                    }
                }
                Op::JNotUndefined => {
                    if !r!(i.a()).is_undefined() {
                        jump!(i.imm());
                    }
                }
                Op::JLt => branch!(lt!(r!(i.a()), r!(i.b()))),
                Op::JLe => branch!(le!(r!(i.a()), r!(i.b()))),
                Op::JGt => branch!(gt!(r!(i.a()), r!(i.b()))),
                Op::JGe => branch!(ge!(r!(i.a()), r!(i.b()))),
                Op::JNotLt => branch!(!lt!(r!(i.a()), r!(i.b()))),
                Op::JNotLe => branch!(!le!(r!(i.a()), r!(i.b()))),
                Op::JNotGt => branch!(!gt!(r!(i.a()), r!(i.b()))),
                Op::JNotGe => branch!(!ge!(r!(i.a()), r!(i.b()))),
                Op::JEq => branch!(loose!(r!(i.a()), r!(i.b()))),
                Op::JNe => branch!(!loose!(r!(i.a()), r!(i.b()))),
                Op::JStrictEq => branch!(strict_equals(r!(i.a()), r!(i.b()))),
                Op::JStrictNe => branch!(!strict_equals(r!(i.a()), r!(i.b()))),
                Op::JLtI => branch!(lt!(r!(i.a()), small!(i.b_signed()))),
                Op::JLeI => branch!(le!(r!(i.a()), small!(i.b_signed()))),
                Op::JGtI => branch!(gt!(r!(i.a()), small!(i.b_signed()))),
                Op::JGeI => branch!(ge!(r!(i.a()), small!(i.b_signed()))),
                Op::JNotLtI => branch!(!lt!(r!(i.a()), small!(i.b_signed()))),
                Op::JNotLeI => branch!(!le!(r!(i.a()), small!(i.b_signed()))),
                Op::JNotGtI => branch!(!gt!(r!(i.a()), small!(i.b_signed()))),
                Op::JNotGeI => branch!(!ge!(r!(i.a()), small!(i.b_signed()))),
                Op::JStrictEqI => branch!(strict_equals(r!(i.a()), small!(i.b_signed()))),
                Op::JStrictNeI => branch!(!strict_equals(r!(i.a()), small!(i.b_signed()))),
                Op::Switch => {
                    use opon_bytecode::unit::Constant;
                    let value = r!(i.a());
                    let n = if value.is_int() {
                        Some(value.as_int())
                    } else if value.is_number() && value.as_number().trunc() == value.as_number() {
                        Some(value.as_number() as i32).filter(|&n| n as f64 == value.as_number())
                    } else {
                        None
                    };
                    let table = &code.function().constants[i.imm() as usize];
                    if let (Some(n), Constant::JumpTable { min, offsets }) = (n, table) {
                        let slot = n.wrapping_sub(*min) as u32 as usize;
                        if let Some(&offset) = offsets.get(slot) {
                            jump!(offset);
                        }
                    }
                }

                Op::ToString => {
                    let a = r!(i.b());
                    // Primitives convert without side effects, so that can wait
                    // for `Concat`. Symbols fail there.
                    r!(i.a()) = if a.is_object() || a.is_symbol() {
                        sync!();
                        check!(rt.to_string(a)).into()
                    } else {
                        a
                    };
                }
                Op::ToKey => {
                    let a = r!(i.b());
                    let object = r!(i.c());
                    if i.b() != i.c() && object.is_nullish() {
                        sync!();
                        check!(rt.get_indexed(object, a));
                    }
                    r!(i.a()) = if a.as_index().is_some() || a.is_string() || a.is_symbol() {
                        a
                    } else {
                        sync!();
                        let key = check!(rt.to_property_key(a));
                        key.to_value(rt)
                    };
                }
                Op::ToObject => {
                    sync!();
                    r!(i.a()) = check!(rt.to_object(r!(i.b()))).into();
                }
                Op::Concat => {
                    sync!();
                    // SAFETY: a window of registers of this frame.
                    let parts = unsafe { std::slice::from_raw_parts(base.add(i.b()), i.c()) };
                    r!(i.a()) = check!(rt.concat_values(parts));
                }

                Op::NewScope => {
                    let names = unsafe { *pc }.imm();
                    pc = unsafe { pc.add(1) };
                    let parent = r!(i.b());
                    // SAFETY: scope registers hold scopes or null.
                    let parent = parent
                        .is_cell()
                        .then(|| unsafe { Scope::from_value(parent) });
                    let fill = if i.x() == 1 {
                        Value::EMPTY
                    } else {
                        Value::UNDEFINED
                    };
                    let scope = rt.new_scope(parent, i.c(), fill);
                    if names != -1 {
                        let info = check!(rt.scope_info(code, names as usize));
                        scope.set_info(info);
                    }
                    r!(i.a()) = scope.to_value();
                }
                Op::CopyScope => {
                    // SAFETY: scope registers hold scopes.
                    let scope = unsafe { Scope::from_value(r!(i.b())) };
                    r!(i.a()) = rt.copy_scope(scope).to_value();
                }
                Op::GetScoped => {
                    // SAFETY: scope registers hold scopes, as deep as counted.
                    let scope = unsafe { Scope::from_value(r!(i.b())) }.up(i.x() as usize);
                    r!(i.a()) = scope.get(i.c());
                }
                Op::GetScopedCheck => {
                    // SAFETY: as above.
                    let scope = unsafe { Scope::from_value(r!(i.b())) }.up(i.x() as usize);
                    let value = scope.get(i.c());
                    if value.is_empty() {
                        let name = constant!(unsafe { *pc }.imm() as usize);
                        pc = unsafe { pc.add(1) };
                        sync!();
                        check!(rt.throw_uninitialized(name));
                    }
                    pc = unsafe { pc.add(1) };
                    r!(i.a()) = value;
                }
                Op::PutScoped => {
                    // SAFETY: as above.
                    let scope = unsafe { Scope::from_value(r!(i.b())) }.up(i.x() as usize);
                    scope.set(i.c(), r!(i.a()));
                }
                Op::ScopeUp => {
                    // SAFETY: as above.
                    r!(i.a()) = unsafe { Scope::from_value(r!(i.b())) }.up(i.c()).to_value();
                }
                Op::CheckInit => {
                    if r!(i.a()).is_empty() {
                        sync!();
                        check!(rt.throw_uninitialized(constant!(i.imm() as usize)));
                    }
                }
                Op::CheckThis => {
                    if r!(i.a()).is_empty() {
                        sync!();
                        check!(rt.throw_reference::<()>(
                            "Must call super constructor in derived class before accessing 'this' or returning from derived constructor"
                        ));
                    }
                }
                Op::CheckThisUnset => {
                    if !r!(i.a()).is_empty() {
                        sync!();
                        check!(
                            rt.throw_reference::<()>("Super constructor may only be called once")
                        );
                    }
                }
                Op::GetImport => {
                    let name = constant!(unsafe { *pc }.imm() as usize);
                    pc = unsafe { pc.add(1) };
                    // SAFETY: as above.
                    let scope = unsafe { Scope::from_value(r!(i.b())) }.up(i.x() as usize);
                    let value = crate::module::read_binding(scope.get(i.c()));
                    if value.is_empty() {
                        sync!();
                        check!(rt.throw_uninitialized(name));
                    }
                    r!(i.a()) = value;
                }
                Op::GetGlobal => {
                    let ic = ic!(i.index());
                    r!(i.a()) = match rt.get_global_quick(ic) {
                        Some(value) => value,
                        None => {
                            sync!();
                            check!(rt.get_global_slow(ic, false))
                        }
                    };
                }
                Op::GetGlobalOrUndefined => {
                    sync!();
                    r!(i.a()) = check!(rt.get_global(ic!(i.index()), true));
                }
                Op::PutGlobal => {
                    sync!();
                    check!(rt.put_global(r!(i.a()), ic!(i.index()), code.is_strict(pc)));
                }
                Op::InitGlobal => {
                    // SAFETY: the cache is the running code's.
                    let key = unsafe { (*ic!(i.index())).key };
                    rt.init_global(r!(i.a()), key);
                }
                op @ (Op::GetDynamic | Op::GetDynamicOrUndefined | Op::GetDynamicCallee) => {
                    sync!();
                    let key = check!(rt.to_property_key(constant!(i.index())));
                    let holder = check!(rt.resolve_dynamic(r!(i.b()), key));
                    let or_undefined = op == Op::GetDynamicOrUndefined;
                    let value =
                        check!(rt.get_resolved(holder, key, code.is_strict(pc), or_undefined));
                    if op == Op::GetDynamicCallee {
                        r!(i.a() + 1) = rt.with_receiver(r!(i.b()), holder);
                    }
                    r!(i.a()) = value;
                }
                Op::ResolveDynamic => {
                    sync!();
                    let key = check!(rt.to_property_key(constant!(i.index())));
                    r!(i.a()) = check!(rt.resolve_dynamic(r!(i.b()), key));
                }
                Op::PutResolved => {
                    sync!();
                    let key = check!(rt.to_property_key(constant!(i.index())));
                    check!(rt.put_resolved(r!(i.b()), key, r!(i.a()), code.is_strict(pc)));
                }
                Op::GetResolved => {
                    sync!();
                    let key = check!(rt.to_property_key(constant!(i.index())));
                    r!(i.a()) = check!(rt.get_resolved(r!(i.b()), key, code.is_strict(pc), false));
                }
                Op::DeleteDynamic => {
                    sync!();
                    let key = check!(rt.to_property_key(constant!(i.index())));
                    r!(i.a()) = check!(rt.delete_dynamic(r!(i.b()), key)).into();
                }
                Op::WithScope => {
                    sync!();
                    let object = check!(rt.to_object(r!(i.b())));
                    let parent = r!(i.c());
                    // SAFETY: scope registers hold scopes or null.
                    let parent = parent
                        .is_cell()
                        .then(|| unsafe { Scope::from_value(parent) });
                    r!(i.a()) = rt.new_with_scope(parent, object.into()).to_value();
                }

                Op::GetProp => {
                    let (object, ic) = (r!(i.b()), ic!(i.index()));
                    r!(i.a()) = match rt.get_named_quick(object, ic) {
                        Some(value) => value,
                        None => {
                            sync!();
                            check!(rt.get_named_slow(object, ic))
                        }
                    };
                }
                Op::PutProp => {
                    let (target, value, ic) = (r!(i.a()), r!(i.b()), ic!(i.index()));
                    if !rt.put_named_quick(target, value, ic) {
                        sync!();
                        check!(rt.put_named_slow(target, value, ic, code.is_strict(pc)));
                    }
                }
                Op::GetMethod => {
                    let (object, ic) = (r!(i.b()), ic!(i.index()));
                    let method = match rt.get_named_quick(object, ic) {
                        Some(method) => method,
                        None => {
                            sync!();
                            check!(rt.get_named_slow(object, ic))
                        }
                    };
                    r!(i.a() + 1) = object;
                    r!(i.a()) = method;
                }
                Op::GetIndex => {
                    let (target, key) = (r!(i.b()), r!(i.c()));
                    // Plain arrays and integer keys, inline.
                    if let (Some(o), Some(n)) = (target.as_object(), key.as_index())
                        && (o.is_array_kind() || !o.has_flag(flag::EXOTIC))
                        && let Some(value) = o.dense(n)
                    {
                        note!(i.x(), seen_index::ARRAY);
                        r!(i.a()) = value;
                    } else if let (Some(o), Some(n)) = (target.as_object(), key.as_index())
                        && let Some(value) = crate::typed_array::get_number(o, n)
                    {
                        if rt.takes_notes() {
                            // SAFETY: the running instruction.
                            unsafe { note_index(pc.sub(1), target, key) };
                        }
                        r!(i.a()) = value;
                    } else {
                        if rt.takes_notes() {
                            // SAFETY: as above.
                            unsafe { note_index(pc.sub(1), target, key) };
                        }
                        sync!();
                        r!(i.a()) = check!(rt.get_indexed(target, key));
                    }
                }
                Op::PutIndex => {
                    let (target, key, value) = (r!(i.a()), r!(i.b()), r!(i.c()));
                    if let (Some(o), Some(n)) = (target.as_object(), key.as_index())
                        && o.is_array_kind()
                        && !o.has_flag(flag::ELEMENTS_READONLY)
                        && let Some(slot) = o.elements_mut().get_mut(n as usize)
                        && !slot.is_empty()
                    {
                        note!(i.x(), seen_index::ARRAY);
                        *slot = value;
                    } else if let (Some(o), Some(n)) = (target.as_object(), key.as_index())
                        && crate::typed_array::put_number(o, n, value)
                    {
                        if rt.takes_notes() {
                            // SAFETY: the running instruction.
                            unsafe { note_index(pc.sub(1), target, key) };
                        }
                    } else {
                        if rt.takes_notes() {
                            // SAFETY: as above.
                            unsafe { note_index(pc.sub(1), target, key) };
                        }
                        if let (Some(o), Some(n)) = (target.as_object(), key.as_index())
                            && o.is_array_kind()
                            && rt.append_within(o, n, value)
                        {
                            continue;
                        }
                        sync!();
                        check!(rt.put_indexed(target, key, value, code.is_strict(pc)));
                    }
                }
                Op::GetIndexMethod => {
                    let object = r!(i.b());
                    sync!();
                    let method = check!(rt.get_indexed(object, r!(i.c())));
                    r!(i.a() + 1) = object;
                    r!(i.a()) = method;
                }
                Op::DefineProp => {
                    sync!();
                    check!(rt.define_named(r!(i.a()), r!(i.b()), ic!(i.index())));
                }
                Op::DefineIndex => {
                    sync!();
                    let key = check!(rt.to_property_key(r!(i.b())));
                    let object = r!(i.a()).as_object().expect("literals are objects");
                    check!(rt.create_data(object, key, r!(i.c())));
                }
                Op::DefineMethod => {
                    sync!();
                    check!(rt.define_method(r!(i.a()), r!(i.b()), r!(i.c()), i.x()));
                }
                Op::Delete => {
                    sync!();
                    let object = check!(rt.to_object(r!(i.b())));
                    let key = check!(rt.to_property_key(r!(i.c())));
                    let done = if code.is_strict(pc) {
                        check!(rt.delete_or_throw(object, key));
                        true
                    } else {
                        check!(rt.delete_property(object, key))
                    };
                    r!(i.a()) = done.into();
                }
                Op::GetSuper => {
                    sync!();
                    // The base is null for an object without a prototype.
                    let (this, proto) = (r!(i.b()), r!(i.b() + 1).as_object());
                    let key = check!(rt.to_property_key(r!(i.c())));
                    r!(i.a()) = match proto {
                        Some(proto) => check!(rt.get_with_receiver(proto, key, this)),
                        None => check!(rt.get_v(Value::NULL, key)),
                    };
                }
                Op::PutSuper => {
                    sync!();
                    // The base is null for an object without a prototype.
                    let (this, proto) = (r!(i.b()), r!(i.b() + 1).as_object());
                    let key = check!(rt.to_property_key(r!(i.c())));
                    let Some(proto) = proto else {
                        check!(rt.get_v(Value::NULL, key));
                        continue;
                    };
                    let done = check!(rt.set_with_receiver(proto, key, r!(i.a()), this));
                    if !done && code.is_strict(pc) {
                        check!(rt.throw_read_only::<()>(this, key));
                    }
                }
                Op::GetPrivate => {
                    // SAFETY: an extra word follows.
                    let ic = ic!(unsafe { *pc }.imm() as usize);
                    sync!();
                    let value = check!(rt.get_private(r!(i.b()), r!(i.c()), ic));
                    // SAFETY: as above.
                    pc = unsafe { pc.add(1) };
                    r!(i.a()) = value;
                }
                Op::PutPrivate => {
                    // SAFETY: as `GetPrivate`.
                    let ic = ic!(unsafe { *pc }.imm() as usize);
                    sync!();
                    check!(rt.put_private(r!(i.a()), r!(i.b()), r!(i.c()), ic));
                    // SAFETY: as above.
                    pc = unsafe { pc.add(1) };
                }
                Op::DefinePrivate => {
                    let kind = i.x() & method_flag::KIND;
                    // SAFETY: as `GetPrivate`.
                    let ic = ic!(unsafe { *pc }.imm() as usize);
                    sync!();
                    check!(rt.define_private(r!(i.a()), r!(i.b()), r!(i.c()), kind, ic));
                    // SAFETY: as above.
                    pc = unsafe { pc.add(1) };
                }
                Op::HasPrivate => {
                    sync!();
                    let key = PropertyKey(r!(i.b()).0);
                    let Some(o) = r!(i.c()).as_object() else {
                        check!(rt.in_operator(r!(i.b()), r!(i.c())));
                        continue;
                    };
                    r!(i.a()) = rt.ordinary_own_property(o, key).is_some().into();
                }
                Op::SetProto => {
                    let (target, proto) = (r!(i.a()), r!(i.b()));
                    if proto.is_object() || proto.is_null() {
                        let target = target.as_object().expect("a literal");
                        rt.set_proto_unchecked(target, proto.as_object());
                    }
                }

                Op::NewObject => {
                    let hint = i.b();
                    let inline = if hint <= crate::object::DEFAULT_INLINE {
                        crate::object::DEFAULT_INLINE
                    } else {
                        (hint | 1).min(crate::object::MAX_INLINE)
                    };
                    let proto = rt.intrinsic(crate::realm::Intrinsic::ObjectPrototype);
                    let shape = rt.root_shape(Some(proto), inline);
                    r!(i.a()) = rt.new_object_with_shape(shape).into();
                }
                Op::NewObjectLiteral => {
                    // SAFETY: a window of registers of this frame.
                    let values = unsafe { base.add(i.b()) };
                    r!(i.a()) = rt.new_literal(code, i.index(), values).into();
                }
                Op::NewArray => {
                    // SAFETY: a window of registers of this frame.
                    let values = unsafe { std::slice::from_raw_parts(base.add(i.b()), i.c()) };
                    r!(i.a()) = rt.new_array_from(values).into();
                }
                Op::CopyArray => {
                    let source = constant!(i.imm() as usize).as_object().expect("an array");
                    r!(i.a()) = rt.new_array_from(source.elements()).into();
                }
                Op::ArrayPush => {
                    let array = r!(i.a()).as_object().expect("an array literal");
                    let hole = i.a() == i.b();
                    rt.push_element(array, if hole { Value::EMPTY } else { r!(i.b()) });
                    array.set_array_length(array.array_length() + 1);
                }
                Op::ArraySpread => {
                    sync!();
                    // SAFETY: the running instruction.
                    unsafe { crate::native::note_spread(pc.sub(1), r!(i.b())) };
                    let array = r!(i.a()).as_object().expect("an array literal");
                    check!(rt.spread_into(array, r!(i.b())));
                }
                Op::NewClosure => {
                    let unit = code.unit.clone();
                    let index = code.functions[i.index()];
                    let inner = rt.code_of(&unit, index);
                    r!(i.a()) = rt.new_closure(inner, r!(i.b())).into();
                }
                Op::SetHome => {
                    let f = r!(i.a()).as_object().expect("a method");
                    crate::function::set_home(f, r!(i.b()));
                }
                Op::SetName => {
                    let f = r!(i.a()).as_object().expect("a function");
                    sync!();
                    let key = check!(rt.to_property_key(r!(i.b())));
                    let prefix = match i.x() {
                        1 => Some("get"),
                        2 => Some("set"),
                        _ => None,
                    };
                    rt.set_function_name(f, key, prefix);
                }
                Op::NewClass => {
                    sync!();
                    let unit = code.unit.clone();
                    let index = code.functions[i.index()];
                    let inner = rt.code_of(&unit, index);
                    let (ctor, proto) = check!(rt.new_class(inner, r!(i.a() + 2), r!(i.b())));
                    r!(i.a()) = ctor.into();
                    r!(i.a() + 1) = proto.into();
                }

                Op::Call => {
                    // SAFETY: a window of registers of this frame.
                    let window = unsafe { base.add(i.b()) };
                    let callee = r!(i.b());
                    pc = unsafe { pc.add(1) };
                    sync!();
                    rt.fuel -= 1;
                    if rt.fuel == 0 {
                        check!(rt.out_of_fuel());
                    }
                    let Some(f) = callee.as_object() else {
                        check!(rt.throw_not_callable_at::<()>(callee));
                        continue;
                    };
                    let argc = i.c();
                    if f.kind() == Kind::Function {
                        let mut callee = js(f).code;
                        let notes = rt.takes_notes();
                        if notes {
                            // SAFETY: the word after the call.
                            unsafe { Callees::note_function(pc.sub(1), f, callee) };
                        }
                        check!(rt.ready_code(callee));
                        // What `enter_function` does for most functions.
                        let params = callee.plain_params;
                        // SAFETY: the window has callee and `this` first. What
                        // lies below the limits is ours, and nothing reads the
                        // fields of the frame that are left out here (compiled
                        // code leaves them out as well).
                        unsafe {
                            let window = window.add(LINKAGE);
                            let top = window.add(callee.register_count as usize);
                            let frame = rt.frame.add(1);
                            if params != u32::MAX && top < rt.top_limit && frame < rt.frames_end {
                                for k in argc..params as usize {
                                    *window.add(k) = Value::UNDEFINED;
                                }
                                (&raw mut (*frame).code).write(Some(callee));
                                (*frame).base = window;
                                (*frame).pc = callee.instructions.as_ptr();
                                (*frame).result = i.a() as u32;
                                (*frame).flags = 0;
                                if notes {
                                    // Without a compiler nothing reads these:
                                    // see `set_jit`.
                                    (*rt.frame).native_pc = std::ptr::null();
                                    (*frame).native_pc = std::ptr::null();
                                    callee.heat = callee.heat.wrapping_add(1);
                                }
                                rt.frame = frame;
                                rt.top = top;
                                rt.realm = callee.realm;
                                pc = callee.instructions.as_ptr();
                                base = window;
                                code = callee;
                                if notes {
                                    enter_native!();
                                }
                                continue;
                            }
                        }
                    } else if rt.takes_notes() {
                        // SAFETY: the word after the call.
                        unsafe { Callees::note(pc.sub(1), f) };
                    }
                    match f.kind() {
                        Kind::Function => {
                            // SAFETY: the window has callee and `this` first.
                            let entered = unsafe {
                                rt.enter_function(
                                    f,
                                    window.add(LINKAGE),
                                    argc as u32,
                                    Value::UNDEFINED,
                                    i.a() as u32,
                                )
                            };
                            check!(entered);
                            load_frame!();
                            enter_native!();
                        }
                        Kind::NativeFunction => {
                            check!(rt.check_stack());
                            // SAFETY: the window holds `argc` arguments.
                            let args =
                                unsafe { std::slice::from_raw_parts(window.add(LINKAGE), argc) };
                            let this = unsafe { *window.add(1) };
                            r!(i.a()) = check!(rt.call_native(f, this, args, Value::UNDEFINED));
                        }
                        kind if kind.is_callable() => {
                            // SAFETY: as above.
                            let args =
                                unsafe { std::slice::from_raw_parts(window.add(LINKAGE), argc) };
                            let this = unsafe { *window.add(1) };
                            r!(i.a()) = check!(rt.call_object(f, this, args, Value::UNDEFINED));
                        }
                        _ => {
                            check!(rt.throw_not_callable_at::<()>(callee));
                        }
                    }
                }
                Op::TailCall => {
                    let callee = r!(i.b());
                    let argc = i.c();
                    pc = unsafe { pc.add(1) };
                    sync!();
                    rt.fuel -= 1;
                    if rt.fuel == 0 {
                        check!(rt.out_of_fuel());
                    }
                    if let Some(f) = callee.as_object() {
                        // SAFETY: the word after the call.
                        unsafe { Callees::note(pc.sub(1), f) };
                    }
                    // SAFETY: a window of registers of this frame.
                    let window = unsafe { base.add(i.b()) };
                    let frame = unsafe { *rt.frame };
                    let replaces = callee
                        .as_object()
                        .is_some_and(|f| f.kind() == Kind::Function && !f.has_flag(flag::CLASS))
                        && frame.flags & (CONSTRUCT | ASYNC | RESUMED | ITERATED) == 0;
                    if replaces {
                        let f = callee.as_object().expect("just checked");
                        // SAFETY: the new window moves down over this frame's
                        // own, starting where its arguments did.
                        unsafe {
                            let args = if code.flags.needs_arguments {
                                frame.args
                            } else {
                                frame.base
                            };
                            let start = (args as *mut Value).sub(LINKAGE);
                            window.copy_to(start, argc + LINKAGE);
                            rt.frame = rt.frame.sub(1);
                            // The caller may be waiting in machine code, for
                            // whoever returns to it.
                            let back = (*rt.frame).native_pc;
                            let entered = rt.enter_function(
                                f,
                                start.add(LINKAGE),
                                argc as u32,
                                Value::UNDEFINED,
                                frame.result,
                            );
                            if entered.is_err() {
                                // Report it from the frame that made the call.
                                rt.frame = rt.frame.add(1);
                                check!(entered);
                            }
                            (*rt.frame.sub(1)).native_pc = back;
                            (*rt.frame).flags |= frame.flags & ENTRY;
                            // `code` is that of the function which is left.
                            if code.realm != rt.realm || frame.flags & FOREIGN != 0 {
                                rt.settle_foreign();
                            }
                        }
                        load_frame!();
                        enter_native!();
                    } else {
                        let Some(f) = callee.as_object().filter(|f| f.is_callable()) else {
                            check!(rt.throw_not_callable_at::<()>(callee));
                            continue;
                        };
                        // SAFETY: the window holds `argc` arguments.
                        let args = unsafe { std::slice::from_raw_parts(window.add(LINKAGE), argc) };
                        let this = unsafe { *window.add(1) };
                        r!(i.a()) = check!(rt.call_object(f, this, args, Value::UNDEFINED));
                    }
                }
                Op::New => {
                    // SAFETY: a window of registers of this frame.
                    let window = unsafe { base.add(i.b()) };
                    let callee = r!(i.b());
                    let argc = i.c();
                    pc = unsafe { pc.add(1) };
                    sync!();
                    if let Some(f) = callee.as_object() {
                        // SAFETY: the word after the call.
                        unsafe { Callees::note(pc.sub(1), f) };
                    }
                    match callee.as_object() {
                        Some(f) if f.kind() == Kind::Function && f.has_flag(flag::CONSTRUCTOR) => {
                            let new_target = unsafe { *window.add(1) };
                            // SAFETY: the window has two registers first.
                            let entered = unsafe {
                                *window.add(1) = Value::EMPTY;
                                rt.enter_function(
                                    f,
                                    window.add(LINKAGE),
                                    argc as u32,
                                    new_target,
                                    i.a() as u32,
                                )
                            };
                            if entered.is_err() {
                                unsafe { rt.top = base.add(code.register_count as usize) };
                            }
                            check!(entered);
                            load_frame!();
                            enter_native!();
                        }
                        _ if !crate::function::is_constructor(callee) => {
                            check!(rt.throw_not_constructor_at::<()>(callee));
                        }
                        _ => {
                            // SAFETY: the window holds `argc` arguments.
                            let args =
                                unsafe { std::slice::from_raw_parts(window.add(LINKAGE), argc) };
                            let new_target = unsafe { *window.add(1) };
                            r!(i.a()) = check!(rt.construct(callee, args, new_target));
                        }
                    }
                }
                Op::CallEval => {
                    // SAFETY: a window of registers of this frame.
                    let window = unsafe { base.add(i.b()) };
                    // SAFETY: the window holds `i.c()` arguments.
                    let args = unsafe { std::slice::from_raw_parts(window.add(LINKAGE), i.c()) };
                    let site = unsafe { *pc }.imm() as usize;
                    pc = unsafe { pc.add(1) };
                    sync!();
                    let callee = r!(i.b());
                    let is_eval = callee == rt.intrinsic(crate::realm::Intrinsic::Eval).into();
                    if !is_eval && i.x() == 1 {
                        // SAFETY: the compiler put a `Ret` and a `TailCall` here.
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    r!(i.a()) = if is_eval {
                        check!(rt.direct_eval(code, site, base, args))
                    } else {
                        let this = unsafe { *window.add(1) };
                        check!(rt.call(callee, this, args))
                    };
                }
                Op::CallSpread => {
                    sync!();
                    let array = r!(i.b() + 2).as_object().expect("an argument array");
                    let args = rt.spread_list(array);
                    let callee = r!(i.b());
                    let is_eval =
                        i.x() > 0 && callee == rt.intrinsic(crate::realm::Intrinsic::Eval).into();
                    r!(i.a()) = if is_eval {
                        check!(rt.direct_eval(code, i.x() as usize - 1, base, &args))
                    } else if callee.as_object().is_some_and(|f| f.is_callable()) {
                        check!(rt.call(callee, r!(i.b() + 1), &args))
                    } else {
                        check!(rt.throw_not_callable_at(callee))
                    };
                }
                Op::NewSpread => {
                    sync!();
                    let array = r!(i.b() + 2).as_object().expect("an argument array");
                    let args = List::from_slice(rt, array.elements());
                    let callee = r!(i.b());
                    r!(i.a()) = if crate::function::is_constructor(callee) {
                        check!(rt.construct(callee, &args, r!(i.b() + 1)))
                    } else {
                        check!(rt.throw_not_constructor_at(callee))
                    };
                }
                Op::SuperCall => {
                    sync!();
                    let (callee, new_target) = (r!(i.b()), r!(i.b() + 1));
                    let result = if i.x() == 1 {
                        let array = r!(i.b() + 2).as_object().expect("an argument array");
                        let args = List::from_slice(rt, array.elements());
                        rt.construct(callee, &args, new_target)
                    } else {
                        // SAFETY: a window of registers of this frame.
                        let args =
                            unsafe { std::slice::from_raw_parts(base.add(i.b() + 2), i.c()) };
                        rt.construct(callee, args, new_target)
                    };
                    r!(i.a()) = check!(result);
                }

                op @ (Op::Ret | Op::RetUndefined) => {
                    let mut value = if op == Op::Ret {
                        r!(i.a())
                    } else {
                        Value::UNDEFINED
                    };
                    // SAFETY: the newest frame is this one. Without `ENTRY`, the
                    // one below it runs a function.
                    unsafe {
                        let frame = &*rt.frame;
                        if frame.flags == 0 {
                            let result = frame.result as usize;
                            rt.frame = rt.frame.sub(1);
                            load_frame!();
                            rt.top = base.add(code.register_count as usize);
                            rt.realm = code.realm;
                            *base.add(result) = value;
                            enter_native!();
                            continue;
                        }
                        // To Rust: whoever called `run` puts back the top of the
                        // registers and the realm.
                        if !STEP && frame.flags == ENTRY {
                            rt.frame = rt.frame.sub(1);
                            return Ok(value);
                        }
                        if !STEP && frame.flags == ENTRY | REPEAT {
                            let repeat = frame.args as *mut crate::caller::Repeat;
                            rt.frame = rt.frame.sub(1);
                            if ((*repeat).step)(rt, repeat, value)? {
                                load_frame!();
                                continue;
                            }
                            return Ok(Value::UNDEFINED);
                        }
                    }
                    let frame = unsafe { *rt.frame };
                    if frame.flags & (CONSTRUCT | ASYNC) != 0 {
                        if frame.flags & CONSTRUCT != 0 {
                            sync!();
                            if frame.flags & DERIVED != 0 && value.is_undefined() {
                                value = check!(rt.derived_this(&frame));
                            }
                            if frame.flags & DERIVED != 0 && !value.is_object() {
                                // The error belongs to the caller: handlers of
                                // the constructor do not see it.
                                rt.pop_frame();
                                let result = rt.construct_result(&frame, value);
                                if frame.flags & ENTRY != 0 {
                                    return result;
                                }
                                check!(result);
                            }
                            value = check!(rt.construct_result(&frame, value));
                        } else {
                            value = rt.promise_of(value).into();
                        }
                    }
                    rt.pop_frame();
                    if frame.flags & ENTRY != 0 {
                        return Ok(value);
                    }
                    if frame.flags & (RESUMED | ITERATED) != 0 {
                        load_frame!();
                        check!(rt.deliver(&frame, value, true));
                        load_frame!();
                        enter_native!();
                    } else {
                        load_frame!();
                        r!(frame.result as usize) = value;
                        enter_native!();
                    }
                }
                Op::Throw => {
                    sync!();
                    if i.x() != 0 {
                        rt.note_throw(r!(i.a()));
                    }
                    check!(rt.throw::<()>(r!(i.a())));
                }
                Op::ThrowError => {
                    sync!();
                    let message = constant!(i.imm() as usize)
                        .as_string()
                        .unwrap()
                        .to_rust_string();
                    check!(rt.throw_error::<()>(error_kind(i.a()), &message));
                }
                Op::Catch => r!(i.a()) = rt.take_exception(),

                Op::GetIterator => {
                    let value = r!(i.b());
                    if i.x() == 0
                        && let Some(array) = rt.is_plain_array(value)
                    {
                        // Its elements are read directly; the index is where
                        // the state goes.
                        r!(i.a()) = array.into();
                        r!(i.a() + 1) = Value::EMPTY;
                        r!(i.a() + 2) = Value::ZERO;
                    } else {
                        sync!();
                        let record = if i.x() == 1 {
                            rt.get_async_iterator(value)
                        } else {
                            rt.get_iterator(value)
                        };
                        let record = check!(record);
                        r!(i.a()) = record.iterator.into();
                        r!(i.a() + 1) = record.next;
                    }
                }
                Op::IterNext => {
                    let (iterator, next) = (r!(i.b()), r!(i.b() + 1));
                    if next.is_empty() && !iterator.is_undefined() {
                        let array = iterator.as_object().expect("a plain array");
                        let at = r!(i.b() + 2).as_int() as u32;
                        if at < array.array_length() {
                            r!(i.b() + 2) = Value::int(at as i32 + 1);
                            r!(i.a()) = match array.dense(at) {
                                Some(value) => value,
                                None => {
                                    sync!();
                                    check!(rt.get_index(array, at as u64))
                                }
                            };
                        } else {
                            r!(i.b()) = Value::UNDEFINED;
                            jump!(i.c_signed());
                        }
                    } else if iterator.is_undefined() {
                        jump!(i.c_signed());
                    } else {
                        sync!();
                        let is_builtin = iterator
                            .as_object()
                            .is_some_and(|o| o.kind() == Kind::Iterator);
                        if !is_builtin
                            && rt.enter_generator(iterator, next, Value::UNDEFINED, 0, i.a())
                        {
                            load_frame!();
                            enter_native!();
                            continue;
                        }
                        // SAFETY: the iterator is in this frame's registers.
                        if !is_builtin && check!(unsafe { rt.enter_next(base.add(i.b()), i.a()) }) {
                            load_frame!();
                            enter_native!();
                            continue;
                        }
                        // Whatever goes wrong, the iterator is done with.
                        r!(i.b()) = Value::UNDEFINED;
                        match check!(rt.step(iterator, next)) {
                            Some(value) => {
                                r!(i.b()) = iterator;
                                r!(i.a()) = value;
                            }
                            None => jump!(i.c_signed()),
                        }
                    }
                }
                Op::IterClose => {
                    let (iterator, next) = (r!(i.a()), r!(i.a() + 1));
                    r!(i.a()) = Value::UNDEFINED;
                    if !iterator.is_undefined() && !next.is_empty() {
                        sync!();
                        let result = rt.close_iterator(iterator);
                        if i.x() == 1 {
                            // The exception being handled wins.
                            check!(rt.catch(result)).ok();
                        } else {
                            check!(result);
                        }
                    }
                }
                Op::IterCall => {
                    sync!();
                    r!(i.a()) = check!(rt.call(r!(i.b() + 1), r!(i.b()), &[]));
                }
                Op::IterUnwrap => {
                    sync!();
                    let result = r!(i.b()).as_object().expect("checked before");
                    let done = check!(rt.get(result, rt.names.done));
                    let done = to_boolean(done);
                    // With `x` set, the value of a result that is not the last
                    // is not looked at: `yield*` passes the object on.
                    if done || i.x() == 0 {
                        r!(i.a()) = check!(rt.get(result, rt.names.value));
                    }
                    if done {
                        jump!(i.c_signed());
                    }
                }
                Op::IterReturn => {
                    let iterator = r!(i.b());
                    r!(i.b()) = Value::UNDEFINED;
                    let mut method = None;
                    if !iterator.is_undefined() {
                        sync!();
                        method = check!(rt.get_method(iterator, rt.names.return_));
                    }
                    match method {
                        Some(method) => r!(i.a()) = check!(rt.call(method, iterator, &[])),
                        None => jump!(i.c_signed()),
                    }
                }
                Op::IterDone => r!(i.a()) = Value::UNDEFINED,
                Op::IterResume => {
                    sync!();
                    let (iterator, next) = (r!(i.b()), r!(i.b() + 1));
                    let (value, mode) = (r!(i.c()), r!(i.c() + 1).as_int());
                    r!(i.a()) = check!(rt.resume_inner(iterator, next, value, mode));
                }
                Op::ForInStart => {
                    sync!();
                    let object = check!(rt.to_object(r!(i.b())));
                    let (keys, own) = check!(rt.for_in_keys(object));
                    let shape = own.then(|| ForIn::shape_of(rt, object));
                    let state = ForIn {
                        object,
                        shape: shape.map(|s| s.0),
                        shape_id: shape.map_or(u32::MAX, |s| s.1),
                        keys,
                        at: 0,
                    };
                    r!(i.a()) = rt.new_internal(state).to_value();
                }
                Op::ForInNext => {
                    sync!();
                    let state = Internal::<ForIn>::from_value(r!(i.b())).expect("an enumerator");
                    match check!(rt.for_in_next(state)) {
                        Some(key) => r!(i.a()) = key,
                        None => jump!(i.c_signed()),
                    }
                }

                Op::InitialYield => {
                    sync!();
                    let generator = check!(rt.new_generator(pc));
                    let frame = rt.pop_frame();
                    if frame.flags & ENTRY != 0 {
                        return Ok(generator);
                    }
                    load_frame!();
                    r!(frame.result as usize) = generator;
                    enter_native!();
                }
                Op::Yield => {
                    sync!();
                    // A bare value: whoever resumed makes the result object.
                    let value = r!(i.b());
                    // SAFETY: the running frame is a generator's.
                    let mut coroutine = unsafe { rt.suspend(pc, i.a()) };
                    coroutine.state = CoroutineState::Yielded;
                    coroutine.raw_throw = i.x() & 1 != 0;
                    coroutine.raw_result = i.x() & 2 != 0;
                    let frame = rt.pop_frame();
                    if frame.flags & ENTRY != 0 {
                        return Ok(value);
                    }
                    load_frame!();
                    check!(rt.deliver(&frame, value, false));
                    load_frame!();
                    enter_native!();
                }
                Op::Await => {
                    sync!();
                    let value = r!(i.b());
                    let frame = unsafe { *rt.frame };
                    // SAFETY: the running frame is an async function's.
                    let mut coroutine = unsafe { rt.suspend(pc, i.a()) };
                    if let Err(_throw) = rt.await_value(coroutine, value) {
                        check!(rt.throw_again::<()>());
                    }
                    coroutine.state = CoroutineState::Awaiting;
                    if frame.flags & RESUMED != 0 {
                        rt.pop_frame();
                        return Ok(Value::UNDEFINED);
                    }
                    // The first stop: the caller gets the promise.
                    let promise = rt.new_promise();
                    coroutine.promise = promise.into();
                    rt.pop_frame();
                    if frame.flags & ENTRY != 0 {
                        return Ok(promise.into());
                    }
                    load_frame!();
                    r!(frame.result as usize) = promise.into();
                    enter_native!();
                }

                Op::Runtime => {
                    sync!();
                    // SAFETY: a window of registers of this frame.
                    let args = unsafe { std::slice::from_raw_parts_mut(base.add(i.b()), i.c()) };
                    let result = check!(rt.runtime_function(i.x(), code, args));
                    r!(i.a()) = result;
                }
                Op::Debugger => {}
                Op::Extra => unreachable!("an extra word was executed"),
            }
        }
    }
}

/// The state of a `for`-`in` loop. Machine code knows the layout.
#[repr(C)]
pub(crate) struct ForIn {
    object: Object,
    /// The object's, if all names are own ones by it: while it is, they are
    /// all there.
    shape: Option<crate::shape::Shape>,
    /// Its id, or one that no object has.
    shape_id: u32,
    keys: List,
    at: usize,
}
/// Offsets inside the cell, for machine code.
pub mod for_in {
    use super::ForIn;
    use crate::object::INTERNAL_DATA;
    use std::mem::offset_of;
    pub const OBJECT: usize = INTERNAL_DATA + offset_of!(ForIn, object);
    pub const KEYS: usize = INTERNAL_DATA + offset_of!(ForIn, keys);
    pub const AT: usize = INTERNAL_DATA + offset_of!(ForIn, at);
    pub const SHAPE_ID: usize = INTERNAL_DATA + offset_of!(ForIn, shape_id);
}
impl crate::object::NativeData for ForIn {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.object.into());
        marker.mark(self.keys.as_cell());
        if let Some(shape) = self.shape {
            marker.mark(shape.as_cell());
        }
    }
}
impl ForIn {
    /// A shape and its id. Kept alive, the id is not given to another shape,
    /// nor is one that a dictionary gave up once it was pinned.
    fn shape_of(rt: &Runtime, o: Object) -> (crate::shape::Shape, u32) {
        let shape = o.shape(rt);
        let id = if shape.is_dictionary() {
            shape.pin()
        } else {
            shape.cache_id()
        };
        (shape, id)
    }
}

#[inline(always)]
fn int_mul(a: i32, b: i32) -> Option<i32> {
    // A zero from a negative factor is -0.
    a.checked_mul(b).filter(|&n| n != 0 || (a | b) >= 0)
}
#[inline(always)]
fn int_div(a: i32, b: i32) -> Option<i32> {
    if b == 0 || a == 0 && b < 0 || a % b.max(1) != 0 && b > 0 {
        return None;
    }
    a.checked_div(b).filter(|&n| n.wrapping_mul(b) == a)
}
#[inline(always)]
fn int_mod(a: i32, b: i32) -> Option<i32> {
    if b > 0 && a >= 0 {
        return Some(a % b);
    }
    // The sign follows the dividend, and -0 is no int32.
    a.checked_rem(b).filter(|&n| n != 0 || a >= 0)
}

/// Whether a byte of source text belongs to a name, for messages.
fn in_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_$#".contains(&b) || b >= 0x80
}

fn error_kind(n: usize) -> crate::error::ErrorKind {
    use crate::error::ErrorKind;
    use opon_bytecode::isa::ErrorType as T;
    const TYPE: usize = T::Type as usize;
    const RANGE: usize = T::Range as usize;
    const SYNTAX: usize = T::Syntax as usize;
    const REFERENCE: usize = T::Reference as usize;
    match n {
        TYPE => ErrorKind::Type,
        RANGE => ErrorKind::Range,
        SYNTAX => ErrorKind::Syntax,
        REFERENCE => ErrorKind::Reference,
        _ => ErrorKind::Error,
    }
}

impl Runtime {
    /// What `run` returns when no frame handled an exception.
    pub(crate) fn finish_unwind(&mut self) -> Result {
        match self.entry_result.take() {
            Some(value) => Ok(value),
            None => self.throw_again(),
        }
    }

    #[cold]
    fn throw_uninitialized(&mut self, name: Value) -> Result<()> {
        let name = name
            .as_string()
            .map(|s| s.to_rust_string())
            .unwrap_or_default();
        self.throw_reference(&format!("Cannot access '{name}' before initialization"))
    }

    #[cold]
    pub(crate) fn throw_not_callable_at<T>(&mut self, callee: Value) -> Result<T> {
        let what = self.callee_text().unwrap_or_else(|| self.describe(callee));
        self.throw_type(&format!("{what} is not a function"))
    }

    #[cold]
    fn throw_not_constructor_at<T>(&mut self, callee: Value) -> Result<T> {
        let what = self.text_here().and_then(|text| {
            let text = text.strip_prefix(b"new")?.trim_ascii_start();
            let end = text.iter().position(|&b| !in_name(b) && b != b'.');
            let text = std::str::from_utf8(&text[..end.unwrap_or(text.len())]).ok()?;
            (!text.is_empty()).then(|| text.to_string())
        });
        let what = what.unwrap_or_else(|| self.describe(callee));
        self.throw_type(&format!("{what} is not a constructor"))
    }

    /// The source text from the position of the running instruction on.
    fn text_here(&self) -> Option<&[u8]> {
        let (code, start) = self.position_here()?;
        code.unit.source.text.get(start..)
    }

    fn position_here(&self) -> Option<(&Internal<Code>, usize)> {
        // SAFETY: the newest frame is initialised.
        let frame = unsafe { &*self.frame };
        let code = frame.code.as_ref()?;
        // SAFETY: `pc` points into the code.
        let pc = unsafe { frame.pc.offset_from(code.instructions.as_ptr()) } as usize;
        let positions = &code.function().positions;
        let i = positions.partition_point(|p| (p.0 as usize) < pc);
        let start = positions.get(i.checked_sub(1)?)?.1 as usize;
        Some((code, start))
    }

    /// The source text of the callee of the call being made, for messages.
    fn callee_text(&self) -> Option<String> {
        let (code, start) = self.position_here()?;
        let source = &code.unit.source.text;
        let text = source.get(start..)?;
        let end = text.iter().position(|&b| !in_name(b) && b != b'.');
        let end = start + end.unwrap_or(text.len());
        // The position is that of the last name: add what it is a property of,
        // unless that is more than names.
        let mut from = start;
        while let Some(before) = source[..from].strip_suffix(b".") {
            let before = before.strip_suffix(b"?").unwrap_or(before);
            let name = before.iter().rev().take_while(|&&b| in_name(b)).count();
            if name == 0 {
                from = start;
                break;
            }
            from = before.len() - name;
        }
        let text = std::str::from_utf8(&source[from..end]).ok()?;
        (!text.is_empty()).then(|| match text.strip_prefix("super.") {
            Some(rest) => format!("(intermediate value).{rest}"),
            None => text.to_string(),
        })
    }

    /// `this` of a derived constructor that returns without a value.
    fn derived_this(&mut self, frame: &Frame) -> Result {
        let code = frame.code.expect("a constructor");
        // SAFETY: the register or scope slot is the one the compiler chose.
        let this = unsafe {
            match code.function().this_place {
                opon_bytecode::unit::ThisPlace::None => Value::UNDEFINED,
                opon_bytecode::unit::ThisPlace::Register(reg) => *frame.base.add(reg as usize),
                opon_bytecode::unit::ThisPlace::Scope(reg, slot) => {
                    Scope::from_value(*frame.base.add(reg as usize)).get(slot as usize)
                }
            }
        };
        Ok(if this.is_empty() {
            Value::UNDEFINED
        } else {
            this
        })
    }

    /// The value `with` gives as `this` to a function found on its object.
    fn with_receiver(&mut self, scope: Value, holder: Value) -> Value {
        // SAFETY: scope registers hold scopes or null.
        let mut next = scope.is_cell().then(|| unsafe { Scope::from_value(scope) });
        while let Some(scope) = next {
            if scope.is_with() && scope.get(0) == holder {
                return holder;
            }
            next = scope.parent();
        }
        Value::UNDEFINED
    }

    pub(crate) fn unwrap_result(&mut self, result: Value) -> Result<Option<Value>> {
        let Some(result) = result.as_object() else {
            let what = self.describe(result);
            return self.throw_type(&format!("Iterator result {what} is not an object"));
        };
        // An iterator mostly makes all its results alike.
        let done = match self.get_known(result, self.names.done) {
            Some(done) => done,
            None => self.get(result, self.names.done)?,
        };
        if to_boolean(done) {
            return Ok(None);
        }
        match self.get_known(result, self.names.value) {
            Some(value) => Ok(Some(value)),
            None => self.get(result, self.names.value).map(Some),
        }
    }

    fn close_iterator(&mut self, iterator: Value) -> Result<()> {
        let Some(method) = self.get_method(iterator, self.names.return_)? else {
            return Ok(());
        };
        let result = self.call(method, iterator, &[])?;
        if !result.is_object() {
            let what = self.describe(result);
            return self.throw_type(&format!("Iterator result {what} is not an object"));
        }
        Ok(())
    }

    /// Passes a resumption on to the inner iterator of `yield*`.
    fn resume_inner(&mut self, iterator: Value, next: Value, value: Value, mode: i32) -> Result {
        let key = match mode {
            resume::NEXT => return self.call(next, iterator, &[value]),
            resume::RETURN => self.names.return_,
            _ => self.names.throw,
        };
        match self.get_method(iterator, key)? {
            Some(method) => self.call(method, iterator, &[value]),
            None => Ok(Value::EMPTY),
        }
    }

    pub(crate) fn for_in_next(&mut self, mut state: Internal<ForIn>) -> Result<Option<Value>> {
        while let Some(&key) = state.keys.get(state.at) {
            state.at += 1;
            if state.shape_id == state.object.shape_id() {
                return Ok(Some(key));
            }
            let property_key = self.to_property_key(key)?;
            // Skip what has been deleted since the loop began.
            let object = state.object;
            if let Some(i) = property_key.as_index()
                && (!object.has_flag(flag::EXOTIC) || object.is_array_kind())
                && let Some((_, attrs)) = object.element(i)
            {
                if attrs & attr::ENUMERABLE != 0 {
                    return Ok(Some(key));
                }
                continue;
            }
            let mut o = Some(object);
            while let Some(holder) = o {
                if let Some(p) = self.get_own_property(holder, property_key)? {
                    if p.is_enumerable() {
                        return Ok(Some(key));
                    }
                    break;
                }
                o = self.get_prototype_of(holder)?;
            }
        }
        Ok(None)
    }

    /// Makes the generator object for the running frame, which stops at `pc`.
    pub(crate) fn new_generator(&mut self, pc: *const Instr) -> Result {
        use crate::promise::AsyncGeneratorData;
        use crate::realm::Intrinsic;
        // SAFETY: the running frame is a generator's.
        let (callee, is_async) = unsafe {
            let frame = &*self.frame;
            (
                frame.callee(),
                frame.code.expect("a function").flags.is_async,
            )
        };
        let default = if is_async {
            Intrinsic::AsyncGeneratorPrototype
        } else {
            Intrinsic::GeneratorPrototype
        };
        let proto = self.prototype_for(callee.into(), default)?;
        // SAFETY: as above.
        let coroutine = unsafe { self.suspend(pc, 0) };
        Ok(if is_async {
            self.new_native(Some(proto), AsyncGeneratorData { coroutine })
                .into()
        } else {
            self.new_native(Some(proto), GeneratorData { coroutine })
                .into()
        })
    }

    fn scope_info(&mut self, code: Internal<Code>, index: usize) -> Result {
        let info = Internal::<crate::code::ScopeInfo>::from_value(code.scope_infos[index])
            .expect("made with the code");
        if !info.is_var_scope {
            return Ok(code.scope_infos[index]);
        }
        // Eval may add names, so each activation needs its own.
        let copy = crate::code::ScopeInfo {
            names: info.names.clone(),
            is_var_scope: true,
            params_only: info.params_only,
            added: None,
        };
        Ok(self.new_internal(copy).to_value())
    }

    /// An object literal with known keys.
    #[inline]
    fn new_literal(
        &mut self,
        mut code: Internal<Code>,
        index: usize,
        values: *const Value,
    ) -> Object {
        let literal = &mut code.literals[index];
        let count = literal.keys.len();
        let shape = match literal.shape {
            Some(shape) => shape,
            None => self.learn_literal(code, index),
        };
        let size = crate::object::OBJECT_HEADER + shape.inline_cap() * 8;
        let root = self.realm.object_shape;
        let o = self.alloc_object(size, Kind::Object, 0, root);
        // Slots that do not fit inside need a cell, which may collect: the
        // object has the root shape until its slots are filled.
        self.reserve_slots(o, shape.inline_cap(), count);
        o.set_shape(shape);
        for i in 0..count {
            // SAFETY: the compiler put `count` values there.
            o.set_slot(shape, i, unsafe { *values.add(i) });
        }
        o
    }

    #[cold]
    fn learn_literal(&mut self, mut code: Internal<Code>, index: usize) -> crate::shape::Shape {
        let count = code.literals[index].keys.len();
        let proto = self.intrinsic(crate::realm::Intrinsic::ObjectPrototype);
        let inline = (count | 1).clamp(3, crate::object::MAX_INLINE);
        let mut shape = self.root_shape(Some(proto), inline);
        for i in 0..count {
            let key = code.literals[index].keys[i];
            shape = self.shape_after_add(shape, key, attr::ALL);
        }
        code.literals[index].shape = Some(shape);
        shape
    }

    /// The constructor and prototype object of a class. `parent` is empty
    /// without an `extends` clause.
    fn new_class(
        &mut self,
        code: Internal<Code>,
        scope: Value,
        parent: Value,
    ) -> Result<(Object, Object)> {
        use crate::realm::Intrinsic;
        let (proto_parent, ctor_parent) = if parent.is_empty() {
            let object = self.intrinsic(Intrinsic::ObjectPrototype);
            (Some(object), self.intrinsic(Intrinsic::FunctionPrototype))
        } else if parent.is_null() {
            (None, self.intrinsic(Intrinsic::FunctionPrototype))
        } else if !crate::function::is_constructor(parent) {
            let what = self.describe(parent);
            return self.throw_type(&format!(
                "Class extends value {what} is not a constructor or null"
            ));
        } else {
            let parent = parent.as_object().expect("constructors are objects");
            let proto = self.get(parent, self.names.prototype)?;
            if !proto.is_object() && !proto.is_null() {
                return self
                    .throw_type("Class extends value does not have valid prototype property");
            }
            (proto.as_object(), parent)
        };
        let proto = self.new_object_with_proto(proto_parent);
        let ctor = self.new_closure(code, scope);
        self.materialize_function(ctor);
        self.set_proto_unchecked(ctor, Some(ctor_parent));
        self.add_slot(ctor, self.names.prototype, proto.into(), attr::NONE);
        let constructor = Descriptor::data(ctor.into(), attr::HIDDEN);
        self.define_or_throw(proto, self.names.constructor, &constructor)?;
        Ok((ctor, proto))
    }
}
