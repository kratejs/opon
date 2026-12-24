//! The waiter lists of `Atomics.wait`, `waitAsync` and `notify`.
//!
//! These are the one piece of process-wide state: threads that share memory
//! have nothing else in common. A list belongs to an address inside shared
//! storage, which every waiter keeps alive so that the address stays its own.

use crate::host_events::{Completer, HostSender, TimerAction, TimerId, lock};
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::typed_array::Storage;
use crate::value::Value;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

struct Waiter {
    address: usize,
    id: u64,
    kind: Kind,
    _storage: Arc<Storage>,
}
enum Kind {
    Blocked(Arc<Parked>),
    Async {
        completer: Completer,
        owner: HostSender,
        timer: Option<TimerId>,
    },
}
#[derive(Default)]
struct Parked {
    /// Written under the lock of the list.
    notified: AtomicBool,
    wake: Condvar,
}

/// Waiters in the order they came, in lists that share a lock. There are
/// seldom more than a few, so finding an address means looking at each.
static LISTS: [Mutex<Vec<Waiter>>; 64] = [const { Mutex::new(Vec::new()) }; 64];
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn list(address: usize) -> &'static Mutex<Vec<Waiter>> {
    &LISTS[(address >> 2 ^ address >> 8) % LISTS.len()]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ok,
    NotEqual,
    TimedOut,
}

/// How often a blocked thread asks the interrupt handler, if there is one.
const INTERRUPT_INTERVAL: Duration = Duration::from_millis(10);

/// A place in shared memory to wait at.
pub(crate) struct Place {
    pub storage: Arc<Storage>,
    pub address: usize,
}

/// Blocks this thread. `None` waits for ever. `is_expected` compares the
/// memory with the expected value.
pub(crate) fn wait(
    rt: &mut Runtime,
    place: Place,
    is_expected: impl Fn() -> bool,
    timeout: Option<Duration>,
) -> Result<Outcome> {
    let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let parked = Arc::new(Parked::default());
    let list = list(place.address);
    let mut waiters = lock(list);
    if !is_expected() {
        return Ok(Outcome::NotEqual);
    }
    waiters.push(Waiter {
        address: place.address,
        id,
        kind: Kind::Blocked(parked.clone()),
        _storage: place.storage,
    });
    loop {
        if parked.notified.load(Ordering::Relaxed) {
            return Ok(Outcome::Ok);
        }
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        if left == Some(Duration::ZERO) {
            waiters.retain(|w| w.id != id);
            return Ok(Outcome::TimedOut);
        }
        let slice = match (left, rt.hooks.interrupt.is_some()) {
            (Some(left), true) => Some(left.min(INTERRUPT_INTERVAL)),
            (None, true) => Some(INTERRUPT_INTERVAL),
            (left, false) => left,
        };
        waiters = match slice {
            None => parked
                .wake
                .wait(waiters)
                .unwrap_or_else(PoisonError::into_inner),
            Some(slice) => {
                let result = parked.wake.wait_timeout(waiters, slice);
                result.unwrap_or_else(PoisonError::into_inner).0
            }
        };
        if rt.hooks.interrupt.is_some() {
            drop(waiters);
            let result = rt.out_of_fuel();
            waiters = lock(list);
            if let Err(throw) = result {
                waiters.retain(|w| w.id != id);
                return Err(throw);
            }
        }
    }
}

/// Makes `promise` settle when notified or after the timeout. Any other
/// outcome than `Ok` is there at once, and the promise is not used.
pub(crate) fn wait_async(
    rt: &mut Runtime,
    place: Place,
    is_expected: impl Fn() -> bool,
    timeout: Option<Duration>,
    promise: Object,
) -> Outcome {
    let address = place.address;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if timeout == Some(Duration::ZERO) {
        // No one could notify it, so the order of the two does not show.
        return if is_expected() {
            Outcome::TimedOut
        } else {
            Outcome::NotEqual
        };
    }
    // Everything that needs the runtime comes before taking the lock. Only a
    // wait that ends by itself keeps an event loop going.
    let completer = rt.begin_operation(promise.into(), timeout.is_some());
    let timer = timeout.map(|t| {
        let action = TimerAction::Host(Box::new(move |rt| time_out(rt, address, id)));
        rt.add_timer(t, action, false)
    });
    let mut waiters = lock(list(address));
    if !is_expected() {
        drop(waiters);
        if let Some(timer) = timer {
            rt.cancel_timer(timer);
        }
        let done = completer.complete_now(rt, |_, _| Ok(()));
        debug_assert!(done.is_ok());
        return Outcome::NotEqual;
    }
    let kind = Kind::Async {
        completer,
        owner: rt.host_sender(),
        timer,
    };
    waiters.push(Waiter {
        address,
        id,
        kind,
        _storage: place.storage,
    });
    Outcome::Ok
}

fn time_out(rt: &mut Runtime, address: usize, id: u64) -> Result<()> {
    let waiter = {
        let mut waiters = lock(list(address));
        // Gone if a notification is on its way.
        let Some(at) = waiters.iter().position(|w| w.id == id) else {
            return Ok(());
        };
        waiters.remove(at)
    };
    match waiter.kind {
        Kind::Async { completer, .. } => {
            completer.complete_now(rt, |rt, promise| settle(rt, promise, "timed-out"))
        }
        Kind::Blocked(_) => unreachable!("only asynchronous waiters have timers"),
    }
}

fn settle(rt: &mut Runtime, promise: Value, result: &str) -> Result<()> {
    let result = rt.string_value(result);
    rt.resolve_promise(
        promise.as_object().expect("the promise it began with"),
        result,
    );
    Ok(())
}

/// Wakes up to `count` waiters, oldest first, and returns how many.
pub(crate) fn notify(rt: &mut Runtime, address: usize, count: usize) -> Result<usize> {
    let mut woken = Vec::new();
    {
        let mut waiters = lock(list(address));
        let mut i = 0;
        while i < waiters.len() && woken.len() < count {
            if waiters[i].address != address {
                i += 1;
                continue;
            }
            let waiter = waiters.remove(i);
            if let Kind::Blocked(parked) = &waiter.kind {
                parked.notified.store(true, Ordering::Relaxed);
                parked.wake.notify_one();
            }
            woken.push(waiter);
        }
    }
    let count = woken.len();
    for waiter in woken {
        let Kind::Async {
            completer, timer, ..
        } = waiter.kind
        else {
            continue;
        };
        let finish = move |rt: &mut Runtime, promise| {
            if let Some(timer) = timer {
                rt.cancel_timer(timer);
            }
            settle(rt, promise, "ok")
        };
        if completer.belongs_to(rt) {
            completer.complete_now(rt, finish)?;
        } else {
            completer.complete(finish);
        }
    }
    Ok(count)
}

/// Removes the asynchronous waiters of a runtime that goes away.
pub(crate) fn forget(runtime: &HostSender) {
    for list in &LISTS {
        let gone: Vec<Waiter> = lock(list)
            .extract_if(
                ..,
                |w| matches!(&w.kind, Kind::Async { owner, .. } if owner.is_same(runtime)),
            )
            .collect();
        // Dropped here, without the lock.
        drop(gone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::Source;
    use crate::eval::ScriptOptions;

    fn eval(rt: &mut Runtime, text: &str) -> Result {
        let source = Source::new("test", text.as_bytes().to_vec());
        rt.eval_script(&source, &ScriptOptions::default())
    }

    const WAIT: &str = "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)";

    #[test]
    fn an_interrupt_ends_a_wait_for_ever() {
        let mut rt = Runtime::new();
        rt.new_realm();
        let mut calls = 0;
        rt.hooks.interrupt = Some(Box::new(move || {
            calls += 1;
            calls > 2
        }));
        assert!(eval(&mut rt, WAIT).is_err());
        assert!(rt.uncatchable);
    }

    #[test]
    fn a_thread_that_must_not_block_throws() {
        let mut rt = Runtime::new();
        rt.new_realm();
        rt.set_can_block(false);
        assert!(eval(&mut rt, WAIT).is_err());
        assert!(!rt.uncatchable);
    }

    #[test]
    fn a_dropped_runtime_leaves_no_waiters() {
        let mut rt = Runtime::new();
        rt.new_realm();
        let text = "var a = new Int32Array(new SharedArrayBuffer(4));
            Atomics.waitAsync(a, 0, 0); a";
        let array = eval(&mut rt, text).unwrap().as_object().unwrap();
        let address = crate::typed_array::view(array).unwrap().ptr as usize;
        let count = || {
            lock(list(address))
                .iter()
                .filter(|w| w.address == address)
                .count()
        };
        assert_eq!(count(), 1);
        drop(rt);
        assert_eq!(count(), 0);
    }
}
