//! The engine's runtime with what this crate adds to it, behind a lock.

use super::{
    InterruptHandler, MemoryUsage, PromiseHook, RejectionTracker, job_error, opaque::RuntimeOpaque,
};
use crate::result::callback;
use crate::{JobError, StdResult, Value};
use core::cell::RefCell;
use core::ptr::NonNull;
use opon_vm::{self as vm, host::RealmHandle};
use std::sync::Arc;
#[cfg(feature = "parallel")]
use std::sync::atomic::{AtomicUsize, Ordering};

/// Things to drop that belong to a runtime, by somebody who may not hold its
/// lock.
pub(crate) struct Deferred {
    #[cfg(feature = "parallel")]
    state: std::sync::Mutex<DeferredState>,
    /// The thread that holds the lock, as `thread_id` has it; 0 for none.
    /// Handles look at it too.
    #[cfg(feature = "parallel")]
    owner: Arc<AtomicUsize>,
}

#[cfg(feature = "parallel")]
#[derive(Default)]
struct DeferredState {
    garbage: Vec<Garbage>,
    /// The runtime is gone. Whoever adds something also drops it.
    is_dead: bool,
    is_draining: bool,
}

/// Something of a runtime without its type and lifetime.
#[cfg(feature = "parallel")]
struct Garbage {
    data: *mut (),
    drop: unsafe fn(*mut ()),
}
// SAFETY: only touched under the runtime's lock, or by one thread at a time
// once the runtime is gone.
#[cfg(feature = "parallel")]
unsafe impl Send for Garbage {}

/// A number for the running thread: it is of no other one that runs now.
#[cfg(feature = "parallel")]
#[inline(always)]
pub(crate) fn thread_id() -> usize {
    thread_local!(static PLACE: u8 = const { 0 });
    PLACE.with(|place| place as *const u8 as usize)
}

impl Deferred {
    fn new(_handles: &vm::host::Handles) -> Arc<Deferred> {
        Arc::new(Deferred {
            #[cfg(feature = "parallel")]
            state: Default::default(),
            #[cfg(feature = "parallel")]
            owner: _handles.owner.clone(),
        })
    }

    /// Whether this thread may touch things of the runtime now.
    pub(crate) fn is_owner(&self) -> bool {
        #[cfg(feature = "parallel")]
        return self.owner.load(Ordering::Relaxed) == thread_id();
        #[cfg(not(feature = "parallel"))]
        true
    }

    /// Drops `value` now or, if another thread may be using the runtime, when
    /// it is locked next.
    pub(crate) fn dispose<T>(&self, value: T) {
        if self.is_owner() {
            drop(value);
        } else {
            #[cfg(feature = "parallel")]
            self.defer(value);
        }
    }

    #[cfg(feature = "parallel")]
    fn defer<T>(&self, value: T) {
        unsafe fn drop_box<T>(data: *mut ()) {
            // SAFETY: made below.
            drop(unsafe { Box::from_raw(data as *mut T) });
        }
        let data = Box::into_raw(Box::new(value)) as *mut ();
        let mut state = self.lock();
        state.garbage.push(Garbage {
            data,
            drop: drop_box::<T>,
        });
        if state.is_dead && !state.is_draining {
            self.drain_locked(state);
        }
    }

    #[cfg(feature = "parallel")]
    fn lock(&self) -> std::sync::MutexGuard<'_, DeferredState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drops everything, also what is added by that. The mutex is open while
    /// other people's code runs.
    #[cfg(feature = "parallel")]
    fn drain_locked<'a>(&'a self, mut state: std::sync::MutexGuard<'a, DeferredState>) {
        state.is_draining = true;
        let _owner = Ownership::take(self);
        while let Some(garbage) = state.garbage.pop() {
            drop(state);
            // SAFETY: made by `drop`, and popped only once.
            unsafe { (garbage.drop)(garbage.data) };
            state = self.lock();
        }
        state.is_draining = false;
    }

    /// Called with the runtime locked.
    #[inline]
    fn drain(&self) {
        #[cfg(feature = "parallel")]
        {
            let state = self.lock();
            if !state.garbage.is_empty() {
                self.drain_locked(state);
            }
        }
    }
}

/// Tells `Deferred` who holds the lock.
struct Ownership<'a> {
    #[cfg(feature = "parallel")]
    deferred: &'a Deferred,
    #[cfg(feature = "parallel")]
    previous: usize,
    #[cfg(not(feature = "parallel"))]
    _marker: core::marker::PhantomData<&'a ()>,
}
impl<'a> Ownership<'a> {
    #[inline]
    fn take(_deferred: &'a Deferred) -> Self {
        Ownership {
            #[cfg(feature = "parallel")]
            previous: _deferred.owner.swap(thread_id(), Ordering::Relaxed),
            #[cfg(feature = "parallel")]
            deferred: _deferred,
            #[cfg(not(feature = "parallel"))]
            _marker: core::marker::PhantomData,
        }
    }
}
#[cfg(feature = "parallel")]
impl Drop for Ownership<'_> {
    fn drop(&mut self) {
        self.deferred.owner.store(self.previous, Ordering::Relaxed);
    }
}

pub(crate) struct RawRuntime {
    /// Owned. A pointer, because contexts reach the runtime past this struct.
    rt: NonNull<vm::Runtime>,
    /// Owned.
    opaque: NonNull<RuntimeOpaque<'static>>,
    pub deferred: Arc<Deferred>,
    info: RefCell<String>,
}

// SAFETY: a runtime has no ties to a thread while it is not running, and the
// embedder's part of it has to be `Send` with this feature.
#[cfg(feature = "parallel")]
unsafe impl Send for RawRuntime {}

impl core::fmt::Debug for RawRuntime {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RawRuntime")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// Stack left for native code that does not check how much there is.
const STACK_RESERVE: usize = 128 * 1024;
/// More than this is not used where the size of the stack is unknown.
const STACK_MAX: usize = 16 << 20;
const STACK_DEFAULT: usize = 1 << 20;

/// The engine's runtime, with what makes it fast.
pub(crate) fn new_engine() -> Box<vm::Runtime> {
    #[allow(unused_mut)]
    let mut rt = vm::Runtime::new();
    #[cfg(feature = "jit")]
    opon_jit::install(&mut rt);
    rt
}

impl RawRuntime {
    pub fn new(opaque: RuntimeOpaque<'static>) -> Self {
        let mut rt = new_engine();
        rt.set_native_stack(STACK_DEFAULT);
        let deferred = Deferred::new(&rt.handles);
        opaque.set_deferred(deferred.clone());
        rt.hooks.modules = Some(crate::module_host::ModuleHost::new());
        let opaque = NonNull::from(Box::leak(Box::new(opaque)));
        rt.handles.data.set(opaque.as_ptr() as *const ());
        RawRuntime {
            rt: NonNull::from(Box::leak(rt)),
            opaque,
            deferred,
            info: RefCell::default(),
        }
    }

    /// Runs `f` with the runtime ready for use through any `Ctx`. The caller
    /// holds the lock.
    pub fn enter<R>(&self, f: impl FnOnce(&mut vm::Runtime) -> R) -> R {
        // SAFETY: the lock makes this the only reference, but for that of an
        // `enter` further out, which waits for this one.
        let rt = unsafe { &mut *self.rt.as_ptr() };
        let wanted = self.opaque().stack_size.get();
        let here = &raw const wanted as usize;
        let (bottom, _) = vm::stack::bounds();
        let left = match bottom {
            0 => STACK_MAX,
            _ => here.saturating_sub(bottom + STACK_RESERVE),
        };
        rt.set_native_stack(wanted.min(left).max(16 * 1024));
        let _owner = Ownership::take(&self.deferred);
        rt.enter(|rt| {
            struct Restore<'a>(&'a vm::host::Handles, *mut vm::Runtime);
            impl Drop for Restore<'_> {
                fn drop(&mut self) {
                    self.0.set_runtime(self.1);
                }
            }
            // SAFETY: the runtime keeps them until it goes, which it does not
            // while it is entered. The reference must not depend on `rt`,
            // which is taken from us while `f` runs.
            let handles = unsafe { &*std::rc::Rc::as_ptr(&rt.handles) };
            let previous = handles.set_runtime(rt);
            let restore = Restore(handles, previous);
            self.deferred.drain();
            // `f` is given what a `Ctx` uses, not our own reference.
            // SAFETY: set just now.
            let result = f(unsafe { &mut *restore.0.runtime() });
            self.deferred.drain();
            if restore.0.needs_care() {
                // SAFETY: as above; `f` is done.
                unsafe { &mut *restore.0.runtime() }.drop_dead_hosts();
                let panic = restore.0.take_panic();
                drop(restore);
                if let Some(panic) = panic {
                    crate::util::resume_unwind(panic);
                }
            }
            result
        })
    }

    #[inline]
    pub fn opaque(&self) -> &RuntimeOpaque<'static> {
        // SAFETY: owned; everything in it can be used through `&`.
        unsafe { self.opaque.as_ref() }
    }

    pub fn is_job_pending(&self) -> bool {
        // SAFETY: as in `enter`.
        unsafe { self.rt.as_ref() }.has_jobs()
    }

    pub fn set_info(&self, info: String) {
        *self.info.borrow_mut() = info;
    }
    pub fn info(&self) -> String {
        self.info.borrow().clone()
    }
    pub fn set_memory_limit(&self, limit: usize) {
        let limit = if limit == 0 { usize::MAX } else { limit };
        self.enter(|rt| rt.set_memory_limit(limit));
    }
    pub fn set_max_stack_size(&self, limit: usize) {
        self.opaque()
            .stack_size
            .set(if limit == 0 { usize::MAX } else { limit });
    }
    pub fn set_gc_threshold(&self, threshold: usize) {
        self.enter(|rt| rt.set_gc_threshold(threshold));
    }
    pub fn run_gc(&self) {
        self.enter(|rt| {
            // SAFETY: the lock was free, so this is the outermost call.
            unsafe { rt.collect_precisely() };
            rt.finish_collection();
        });
    }
    pub fn memory_usage(&self) -> MemoryUsage {
        self.enter(|rt| rt.memory_usage())
    }

    pub fn set_interrupt_handler(&self, handler: Option<InterruptHandler>) {
        self.enter(|rt| {
            let handles = rt.handles.clone();
            rt.hooks.interrupt = handler.map(|mut handler| {
                let hook = move || {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut handler))
                        .unwrap_or_else(|panic| {
                            handles.set_panic(panic);
                            true
                        })
                };
                Box::new(hook) as Box<dyn FnMut() -> bool>
            });
        });
    }

    pub fn set_host_promise_rejection_tracker(&self, tracker: Option<RejectionTracker>) {
        self.enter(|rt| {
            rt.hooks.promise_rejection = tracker.map(|tracker| {
                let hook = move |rt: &mut vm::Runtime,
                                 promise: vm::Object,
                                 reason: vm::Value,
                                 is_handled: bool| {
                    let done = callback(rt, |ctx| {
                        let promise = Value::from_js_value(ctx.clone(), promise.into());
                        let reason = Value::from_js_value(ctx.clone(), reason);
                        tracker(ctx.clone(), promise, reason, is_handled);
                        Ok(())
                    });
                    debug_assert!(done.is_ok() || rt.is_uncatchable());
                };
                Box::new(hook) as Box<_>
            });
        });
    }

    pub fn set_promise_hook(&self, hook: Option<PromiseHook>) {
        self.enter(|rt| {
            rt.hooks.promise = hook.map(|hook| {
                let hook = move |rt: &mut vm::Runtime,
                                 kind: vm::promise::PromiseEvent,
                                 promise: vm::Object,
                                 parent: vm::Value| {
                    let _ = callback(rt, |ctx| {
                        let promise = Value::from_js_value(ctx.clone(), promise.into());
                        let parent = Value::from_js_value(ctx.clone(), parent);
                        hook(ctx.clone(), kind.into(), promise, parent);
                        Ok(())
                    });
                };
                Box::new(hook) as Box<_>
            });
        });
    }

    #[cfg(feature = "loader")]
    pub fn set_loader<R, L>(&self, resolver: R, loader: L)
    where
        R: crate::loader::Resolver + 'static,
        L: crate::loader::Loader + 'static,
    {
        let host = crate::module_host::ModuleHost::with_loader(resolver, loader);
        self.enter(|rt| rt.hooks.modules = Some(host));
    }

    /// Makes a context. The reference to it is the caller's.
    pub fn new_context(&self, intrinsics: crate::context::Intrinsics) -> NonNull<RealmHandle> {
        self.enter(|rt| {
            let handle = rt.new_handled_realm();
            // SAFETY: the handle was just made.
            let realm = unsafe { handle.as_ref() }
                .realm()
                .expect("the realm is alive");
            rt.in_realm(realm, |rt| crate::context::set_up(rt, intrinsics));
            handle
        })
    }

    /// Runs one job of the engine.
    pub fn execute_pending_job(&self) -> StdResult<bool, JobError> {
        self.enter(job_error::execute_pending_job)
    }

    /// One turn of the event loop, or with `wait` all of it. Returns whether
    /// something is left to wait for.
    pub fn run_event_loop(&self, wait: bool) -> StdResult<bool, JobError> {
        self.enter(|rt| {
            #[cfg(feature = "std")]
            if let Some(result) = crate::std_modules::run(rt, wait) {
                return result.map_err(|_| job_error::failed_job(rt));
            }
            let result = if wait {
                rt.run_event_loop()
            } else {
                rt.run_jobs()
            };
            result.map_err(|_| job_error::failed_job(rt))?;
            Ok(rt.has_pending_host_events())
        })
    }

    pub fn set_can_block(&self, can_block: bool) {
        self.enter(|rt| rt.set_can_block(can_block));
    }

    #[cfg(feature = "intl")]
    pub fn set_default_locale(&self, locale: &str) -> bool {
        self.enter(|rt| rt.set_default_locale(locale))
    }
}

impl Drop for RawRuntime {
    fn drop(&mut self) {
        self.enter(|rt| {
            // Futures, handlers and user data may hold handles and run code
            // when they are dropped.
            self.opaque().clear();
            let hooks = core::mem::take(&mut rt.hooks);
            drop(hooks);
            rt.abandon_handles();
            // Again, for what those have stored or spawned when dropped.
            self.opaque().clear();
            // A `Ctx` can live on, in a `Persistent` for one.
            rt.handles.data.set(core::ptr::null());
        });
        #[cfg(feature = "parallel")]
        {
            let _owner = Ownership::take(&self.deferred);
            // SAFETY: owned, and nothing is left that could reach them but
            // handles, which know that the runtime is gone.
            unsafe { drop(Box::from_raw(self.rt.as_ptr())) };
            let mut state = self.deferred.lock();
            state.is_dead = true;
            self.deferred.drain_locked(state);
        }
        #[cfg(not(feature = "parallel"))]
        // SAFETY: as above.
        unsafe {
            drop(Box::from_raw(self.rt.as_ptr()))
        };
        // SAFETY: owned.
        unsafe { drop(Box::from_raw(self.opaque.as_ptr())) };
    }
}
