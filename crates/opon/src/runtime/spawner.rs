use super::{
    AsyncWeakRuntime, InnerRuntime,
    job_error::{self, JobError},
    schedular::{Listener, Schedular, SchedularPoll},
};
use crate::AsyncRuntime;
use core::{
    future::Future,
    pin::Pin,
    result::Result as StdResult,
    task::{Context, Poll, ready},
};

use async_lock::futures::LockArc;

/// A structure to hold futures spawned inside the runtime.
pub struct Spawner {
    schedular: Schedular,
}

impl Spawner {
    pub fn new() -> Self {
        Spawner {
            schedular: Schedular::new(),
        }
    }

    pub unsafe fn push<F>(&self, f: F)
    where
        F: Future<Output = ()>,
    {
        unsafe { self.schedular.push(f) };
    }

    pub fn listen(&self) -> Listener {
        self.schedular.listen()
    }

    pub fn is_empty(&self) -> bool {
        self.schedular.is_empty()
    }

    pub fn clear(&self) {
        self.schedular.clear()
    }

    pub fn poll(&self, cx: &mut Context) -> SchedularPoll {
        unsafe { self.schedular.poll(cx) }
    }
}

enum DriveFutureState {
    Initial,
    Lock {
        lock_future: Option<LockArc<InnerRuntime>>,
        // Here to ensure the lock remains valid.
        _runtime: AsyncRuntime,
    },
}

pub struct DriveFuture {
    rt: AsyncWeakRuntime,
    state: DriveFutureState,
    listener: Option<Listener>,
}

#[cfg(feature = "parallel")]
unsafe impl Send for DriveFuture {}
#[cfg(feature = "parallel")]
unsafe impl Sync for DriveFuture {}

impl DriveFuture {
    pub(crate) fn new(rt: AsyncWeakRuntime) -> Self {
        Self {
            rt,
            state: DriveFutureState::Initial,
            listener: None,
        }
    }
}

impl Future for DriveFuture {
    type Output = StdResult<(), JobError>;

    fn poll(self: Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> Poll<Self::Output> {
        // Safety: We manually ensure that pinned values remained properly pinned.
        let this = unsafe { self.get_unchecked_mut() };
        if let Some(listener) = &mut this.listener {
            listener.register(cx);
        }
        loop {
            let lock = match this.state {
                DriveFutureState::Initial => {
                    let Some(_runtime) = this.rt.try_ref() else {
                        this.listener = None;
                        return Poll::Ready(Ok(()));
                    };

                    let lock_future = _runtime.inner.lock_arc();
                    this.state = DriveFutureState::Lock {
                        lock_future: Some(lock_future),
                        _runtime,
                    };
                    continue;
                }
                DriveFutureState::Lock {
                    ref mut lock_future,
                    ..
                } => {
                    // Safety: The future will not be moved until it is ready and then dropped.
                    let res = unsafe {
                        ready!(Pin::new_unchecked(lock_future.as_mut().unwrap()).poll(cx))
                    };
                    // Assign none explicitly so it we don't move out of the future.
                    *lock_future = None;
                    res
                }
            };

            let listener = &mut this.listener;
            let res = lock.runtime.enter(|rt| {
                let opaque = lock.runtime.opaque();
                listener.get_or_insert_with(|| opaque.listen()).register(cx);
                loop {
                    while job_error::execute_pending_job(rt)? {}
                    match opaque.poll(cx) {
                        SchedularPoll::ShouldYield
                        | SchedularPoll::Empty
                        | SchedularPoll::Pending => return Ok(()),
                        SchedularPoll::PendingProgress => {}
                    }
                }
            });
            if let Err(err) = res {
                this.state = DriveFutureState::Initial;
                this.listener = None;
                return Poll::Ready(Err(err));
            }

            this.state = DriveFutureState::Initial;
            return Poll::Pending;
        }
    }
}
