//! What an embedder holds on to: counted handles to values and realms, and
//! objects with Rust data that may itself hold handles.
//!
//! The collector sees neither Rust's heap nor suspended futures, so a value
//! that leaves the engine lives in a [`Slot`] and the embedder has a counted
//! pointer to that. A slot is a root as long as somebody outside the heap
//! refers to it. References from Rust data that belongs to an object are not
//! "outside": before marking, the collector lets all such data report the
//! handles it holds ([`Tracer`]), and a slot is a root only if it has more
//! references than were reported. So cycles through Rust data are garbage like
//! any other.
//!
//! The reports come from code that need not be right. A wrong one can make a
//! value die that somebody still has a handle to. Such a slot then gets a
//! stand-in of the same basic type (string, symbol, bigint or object), so
//! nobody ever sees freed memory; code above this layer must therefore look at
//! an object's kind each time it uses a handle.

use crate::cell::{Kind, flag};
use crate::function::NativeFn;
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::props::Descriptor;
use crate::realm::Realm;
use crate::runtime::{Result, Runtime};
use crate::string::JsString;
use crate::symbol::{PropertyKey, Symbol};
use crate::value::Value;
use crate::{Args, List};
use std::any::{Any, TypeId};
use std::cell::{Cell, UnsafeCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::{Arc, atomic::AtomicUsize};

/// A counted reference to a value. Never moves.
#[repr(C)]
pub struct Slot {
    /// While `refs` is zero: the address of the next free slot.
    value: Cell<Value>,
    refs: Cell<u32>,
    /// References that Rust data in the heap reported.
    inner: Cell<u32>,
}

impl Slot {
    #[inline(always)]
    pub fn value(&self) -> Value {
        self.value.get()
    }
    #[inline(always)]
    pub fn retain(&self) {
        let refs = self.refs.get() + 1;
        self.refs.set(refs);
        // As `Rc` does: only leaking references in a loop gets here.
        if refs > u32::MAX / 2 {
            std::process::abort();
        }
    }
    fn is_root(&self) -> bool {
        self.refs.get() > self.inner.get()
    }
}

const CHUNK: usize = 256;

/// All handles of a runtime. Outlives the runtime while handles do.
pub struct Handles {
    /// The running runtime. Null once it is gone, and while the collector
    /// runs code of the embedder, which must not use it then.
    rt: Cell<*mut Runtime>,
    free: Cell<*const Slot>,
    chunks: UnsafeCell<Vec<Box<[Slot; CHUNK]>>>,
    realms: UnsafeCell<Vec<NonNull<RealmHandle>>>,
    hosts: UnsafeCell<Vec<NonNull<HostHeader>>>,
    /// Rust data of dead objects, to be dropped when it is safe to run code.
    doomed: UnsafeCell<Vec<NonNull<HostHeader>>>,
    /// `doomed` or `panic` has something.
    needs_care: Cell<bool>,
    /// Stand-ins for the dead: an object, a string, a symbol and a bigint.
    stand_ins: Cell<[Value; 4]>,
    /// A panic of code the collector called.
    panic: Cell<Option<Box<dyn Any + Send>>>,
    /// Whatever the embedder keeps with the runtime.
    pub data: Cell<*const ()>,
    /// For an embedder that shares the runtime between threads: a number for
    /// the one that may use it now.
    pub owner: Arc<AtomicUsize>,
}

impl Handles {
    pub(crate) fn new() -> Rc<Handles> {
        Rc::new(Handles {
            rt: Cell::new(std::ptr::null_mut()),
            free: Cell::new(std::ptr::null()),
            chunks: UnsafeCell::new(Vec::new()),
            realms: UnsafeCell::new(Vec::new()),
            hosts: UnsafeCell::new(Vec::new()),
            doomed: UnsafeCell::new(Vec::new()),
            needs_care: Cell::new(false),
            stand_ins: Cell::new([Value::UNDEFINED; 4]),
            panic: Cell::new(None),
            data: Cell::new(std::ptr::null()),
            owner: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// The runtime, or null when it may not be used now.
    #[inline(always)]
    pub fn runtime(&self) -> *mut Runtime {
        self.rt.get()
    }
    /// Sets what `runtime` returns, and returns what it was.
    #[inline(always)]
    pub fn set_runtime(&self, rt: *mut Runtime) -> *mut Runtime {
        self.rt.replace(rt)
    }

    /// A slot with one reference. The value is a cell.
    #[inline(always)]
    pub fn alloc(&self, value: Value) -> NonNull<Slot> {
        debug_assert!(value.is_cell());
        let slot = self.free.get();
        if slot.is_null() {
            return self.alloc_slow(value);
        }
        // SAFETY: free slots are in our chunks.
        unsafe {
            self.free.set((*slot).value.get().0 as *const Slot);
            (*slot).value.set(value);
            (*slot).refs.set(1);
            NonNull::new_unchecked(slot as *mut Slot)
        }
    }
    #[cold]
    #[inline(never)]
    fn alloc_slow(&self, value: Value) -> NonNull<Slot> {
        let empty = |_| Slot {
            value: Cell::new(Value(0)),
            refs: Cell::new(0),
            inner: Cell::new(0),
        };
        let chunk: Box<[Slot; CHUNK]> = Box::new(std::array::from_fn(empty));
        // SAFETY: nobody else borrows the list during this call.
        let chunks = unsafe { &mut *self.chunks.get() };
        chunks.push(chunk);
        for slot in chunks.last().expect("just pushed").iter().rev() {
            slot.value.set(Value(self.free.get() as u64));
            self.free.set(slot);
        }
        self.alloc(value)
    }

    /// Gives up one reference.
    ///
    /// # Safety
    /// The slot is one of ours and the caller owned a reference to it.
    #[inline(always)]
    pub unsafe fn release(&self, slot: NonNull<Slot>) {
        // SAFETY: by the contract.
        let s = unsafe { slot.as_ref() };
        let refs = s.refs.get() - 1;
        s.refs.set(refs);
        if refs == 0 {
            s.value.set(Value(self.free.get() as u64));
            self.free.set(slot.as_ptr());
        }
    }

    /// How many slots are in use, for tests and statistics.
    pub fn count(&self) -> usize {
        // SAFETY: only read, and nothing here adds a chunk.
        unsafe { &*self.chunks.get() }
            .iter()
            .flat_map(|c| c.iter())
            .filter(|s| s.refs.get() > 0)
            .count()
    }

    // --- Collection --------------------------------------------------------------

    pub(crate) fn set_stand_ins(&self, values: [Value; 4]) {
        self.stand_ins.set(values);
    }

    /// Calls the embedder's code with the runtime out of its reach.
    fn guarded(&self, f: impl FnOnce()) {
        let rt = self.set_runtime(std::ptr::null_mut());
        if let Err(panic) = catch_unwind(AssertUnwindSafe(f)) {
            self.set_panic(panic);
        }
        self.set_runtime(rt);
    }

    /// Before marking: finds out which handles belong to objects.
    pub(crate) fn count_inner(&self) {
        let mut i = 0;
        // Code that is called may drop handles, but makes or frees no hosts.
        // SAFETY: the list is only borrowed for the length of a statement.
        while let Some(host) = unsafe { &*self.hosts.get() }.get(i).copied() {
            i += 1;
            // SAFETY: listed hosts are alive.
            let vtable = unsafe { host.as_ref() }.vtable;
            if let Some(trace) = vtable.trace {
                // SAFETY: the function belongs to the host.
                self.guarded(|| unsafe { trace(host, &mut Tracer(Mode::Count)) });
            }
        }
    }

    pub(crate) fn trace_roots(&self, marker: &mut Marker) {
        marker.values(&self.stand_ins.get());
        // SAFETY: nothing is called that could change the lists.
        unsafe {
            for slot in (&*self.chunks.get()).iter().flat_map(|c| c.iter()) {
                if slot.is_root() {
                    marker.value(slot.value.get());
                }
                slot.inner.set(0);
            }
            for realm in &*self.realms.get() {
                let slot = &realm.as_ref().slot;
                if slot.is_root() {
                    marker.value(slot.value.get());
                }
                slot.inner.set(0);
            }
        }
    }

    /// After marking: takes the dead out of slots that are still referred to.
    pub(crate) fn clear_dead(&self, marker: &Marker) {
        let [object, string, symbol, bigint] = self.stand_ins.get();
        // SAFETY: as `trace_roots`.
        unsafe {
            for slot in (&*self.chunks.get()).iter().flat_map(|c| c.iter()) {
                if slot.refs.get() > 0
                    && let Some(cell) = slot.value.get().as_cell()
                    && !marker.is_marked(cell)
                {
                    slot.value.set(match cell.as_ref().kind {
                        Kind::String => string,
                        Kind::Symbol => symbol,
                        Kind::BigInt => bigint,
                        _ => object,
                    });
                }
            }
            for realm in &*self.realms.get() {
                let slot = &realm.as_ref().slot;
                if let Some(cell) = slot.value.get().as_cell()
                    && !marker.is_marked(cell)
                {
                    slot.value.set(Value::EMPTY);
                }
            }
        }
    }

    // --- Rust data -------------------------------------------------------------

    fn register(&self, host: NonNull<HostHeader>) {
        // SAFETY: the host is new; the list is not borrowed.
        unsafe {
            let hosts = &mut *self.hosts.get();
            host.as_ref().index.set(hosts.len());
            hosts.push(host);
        }
    }
    fn unregister(&self, host: NonNull<HostHeader>) {
        // SAFETY: listed hosts are alive; the list is not borrowed.
        unsafe {
            let hosts = &mut *self.hosts.get();
            let i = host.as_ref().index.get();
            hosts.swap_remove(i);
            if let Some(moved) = hosts.get(i) {
                moved.as_ref().index.set(i);
            }
        }
    }

    /// Whether there may be work for `Runtime::drop_dead_hosts` or a panic to
    /// take.
    #[inline(always)]
    pub fn needs_care(&self) -> bool {
        self.needs_care.get()
    }

    /// A panic of `trace` code, for somebody to go on with.
    pub fn take_panic(&self) -> Option<Box<dyn Any + Send>> {
        self.panic.take()
    }
    /// Keeps the first one until it is taken. Others are leaked: dropping what
    /// they carry could panic again, here where nothing may unwind.
    pub fn set_panic(&self, panic: Box<dyn Any + Send>) {
        let first = match self.panic.take() {
            Some(first) => {
                std::mem::forget(panic);
                first
            }
            None => panic,
        };
        self.panic.set(Some(first));
        self.needs_care.set(true);
    }
}

impl Drop for Handles {
    fn drop(&mut self) {
        // Data that was in use when the runtime went away. Nobody can have a
        // borrow of it any more: borrows hold a handle.
        for host in std::mem::take(self.doomed.get_mut()) {
            // SAFETY: nothing else refers to it.
            unsafe { (host.as_ref().vtable.drop)(host) };
        }
    }
}

// ---------------------------------------------------------------------------
// Realms

/// A counted reference to a realm. The realm lives while it has references
/// from outside the heap, or is reachable.
#[repr(C)]
pub struct RealmHandle {
    /// The realm's cell; empty once it is dead.
    slot: Slot,
    handles: Rc<Handles>,
}

impl RealmHandle {
    #[inline(always)]
    pub fn handles(&self) -> &Handles {
        &self.handles
    }
    pub fn handles_rc(&self) -> &Rc<Handles> {
        &self.handles
    }
    #[inline(always)]
    pub fn realm(&self) -> Option<Realm> {
        let value = self.slot.value.get();
        // SAFETY: only `Runtime::realm_handle` stores here, and only realms.
        value
            .is_cell()
            .then(|| unsafe { std::mem::transmute::<*const (), Realm>(value.0 as *const ()) })
    }
    #[inline(always)]
    pub fn retain(&self) {
        self.slot.retain();
    }
    /// # Safety
    /// The caller owned a reference.
    #[inline(always)]
    pub unsafe fn release(this: NonNull<RealmHandle>) {
        // SAFETY: by the contract.
        let slot = unsafe { &this.as_ref().slot };
        let refs = slot.refs.get() - 1;
        slot.refs.set(refs);
        if refs == 0 {
            // SAFETY: that was the last one.
            unsafe { RealmHandle::free(this) };
        }
    }
    #[cold]
    #[inline(never)]
    unsafe fn free(this: NonNull<RealmHandle>) {
        // SAFETY: by the contract of `release`. A realm that is in the slot is
        // alive if the runtime is, since dead ones are taken out.
        unsafe {
            let me = Box::from_raw(this.as_ptr());
            (&mut *me.handles.realms.get()).retain(|r| *r != this);
            if let Some(realm) = me.realm() {
                realm.embed.set(std::ptr::null());
            }
        }
    }
}

impl Runtime {
    /// The handle of a realm, with a new reference that the caller owns.
    #[inline(always)]
    pub fn realm_handle(&self, realm: Realm) -> NonNull<RealmHandle> {
        match NonNull::new(realm.embed.get() as *mut RealmHandle) {
            Some(handle) => {
                // SAFETY: cleared when the handle is freed.
                unsafe { handle.as_ref() }.retain();
                handle
            }
            None => self.new_realm_handle(realm),
        }
    }
    #[cold]
    fn new_realm_handle(&self, realm: Realm) -> NonNull<RealmHandle> {
        let slot = Slot {
            value: Cell::new(realm.to_value()),
            refs: Cell::new(1),
            inner: Cell::new(0),
        };
        let handle = Box::new(RealmHandle {
            slot,
            handles: self.handles.clone(),
        });
        // SAFETY: a box is not null; the list is not borrowed.
        unsafe {
            let handle = NonNull::new_unchecked(Box::into_raw(handle));
            (&mut *self.handles.realms.get()).push(handle);
            realm.embed.set(handle.as_ptr() as *const ());
            handle
        }
    }

    /// Makes a realm that lives only as long as it has handles or something
    /// refers to it. The caller owns a reference to the handle.
    pub fn new_handled_realm(&mut self) -> NonNull<RealmHandle> {
        self.enter(|rt| {
            let realm = rt.new_realm();
            let handle = rt.realm_handle(realm);
            rt.release_realm(realm);
            handle
        })
    }

    /// The runtime went away as far as handles are concerned. No realm or
    /// value may be looked at through one from now on.
    pub fn abandon_handles(&mut self) {
        self.enter(|rt| {
            // Rust data goes first, while its `drop` can still use values.
            // SAFETY: the list is only borrowed for a statement.
            while let Some(host) = unsafe { &*rt.handles.hosts.get() }.last().copied() {
                // SAFETY: listed hosts are alive, and so is their cell.
                unsafe { (*host.as_ref().owner.get()).detach() };
                rt.drop_dead_hosts();
            }
        });
        let handles = self.handles.clone();
        handles.set_runtime(std::ptr::null_mut());
        // SAFETY: as `trace_roots`.
        unsafe {
            for slot in (&*handles.chunks.get()).iter().flat_map(|c| c.iter()) {
                if slot.refs.get() > 0 {
                    slot.value.set(Value::UNDEFINED);
                }
            }
            for realm in &*handles.realms.get() {
                realm.as_ref().slot.value.set(Value::EMPTY);
            }
        }
    }

    /// Drops the Rust data of dead objects. Its `drop` may run any code, so
    /// this is called only where any code may run.
    #[cold]
    #[inline(never)]
    pub fn drop_dead_hosts(&mut self) {
        let handles = self.handles.clone();
        // Not again from inside: that could nest without end.
        handles.needs_care.set(false);
        // SAFETY: the list is only borrowed for a statement.
        let list = unsafe { std::mem::take(&mut *handles.doomed.get()) };
        let exception = self.has_exception().then(|| self.take_exception());
        let uncatchable = std::mem::take(&mut self.uncatchable);
        let previous = handles.set_runtime(self);
        for host in list {
            // SAFETY: doomed hosts have lost their cell.
            unsafe {
                if host.as_ref().pins.get() > 0 || (host.as_ref().vtable.in_use)(host) {
                    // Only possible after a wrong report. Try again later.
                    (&mut *handles.doomed.get()).push(host);
                } else if let Err(panic) =
                    catch_unwind(AssertUnwindSafe(|| (host.as_ref().vtable.drop)(host)))
                {
                    handles.set_panic(panic);
                }
            }
        }
        handles.set_runtime(previous);
        let panic = handles.panic.take();
        // SAFETY: as above.
        let is_left = unsafe { !(&*handles.doomed.get()).is_empty() };
        handles.needs_care.set(is_left || panic.is_some());
        handles.panic.set(panic);
        self.uncatchable = uncatchable;
        if let Some(exception) = exception {
            let _ = self.throw::<()>(exception);
        }
    }
}

// ---------------------------------------------------------------------------
// Tracing Rust data

enum Mode<'a> {
    Count,
    Mark(&'a mut Marker),
}

/// Told about the handles that the Rust data of an object holds.
pub struct Tracer<'a>(Mode<'a>);

impl Tracer<'_> {
    #[inline]
    pub fn slot(&mut self, slot: &Slot) {
        match &mut self.0 {
            Mode::Count => slot.inner.set(slot.inner.get().saturating_add(1)),
            Mode::Mark(marker) => marker.value(slot.value.get()),
        }
    }
    #[inline]
    pub fn realm(&mut self, realm: &RealmHandle) {
        self.slot(&realm.slot);
    }
}

// ---------------------------------------------------------------------------
// Rust data in objects

/// How the collector and the object model deal with a type of Rust data.
pub struct HostVTable {
    pub type_id: fn() -> TypeId,
    /// Reports handles. `None` when there are none, or when they are to count
    /// as roots.
    pub trace: Option<unsafe fn(NonNull<HostHeader>, &mut Tracer)>,
    /// Drops the data and frees its memory.
    pub drop: unsafe fn(NonNull<HostHeader>),
    /// Whether something borrows the data, besides what `pins` counts.
    pub in_use: unsafe fn(NonNull<HostHeader>) -> bool,
    pub exotic: Option<&'static ExoticOps>,
    /// Bytes outside the heap.
    pub size: usize,
}

/// The start of boxed Rust data.
#[repr(C)]
pub struct HostHeader {
    pub vtable: &'static HostVTable,
    /// Place in the list of all hosts.
    index: Cell<usize>,
    /// The cell that owns the data, while it does.
    owner: Cell<*const HostRef>,
    /// Borrows that keep the data although its object may be dead.
    pub pins: Cell<u32>,
}

impl HostHeader {
    pub fn new(vtable: &'static HostVTable) -> HostHeader {
        HostHeader {
            vtable,
            index: Cell::new(0),
            owner: Cell::new(std::ptr::null()),
            pins: Cell::new(0),
        }
    }
}

/// Owns boxed data from inside a cell.
pub struct HostRef {
    /// Null once the data was taken away, when the runtime ends.
    data: Cell<*mut HostHeader>,
    handles: Rc<Handles>,
}
impl HostRef {
    /// Leaves the data to be dropped later.
    fn detach(&self) {
        if let Some(host) = NonNull::new(self.data.replace(std::ptr::null_mut())) {
            self.handles.unregister(host);
            // SAFETY: the data is alive; the list is not borrowed.
            unsafe {
                host.as_ref().owner.set(std::ptr::null());
                (&mut *self.handles.doomed.get()).push(host);
            }
            self.handles.needs_care.set(true);
        }
    }
    fn trace(&self, marker: &mut Marker) {
        if let Some(host) = NonNull::new(self.data.get()) {
            // SAFETY: the cell owns the data.
            let vtable = unsafe { host.as_ref() }.vtable;
            marker.external += vtable.size;
            if let Some(trace) = vtable.trace {
                // SAFETY: the function belongs to the host.
                self.handles
                    .guarded(|| unsafe { trace(host, &mut Tracer(Mode::Mark(marker))) });
            }
        }
    }
}
impl Drop for HostRef {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Data of an instance of an embedder's class.
pub struct HostObject(HostRef);
impl NativeData for HostObject {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        self.0.trace(marker);
    }
}
/// Data of an embedder's function, or of a callable class instance.
pub struct HostFunction(HostRef);
impl NativeData for HostFunction {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.0.trace(marker);
    }
}

/// The Rust data of an object, if it has any and still has it.
#[inline]
pub fn host_of(o: Object) -> Option<NonNull<HostHeader>> {
    let data = match o.kind() {
        Kind::Native => o.data::<HostObject>()?.0.data.get(),
        Kind::NativeFunction => {
            Internal::<HostFunction>::from_value(crate::function::native(o).data[0])?
                .0
                .data
                .get()
        }
        _ => return None,
    };
    NonNull::new(data)
}

/// As `host_of`, for the function being called, which has such data.
#[inline(always)]
pub fn host_of_callee(args: &Args) -> Option<NonNull<HostHeader>> {
    let data = args.data(0);
    debug_assert!(Internal::<HostFunction>::from_value(data).is_some());
    // SAFETY: by the contract. (A cast, as the address alone is no pointer.)
    let cell =
        unsafe { std::mem::transmute::<*const (), Internal<HostFunction>>(data.0 as *const ()) };
    NonNull::new(cell.0.data.get())
}

impl Runtime {
    fn new_host_ref(&self) -> HostRef {
        HostRef {
            data: Cell::new(std::ptr::null_mut()),
            handles: self.handles.clone(),
        }
    }

    /// Hands `host` over to a cell that exists. Not before: from then on, its
    /// handles are alive only because the cell is.
    ///
    /// # Safety
    /// `host` was made by `Box::into_raw` of a struct that starts with it, and
    /// belongs to nobody. Its `vtable` fits the struct. `owner` is in a cell.
    unsafe fn attach_host(&mut self, owner: &HostRef, host: NonNull<HostHeader>) {
        self.handles.register(host);
        owner.data.set(host.as_ptr());
        // SAFETY: by the contract; cells do not move.
        let size = unsafe {
            host.as_ref().owner.set(owner);
            host.as_ref().vtable.size
        };
        self.note_external(size);
    }

    /// An object that owns `host`.
    ///
    /// # Safety
    /// As `Box::from_raw`: `host` was made by `Box::into_raw` of a struct that
    /// starts with it, belongs to nobody, and has a fitting `vtable`.
    pub unsafe fn new_host_object(
        &mut self,
        proto: Option<Object>,
        host: NonNull<HostHeader>,
    ) -> Object {
        let data = HostObject(self.new_host_ref());
        let object = self.new_native(proto, data);
        // SAFETY: by the contract.
        if unsafe { host.as_ref() }.vtable.exotic.is_some() {
            object.set_flag(flag::EXOTIC);
            // Inline caches must not take it for an ordinary object with
            // the same prototype.
            let shape = object.shape(self);
            let shape = self.dictionary_copy(shape);
            object.set_shape(shape);
        }
        let data = object.data::<HostObject>().expect("just made");
        // SAFETY: by the contract; the data is in the new cell.
        unsafe { self.attach_host(&data.0, host) };
        object
    }

    /// A function that owns `host`, for `function` to find with
    /// `host_of_callee`. Without `proto` it is a plain function.
    ///
    /// # Safety
    /// As `new_host_object`.
    pub unsafe fn new_host_function(
        &mut self,
        proto: Option<Option<Object>>,
        name: PropertyKey,
        length: u32,
        function: NativeFn,
        host: NonNull<HostHeader>,
    ) -> Object {
        let data = HostFunction(self.new_host_ref());
        let data = self.new_internal(data);
        let f = self.new_native_function(name, length, function, 0);
        crate::function::set_native_data(f, [data.to_value(), Value::UNDEFINED]);
        if let Some(proto) = proto {
            self.set_proto_unchecked(f, proto);
        }
        // SAFETY: by the contract; the data is in the new cell.
        unsafe { self.attach_host(&data.0, host) };
        f
    }
}

// ---------------------------------------------------------------------------
// Exotic objects

/// What an embedder's class does instead of ordinary property access. Own
/// properties that the object really has are found first.
pub struct ExoticOps {
    pub get_own: fn(&mut Runtime, Object, PropertyKey) -> Result<Option<Descriptor>>,
    pub has: fn(&mut Runtime, Object, PropertyKey) -> Result<bool>,
    pub get: fn(&mut Runtime, Object, PropertyKey, Value) -> Result,
    /// (object, key, value, receiver)
    pub set: fn(&mut Runtime, Object, PropertyKey, Value, Value) -> Result<bool>,
    pub delete: fn(&mut Runtime, Object, PropertyKey) -> Result<bool>,
    /// `Object.defineProperty`. Without it, the object gets a real property.
    pub define: Option<fn(&mut Runtime, Object, PropertyKey, &Descriptor) -> Result<bool>>,
    /// Appends keys: all of them, or only those that are enumerable.
    pub keys: fn(&mut Runtime, Object, &mut List, bool) -> Result<()>,
}

/// The hooks of an object that has the `EXOTIC` flag.
#[inline]
pub(crate) fn exotic(o: Object) -> Option<&'static ExoticOps> {
    if o.kind() != Kind::Native {
        return None;
    }
    // SAFETY: hosts of living cells are alive.
    unsafe { host_of(o)?.as_ref() }.vtable.exotic
}

// ---------------------------------------------------------------------------
// Statistics

/// Counts and sizes of what is in the heap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    /// Bytes in use, with what cells own outside the heap.
    pub used: usize,
    /// The limit, `usize::MAX` for none.
    pub limit: usize,
    pub cells: usize,
    pub strings: usize,
    pub string_bytes: usize,
    pub interned: usize,
    pub symbols: usize,
    pub objects: usize,
    pub object_bytes: usize,
    pub arrays: usize,
    pub functions: usize,
    pub native_functions: usize,
    pub shapes: usize,
    pub shape_bytes: usize,
    pub property_bytes: usize,
    pub element_bytes: usize,
    pub code: usize,
    pub host_objects: usize,
    pub handles: usize,
    pub collections: u64,
}

impl Runtime {
    /// Looks at every cell. Garbage that was not collected yet counts too.
    pub fn memory_usage(&mut self) -> MemoryUsage {
        let mut m = MemoryUsage {
            used: self.heap.bytes,
            limit: self.heap.limit,
            handles: self.handles.count(),
            collections: self.heap.collections,
            // SAFETY: only read for a statement.
            host_objects: unsafe { (&*self.handles.hosts.get()).len() },
            ..MemoryUsage::default()
        };
        self.heap.for_each_cell(&mut |cell, size| {
            m.cells += 1;
            // SAFETY: a live cell; each kind proves its layout.
            let (kind, addr) = (unsafe { cell.as_ref().kind }, cell.as_ptr() as u64);
            match kind {
                Kind::String => {
                    m.strings += 1;
                    m.string_bytes += size;
                    // SAFETY: as above.
                    m.interned += unsafe { JsString::from_cell(addr) }.is_interned() as usize;
                }
                Kind::Symbol => m.symbols += 1,
                Kind::Shape => {
                    m.shapes += 1;
                    m.shape_bytes += size;
                }
                Kind::Slots | Kind::Accessor => m.property_bytes += size,
                Kind::Elements | Kind::SparseElements => m.element_bytes += size,
                Kind::Internal => {
                    m.code +=
                        Internal::<crate::code::Code>::from_value(Value(addr)).is_some() as usize;
                }
                kind if kind.is_object() => {
                    m.objects += 1;
                    m.object_bytes += size;
                    match kind {
                        Kind::Array => m.arrays += 1,
                        Kind::Function => m.functions += 1,
                        Kind::NativeFunction => m.native_functions += 1,
                        _ => {}
                    }
                }
                _ => {}
            }
        });
        m
    }

    pub(crate) fn make_stand_ins(&mut self) {
        // Realms do not exist yet: an object without prototype or properties.
        let object = self.new_object_with_proto(None);
        let symbol: Symbol = self.symbols.iterator;
        let bigint = crate::bigint::from_i64(self, 0);
        self.handles
            .set_stand_ins([object.into(), self.empty.into(), symbol.into(), bigint]);
    }
}

/// Without a realm, so that these are quick enough for Miri.
#[cfg(test)]
mod tests {
    use super::*;

    /// Data that holds slots, and counts how often it is dropped.
    #[repr(C)]
    struct Data {
        header: HostHeader,
        slots: Vec<NonNull<Slot>>,
        handles: Rc<Handles>,
        /// How often each slot is reported.
        reports: usize,
        drops: Rc<Cell<u32>>,
    }
    static VTABLE: HostVTable = HostVTable {
        type_id: TypeId::of::<Data>,
        trace: Some(|host, tracer| {
            // SAFETY: only used for `Data`, whose slots are alive.
            let data = unsafe { host.cast::<Data>().as_ref() };
            for slot in &data.slots {
                (0..data.reports).for_each(|_| tracer.slot(unsafe { slot.as_ref() }));
            }
        }),
        // SAFETY: made by `Box::leak` below.
        drop: |host| drop(unsafe { Box::from_raw(host.cast::<Data>().as_ptr()) }),
        in_use: |_| false,
        exotic: None,
        size: size_of::<Data>(),
    };
    impl Drop for Data {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            // SAFETY: the data owned these references.
            self.slots
                .iter()
                .for_each(|&slot| unsafe { self.handles.release(slot) });
        }
    }

    fn make(rt: &mut Runtime, reports: usize, drops: &Rc<Cell<u32>>) -> NonNull<Slot> {
        let data = Data {
            header: HostHeader::new(&VTABLE),
            slots: Vec::new(),
            handles: rt.handles.clone(),
            reports,
            drops: drops.clone(),
        };
        let host = NonNull::from(Box::leak(Box::new(data))).cast();
        // SAFETY: just made, with its vtable.
        let object = unsafe { rt.new_host_object(None, host) };
        rt.handles.alloc(object.into())
    }
    /// Gives `from` a reference to `to`.
    fn link(from: NonNull<Slot>, to: NonNull<Slot>) {
        // SAFETY: both slots are in use.
        unsafe {
            let host = host_of(from.as_ref().value().as_object().unwrap()).unwrap();
            to.as_ref().retain();
            (*host.cast::<Data>().as_ptr()).slots.push(to);
        }
    }
    fn collect(rt: &mut Runtime) {
        rt.enter(|rt| {
            // SAFETY: the tests keep slots, not values.
            unsafe { rt.collect_precisely() };
            rt.finish_collection();
        });
    }

    #[test]
    fn slots_keep_values_and_are_used_again() {
        let mut rt = Runtime::new();
        let before = rt.handles.count();
        let slots: Vec<_> = (0..if cfg!(miri) { 300 } else { 600 })
            .map(|i| {
                let s = rt.new_string(&format!("string number {i}"));
                rt.handles.alloc(s.into())
            })
            .collect();
        collect(&mut rt);
        for (i, slot) in slots.iter().enumerate() {
            // SAFETY: in use.
            let text = unsafe { slot.as_ref() }.value().as_string().unwrap();
            assert_eq!(text.to_rust_string(), format!("string number {i}"));
        }
        // SAFETY: each is given up once.
        slots.iter().for_each(|&s| unsafe { rt.handles.release(s) });
        assert_eq!(rt.handles.count(), before);
    }

    #[test]
    fn cycles_die_and_the_rest_lives() {
        let (mut rt, drops) = (Runtime::new(), Rc::new(Cell::new(0)));
        let [a, b, c] = [1, 1, 1].map(|n| make(&mut rt, n, &drops));
        link(a, b);
        link(b, a);
        link(b, c);
        collect(&mut rt);
        assert_eq!(drops.get(), 0);
        // SAFETY: each is given up once.
        unsafe { rt.handles.release(a) };
        collect(&mut rt);
        assert_eq!(drops.get(), 0, "`b` is still held");
        unsafe { rt.handles.release(b) };
        collect(&mut rt);
        assert_eq!(drops.get(), 2, "`c` is held");
        assert!(host_of(unsafe { c.as_ref() }.value().as_object().unwrap()).is_some());
        unsafe { rt.handles.release(c) };
        rt.abandon_handles();
        assert_eq!(drops.get(), 3);
    }

    /// Claiming a reference that somebody else holds gives them a stand-in.
    #[test]
    fn wrong_reports_leave_a_stand_in() {
        let (mut rt, drops) = (Runtime::new(), Rc::new(Cell::new(0)));
        let garbage = make(&mut rt, 2, &drops);
        let victim = make(&mut rt, 1, &drops);
        let text = rt.new_string("some text that dies early");
        let text = rt.handles.alloc(text.into());
        link(garbage, victim);
        link(garbage, text);
        // SAFETY: each is given up once.
        unsafe { rt.handles.release(garbage) };
        collect(&mut rt);
        assert_eq!(drops.get(), 2);
        // SAFETY: both are still in use by us.
        unsafe {
            let object = victim.as_ref().value().as_object().unwrap();
            assert!(host_of(object).is_none());
            assert!(text.as_ref().value().as_string().unwrap().is_empty());
            rt.handles.release(victim);
            rt.handles.release(text);
        }
    }

    /// Slots and what they belong to outlive the runtime.
    #[test]
    fn slots_outlive_the_runtime() {
        let (mut rt, drops) = (Runtime::new(), Rc::new(Cell::new(0)));
        let slot = make(&mut rt, 1, &drops);
        let handles = rt.handles.clone();
        rt.abandon_handles();
        drop(rt);
        assert_eq!(drops.get(), 1);
        // SAFETY: in use until it is given up.
        unsafe {
            assert_eq!(slot.as_ref().value(), Value::UNDEFINED);
            handles.release(slot);
        }
        assert_eq!(handles.count(), 0);
    }
}
