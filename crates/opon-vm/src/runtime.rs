//! The runtime: heap, interned data, the register stack and collection.
//!
//! A runtime holds no global state and any number of realms. It is used by
//! one thread at a time.

use crate::cell::{Cell, Kind};
use crate::heap::{CHUNK, CellOps, Heap, Marker, with_spilled_registers};
use crate::interp::Frame;
use crate::names::{Names, Symbols};
use crate::object::{self, Internal, Object};
use crate::promise::Job;
use crate::realm::Realm;
use crate::scope::Scope;
use crate::shape::{Shape, ShapeTable};
use crate::string::JsString;
use crate::symbol::{InternTable, PropertyKey, Symbol};
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// An exception is on its way. The thrown value is in the runtime.
///
/// Returning this without having set an exception is a bug, so it is made by
/// `Runtime::throw` and friends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throw(());

pub type Result<T = Value> = std::result::Result<T, Throw>;

/// Owns the heap behind a pointer, so that it has a fixed address and strings
/// can reach it to flatten themselves while the runtime is borrowed.
pub(crate) struct HeapPtr(NonNull<Heap>);
impl Deref for HeapPtr {
    type Target = Heap;
    #[inline(always)]
    fn deref(&self) -> &Heap {
        // SAFETY: owned and valid until drop.
        unsafe { self.0.as_ref() }
    }
}
impl DerefMut for HeapPtr {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Heap {
        // SAFETY: as above.
        unsafe { self.0.as_mut() }
    }
}
impl Drop for HeapPtr {
    fn drop(&mut self) {
        // SAFETY: made by `Box::into_raw`.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// The memory a runtime starts with: its registers, its frames and the first
/// blocks of the heap. One mapping for all of it, because mapping and unmapping
/// are a good part of what a short-lived runtime costs.
pub(crate) struct Arena {
    base: NonNull<u8>,
    bytes: usize,
}
impl Arena {
    fn new() -> (Arena, Region<Value>, Region<Frame>, NonNull<u8>) {
        let registers = STACK_REGISTERS * size_of::<Value>();
        let frames = MAX_FRAMES * size_of::<Frame>();
        let align = CHUNK.align();
        let bytes = registers + frames + CHUNK.size() + align;
        let base = NonNull::new(reserve(bytes)).unwrap_or_else(|| {
            std::alloc::handle_alloc_error(std::alloc::Layout::array::<u8>(bytes).unwrap())
        });
        // Zeroed memory is a valid `Value` and is never read as a `Frame`
        // before it is written.
        // SAFETY: the sum above has room for the three and for aligning the
        // last. The first two are aligned as mappings and their sizes are.
        unsafe {
            let chunk = base.add(registers + frames);
            let chunk = chunk.add(chunk.align_offset(align));
            (
                Arena { base, bytes },
                Region {
                    base: base.cast(),
                    len: STACK_REGISTERS,
                },
                Region {
                    base: base.add(registers).cast(),
                    len: MAX_FRAMES,
                },
                chunk,
            )
        }
    }
}
impl Drop for Arena {
    fn drop(&mut self) {
        // SAFETY: made by `reserve` with this size, and not used any more.
        unsafe { unreserve(self.base.as_ptr(), self.bytes) };
    }
}

/// Memory that never moves and that the system provides as it is touched.
/// Part of an `Arena`.
pub(crate) struct Region<T> {
    base: NonNull<T>,
    len: usize,
}
impl<T> Region<T> {
    #[inline(always)]
    pub fn base(&self) -> *mut T {
        self.base.as_ptr()
    }
    #[inline(always)]
    pub fn end(&self) -> *mut T {
        // SAFETY: one past the end.
        unsafe { self.base().add(self.len) }
    }
}

/// Zeroed address space that takes memory only where it is touched. Null when
/// there is none.
#[cfg(unix)]
fn reserve(bytes: usize) -> *mut u8 {
    // SAFETY: a fresh anonymous mapping, and advice about it.
    unsafe {
        let base = libc::mmap(
            std::ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if base == libc::MAP_FAILED {
            return std::ptr::null_mut();
        }
        // A huge page would cost 2 MB, zeroed at the first touch, where most
        // programs use a few kilobytes.
        #[cfg(target_os = "linux")]
        libc::madvise(base, bytes, libc::MADV_NOHUGEPAGE);
        base as *mut u8
    }
}
/// # Safety
/// `base` came from `reserve(bytes)`.
#[cfg(unix)]
unsafe fn unreserve(base: *mut u8, bytes: usize) {
    // SAFETY: by the contract.
    unsafe { libc::munmap(base as *mut libc::c_void, bytes) };
}

// Zeroed like the above, and memory only where it is touched.
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(at: *mut u8, bytes: usize, kind: u32, access: u32) -> *mut u8;
    fn VirtualFree(base: *mut u8, bytes: usize, kind: u32) -> i32;
}
#[cfg(windows)]
fn reserve(bytes: usize) -> *mut u8 {
    const COMMIT_AND_RESERVE: u32 = 0x3000;
    const READ_WRITE: u32 = 4;
    // SAFETY: new memory at an address of the system's choice.
    unsafe { VirtualAlloc(std::ptr::null_mut(), bytes, COMMIT_AND_RESERVE, READ_WRITE) }
}
/// # Safety
/// `base` came from `reserve(bytes)`.
#[cfg(windows)]
unsafe fn unreserve(base: *mut u8, _bytes: usize) {
    const RELEASE: u32 = 0x8000;
    // SAFETY: by the contract. All of it goes, which a size of zero means.
    unsafe { VirtualFree(base, 0, RELEASE) };
}

#[cfg(not(any(unix, windows)))]
fn region_layout(bytes: usize) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(bytes, 16).expect("sizes are small constants")
}
#[cfg(not(any(unix, windows)))]
fn reserve(bytes: usize) -> *mut u8 {
    // SAFETY: the size is not zero.
    unsafe { std::alloc::alloc_zeroed(region_layout(bytes)) }
}
/// # Safety
/// `base` came from `reserve(bytes)`.
#[cfg(not(any(unix, windows)))]
unsafe fn unreserve(base: *mut u8, bytes: usize) {
    // SAFETY: by the contract.
    unsafe { std::alloc::dealloc(base, region_layout(bytes)) };
}

const STACK_REGISTERS: usize = 1 << 20;
const MAX_FRAMES: usize = 1 << 16;
/// Native stack a runtime may use by default.
const NATIVE_STACK: usize = 1 << 20;

pub type InterruptHandler = Box<dyn FnMut() -> bool>;

/// What the embedder provides.
#[derive(Default)]
pub struct Hooks {
    /// Called now and then while code runs. True stops it.
    pub interrupt: Option<InterruptHandler>,
    /// (runtime, promise, reason, is handled now)
    pub promise_rejection: Option<Box<dyn FnMut(&mut Runtime, Object, Value, bool)>>,
    pub modules: Option<std::rc::Rc<dyn crate::module::ModuleHost>>,
    /// (runtime, what happens, promise, the promise it derives from)
    pub promise: Option<crate::promise::PromiseHook>,
    /// A promise's resolving functions were called again: (runtime, promise,
    /// value, is it a rejection)
    pub resolved_again: Option<fn(&mut Runtime, Object, Value, bool)>,
    /// Makes stacks as V8 does. See `StackHook`.
    pub stack: Option<crate::error::StackHook>,
}

pub struct Runtime {
    pub(crate) heap: HeapPtr,
    pub(crate) shapes: ShapeTable,
    pub(crate) interned: InternTable,
    pub(crate) symbol_count: u32,
    pub(crate) symbol_registry: FxHashMap<JsString, Symbol>,
    pub(crate) char_strings: &'static [JsString; 256],
    pub(crate) empty: JsString,
    pub names: Names,
    pub symbols: Symbols,

    /// The current realm: that of the running function.
    pub realm: Realm,
    pub(crate) realms: Vec<Realm>,
    /// Realms that live only as long as something refers to them.
    pub(crate) weak_realms: Vec<Realm>,

    /// The exception that `Throw` announces.
    exception: Option<Value>,
    /// The exception that a `throw` statement threw last, and where that is.
    pub(crate) throw_site: Option<(Value, crate::error::StackFrame)>,
    /// Any value: promise reactions and `await` keep what it is when they are
    /// made and have it back when they run. Undefined unless a host uses it.
    pub continuation: Value,
    /// The exception must not be caught: an interrupt or `exit`.
    pub(crate) uncatchable: bool,
    /// An interrupt came where nothing can be thrown: the next check throws it.
    pub(crate) interrupted: bool,
    /// The value an entry frame returns although it was left by an exception:
    /// an async function's rejected promise.
    pub(crate) entry_result: Option<Value>,

    pub(crate) registers: Region<Value>,
    pub(crate) frames: Region<Frame>,
    /// The running frame; one below the first when none is.
    pub(crate) frame: *mut Frame,
    /// Stack traces end above this frame.
    pub(crate) trace_barrier: *mut Frame,
    /// The first register no frame or pending call uses.
    pub(crate) top: *mut Value,

    /// Changes whenever a property that inline caches found on (or missing
    /// from) a prototype chain may have moved.
    pub(crate) proto_epoch: u32,
    /// Places of properties for code that sees many shapes.
    pub(crate) shared: crate::shared::Shared,
    pub(crate) names_of_shapes: crate::props::NamesOfShapes,
    pub(crate) last_instance_of: crate::native::InstanceOf,
    pub(crate) default_arrays: std::cell::Cell<crate::builtins::array::DefaultArrays>,
    pub(crate) forwarded: crate::shared::Forwarded,
    pub(crate) keyed: crate::shared::Keyed,
    pub(crate) asked: crate::shared::Asked,
    /// Whether there is an object whose type is "undefined".
    pub(crate) html_dda: bool,
    /// Likewise the prototype that a call of `Object.create` is always given.
    pub(crate) prototypes: crate::shared::Keyed,
    /// See `Runtime::take_unwound`.
    pub(crate) unwound: bool,
    /// Some prototype may have integer-keyed properties, so a hole needs a
    /// look at the prototype chain.
    pub(crate) indexed_prototypes: bool,
    /// Something patched array iteration, so `for`-`of` and spread of arrays
    /// go through the protocol.
    pub(crate) array_iteration_patched: bool,

    /// The matcher's memory and the compiled patterns.
    pub(crate) regexp: crate::builtins::regexp::State,
    /// The names of Temporal's fields.
    pub(crate) temporal: crate::builtins::temporal::State,
    /// Locale data and formatters.
    #[cfg(feature = "intl")]
    pub(crate) intl: crate::builtins::intl::State,
    pub(crate) case_tables: crate::builtins::string_case::CaseTables,
    /// The time zone database and the local zone.
    pub time_zones: opon_num::date::TimeZones,
    /// Arrays being turned into strings; each is on the native stack too.
    pub(crate) joining: Vec<Object>,

    pub(crate) jobs: VecDeque<Job>,
    /// Targets of `WeakRef`s used in this job.
    pub(crate) kept_alive: Vec<Value>,
    pub hooks: Hooks,
    /// Data that libraries on top of the engine keep per runtime, by type.
    /// See `extension`.
    pub(crate) extensions: FxHashMap<std::any::TypeId, Value>,
    /// Timers and what other threads send.
    pub(crate) events: crate::host_events::HostEvents,
    /// Compiles hot code. See `native`.
    pub(crate) jit: Option<Box<dyn crate::native::Jit>>,
    pub(crate) stubs: crate::native::Stubs,
    /// Built-ins in bytecode, once there was a use for them.
    pub(crate) hosted: Option<Internal<crate::code::Code>>,
    /// The table of names of the last script, for its memory.
    pub(crate) spare_names: Option<opon_syntax::names::Names>,
    /// See `native::HOT`.
    pub(crate) hot: u32,
    /// Compiled code pushes no frame at or past this; see `native`.
    pub(crate) frame_limit: *mut Frame,
    pub(crate) frames_end: *mut Frame,
    /// A frame's registers end below this.
    pub(crate) top_limit: *mut Value,
    /// What a run of machine code ended with, when it returned.
    pub(crate) native_result: Result,
    /// The same when it returned normally.
    pub(crate) native_value: Value,
    /// What `native::step_builtin` found last.
    pub(crate) iterated: [Value; 2],
    /// A single step finished without leaving its entry frame.
    pub(crate) step_done: bool,
    /// Counts down to the next interrupt check.
    pub(crate) fuel: u32,

    /// What the embedder holds on to. See `host`.
    pub handles: std::rc::Rc<crate::host::Handles>,

    /// Native stack addresses: scanned up to here...
    stack_base: usize,
    /// ...and used down to here.
    pub(crate) stack_limit: usize,
    native_stack: usize,
    /// Where the stack ends if it is not the thread's own, as for a coroutine of
    /// the embedder. Never scanned beyond. See `stack`.
    pub stack_end: usize,
    /// Nesting of `enter`. Outside it the stack to scan is unknown, so
    /// nothing is collected.
    entered: u32,
    pub(crate) gc_off: u32,
    /// Holds the registers, the frames and part of the heap: must come after
    /// `heap`, as fields are dropped in their order.
    _arena: Arena,
}

/// How often the interrupt handler runs, in calls and backward jumps.
pub(crate) const FUEL: u32 = 10_000;

/// The address of a local variable, near enough to the stack pointer.
#[inline(always)]
pub(crate) fn stack_address() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

impl Runtime {
    /// Makes a runtime without any realm. See `Runtime::new_realm`.
    ///
    /// It is boxed because realms and compiled code point back at it.
    pub fn new() -> Box<Runtime> {
        let mut heap = Box::new(Heap::new::<Ops>());
        if let Some(n) = std::env::var("OPON_GC_STRESS")
            .ok()
            .and_then(|s| s.parse().ok())
        {
            heap.stress = n;
        }
        // A collection after so many bytes. Unlike the one above it leaves machine
        // code the free cells it takes by itself, which then lie between live ones.
        if cfg!(debug_assertions)
            && let Some(n) = std::env::var("OPON_GC_BYTES")
                .ok()
                .and_then(|s| s.parse().ok())
        {
            heap.collect_every(n);
        }
        // SAFETY: a box is not null.
        let mut heap = HeapPtr(unsafe { NonNull::new_unchecked(Box::into_raw(heap)) });
        heap.origin = heap.0.as_ptr();
        let (arena, registers, frames, chunk) = Arena::new();
        // SAFETY: the chunk is there as long as the arena, which the runtime
        // drops after the heap.
        unsafe { heap.lend_chunk(chunk) };
        let (empty, char_strings) = crate::string::shared_strings();
        // SAFETY: inside the region. The rest is for frames that optimized code
        // makes up when it leaves inlined calls, which nobody checks for room.
        let frames_end = unsafe { frames.end().sub(crate::native::MAX_INLINED) };
        // SAFETY: inside the region.
        let top_limit = unsafe {
            registers
                .end()
                .sub(crate::interp::LINKAGE + crate::native::SPARE_REGISTERS)
        };
        let here = stack_address();
        let dangling = crate::realm::dangling();
        let mut rt = Box::new(Runtime {
            heap,
            shapes: ShapeTable::new(),
            interned: InternTable::default(),
            symbol_count: 0,
            symbol_registry: FxHashMap::default(),
            char_strings,
            empty,
            names: Names::unset(),
            // SAFETY: symbols are non-null pointers and are replaced below,
            // before anything can look at them: collections are off.
            symbols: unsafe {
                std::mem::transmute::<[usize; size_of::<Symbols>() / 8], Symbols>([8; _])
            },
            realm: dangling,
            realms: Vec::new(),
            weak_realms: Vec::new(),
            exception: None,
            throw_site: None,
            continuation: Value::UNDEFINED,
            uncatchable: false,
            interrupted: false,
            entry_result: None,
            top: registers.base(),
            registers,
            frame: frames.base(),
            trace_barrier: frames.base(),
            frames,
            proto_epoch: 1,
            shared: Default::default(),
            names_of_shapes: Default::default(),
            last_instance_of: Default::default(),
            default_arrays: Default::default(),
            forwarded: Default::default(),
            keyed: Default::default(),
            asked: Default::default(),
            html_dda: false,
            prototypes: Default::default(),
            unwound: false,
            indexed_prototypes: false,
            array_iteration_patched: false,
            regexp: Default::default(),
            temporal: Default::default(),
            #[cfg(feature = "intl")]
            intl: Default::default(),
            case_tables: Default::default(),
            time_zones: Default::default(),
            joining: Vec::new(),
            jobs: VecDeque::new(),
            kept_alive: Vec::new(),
            hooks: Hooks::default(),
            extensions: FxHashMap::default(),
            events: crate::host_events::HostEvents::new(),
            jit: None,
            stubs: crate::native::Stubs::default(),
            hosted: None,
            spare_names: None,
            iterated: [Value::UNDEFINED; 2],
            hot: crate::native::HOT,
            frame_limit: frames_end,
            frames_end,
            top_limit,
            _arena: arena,
            native_result: Ok(Value::UNDEFINED),
            native_value: Value::UNDEFINED,
            step_done: false,
            fuel: FUEL,
            handles: crate::host::Handles::new(),
            stack_base: here,
            stack_limit: here.saturating_sub(NATIVE_STACK),
            native_stack: NATIVE_STACK,
            stack_end: usize::MAX,
            entered: 0,
            gc_off: 1,
        });
        // Frame zero stands for "no code is running".
        // SAFETY: the region has room.
        unsafe { rt.frame.write(Frame::outermost(rt.top)) };
        rt.names = Names::new(&mut rt);
        rt.symbols = Symbols::new(&mut rt);
        rt.make_stand_ins();
        rt.gc_off = 0;
        rt
    }

    /// Runs `f` with this frame as the bottom of the stack to scan. Every way
    /// into the runtime from outside goes through here: values in frames
    /// further out are not seen by the collector, which therefore never runs
    /// except inside `enter`.
    pub fn enter<T>(&mut self, f: impl FnOnce(&mut Runtime) -> T) -> T {
        let saved = (self.stack_base, self.stack_limit);
        if self.entered == 0 {
            // Leave room for this very frame.
            let here = stack_address();
            self.stack_base = [self.stack_end, crate::stack::end()]
                .into_iter()
                // One below is of another stack.
                .filter(|&end| end > here)
                .fold(here + 4096, usize::min);
            self.stack_limit = self.stack_base.saturating_sub(self.native_stack);
            // Another thread may have written the machine code since this
            // processor last looked.
            // SAFETY: forgets instructions that were fetched, no more.
            #[cfg(all(target_arch = "aarch64", not(miri)))]
            unsafe {
                std::arch::asm!("isb", options(nostack, preserves_flags));
            }
        }
        self.entered += 1;
        // The embedder's code may panic, and catch that further out.
        struct Leave(*mut Runtime, (usize, usize));
        impl Drop for Leave {
            fn drop(&mut self) {
                // SAFETY: the runtime outlives this frame, which borrows it,
                // and `f` is done with it.
                unsafe {
                    let rt = &mut *self.0;
                    rt.entered -= 1;
                    (rt.stack_base, rt.stack_limit) = self.1;
                    if rt.entered == 0 {
                        rt.clear_kept_objects();
                    }
                }
            }
        }
        let this: *mut Runtime = self;
        let _leave = Leave(this, saved);
        // SAFETY: `self` is not used again but through this pointer.
        f(unsafe { &mut *this })
    }
    /// `ClearKeptObjects`, unless code is running still: lets go of what weak
    /// references gave out. To be called when a script or a job has ended.
    pub(crate) fn clear_kept_objects(&mut self) {
        if !self.is_running() {
            self.kept_alive.clear();
        }
    }
    /// Whether this is inside `enter`.
    pub fn is_entered(&self) -> bool {
        self.entered != 0
    }
    /// Whether JavaScript code is running.
    pub fn is_running(&self) -> bool {
        self.frame != self.frames.base()
    }

    pub fn set_native_stack(&mut self, bytes: usize) {
        self.native_stack = bytes;
        self.stack_limit = self.stack_base.saturating_sub(bytes);
    }
    /// Limits how much stack of any kind programs may use, and with that how
    /// deep they can recurse: the native one, which built-ins and the parser
    /// take, and the frames and registers of JavaScript functions, which most
    /// calls are content with. More than there is room for changes nothing.
    /// Only while nothing runs.
    pub fn set_stack_size(&mut self, bytes: usize) {
        assert!(!self.is_entered(), "the stack is in use");
        self.set_native_stack(bytes);
        // Which of the two a program needs more of depends on its functions.
        let frames = (bytes / 2 / size_of::<Frame>()).max(64);
        let registers = (bytes / 2 / size_of::<Value>()).max(4 << 10);
        // SAFETY: inside the regions, and as far from their ends as in `new`.
        unsafe {
            let end = self.frames.end().sub(crate::native::MAX_INLINED);
            self.frames_end = self.frames.base().wrapping_add(frames).min(end);
            self.frame_limit = self.frames_end;
            let spare = crate::interp::LINKAGE + crate::native::SPARE_REGISTERS;
            let end = self.registers.end().sub(spare);
            self.top_limit = self.registers.base().wrapping_add(registers).min(end);
        }
    }
    pub fn set_memory_limit(&mut self, bytes: usize) {
        self.heap.limit = bytes;
        self.heap.over_limit = self.heap.bytes > bytes;
    }
    #[inline(always)]
    pub fn is_over_memory_limit(&self) -> bool {
        self.heap.over_limit
    }
    pub fn set_gc_threshold(&mut self, bytes: usize) {
        self.heap.set_min_threshold(bytes);
    }
    pub fn memory_used(&self) -> usize {
        self.heap.bytes
    }

    /// Native stack that may still be used, before `check_stack` fails.
    pub fn stack_left(&self) -> usize {
        stack_address().saturating_sub(self.stack_limit)
    }

    /// Fails with a RangeError when little native stack is left. Called by
    /// everything that recurses natively.
    #[inline(always)]
    pub fn check_stack(&mut self) -> Result<()> {
        if stack_address() < self.stack_limit {
            self.stack_overflow()
        } else {
            Ok(())
        }
    }
    #[cold]
    pub(crate) fn stack_overflow(&mut self) -> Result<()> {
        // The error itself needs some stack to be made.
        let limit = std::mem::take(&mut self.stack_limit);
        let result = self.throw_range("Maximum call stack size exceeded");
        self.stack_limit = limit;
        result
    }

    /// What `set_extension` stored for this type. The collector traces it.
    pub fn extension<T: object::NativeData>(&self) -> Option<object::Internal<T>> {
        let value = self.extensions.get(&std::any::TypeId::of::<T>())?;
        object::Internal::from_value(*value)
    }
    pub fn set_extension<T: object::NativeData>(&mut self, data: T) -> object::Internal<T> {
        let cell = self.new_internal(data);
        self.extensions
            .insert(std::any::TypeId::of::<T>(), cell.to_value());
        cell
    }

    // --- Exceptions -------------------------------------------------------------

    /// Throws any value.
    #[cold]
    pub fn throw<T>(&mut self, value: Value) -> Result<T> {
        self.exception = Some(value);
        Err(Throw(()))
    }
    /// Takes the exception that a `Throw` announced.
    pub fn take_exception(&mut self) -> Value {
        debug_assert!(self.exception.is_some(), "a `Throw` without an exception");
        self.exception.take().unwrap_or(Value::UNDEFINED)
    }
    pub fn has_exception(&self) -> bool {
        self.exception.is_some()
    }
    /// Stops all code. `finally` blocks and handlers do not run.
    pub fn terminate<T>(&mut self) -> Result<T> {
        self.uncatchable = true;
        self.throw(Value::UNDEFINED)
    }
    /// Whether the exception that was thrown last cannot be caught.
    pub fn is_uncatchable(&self) -> bool {
        self.uncatchable
    }
    /// As `take_exception`, for an embedder that ends the matter there: also
    /// takes an exception that code cannot catch.
    pub fn catch_any(&mut self) -> Option<Value> {
        self.uncatchable = false;
        self.exception.take()
    }
    /// Turns an exception into `Ok(Err(value))`, unless it cannot be caught.
    pub fn catch<T>(&mut self, result: Result<T>) -> Result<std::result::Result<T, Value>> {
        match result {
            Ok(value) => Ok(Ok(value)),
            Err(throw) if self.uncatchable => Err(throw),
            Err(_) => Ok(Err(self.take_exception())),
        }
    }

    // --- Allocation -------------------------------------------------------------

    /// Allocates a cell. May collect first, so every value the caller still
    /// needs must be on the stack or reachable. The cell's contents past the
    /// header are garbage; write them before the next allocation.
    #[inline(always)]
    pub(crate) fn alloc_cell(&mut self, size: usize, header: Cell) -> NonNull<Cell> {
        // `OPON_GC_STRESS` counts in the slow path only.
        #[cfg(debug_assertions)]
        if self.heap.stress != 0 {
            return self.alloc_cell_slow(size, header);
        }
        match self.heap.try_alloc(size, header) {
            Some(cell) => cell,
            None => self.alloc_cell_slow(size, header),
        }
    }
    #[cold]
    #[inline(never)]
    fn alloc_cell_slow(&mut self, size: usize, header: Cell) -> NonNull<Cell> {
        self.maybe_collect_for(size);
        self.heap.alloc_no_gc(size, header)
    }

    /// Collects if it is time to, or would be after an allocation of `size`:
    /// what is dead makes room for large things before they are there.
    #[inline]
    pub(crate) fn maybe_collect_for(&mut self, size: usize) {
        if self.gc_off == 0 && self.entered != 0 && self.heap.wants_collection(size) {
            self.collect();
        }
    }

    /// Tells the collector about memory a cell owns outside the heap. Report
    /// the same amount from `NativeData::trace` through `Marker::external`.
    pub fn note_external(&mut self, bytes: usize) {
        self.heap.add_bytes(bytes);
    }

    /// Takes back what `note_external` told, when the memory is freed or
    /// changes hands before the cell dies.
    pub fn forget_external(&mut self, bytes: usize) {
        self.heap.sub_bytes(bytes);
    }

    /// Fails if the memory limit has been passed. Builtins that allocate a lot
    /// in one go call this; the interpreter does at calls and loops.
    pub fn check_memory(&mut self) -> Result<()> {
        if self.heap.over_limit {
            self.collect();
            if self.heap.over_limit {
                let limit = std::mem::replace(&mut self.heap.limit, usize::MAX);
                self.heap.over_limit = false;
                let result = self.throw_error(crate::error::ErrorKind::Internal, "out of memory");
                self.heap.limit = limit;
                return result;
            }
        }
        Ok(())
    }

    /// Collects garbage now.
    #[inline(never)]
    pub fn collect(&mut self) {
        if self.gc_off != 0 || self.entered == 0 {
            return;
        }
        with_spilled_registers(&mut |low| self.collect_from(low));
    }

    /// Collects garbage without guessing from the stack.
    ///
    /// # Safety
    /// This is the outermost `enter`, and neither the caller nor anything
    /// further out will use a value it has not got a handle for.
    pub unsafe fn collect_precisely(&mut self) {
        if self.gc_off == 0 && self.entered == 1 && !self.is_running() {
            self.collect_from(self.stack_base);
        }
    }

    fn collect_from(&mut self, stack_low: usize) {
        let mut marker = self.heap.start();
        self.handles.count_inner();
        // SAFETY: from below this frame to where the runtime was entered.
        unsafe { marker.scan_stack(stack_low, self.stack_base) };
        // Registers may hold leftovers from finished frames, so they are only
        // guesses too.
        let registers = self.registers.base() as usize;
        let used = self.top as usize - registers;
        // SAFETY: inside the register region.
        unsafe { marker.scan_stack(registers, registers + used) };
        self.regexp.memo.clear();
        self.trace_roots(&mut marker);
        marker.drain(|cell, marker| trace(self, cell, marker));
        self.trace_ephemerons(&mut marker);
        JsString::settle_slices(&mut marker);
        marker.drain(|_, _| unreachable!("only texts were left"));
        self.clear_weak(&marker);
        let marking = marker.time();
        self.heap.finish(marker);
        self.heap.set_threshold(marking);
    }

    fn trace_roots(&self, marker: &mut Marker) {
        self.names.trace(marker);
        self.symbols.trace(marker);
        self.realms.iter().for_each(|r| marker.mark(r.as_cell()));
        self.regexp.trace(marker);
        self.temporal.trace(marker);
        if let Some(value) = self.exception {
            marker.value(value);
        }
        if let Some((value, frame)) = &self.throw_site {
            marker.value(*value);
            marker.mark(frame.code.as_cell());
        }
        marker.value(self.continuation);
        if let Some(hosted) = self.hosted {
            marker.mark(hosted.as_cell());
        }
        // SAFETY: frames up to the running one are initialised.
        unsafe {
            let mut frame = self.frames.base();
            while frame <= self.frame {
                (*frame).trace(marker);
                frame = frame.add(1);
            }
        }
        self.jobs.iter().for_each(|job| job.trace(marker));
        marker.values(&self.kept_alive);
        self.extensions.values().for_each(|&v| marker.value(v));
        self.events.trace(marker);
        self.names_of_shapes.trace(marker);
        self.handles.trace_roots(marker);
        for (&key, &symbol) in &self.symbol_registry {
            marker.value(key.into());
            marker.value(symbol.into());
        }
    }

    /// Marks values of weak maps whose keys turn out to be alive. Each entry
    /// is looked at once, so long chains of maps do not take quadratic time.
    fn trace_ephemerons(&mut self, marker: &mut Marker) {
        let mut waiting = Default::default();
        let mut next = 0;
        // Marking can reach further weak maps, which join the list.
        while next < marker.weak.len() {
            let cell = marker.weak[next];
            next += 1;
            // SAFETY: marked, so alive.
            if unsafe { cell.as_ref() }.kind != Kind::WeakMap {
                continue;
            }
            // SAFETY: the kind proves it is an object.
            let map = unsafe { Object::from_cell(cell.as_ptr() as u64) };
            crate::builtins::weak::trace_ephemerons(map, marker, &mut waiting);
            let waiting = std::cell::RefCell::new(&mut waiting);
            marker.drain(|cell, marker| {
                trace(self, cell, marker);
                if let Some(values) = waiting.borrow_mut().remove(&(cell.as_ptr() as u64)) {
                    // Not as a list: it is gone when the marker gets there.
                    values.iter().for_each(|&v| marker.value(v));
                }
            });
        }
    }

    /// Drops references to the dead, after marking and before sweeping.
    fn clear_weak(&mut self, marker: &Marker) {
        let weak = marker.weak.clone();
        for cell in weak {
            // SAFETY: marked, so alive.
            match unsafe { cell.as_ref() }.kind {
                Kind::Shape => {
                    // SAFETY: the kind proves the layout.
                    let shape = unsafe { Shape::from_cell(cell) };
                    shape.drop_dead_transitions(|s| marker.is_marked(s.as_cell()));
                }
                Kind::ArrayBuffer => {
                    // SAFETY: the kind proves it is an object.
                    let buffer = unsafe { Object::from_cell(cell.as_ptr() as u64) };
                    crate::typed_array::clear_dead(buffer, marker);
                }
                // SAFETY: the kind proves it is an object.
                kind if kind.is_object() => unsafe {
                    let object = Object::from_cell(cell.as_ptr() as u64);
                    crate::builtins::weak::clear_dead(self, object, marker);
                },
                _ => {}
            }
        }
        self.weak_realms.retain(|r| marker.is_marked(r.as_cell()));
        self.handles.clear_dead(marker);
        if !self.all_realms().any(|r| *r == self.realm) {
            // Nothing runs in it any more.
            let other = self.all_realms().next().copied();
            self.realm = other.unwrap_or(crate::realm::dangling());
        }
        self.shapes.sweep(|cell| marker.is_marked(cell));
        let shapes = &self.shapes;
        self.shared.sweep(|entry| {
            use crate::shared::{WRITE, how};
            let is_marked = |c: Option<NonNull<Cell>>| c.is_none_or(|c| marker.is_marked(c));
            let holder = match entry.how {
                how::ADD => !shapes.is_dead(entry.holder as u32),
                how::ABSENT => true,
                _ => is_marked(NonNull::new(entry.holder as *mut Cell)),
            };
            holder
                && !shapes.is_dead(entry.shape)
                && is_marked(PropertyKey(entry.key & !WRITE).cell())
        });
        self.names_of_shapes.sweep(&self.shapes, marker);
        self.keyed.sweep(|shape, key| {
            !shapes.is_dead(shape) && Value(key).as_cell().is_some_and(|c| marker.is_marked(c))
        });
        let is_marked = |o: u64| Value(o).as_cell().is_some_and(|c| marker.is_marked(c));
        self.prototypes.sweep(|_, proto| is_marked(proto));
        self.asked.sweep(|shape| shapes.is_dead(shape), is_marked);
        self.forwarded
            .sweep(|code| marker.is_marked(code.as_cell()));
        self.last_instance_of = Default::default();
        self.default_arrays = Default::default();
        self.interned.sweep(|s| marker.is_marked(s.as_cell()));
        crate::code::clear_dead_caches(self, marker);
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Rust data in cells may hold things that call back; there is nothing
        // to call back into, so just free. The heap drops its cells.
        self.jobs.clear();
        self.hooks = Hooks::default();
    }
}

/// Whether a cell of this kind may own something outside the heap.
#[inline(always)]
pub(crate) const fn needs_drop(kind: Kind) -> bool {
    match kind {
        Kind::Shape | Kind::SparseElements | Kind::Internal => true,
        Kind::Object | Kind::Array | Kind::Function | Kind::NativeFunction => false,
        // Many are made, and `RegExpData` has nothing to drop.
        Kind::RegExp => false,
        _ => crate::realm::has_native_data(kind),
    }
}

/// What the collector does for each kind of cell.
pub(crate) struct Ops;
impl CellOps for Ops {
    fn needs_drop(kind: Kind) -> bool {
        needs_drop(kind)
    }
    unsafe fn drop_cell(cell: NonNull<Cell>) {
        // SAFETY: by the contract; each kind proves its layout.
        unsafe {
            match cell.as_ref().kind {
                Kind::Shape => Shape::from_cell(cell).drop_in_place(),
                Kind::SparseElements => {
                    (&raw mut (*(cell.as_ptr() as *mut object::SparseCell)).map).drop_in_place()
                }
                Kind::BigInt => {}
                _ => object::drop_native(cell),
            }
        }
    }
}

/// Visits everything a live cell refers to.
fn trace(rt: &Runtime, cell: NonNull<Cell>, marker: &mut Marker) {
    {
        // SAFETY: the marker only hands out live cells; each kind proves its
        // layout.
        unsafe {
            let addr = cell.as_ptr() as u64;
            match cell.as_ref().kind {
                Kind::Free => unreachable!("a free cell was marked"),
                Kind::String => {
                    JsString::from_cell(addr).trace(marker);
                }
                Kind::Symbol => marker.value(Symbol::from_cell(addr).description()),
                Kind::BigInt => {}
                Kind::Shape => Shape::from_cell(cell).trace(marker),
                Kind::Slots | Kind::Elements | Kind::SparseElements | Kind::Accessor => {
                    object::trace_storage(cell, marker);
                }
                Kind::Scope => Scope::from_cell(cell).trace(marker),
                Kind::Internal => object::trace_native(cell, marker),
                kind => {
                    let object = Object::from_cell(addr);
                    object.trace(rt, marker);
                    match kind {
                        Kind::Function | Kind::NativeFunction | Kind::BoundFunction => {
                            crate::function::trace(object, marker);
                        }
                        Kind::Object | Kind::Array => {}
                        _ if crate::realm::has_native_data(kind) => {
                            object::trace_native(cell, marker);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}
