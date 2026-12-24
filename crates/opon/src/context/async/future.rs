use alloc::boxed::Box;
use core::{
    future::Future,
    mem::{self, ManuallyDrop},
    pin::Pin,
    result::Result as StdResult,
    task::{Context, Poll, ready},
};

use async_lock::futures::Lock;

use crate::{
    AsyncContext, Ctx,
    markers::ParallelSend,
    runtime::{
        InnerRuntime,
        job_error::{self, JobError},
        schedular::{Listener, SchedularPoll},
    },
};

pub struct WithFuture<'a, F, R> {
    context: &'a AsyncContext,
    lock_state: LockState<'a>,
    state: WithFutureState<'a, F, R>,
    listener: Option<Listener>,
}

enum LockState<'a> {
    Initial,
    Pending(ManuallyDrop<Lock<'a, InnerRuntime>>),
}

impl<'a> Drop for LockState<'a> {
    fn drop(&mut self) {
        if let LockState::Pending(x) = self {
            unsafe { ManuallyDrop::drop(x) }
        }
    }
}

enum WithFutureState<'a, F, R> {
    Initial {
        closure: F,
    },
    FutureCreated {
        future: Pin<Box<dyn Future<Output = R> + 'a>>,
    },
    Done,
}

impl<'a, F, R> WithFuture<'a, F, R>
where
    F: for<'js> AsyncFnOnce(Ctx<'js>) -> R + ParallelSend,
    R: ParallelSend,
{
    pub fn new(context: &'a AsyncContext, f: F) -> Self {
        Self {
            context,
            lock_state: LockState::Initial,
            state: WithFutureState::Initial { closure: f },
            listener: None,
        }
    }
}

impl<'a, F, R> Future for WithFuture<'a, F, R>
where
    F: for<'js> AsyncFnOnce(Ctx<'js>) -> R + ParallelSend + 'a,
    R: ParallelSend + 'static,
{
    type Output = StdResult<R, JobError>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // Implementation ensures we don't break pin guarantees.
        let this = unsafe { self.get_unchecked_mut() };
        if let Some(listener) = &mut this.listener {
            listener.register(cx);
        }

        let lock = loop {
            // We don't move the lock_state as long as it is pending
            if let LockState::Pending(fut) = &mut this.lock_state {
                // SAFETY: Sound as we don't move future while it is pending.
                let pin = unsafe { Pin::new_unchecked(&mut **fut) };
                let lock = ready!(pin.poll(cx));
                // Replace lock_state with Initial first, so the old Pending variant
                // is moved out and its Drop runs exactly once.
                let old = mem::replace(&mut this.lock_state, LockState::Initial);
                drop(old);
                break lock;
            } else {
                // we assign a state with manually drop so we can drop the value when we need to
                // replace it.
                // Assign
                this.lock_state =
                    LockState::Pending(ManuallyDrop::new(this.context.0.rt().inner.lock()));
            }
        };

        let context = this.context;
        let (state, listener) = (&mut this.state, &mut this.listener);
        // At this point we have locked the runtime so we start running the actual future
        lock.runtime.enter(|rt| {
            let opaque = lock.runtime.opaque();
            listener.get_or_insert_with(|| opaque.listen()).register(cx);
            // SAFETY: a context that is in use is alive.
            rt.realm = unsafe { context.0.handle().as_ref() }
                .realm()
                .expect("the context is alive");

            // we can move this memory since the future is boxed and thus movable.
            let mut future = match mem::replace(state, WithFutureState::Done) {
                WithFutureState::Initial { closure } => {
                    // SAFETY: we have a lock, so creating this ctx is save.
                    let ctx = unsafe { Ctx::from_handle_dup(context.0.handle()) };
                    Box::pin(closure(ctx))
                }
                WithFutureState::FutureCreated { future } => future,
                // The future was called an additional time,
                // We don't have anything valid to do here so just panic.
                WithFutureState::Done => panic!("With future called after it returned"),
            };

            loop {
                let mut made_progress = false;

                // The future is dropped before the lock is given back: it may
                // own JavaScript values.
                if let Poll::Ready(x) = future.as_mut().poll(cx) {
                    *listener = None;
                    return Poll::Ready(Ok(x));
                };

                match opaque.poll(cx) {
                    // if the schedular is empty that means the future is waiting on an external or
                    // on a promise.
                    SchedularPoll::Empty => {}
                    SchedularPoll::ShouldYield => {
                        *state = WithFutureState::FutureCreated { future };
                        return Poll::Pending;
                    }
                    // we couldn't drive any futures so we should run some jobs to see we can get
                    // some progress.
                    SchedularPoll::Pending => {}
                    // We did make some progress so the root future might not be blocked, but it is
                    // probably still a good idea to run some jobs as most futures first require a
                    // single job to run before unblocking.
                    SchedularPoll::PendingProgress => made_progress = true,
                };

                loop {
                    match job_error::execute_pending_job(rt) {
                        Ok(false) => break,
                        Ok(true) => made_progress = true,
                        // The failed job may have been the one that would have settled the
                        // promise the closure awaits, so cancel the closure and report it.
                        Err(err) => {
                            *listener = None;
                            return Poll::Ready(Err(err));
                        }
                    }
                }

                // If no work could be done we should yield back.
                if !made_progress {
                    *state = WithFutureState::FutureCreated { future };
                    return Poll::Pending;
                }
            }
        })
    }
}

/// A future that is not finished may own JavaScript values and data whose
/// `drop` uses them, so it is dropped with the runtime locked.
impl<F, R> Drop for WithFuture<'_, F, R> {
    fn drop(&mut self) {
        let WithFutureState::FutureCreated { future } =
            mem::replace(&mut self.state, WithFutureState::Done)
        else {
            return;
        };
        // Whoever polls the lock would keep us from getting it.
        self.lock_state = LockState::Initial;
        let inner = &self.context.0.rt().inner;
        if let Some(lock) = inner.try_lock() {
            lock.runtime.enter(|_| drop(future));
        } else if cfg!(feature = "parallel") && !self.context.0.deferred().is_owner() {
            inner.lock_blocking().runtime.enter(|_| drop(future));
        } else {
            // This is code that runs with the runtime locked.
            drop(future);
        }
    }
}

#[cfg(feature = "parallel")]
unsafe impl<F, R> Send for WithFuture<'_, F, R> {}
