//! What reaches a runtime from outside of its own code: results of work done
//! elsewhere, and timers.
//!
//! Three things build on each other:
//!
//! - The **inbox** takes closures from any thread ([`HostSender`]). They run
//!   on the runtime's thread, one at a time, when it has no jobs left.
//! - **Operations** are promises, or any other value, that something outside
//!   will finish. [`Runtime::begin_operation`] keeps the value alive and
//!   returns a [`Completer`], which any thread may hold and use once.
//! - **Timers** call a function, or run host code, after a delay.
//!
//! [`Runtime::run_jobs`] runs what is ready and never waits.
//! [`Runtime::wait_for_host_event`] waits until something is, and
//! [`Runtime::run_event_loop`] is a whole event loop out of the two. A host
//! with an event loop of its own calls `run_jobs` when the callback it gave to
//! [`HostSender::set_waker`] tells it to, or at [`Runtime::next_deadline`].

use crate::heap::Marker;
use crate::object::List;
use crate::realm::Realm;
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Locks a mutex whose data is valid whenever it is unlocked, so that a panic
/// elsewhere does not matter.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type Message = Box<dyn FnOnce(&mut Runtime) -> Result<()> + Send>;
type HostTask = Box<dyn FnOnce(&mut Runtime) -> Result<()>>;
type Waker = Arc<dyn Fn() + Send + Sync>;

struct Inbox {
    state: Mutex<InboxState>,
    arrived: Condvar,
    /// Whether there are messages: spares the common case the lock.
    ready: AtomicBool,
}
#[derive(Default)]
struct InboxState {
    messages: VecDeque<Message>,
    waker: Option<Waker>,
    /// The runtime is gone.
    closed: bool,
}

/// Sends work to a runtime from any thread.
#[derive(Clone)]
pub struct HostSender(Arc<Inbox>);

impl HostSender {
    /// Has the runtime call `f`. Returns false if the runtime is gone.
    pub fn send(&self, f: impl FnOnce(&mut Runtime) -> Result<()> + Send + 'static) -> bool {
        let waker = {
            let mut state = lock(&self.0.state);
            if state.closed {
                drop(state);
                // `f` is dropped without the lock: it may hold a `Completer`.
                return false;
            }
            state.messages.push_back(Box::new(f));
            self.0.ready.store(true, Ordering::Release);
            state.waker.clone()
        };
        self.0.arrived.notify_one();
        if let Some(waker) = waker {
            waker();
        }
        true
    }

    /// Sets what is called, on the sending thread, after something was sent.
    pub fn set_waker(&self, waker: Option<Waker>) {
        lock(&self.0.state).waker = waker;
    }

    /// Whether both send to the same runtime.
    pub fn is_same(&self, other: &HostSender) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Finishes an operation. Dropping it unused abandons the operation: its
/// promise never settles, but an event loop no longer waits for it.
pub struct Completer {
    id: u64,
    sender: HostSender,
    used: bool,
}
impl Completer {
    /// Has the runtime call `f` with the operation's value, in the realm that
    /// began the operation. Works from any thread.
    pub fn complete(mut self, f: impl FnOnce(&mut Runtime, Value) -> Result<()> + Send + 'static) {
        self.used = true;
        let id = self.id;
        self.sender.send(move |rt| rt.finish_operation(id, f));
    }

    /// As `complete`, at once. Only on the runtime's own thread.
    pub fn complete_now(
        mut self,
        rt: &mut Runtime,
        f: impl FnOnce(&mut Runtime, Value) -> Result<()>,
    ) -> Result<()> {
        debug_assert!(self.belongs_to(rt));
        self.used = true;
        rt.finish_operation(self.id, f)
    }

    pub fn belongs_to(&self, rt: &Runtime) -> bool {
        Arc::ptr_eq(&self.sender.0, &rt.events.inbox)
    }
}
impl Drop for Completer {
    fn drop(&mut self) {
        if !self.used {
            let id = self.id;
            self.sender
                .send(move |rt| rt.finish_operation(id, |_, _| Ok(())));
        }
    }
}

struct Operation {
    value: Value,
    realm: Realm,
    keeps_alive: bool,
}

/// What a timer does.
pub enum TimerAction {
    Call { function: Value, args: Vec<Value> },
    Host(HostTask),
}
struct Timer {
    action: TimerAction,
    realm: Realm,
    keeps_alive: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimerId(pub u64);

/// The runtime's side.
pub(crate) struct HostEvents {
    inbox: Arc<Inbox>,
    operations: FxHashMap<u64, Operation>,
    /// By time, then by age.
    timers: BTreeMap<(Instant, u64), Timer>,
    deadlines: FxHashMap<u64, Instant>,
    /// Numbers operations and timers.
    next_id: u64,
    /// Operations and timers an event loop waits for.
    alive: usize,
    /// It is a message's turn, so that timers and messages cannot starve each
    /// other.
    prefer_inbox: bool,
    /// Whether this thread may block: `[[CanBlock]]`.
    pub can_block: bool,
}

impl HostEvents {
    pub fn new() -> HostEvents {
        HostEvents {
            inbox: Arc::new(Inbox {
                state: Mutex::default(),
                arrived: Condvar::new(),
                ready: AtomicBool::new(false),
            }),
            operations: FxHashMap::default(),
            timers: BTreeMap::new(),
            deadlines: FxHashMap::default(),
            next_id: 1,
            alive: 0,
            prefer_inbox: false,
            can_block: true,
        }
    }

    pub fn trace(&self, marker: &mut Marker) {
        for operation in self.operations.values() {
            marker.value(operation.value);
            marker.mark(operation.realm.as_cell());
        }
        for timer in self.timers.values() {
            marker.mark(timer.realm.as_cell());
            if let TimerAction::Call { function, args } = &timer.action {
                marker.value(*function);
                marker.values(args);
            }
        }
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn take_message(&mut self) -> Option<Message> {
        if !self.inbox.ready.load(Ordering::Acquire) {
            return None;
        }
        let mut state = lock(&self.inbox.state);
        let message = state.messages.pop_front();
        self.inbox
            .ready
            .store(!state.messages.is_empty(), Ordering::Release);
        message
    }

    fn take_timer(&mut self) -> Option<Timer> {
        let (&(deadline, id), _) = self.timers.first_key_value()?;
        if deadline > Instant::now() {
            return None;
        }
        self.remove_timer(id)
    }

    fn remove_timer(&mut self, id: u64) -> Option<Timer> {
        let deadline = self.deadlines.remove(&id)?;
        let timer = self.timers.remove(&(deadline, id))?;
        self.alive -= timer.keeps_alive as usize;
        Some(timer)
    }
}

impl Drop for HostEvents {
    fn drop(&mut self) {
        let messages = {
            let mut state = lock(&self.inbox.state);
            state.closed = true;
            state.waker = None;
            std::mem::take(&mut state.messages)
        };
        // Without the lock: a dropped `Completer` tries to send.
        drop(messages);
        crate::waiters::forget(&HostSender(self.inbox.clone()));
    }
}

impl Runtime {
    /// For sending work to this runtime from other threads.
    pub fn host_sender(&self) -> HostSender {
        HostSender(self.events.inbox.clone())
    }

    /// Whether the runtime's thread may block, as `Atomics.wait` does.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.events.can_block = can_block;
    }

    /// Keeps `value`, usually a promise, for something outside to finish. An
    /// event loop waits for operations that `keep_alive`.
    pub fn begin_operation(&mut self, value: Value, keeps_alive: bool) -> Completer {
        let id = self.events.new_id();
        let realm = self.realm;
        self.events.operations.insert(
            id,
            Operation {
                value,
                realm,
                keeps_alive,
            },
        );
        self.events.alive += keeps_alive as usize;
        Completer {
            id,
            sender: self.host_sender(),
            used: false,
        }
    }

    fn finish_operation(
        &mut self,
        id: u64,
        f: impl FnOnce(&mut Runtime, Value) -> Result<()>,
    ) -> Result<()> {
        let Some(operation) = self.events.operations.remove(&id) else {
            return Ok(());
        };
        self.events.alive -= operation.keeps_alive as usize;
        let (value, realm) = (operation.value, operation.realm);
        self.in_realm(realm, |rt| f(rt, value))
    }

    /// Runs `action` once, after `delay`. An event loop waits for timers that
    /// `keep_alive`.
    pub fn add_timer(
        &mut self,
        delay: Duration,
        action: TimerAction,
        keeps_alive: bool,
    ) -> TimerId {
        let id = self.events.new_id();
        let now = Instant::now();
        // What does not fit is centuries away.
        let deadline = now
            .checked_add(delay)
            .unwrap_or_else(|| now + Duration::from_secs(60 * 60 * 24 * 365 * 100));
        let realm = self.realm;
        self.events.timers.insert(
            (deadline, id),
            Timer {
                action,
                realm,
                keeps_alive,
            },
        );
        self.events.deadlines.insert(id, deadline);
        self.events.alive += keeps_alive as usize;
        TimerId(id)
    }

    /// Returns whether the timer had yet to run.
    pub fn cancel_timer(&mut self, id: TimerId) -> bool {
        self.events.remove_timer(id.0).is_some()
    }

    /// Changes whether an event loop waits for the timer. Returns false if it
    /// has run already.
    pub fn set_timer_keeps_alive(&mut self, id: TimerId, keeps_alive: bool) -> bool {
        let events = &mut self.events;
        let Some(&deadline) = events.deadlines.get(&id.0) else {
            return false;
        };
        let Some(timer) = events.timers.get_mut(&(deadline, id.0)) else {
            return false;
        };
        events.alive -= timer.keeps_alive as usize;
        events.alive += keeps_alive as usize;
        timer.keeps_alive = keeps_alive;
        true
    }

    /// When the next timer is due.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.events
            .timers
            .first_key_value()
            .map(|(&(deadline, _), _)| deadline)
    }

    /// Whether an event loop has something to wait for.
    pub fn has_pending_host_events(&self) -> bool {
        self.events.alive > 0 || self.events.inbox.ready.load(Ordering::Acquire)
    }

    /// Whether another thread has sent something that has yet to run.
    pub fn has_ready_message(&self) -> bool {
        self.events.inbox.ready.load(Ordering::Acquire)
    }

    /// Runs one message or timer that is ready. Returns false if none was.
    /// Jobs come first: call this when there are none.
    pub fn run_host_event(&mut self) -> Result<bool> {
        let events = &mut self.events;
        if events.prefer_inbox
            && let Some(message) = events.take_message()
        {
            events.prefer_inbox = false;
            return self.enter(message).map(|()| true);
        }
        if let Some(timer) = events.take_timer() {
            events.prefer_inbox = true;
            let realm = timer.realm;
            self.enter(|rt| {
                rt.in_realm(realm, |rt| match timer.action {
                    TimerAction::Call { function, args } => {
                        let args = List::from_unrooted(rt, args);
                        rt.call(function, Value::UNDEFINED, &args).map(drop)
                    }
                    TimerAction::Host(f) => f(rt),
                })
            })?;
            return Ok(true);
        }
        match events.take_message() {
            Some(message) => self.enter(message).map(|()| true),
            None => Ok(false),
        }
    }

    /// Blocks until a message arrives, a timer is due or `until` has come; not
    /// at all while there are jobs. Returns whether there is something to run.
    pub fn wait_for_host_event(&mut self, until: Option<Instant>) -> bool {
        if self.has_jobs() {
            return true;
        }
        let timer = self.next_deadline();
        let deadline = match (timer, until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let inbox = &self.events.inbox;
        let mut state = lock(&inbox.state);
        while state.messages.is_empty() {
            let Some(deadline) = deadline else {
                state = inbox
                    .arrived
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return timer.is_some_and(|t| t <= Instant::now());
            }
            let result = inbox.arrived.wait_timeout(state, left);
            state = result.unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    /// Runs jobs, messages and timers until there is nothing left to wait for.
    pub fn run_event_loop(&mut self) -> Result<()> {
        loop {
            self.run_jobs()?;
            if !self.has_pending_host_events() {
                return Ok(());
            }
            self.wait_for_host_event(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn runtime() -> Box<Runtime> {
        let mut rt = Runtime::new();
        rt.new_realm();
        rt
    }

    #[test]
    fn timers_run_in_order_and_can_be_cancelled() {
        let mut rt = runtime();
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut add = |ms, name: &'static str| {
            let log = log.clone();
            let action = TimerAction::Host(Box::new(move |_| {
                log.borrow_mut().push(name);
                Ok(())
            }));
            rt.add_timer(Duration::from_millis(ms), action, true)
        };
        add(20, "late");
        add(5, "first");
        add(5, "second");
        let gone = add(10, "cancelled");
        assert!(rt.cancel_timer(gone) && !rt.cancel_timer(gone));
        rt.run_event_loop().unwrap();
        assert_eq!(*log.borrow(), ["first", "second", "late"]);
    }

    #[test]
    fn operations_finish_from_other_threads() {
        let mut rt = runtime();
        let promise = rt.new_promise();
        let completer = rt.begin_operation(promise.into(), true);
        let abandoned = rt.begin_operation(Value::NULL, true);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            drop(abandoned);
            completer.complete(|rt, promise| {
                rt.resolve_promise(promise.as_object().unwrap(), Value::int(7));
                Ok(())
            });
        });
        rt.run_event_loop().unwrap();
        let data = promise.data::<crate::promise::PromiseData>().unwrap();
        assert_eq!(data.value, Value::int(7));
    }

    #[test]
    fn a_dropped_runtime_takes_no_messages() {
        let mut rt = runtime();
        let sender = rt.host_sender();
        let completer = rt.begin_operation(Value::NULL, true);
        assert!(sender.send(move |_| {
            drop(completer);
            Ok(())
        }));
        drop(rt);
        assert!(!sender.send(|_| Ok(())));
    }
}
