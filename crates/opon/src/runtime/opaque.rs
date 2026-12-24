//! What this crate keeps with the engine's runtime.

use super::{
    UserDataError,
    job_error::{Entry as JobErrorEntry, JobError, JobErrors},
    raw::Deferred,
    userdata::{UserDataGuard, UserDataMap},
};
use crate::{Ctx, JsLifetime, Persistent, Value};
use alloc::{boxed::Box, sync::Arc};
use core::{
    any::Any,
    cell::{Cell, OnceCell, RefCell},
    marker::PhantomData,
};

#[cfg(feature = "futures")]
use super::{
    schedular::{Listener, SchedularPoll},
    spawner::Spawner,
};
#[cfg(feature = "futures")]
use core::{cell::UnsafeCell, future::Future, task::Context};

pub(crate) struct RuntimeOpaque<'js> {
    userdata: UserDataMap,
    job_errors: RefCell<JobErrors>,
    /// Set when the runtime is complete.
    deferred: OnceCell<Arc<Deferred>>,
    /// Wanted size of the native stack.
    pub stack_size: Cell<usize>,
    #[cfg(feature = "futures")]
    spawner: UnsafeCell<Option<Spawner>>,
    /// Invariant, as this is a store for things of the runtime.
    _marker: PhantomData<Cell<&'js ()>>,
}

impl<'js> RuntimeOpaque<'js> {
    pub fn new() -> Self {
        RuntimeOpaque {
            userdata: UserDataMap::default(),
            job_errors: RefCell::default(),
            deferred: OnceCell::new(),
            stack_size: Cell::new(1 << 20),
            #[cfg(feature = "futures")]
            spawner: UnsafeCell::new(None),
            _marker: PhantomData,
        }
    }

    pub fn set_deferred(&self, deferred: Arc<Deferred>) {
        let _ = self.deferred.set(deferred);
    }
    #[cfg(feature = "parallel")]
    pub fn deferred(&self) -> &Arc<Deferred> {
        self.deferred.get().expect("set when the runtime was made")
    }

    #[cfg(feature = "futures")]
    pub fn with_spawner() -> Self {
        let mut this = RuntimeOpaque::new();
        this.spawner = UnsafeCell::new(Some(Spawner::new()));
        this
    }

    #[cfg(feature = "futures")]
    fn spawner(&self) -> &Spawner {
        // SAFETY: only `clear` takes it away, when nothing polls any more.
        unsafe { &*self.spawner.get() }
            .as_ref()
            .expect("tried to use async function in non async runtime")
    }

    /// # Safety
    /// The future does not outlive what it borrows: it is dropped with the
    /// runtime at the latest.
    #[cfg(feature = "futures")]
    pub unsafe fn push<F>(&self, f: F)
    where
        F: Future<Output = ()>,
    {
        // SAFETY: by the contract.
        unsafe { self.spawner().push(f) }
    }
    #[cfg(feature = "futures")]
    pub fn listen(&self) -> Listener {
        self.spawner().listen()
    }
    #[cfg(feature = "futures")]
    pub fn spawner_is_empty(&self) -> bool {
        self.spawner().is_empty()
    }
    #[cfg(feature = "futures")]
    pub fn poll(&self, cx: &mut Context) -> SchedularPoll {
        self.spawner().poll(cx)
    }

    pub fn insert_userdata<U>(&self, data: U) -> Result<Option<Box<U>>, UserDataError<U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.insert(data)
    }
    pub fn remove_userdata<U>(&self) -> Result<Option<Box<U>>, UserDataError<()>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.remove()
    }
    pub fn get_userdata<U>(&self) -> Option<UserDataGuard<'_, U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.userdata.get()
    }

    pub(crate) fn capture_job_error<'a>(
        &self,
        id: u64,
        ctx: &Ctx<'a>,
        value: Value<'a>,
    ) -> JobError {
        let entry = JobErrorEntry {
            id,
            value: Persistent::save(ctx, value),
        };
        let evicted = self.job_errors.borrow_mut().push(entry);
        // Drop after the borrow ends: dropping may run other code.
        drop(evicted);
        JobError { id }
    }
    pub(crate) fn take_job_error<'a>(&self, id: u64, ctx: &Ctx<'a>) -> crate::Result<Value<'a>> {
        self.job_errors.borrow().get(id, ctx)
    }

    /// Drops everything that may hold handles, while they can still be used.
    pub fn clear(&self) {
        let stale = self.job_errors.borrow_mut().take_all();
        drop(stale);
        #[cfg(feature = "futures")]
        if let Some(spawner) = unsafe { &*self.spawner.get() } {
            spawner.clear();
        }
        self.userdata.clear();
    }
}
