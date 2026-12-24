//! What a compiler from the bytecode to machine code needs; `opon-jit` has
//! one. Not part of the interface of this crate.
//!
//! Machine code is a function [`MatchFn`]. It finds its registers and its
//! backtrack stack through a [`Context`], and comes back to Rust (`refill`)
//! when it has run for a while or its stack is full.

use std::any::Any;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

pub use crate::ast::{Assertion, INFINITE};
pub use crate::class::{ByteSet, Class, Filter, HighView};
use crate::exec::Scratch;
pub use crate::program::{Counter, LoopKind, LoopShape, Op, Prefilter, Program, Start, UNSET};
pub use crate::simd::{Buckets, MAX_BUCKET_LEN, Probe};
use crate::{ExecError, Input, Limits, Regex};

/// Steps between two calls of the interrupt callback.
const FUEL: i32 = 5000;
/// The stack at the start, in words.
const STACK: usize = 512;

/// Runs a search in `end[-len..]` from the unit `from` on. The registers are
/// behind the context.
///
/// Returns [`NO_MATCH`], [`MATCH`] with the capture slots in `Context::out`, or
/// [`STOPPED`].
#[cfg(target_arch = "x86_64")]
pub type MatchFn = unsafe extern "sysv64" fn(
    end: *const c_void,
    len: usize,
    from: usize,
    context: *mut Context,
) -> u32;
#[cfg(not(target_arch = "x86_64"))]
pub type MatchFn =
    unsafe extern "C" fn(end: *const c_void, len: usize, from: usize, context: *mut Context) -> u32;

pub const NO_MATCH: u32 = 0;
pub const MATCH: u32 = 1;
pub const STOPPED: u32 = 2;

/// The state of a match in machine code. Positions in it are negative: they
/// count from the end of the input.
#[repr(C)]
pub struct Context {
    /// The bottom of the backtrack stack.
    pub stack: *mut u64,
    /// Below the end of the stack by [`Code::slack`] words.
    pub stack_limit: *mut u64,
    /// Gets the capture slots.
    pub out: *mut u32,
    pub fuel: i32,
    /// Whether only the first position is tried.
    pub once: u32,
    /// Where the attempt began.
    pub start: i64,
    /// Every position up to this has the required unit behind it.
    pub required_at: i64,
    /// Where the loop ended that the attempt began with, if the scan for its
    /// start has run it.
    pub loop_end: i64,
    /// Room for the machine code to save its registers.
    pub saved: [u64; 8],
    /// Of the call that runs.
    input: *const c_void,
    len: usize,
    program: *const Program,
    wide: bool,
    memory: *mut Memory,
    limits: *mut c_void,
    error: Option<ExecError>,
    panic: Option<Box<dyn Any + Send>>,
}

/// Where the registers are: at this offset from the context.
pub const REGISTERS: usize = size_of::<Context>();

/// The memory machine code works on.
#[derive(Default)]
pub struct Memory {
    /// A context and the registers.
    block: Vec<u64>,
    stack: Vec<u64>,
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memory").finish_non_exhaustive()
    }
}

impl Memory {
    pub fn size(&self) -> usize {
        (self.block.capacity() + self.stack.capacity()) * 8
    }

    #[inline]
    fn context(&mut self) -> *mut Context {
        self.block.as_mut_ptr().cast()
    }

    #[cold]
    fn grow(&mut self, block: usize, stack: usize) {
        self.block.resize(block.max(self.block.len()), 0);
        self.stack.resize(stack.max(self.stack.len()), 0);
    }
}

/// Machine code for one expression and one width of input.
pub struct Code {
    pub run: MatchFn,
    /// More words than it pushes between two looks at `stack_limit`.
    pub slack: usize,
    /// Bytes of code.
    pub size: usize,
    /// Keeps the code where it is.
    pub memory: Box<dyn Any>,
}

/// Makes machine code.
pub trait Compiler {
    /// Compiles for UTF-16 if `wide`, else for Latin-1. `None` means that the
    /// interpreter has to go on with this expression. The code must
    /// not outlive the expression.
    fn compile(&mut self, regex: &Regex, wide: bool) -> Option<Code>;
}

/// A search for matches of one expression in one input.
pub struct Session<'a> {
    code: &'a Code,
    context: *mut Context,
    end: *const c_void,
    input: Input<'a>,
    len: usize,
    unicode: bool,
    only_at_start: bool,
    /// Slots of a match.
    slots: usize,
}

impl<'a> Session<'a> {
    /// The scratch and the limits belong to the session as long as it lives.
    ///
    /// # Safety
    /// `code` was made for this expression and the width of `input`.
    #[inline]
    pub unsafe fn new(
        code: &'a Code,
        regex: &'a Regex,
        input: Input<'a>,
        sticky: bool,
        scratch: &'a mut Scratch,
        limits: &'a mut Limits<'_>,
    ) -> Result<Session<'a>, ExecError> {
        // The code may read a little further than the input, on the same page.
        // An empty slice need not point to memory at all.
        static EMPTY: [u64; 8] = [0; 8];
        let program = regex.program();
        let (start, len, wide) = match input {
            Input::Latin1([]) => (EMPTY.as_ptr().cast::<c_void>(), 0, false),
            Input::Utf16([]) => (EMPTY.as_ptr().cast(), 0, true),
            Input::Latin1(s) => (s.as_ptr().cast(), s.len(), false),
            Input::Utf16(s) => (s.as_ptr().cast(), s.len(), true),
        };
        if len >= i32::MAX as usize {
            return Err(ExecError::InputTooLong);
        }
        let memory = &mut scratch.native;
        let words = (REGISTERS + program.register_count * 4).div_ceil(8);
        if memory.block.len() < words || memory.stack.len() < STACK + code.slack {
            memory.grow(words, STACK + code.slack);
        }
        let context = memory.context();
        let stack = memory.stack.as_mut_ptr();
        let room = memory.stack.len() - code.slack;
        let only_at_start = program.start == Start::Input;
        let limits: *mut Limits<'_> = limits;
        // SAFETY: the block is large enough for a context. Its other fields are
        // written before anybody reads them, and nothing in it needs dropping,
        // as `stopped` takes the panic out. The stack is longer than the slack.
        unsafe {
            (&raw mut (*context).stack).write(stack);
            (&raw mut (*context).stack_limit).write(stack.add(room));
            (&raw mut (*context).fuel).write(FUEL);
            (&raw mut (*context).once).write((sticky || only_at_start).into());
            (&raw mut (*context).required_at).write(i64::MIN);
            (&raw mut (*context).input).write(start);
            (&raw mut (*context).len).write(len);
            (&raw mut (*context).program).write(program);
            (&raw mut (*context).wide).write(wide);
            (&raw mut (*context).memory).write(memory);
            (&raw mut (*context).limits).write(limits.cast());
            Ok(Session {
                code,
                context,
                end: start.cast::<u8>().add(len << u32::from(wide)).cast(),
                input,
                len,
                unicode: program.unicode && wide,
                only_at_start,
                slots: program.slot_count,
            })
        }
    }

    /// Finds the first match from `from` on, as [`Regex::exec_sticky`] does, and
    /// writes its slots to `out`, which stays as it is without a match. `from`
    /// must not go down from one call to the next.
    ///
    /// # Safety
    /// There is room for all slots at `out`.
    #[inline]
    pub unsafe fn next(&mut self, mut from: usize, out: *mut u32) -> Result<bool, ExecError> {
        if from > self.len {
            return Ok(false);
        }
        if self.unicode
            && let Input::Utf16(s) = self.input
            && from > 0
            && from < self.len
            && s[from] & 0xFC00 == 0xDC00
            && s[from - 1] & 0xFC00 == 0xD800
        {
            from -= 1;
        }
        if self.only_at_start && from > 0 {
            return Ok(false);
        }
        // SAFETY: the code stays within the input, the stack, the registers and
        // `out`.
        unsafe {
            (&raw mut (*self.context).out).write(out);
            match (self.code.run)(self.end, self.len, from, self.context) {
                NO_MATCH => Ok(false),
                MATCH => Ok(true),
                _ => Err(stopped(self.context)),
            }
        }
    }

    /// Appends the slots of all matches from `from` on to `out`, each search
    /// beginning where the last match ended, or one character behind an empty
    /// one. Stops when there are `most` slots; then it returns where to go on.
    pub fn all(
        &mut self,
        mut from: usize,
        out: &mut Vec<u32>,
        most: usize,
    ) -> Result<Option<usize>, ExecError> {
        while out.len() < most {
            out.reserve(self.slots);
            let len = out.len();
            // SAFETY: room was just made, and a match fills it.
            unsafe {
                if !self.next(from, out.as_mut_ptr().add(len))? {
                    return Ok(None);
                }
                out.set_len(len + self.slots);
            }
            let (start, end) = (out[len] as usize, out[len + 1] as usize);
            from = if start == end { self.behind(end) } else { end };
            // Matches found at once use no fuel.
            // SAFETY: the context is this session's, and its stack is empty.
            unsafe {
                (*self.context).fuel -= 1;
                if (*self.context).fuel < 0
                    && refill_any(self.context, (*self.context).stack).is_null()
                {
                    return Err(stopped(self.context));
                }
            }
        }
        Ok(Some(from))
    }

    fn behind(&self, at: usize) -> usize {
        let is_pair = self.unicode
            && match self.input {
                Input::Utf16(s) => {
                    at + 1 < s.len() && s[at] & 0xFC00 == 0xD800 && s[at + 1] & 0xFC00 == 0xDC00
                }
                Input::Latin1(_) => false,
            };
        at + 1 + usize::from(is_pair)
    }
}

/// # Safety
/// `refill` has just returned null with this context.
#[cold]
unsafe fn stopped(context: *mut Context) -> ExecError {
    // SAFETY: `refill` has written both.
    let (error, panic) = unsafe {
        (
            (*context).error.take(),
            (&raw mut (*context).panic).replace(None),
        )
    };
    if let Some(panic) = panic {
        resume_unwind(panic);
    }
    error.unwrap_or(ExecError::Interrupted)
}

/// Machine code calls this when it has no fuel left or less than its slack of
/// stack. Returns the new top of the stack, or null to give up.
///
/// # Safety
/// `context` is the one the code was called with, and `top` is in its stack.
#[cfg(target_arch = "x86_64")]
pub unsafe extern "sysv64" fn refill(context: *mut Context, top: *mut u64) -> *mut u64 {
    // SAFETY: the same.
    unsafe { refill_any(context, top) }
}
/// # Safety
/// As above.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe extern "C" fn refill(context: *mut Context, top: *mut u64) -> *mut u64 {
    // SAFETY: the same.
    unsafe { refill_any(context, top) }
}

unsafe fn refill_any(context: *mut Context, top: *mut u64) -> *mut u64 {
    // SAFETY: `exec` waits for the code and touches none of this meanwhile.
    // The limits are only used for this call, so that their lifetime is right.
    let (c, memory, limits) = unsafe {
        let c = &mut *context;
        let limits: &mut Limits<'static> = &mut *c.limits.cast();
        // The registers are behind the context in the same block, which must
        // stay where it is: only the stack is used.
        let memory = &mut (*c.memory).stack;
        (c, memory, limits)
    };
    // SAFETY: both point into the stack; the fields may still be unwritten.
    let used = unsafe {
        (&raw mut c.error).write(None);
        (&raw mut c.panic).write(None);
        top.offset_from(c.stack) as usize
    };
    if c.fuel <= 0 {
        c.fuel = FUEL;
        if let Some(interrupt) = &mut limits.interrupt {
            match catch_unwind(AssertUnwindSafe(interrupt)) {
                Ok(answer) if answer.is_continue() => {}
                Ok(_) => {
                    c.error = Some(ExecError::Interrupted);
                    return std::ptr::null_mut();
                }
                Err(panic) => {
                    c.panic = Some(panic);
                    return std::ptr::null_mut();
                }
            }
        }
    }
    if top >= c.stack_limit {
        // SAFETY: both point into the stack.
        let slack = memory.len() - unsafe { c.stack_limit.offset_from(c.stack) } as usize;
        if memory.len() * 8 >= limits.max_backtrack_bytes {
            c.error = Some(ExecError::BacktrackLimit);
            return std::ptr::null_mut();
        }
        let len = (memory.len() * 2).max(slack * 2 + STACK);
        memory.resize(len, 0);
        c.stack = memory.as_mut_ptr();
        // SAFETY: the stack is longer than the slack.
        c.stack_limit = unsafe { c.stack.add(len - slack) };
    }
    // SAFETY: the stack did not become shorter.
    unsafe { c.stack.add(used) }
}

/// Runs a back reference: returns the new position (negative, from the end of
/// the input), or 1 if it does not match.
///
/// # Safety
/// `context` is the one the code was called with, `op` the index of the op, and
/// `at` a position in the input.
#[cfg(target_arch = "x86_64")]
pub unsafe extern "sysv64" fn back_reference(context: *mut Context, op: usize, at: i64) -> i64 {
    // SAFETY: the same.
    unsafe { back_reference_any(context, op, at) }
}
/// # Safety
/// As above.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe extern "C" fn back_reference(context: *mut Context, op: usize, at: i64) -> i64 {
    // SAFETY: the same.
    unsafe { back_reference_any(context, op, at) }
}

unsafe fn back_reference_any(context: *mut Context, op: usize, at: i64) -> i64 {
    // SAFETY: `exec` wrote these for this call, and the registers are behind
    // the context.
    let (program, registers, len, input) = unsafe {
        let c = &*context;
        let program = &*c.program;
        let registers = context.cast::<u8>().add(REGISTERS).cast::<u32>();
        let registers = std::slice::from_raw_parts(registers, program.register_count);
        let input = if c.wide {
            Input::Utf16(std::slice::from_raw_parts(c.input.cast(), c.len))
        } else {
            Input::Latin1(std::slice::from_raw_parts(c.input.cast(), c.len))
        };
        (program, registers, c.len, input)
    };
    let at = (at + len as i64) as usize;
    let found = match input {
        Input::Latin1(s) => crate::exec::back_reference(program, s, registers, op, at),
        Input::Utf16(s) => crate::exec::back_reference(program, s, registers, op, at),
    };
    found.map_or(1, |at| at as i64 - len as i64)
}

impl Program {
    /// What the next unit (the previous one if `back`) has to be for the
    /// program to succeed from op `at`.
    pub fn follow(&self, at: usize, back: bool) -> Filter {
        crate::emit::follow(self, at as u32, back)
    }
}

/// Whether a character above U+00FF is in class `class`.
///
/// # Safety
/// `class` points to a class.
#[cfg(target_arch = "x86_64")]
pub unsafe extern "sysv64" fn contains(class: *const Class, c: u32) -> bool {
    // SAFETY: the same.
    unsafe { (*class).contains(c) }
}
/// # Safety
/// As above.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe extern "C" fn contains(class: *const Class, c: u32) -> bool {
    // SAFETY: the same.
    unsafe { (*class).contains(c) }
}
