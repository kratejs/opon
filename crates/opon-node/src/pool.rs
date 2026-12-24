//! The thread pool for work that blocks: files, host names, long
//! computations.

use opon_vm::{Result, Runtime, Value};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

pub type Work = Box<dyn FnOnce() + Send>;

struct Pool {
    state: Mutex<State>,
    arrived: Condvar,
}
struct State {
    queue: VecDeque<Work>,
    threads: usize,
    idle: usize,
}
/// Threads belong to the process, as in Node, where workers share them.
static POOL: Pool = Pool {
    state: Mutex::new(State {
        queue: VecDeque::new(),
        threads: 0,
        idle: 0,
    }),
    arrived: Condvar::new(),
};

fn lock() -> MutexGuard<'static, State> {
    // Work runs without the lock, so a panic in it leaves the state whole.
    POOL.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `UV_THREADPOOL_SIZE`, as libuv reads it.
fn size() -> usize {
    std::env::var("UV_THREADPOOL_SIZE")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map_or(4, |n| n.clamp(1, 1024))
}

pub fn submit(work: Work) {
    let mut state = lock();
    state.queue.push_back(work);
    if state.idle < state.queue.len() && state.threads < size() {
        let thread = std::thread::Builder::new()
            .name("opon-pool".into())
            .stack_size(1 << 20);
        if thread.spawn(serve).is_ok() {
            state.threads += 1;
        }
    }
    let has_threads = state.threads > 0;
    drop(state);
    if has_threads {
        POOL.arrived.notify_one();
    } else {
        // No thread to be had: better late than never.
        let work = lock().queue.pop_back();
        work.into_iter().for_each(|work| work());
    }
}

fn serve() {
    let mut state = lock();
    loop {
        match state.queue.pop_front() {
            Some(work) => {
                drop(state);
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
                state = lock();
            }
            None => {
                state.idle += 1;
                state = POOL
                    .arrived
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                state.idle -= 1;
            }
        }
    }
}

/// Runs `work` on another thread, then `done` with `held` and its result on
/// this one. The event loop waits for it, and `held` stays alive.
pub fn queue_work<T: Send + 'static>(
    rt: &mut Runtime,
    held: Value,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut Runtime, Value, T) -> Result<()> + Send + 'static,
) {
    let completer = rt.begin_operation(held, true);
    submit(Box::new(move || {
        let result = work();
        completer.complete(move |rt, held| done(rt, held, result));
    }));
}
