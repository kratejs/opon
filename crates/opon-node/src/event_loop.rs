//! The event loop, in the phases of libuv: timers, input and output,
//! `setImmediate`, closing.
//!
//! What can be waited for:
//!
//! - **Descriptors**: [`EventLoop::watch`] calls a function when one is ready.
//! - **Work elsewhere**: [`queue_work`](crate::pool::queue_work) and anything
//!   else that uses `Runtime::begin_operation` or `host_sender`.
//! - **The timer** that `lib/internal/timers.js` multiplexes.
//!
//! The loop ends when nothing is *alive*. Native immediates and descriptors
//! count if they are referenced; operations if they were begun so.

use crate::async_hooks::{AsyncIds, in_scope, run_ticks};
use crate::env::{env, immediate_field};
use opon_syntax::names::FxHashMap;
use opon_vm::heap::Marker;
use opon_vm::{Object, Runtime, Value};
use std::collections::VecDeque;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const READABLE: u32 = libc::EPOLLIN as u32;
pub const WRITABLE: u32 = libc::EPOLLOUT as u32;
pub const HANG_UP: u32 = (libc::EPOLLHUP | libc::EPOLLRDHUP) as u32;
pub const FAILED: u32 = libc::EPOLLERR as u32;

/// Called with the owner given to `watch` and what the descriptor is ready
/// for.
pub type IoCallback = fn(&mut Runtime, Value, u32);

#[derive(Clone, Copy)]
struct Watcher {
    interest: u32,
    callback: IoCallback,
    owner: Value,
    referenced: bool,
    /// Tells it from one that had the descriptor before.
    generation: u32,
}

type NativeImmediate = fn(&mut Runtime);

pub struct EventLoop {
    epoll: Option<OwnedFd>,
    /// Written by other threads when they have sent something.
    wake: Option<Arc<OwnedFd>>,
    watchers: FxHashMap<i32, Watcher>,
    generation: u32,
    /// Referenced things that are neither watchers nor operations.
    pub alive: usize,
    /// Handles that have not been closed.
    pub handles: Vec<Object>,
    /// When the library's timer is due, in loop time, and whether it keeps the
    /// loop alive.
    timer: Option<u64>,
    timer_referenced: bool,
    /// Timers of the native side, by the time they are due and a number.
    native_timers: std::collections::BTreeMap<(u64, u32), (Value, fn(&mut Runtime, Value))>,
    immediates: Vec<(NativeImmediate, bool)>,
    /// The same for something that belongs to an object.
    owned_immediates: VecDeque<(Value, fn(&mut Runtime, Value))>,
    /// Called in the closing phase.
    closing: VecDeque<(Value, fn(&mut Runtime, Value))>,
    origin: Instant,
    /// Loop time in milliseconds, updated once a turn.
    now: u64,
    /// Time spent waiting, for `performance.eventLoopUtilization`.
    pub idle: Duration,
    /// When the loop began.
    pub started: Option<Instant>,
    stopped: bool,
}

impl EventLoop {
    pub fn new(origin: Instant) -> EventLoop {
        EventLoop {
            epoll: None,
            wake: None,
            watchers: FxHashMap::default(),
            generation: 0,
            alive: 0,
            handles: Vec::new(),
            timer: None,
            timer_referenced: true,
            native_timers: Default::default(),
            immediates: Vec::new(),
            owned_immediates: VecDeque::new(),
            closing: VecDeque::new(),
            origin,
            now: 0,
            idle: Duration::ZERO,
            started: None,
            stopped: false,
        }
    }
    pub fn trace(&self, marker: &mut Marker) {
        self.watchers.values().for_each(|w| marker.value(w.owner));
        self.closing
            .iter()
            .chain(&self.owned_immediates)
            .for_each(|c| marker.value(c.0));
        self.native_timers.values().for_each(|t| marker.value(t.0));
        self.handles.iter().for_each(|&h| marker.value(h.into()));
    }

    // --- Time -------------------------------------------------------------------

    pub fn update_time(&mut self) {
        self.now = self.origin.elapsed().as_millis() as u64;
    }
    /// Milliseconds since the loop was made.
    pub fn now(&self) -> u64 {
        self.now
    }
    /// Sets when the library's timer runs next, counted from now.
    pub fn set_timer(&mut self, after: Option<u64>) {
        self.timer = after.map(|ms| self.now + ms);
    }
    pub fn reference_timer(&mut self, referenced: bool) {
        self.timer_referenced = referenced;
    }

    // --- Descriptors --------------------------------------------------------------

    fn epoll(&mut self) -> i32 {
        self.epoll
            .get_or_insert_with(|| {
                // SAFETY: makes a descriptor that nothing else owns.
                let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
                assert!(
                    fd >= 0,
                    "cannot make an epoll instance: {}",
                    std::io::Error::last_os_error()
                );
                // SAFETY: as above.
                unsafe { OwnedFd::from_raw_fd(fd) }
            })
            .as_raw_fd()
    }

    fn control(&mut self, operation: i32, fd: i32, interest: u32) -> std::io::Result<()> {
        let mut event = libc::epoll_event {
            events: interest,
            u64: fd as u64,
        };
        let epoll = self.epoll();
        // SAFETY: a valid event for the length of the call.
        match unsafe { libc::epoll_ctl(epoll, operation, fd, &mut event) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }

    /// Calls `callback` with `owner` whenever `fd` is ready for something in
    /// `interest`, for as long as it is (level-triggered). Replaces what was
    /// there for the descriptor.
    pub fn watch(
        &mut self,
        fd: i32,
        interest: u32,
        callback: IoCallback,
        owner: Value,
        referenced: bool,
    ) -> std::io::Result<()> {
        let known = self.watchers.contains_key(&fd);
        let operation = if known {
            libc::EPOLL_CTL_MOD
        } else {
            libc::EPOLL_CTL_ADD
        };
        self.control(operation, fd, interest)?;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.watchers.insert(
            fd,
            Watcher {
                interest,
                callback,
                owner,
                referenced,
                generation,
            },
        );
        Ok(())
    }
    /// Must be called before the descriptor is closed.
    pub fn unwatch(&mut self, fd: i32) {
        if self.watchers.remove(&fd).is_some() {
            let _ = self.control(libc::EPOLL_CTL_DEL, fd, 0);
        }
    }
    pub fn interest(&self, fd: i32) -> u32 {
        self.watchers.get(&fd).map_or(0, |w| w.interest)
    }
    pub fn reference_watcher(&mut self, fd: i32, referenced: bool) {
        if let Some(watcher) = self.watchers.get_mut(&fd) {
            watcher.referenced = referenced;
        }
    }

    // --- Other callbacks ------------------------------------------------------------

    /// Runs `f` in the phase of `setImmediate`, before those.
    pub fn add_native_immediate(&mut self, f: NativeImmediate, referenced: bool) {
        self.immediates.push((f, referenced));
    }
    /// Runs `f` in the phase of `setImmediate`, before those. The loop waits
    /// for it.
    pub fn add_immediate(&mut self, owner: Value, f: fn(&mut Runtime, Value)) {
        self.owned_immediates.push_back((owner, f));
    }
    /// Runs `f` once, after some milliseconds. This does not keep the loop
    /// alive; what belongs to a handle does. Returns what `cancel_timer` takes.
    pub fn add_timer(
        &mut self,
        after: u64,
        owner: Value,
        f: fn(&mut Runtime, Value),
    ) -> (u64, u32) {
        self.update_time();
        self.generation = self.generation.wrapping_add(1);
        let id = (self.now + after, self.generation);
        self.native_timers.insert(id, (owner, f));
        id
    }
    pub fn cancel_timer(&mut self, id: (u64, u32)) {
        self.native_timers.remove(&id);
    }
    /// Runs `f` in the closing phase.
    pub fn add_closing(&mut self, owner: Value, f: fn(&mut Runtime, Value)) {
        self.closing.push_back((owner, f));
    }
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    fn is_alive(&self) -> bool {
        self.alive > 0
            || !self.closing.is_empty()
            || !self.owned_immediates.is_empty()
            || self.timer.is_some() && self.timer_referenced
            || self.watchers.values().any(|w| w.referenced)
            || self.immediates.iter().any(|i| i.1)
    }

    /// Has other threads wake `epoll_wait`.
    fn need_wake(&mut self, rt: &Runtime) {
        if self.wake.is_some() {
            return;
        }
        // SAFETY: makes a descriptor that nothing else owns.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        assert!(
            fd >= 0,
            "cannot make an eventfd: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: as above.
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        self.control(libc::EPOLL_CTL_ADD, fd.as_raw_fd(), READABLE)
            .expect("a fresh descriptor");
        let writer = fd.clone();
        self.wake = Some(fd);
        rt.host_sender().set_waker(Some(Arc::new(move || {
            // SAFETY: the closure keeps the descriptor open.
            unsafe { libc::write(writer.as_raw_fd(), 1u64.to_ne_bytes().as_ptr().cast(), 8) };
        })));
    }
}

/// Whether something can still happen that the program waits for.
pub fn is_alive(rt: &Runtime) -> bool {
    let env = env(rt);
    env.event_loop.is_alive()
        || env.immediate_info.get(immediate_field::REF_COUNT) > 0
        || rt.has_pending_host_events()
}

/// Runs until nothing is alive.
pub fn run(rt: &mut Runtime) {
    let mut env = env(rt);
    env.event_loop.started.get_or_insert_with(Instant::now);
    env.event_loop.stopped = false;
    if is_alive(rt) {
        env.event_loop.update_time();
        run_timers(rt);
    }
    while is_alive(rt) && !env.event_loop.stopped {
        poll(rt);
        run_immediates(rt);
        run_closing(rt);
        env.event_loop.update_time();
        run_timers(rt);
    }
}

/// How long the poll phase may wait. `None` is forever.
fn timeout(rt: &Runtime) -> Option<Duration> {
    let env = env(rt);
    let event_loop = &env.event_loop;
    let has_immediates = env.immediate_info.get(immediate_field::REF_COUNT) > 0
        || event_loop.immediates.iter().any(|i| i.1)
        || !event_loop.owned_immediates.is_empty();
    if has_immediates || !event_loop.closing.is_empty() || event_loop.stopped || !is_alive(rt) {
        return Some(Duration::ZERO);
    }
    let native = event_loop
        .native_timers
        .first_key_value()
        .map(|(id, _)| id.0);
    let due = match (event_loop.timer, native) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let timer = due.map(|due| Duration::from_millis(due.saturating_sub(event_loop.now)));
    // Those of the engine itself, for `Atomics.waitAsync`.
    let engine = rt
        .next_deadline()
        .map(|at| at.saturating_duration_since(Instant::now()));
    match (timer, engine) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn poll(rt: &mut Runtime) {
    let mut env = env(rt);
    let wait = timeout(rt);
    let before = Instant::now();
    if env.event_loop.watchers.is_empty() {
        // Nothing but messages can come, and the runtime can wait for those.
        if wait != Some(Duration::ZERO) {
            rt.wait_for_host_event(wait.and_then(|wait| before.checked_add(wait)));
            env.event_loop.idle += before.elapsed();
        }
        env.event_loop.update_time();
        run_messages(rt);
        return;
    }
    env.event_loop.need_wake(rt);
    // Something sent before there was a way to wake us does not wake us.
    let wait = if rt.has_ready_message() {
        Some(Duration::ZERO)
    } else {
        wait
    };
    let wait = wait.map_or(-1, |wait| {
        wait.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
    });
    const COUNT: usize = 256;
    let mut events = [libc::epoll_event { events: 0, u64: 0 }; COUNT];
    let epoll = env.event_loop.epoll();
    // SAFETY: room for as many events as it says.
    let ready = unsafe { libc::epoll_wait(epoll, events.as_mut_ptr(), COUNT as i32, wait) };
    if wait != 0 {
        env.event_loop.idle += before.elapsed();
    }
    env.event_loop.update_time();
    let wake = env.event_loop.wake.as_ref().map_or(-1, |fd| fd.as_raw_fd());
    // A callback may close a descriptor that a later event is about, and its
    // number may even be taken again.
    let last = env.event_loop.generation;
    let mut woken = false;
    for event in &events[..ready.max(0) as usize] {
        let (fd, events) = (event.u64 as i32, event.events);
        if fd == wake {
            let mut count = [0u8; 8];
            // SAFETY: room for the eight bytes of the counter.
            unsafe { libc::read(wake, count.as_mut_ptr().cast(), 8) };
            woken = true;
            continue;
        }
        let Some(&watcher) = env.event_loop.watchers.get(&fd) else {
            continue;
        };
        if watcher.generation.wrapping_sub(last) as i32 > 0 {
            continue;
        }
        // Errors and hang-ups go to whoever reads or writes.
        let events = events & (watcher.interest | HANG_UP | FAILED);
        if events != 0 {
            (watcher.callback)(rt, watcher.owner, events);
        }
    }
    if woken || rt.has_ready_message() {
        run_messages(rt);
    }
}

/// Runs what other threads have sent, and the engine's own timers.
fn run_messages(rt: &mut Runtime) {
    // What arrives meanwhile is for the next turn, so that nothing starves.
    for _ in 0..1024 {
        match rt.run_host_event() {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => crate::errors::report_uncaught(rt),
        }
        // Messages are not callbacks of some resource unless they say so.
        if rt.has_jobs() {
            let result = in_scope(rt, Value::EMPTY, AsyncIds::default(), |_| {
                Ok(Value::UNDEFINED)
            });
            if result.is_err() {
                crate::errors::report_uncaught(rt);
            }
        }
    }
}

fn run_immediates(rt: &mut Runtime) {
    let mut env = env(rt);
    // One at a time, so that the collector sees those that still wait. What
    // they add themselves is for the next turn.
    for _ in 0..env.event_loop.owned_immediates.len() {
        if let Some((owner, f)) = env.event_loop.owned_immediates.pop_front() {
            f(rt, owner);
        }
    }
    for (f, _) in std::mem::take(&mut env.event_loop.immediates) {
        f(rt);
        if run_ticks(rt).is_err() {
            crate::errors::report_uncaught(rt);
        }
    }
    if env.immediate_info.get(immediate_field::COUNT) == 0 {
        return;
    }
    // Again as long as an exception kept some of them from running.
    loop {
        let process = env.process;
        let function = env.callbacks.process_immediate;
        crate::async_hooks::call_back(rt, process, function, &[], AsyncIds::default());
        if env.immediate_info.get(immediate_field::HAS_OUTSTANDING) == 0 {
            return;
        }
    }
}

fn run_closing(rt: &mut Runtime) {
    let mut env = env(rt);
    // One at a time, as above.
    for _ in 0..env.event_loop.closing.len() {
        if let Some((owner, f)) = env.event_loop.closing.pop_front() {
            f(rt, owner);
        }
    }
}

fn run_timers(rt: &mut Runtime) {
    let mut env = env(rt);
    let now = env.event_loop.now;
    while let Some(entry) = env.event_loop.native_timers.first_entry()
        && entry.key().0 <= now
    {
        let (owner, f) = entry.remove();
        f(rt, owner);
    }
    let event_loop = &mut env.event_loop;
    if event_loop.timer.is_none_or(|due| due > event_loop.now) {
        return;
    }
    event_loop.timer = None;
    let (process, function) = (env.process, env.callbacks.process_timers);
    let result = in_scope(rt, process.into(), AsyncIds::default(), |rt| {
        loop {
            let now = env.event_loop.now;
            // An exception leaves timers that are due: those run next.
            match rt.call(function, process.into(), &[(now as f64).into()]) {
                Ok(next) => return Ok(next),
                Err(_) => crate::errors::report_uncaught(rt),
            }
        }
    });
    let next = match result {
        Ok(next) => next.as_number(),
        Err(_) => {
            crate::errors::report_uncaught(rt);
            return;
        }
    };
    // When the next one is due; negative if it does not keep the loop alive.
    let event_loop = &mut env.event_loop;
    if next != 0.0 {
        let now = event_loop.origin.elapsed().as_millis() as f64;
        let after = (next.abs() - now).max(1.0);
        event_loop.update_time();
        event_loop.set_timer(Some(after as u64));
    }
    event_loop.reference_timer(next > 0.0);
}
