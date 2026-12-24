//! Runtime related types.

use super::{
    InterruptHandler, MemoryUsage, PromiseHook, RejectionTracker, opaque::RuntimeOpaque,
    raw::RawRuntime,
};
#[cfg(feature = "loader")]
use crate::loader::{Loader, Resolver};
use crate::{Mut, Ref, Result, StdString, Weak};
use alloc::vec::Vec;

/// A weak handle to the runtime.
///
/// Holding onto this struct does not prevent the runtime from being dropped.
#[derive(Clone)]
pub struct WeakRuntime {
    inner: Weak<Mut<RawRuntime>>,
}

impl WeakRuntime {
    pub fn try_ref(&self) -> Option<Runtime> {
        self.inner.upgrade().map(|inner| Runtime { inner })
    }
}

/// The JavaScript engine's runtime, entry point of the library.
#[derive(Clone)]
pub struct Runtime {
    pub(crate) inner: Ref<Mut<RawRuntime>>,
}

impl Runtime {
    /// Create a new runtime.
    ///
    /// Will generally only fail if not enough memory was available.
    ///
    /// # Features
    /// *If the `"rust-alloc"` feature is enabled the Rust's global allocator will be used in favor of libc's one.*
    pub fn new() -> Result<Self> {
        let rt = RawRuntime::new(RuntimeOpaque::new());
        #[allow(clippy::arc_with_non_send_sync)]
        Ok(Self {
            inner: Ref::new(Mut::new(rt)),
        })
    }

    /// Get weak ref to runtime
    pub fn weak(&self) -> WeakRuntime {
        WeakRuntime {
            inner: Ref::downgrade(&self.inner),
        }
    }

    /// Set a closure which is called when a promise is created, resolved, or chained.
    #[inline]
    pub fn set_promise_hook(&self, tracker: Option<PromiseHook>) {
        self.inner.lock().set_promise_hook(tracker);
    }

    /// Set a closure which is called when a Promise is rejected.
    #[inline]
    pub fn set_host_promise_rejection_tracker(&self, tracker: Option<RejectionTracker>) {
        self.inner
            .lock()
            .set_host_promise_rejection_tracker(tracker);
    }

    /// Set a closure which is regularly called by the engine when it is executing code.
    /// If the provided closure returns `true` the interpreter will raise and uncatchable
    /// exception and return control flow to the caller.
    #[inline]
    pub fn set_interrupt_handler(&self, handler: Option<InterruptHandler>) {
        self.inner.lock().set_interrupt_handler(handler);
    }

    /// Set the module loader
    #[cfg(feature = "loader")]
    pub fn set_loader<R, L>(&self, resolver: R, loader: L)
    where
        R: Resolver + 'static,
        L: Loader + 'static,
    {
        self.inner.lock().set_loader(resolver, loader);
    }

    /// Set the info of the runtime
    pub fn set_info<S: Into<Vec<u8>>>(&self, info: S) -> Result<()> {
        let info = StdString::from_utf8(info.into())?;
        self.inner.lock().set_info(info);
        Ok(())
    }

    /// Set a limit on the max amount of memory the runtime will use.
    ///
    /// Setting the limit to 0 is equivalent to unlimited memory.
    ///
    /// Note that is a Noop when a custom allocator is being used,
    /// as is the case for the "rust-alloc" or "allocator" features.
    pub fn set_memory_limit(&self, limit: usize) {
        self.inner.lock().set_memory_limit(limit);
    }

    /// Set a limit on the max size of stack the runtime will use.
    ///
    /// The default values is 256x1024 bytes. Limits above 16 MiB are clamped to 16 MiB.
    pub fn set_max_stack_size(&self, limit: usize) {
        self.inner.lock().set_max_stack_size(limit);
    }

    /// Set a memory threshold for garbage collection.
    pub fn set_gc_threshold(&self, threshold: usize) {
        self.inner.lock().set_gc_threshold(threshold);
    }

    /// The text set with [`Runtime::set_info`].
    pub fn info(&self) -> StdString {
        self.inner.lock().info()
    }

    /// Runs one job, if there is any. See [`Ctx::drain_jobs`](crate::Ctx::drain_jobs).
    pub fn execute_pending_job(&self) -> core::result::Result<bool, super::JobError> {
        self.inner.lock().execute_pending_job()
    }

    /// Manually run the garbage collection.
    ///
    /// Collections happen by themselves when enough memory was allocated. This
    /// one also drops all Rust data in dead objects right away.
    pub fn run_gc(&self) {
        self.inner.lock().run_gc();
    }

    /// Get memory usage stats
    pub fn memory_usage(&self) -> MemoryUsage {
        self.inner.lock().memory_usage()
    }

    /// Test for pending jobs
    ///
    /// Returns true when at least one job is pending.
    #[inline]
    pub fn is_job_pending(&self) -> bool {
        self.inner.lock().is_job_pending()
    }

    /// Runs jobs and what comes from outside the runtime, such as the timeouts
    /// of `Atomics.waitAsync` and, with the feature `std`, the timers and
    /// handlers of the module `os`. Goes on until nothing is left to wait for or
    /// one of them throws. The runtime is locked all the while, also when this
    /// waits.
    pub fn run_event_loop(&self) -> core::result::Result<(), super::JobError> {
        self.inner.lock().run_event_loop(true).map(|_| ())
    }

    /// Like `run_event_loop`, but runs only what is ready and never waits.
    /// Returns whether there is still something to wait for.
    pub fn poll_event_loop(&self) -> core::result::Result<bool, super::JobError> {
        self.inner.lock().run_event_loop(false)
    }

    /// Whether `Atomics.wait` may block the thread. It may unless this says
    /// otherwise.
    pub fn set_can_block(&self, can_block: bool) {
        self.inner.lock().set_can_block(can_block);
    }

    /// Sets the locale that `Intl` and methods such as `toLocaleString` use
    /// when they are given none. By default it is that of the environment.
    /// Returns whether there is data for it; if not, nothing changes.
    #[cfg(feature = "intl")]
    pub fn set_default_locale(&self, locale: &str) -> bool {
        self.inner.lock().set_default_locale(locale)
    }
}

// Since all functions which use runtime are behind a mutex
// sending the runtime to other threads should be fine.
#[cfg(feature = "parallel")]
unsafe impl Send for Runtime {}
#[cfg(feature = "parallel")]
unsafe impl Send for WeakRuntime {}

// Since a global lock needs to be locked for safe use
// using runtime in a sync way should be safe as
// simultaneous accesses is synchronized behind a lock.
#[cfg(feature = "parallel")]
unsafe impl Sync for Runtime {}
#[cfg(feature = "parallel")]
unsafe impl Sync for WeakRuntime {}

#[cfg(test)]
mod test {
    use super::*;
    #[test]
    fn base_runtime() {
        let rt = Runtime::new().unwrap();
        rt.set_info("test runtime").unwrap();
        rt.set_memory_limit(0xFFFF);
        rt.set_gc_threshold(0xFF);
        rt.run_gc();
    }

    // std threads are not available on wasm32-wasip1/wasip2.
    #[cfg_attr(target_arch = "wasm32", ignore)]
    #[test]
    fn set_max_stack_size_above_cap_is_clamped() {
        // 64 MiB of real stack, so the clamped 16 MiB limit is reached first.
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                let rt = Runtime::new().unwrap();
                rt.set_max_stack_size(32 << 20);
                let ctx = crate::Context::full(&rt).unwrap();
                ctx.with(|ctx| {
                    let name = ctx
                        .eval::<std::string::String, _>(
                            "function f() { return f() + 1; } try { f() } catch (e) { e.name }",
                        )
                        .unwrap();
                    assert_eq!(name, "RangeError");
                });
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn set_max_stack_size_large_values() {
        let rt = Runtime::new().unwrap();
        rt.set_max_stack_size(usize::MAX);
        let ctx = crate::Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
        rt.set_max_stack_size(isize::MAX as usize);
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
        rt.set_max_stack_size(0);
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
        rt.set_max_stack_size(256 * 1024);
        ctx.with(|ctx| {
            ctx.eval::<i32, _>("1 + 1").unwrap();
        });
    }

    #[test]
    fn event_loop() {
        let rt = Runtime::new().unwrap();
        assert!(!rt.poll_event_loop().unwrap());
        let ctx = crate::Context::full(&rt).unwrap();
        let source = "const a = new Int32Array(new SharedArrayBuffer(4));
            Atomics.waitAsync(a, 0, 0, 5).value.then(v => globalThis.v = v); 0";
        ctx.with(|ctx| ctx.eval::<i32, _>(source)).unwrap();
        assert!(rt.poll_event_loop().unwrap());
        rt.run_event_loop().unwrap();
        assert!(!rt.poll_event_loop().unwrap());
        let v: StdString = ctx.with(|ctx| ctx.eval("v")).unwrap();
        assert_eq!(v, "timed-out");
    }

    #[test]
    fn blocking_can_be_forbidden() {
        let rt = Runtime::new().unwrap();
        let ctx = crate::Context::full(&rt).unwrap();
        let wait = "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1)";
        let result = |rt: &Runtime, can_block| {
            rt.set_can_block(can_block);
            ctx.with(|ctx| ctx.eval::<StdString, _>(wait)).is_ok()
        };
        assert!(result(&rt, true));
        assert!(!result(&rt, false));
    }

    #[test]
    #[cfg(feature = "intl")]
    fn default_locale() {
        let rt = Runtime::new().unwrap();
        let ctx = crate::Context::full(&rt).unwrap();
        let show = || ctx.with(|ctx| ctx.eval::<StdString, _>("(1234.5).toLocaleString()"));
        assert!(rt.set_default_locale("de"));
        assert_eq!(show().unwrap(), "1.234,5");
        assert!(!rt.set_default_locale("no such locale"));
        assert_eq!(show().unwrap(), "1.234,5");
        assert!(rt.set_default_locale("en"));
        assert_eq!(show().unwrap(), "1,234.5");
    }

    #[test]
    fn context_dropped_while_lock_held() {
        let rt = Runtime::new().unwrap();
        let ctx1 = crate::Context::full(&rt).unwrap();
        let ctx2 = crate::Context::full(&rt).unwrap();

        ctx1.with(|_| {
            drop(ctx2);
        });
    }

    #[test]
    #[cfg(feature = "parallel")]
    fn context_parked_by_other_thread_is_still_freed() {
        use std::sync::{Arc, Barrier};
        use std::{thread, time::Duration};

        let rt = Runtime::new().unwrap();
        let ctx1 = crate::Context::full(&rt).unwrap();
        let ctx2 = crate::Context::full(&rt).unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let barrier_holder = barrier.clone();
        let holder = thread::spawn(move || {
            ctx1.with(|_| {
                barrier_holder.wait();
                thread::sleep(Duration::from_millis(100));
            });
        });

        barrier.wait();
        // The lock is held by the other thread, so this parks rather than
        // freeing. Tearing the runtime down afterwards has to release it;
        // `JS_FreeRuntime` aborts if any context is still alive.
        drop(ctx2);

        holder.join().unwrap();
        drop(rt);
    }
}
