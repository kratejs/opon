//! The event loop: the runtime's own events (see `opon_vm::host_events`), file
//! descriptors and signals.
//!
//! While there are only timers and messages, waiting is the runtime's
//! business. File descriptors and signals need `poll`, which other threads
//! wake through a pipe.

use crate::host::host;
use opon_vm::{Result, Runtime, Value};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::Instant;

/// Signals that have arrived, as bits. Signals belong to the process, so this
/// cannot be part of a runtime.
static PENDING: AtomicU64 = AtomicU64::new(0);
/// Where the signal handler writes to wake the loop; -1 for nowhere.
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

fn errno_location() -> *mut libc::c_int {
    // SAFETY: takes nothing and returns this thread's variable.
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    return unsafe { libc::__error() };
    // SAFETY: as above.
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
    return unsafe { libc::__errno_location() };
}

pub extern "C" fn signal_arrived(signal: libc::c_int) {
    PENDING.fetch_or(1 << (signal as u32 & 63), Ordering::SeqCst);
    let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: `write` may be called in signal handlers; `errno` is put
        // back for the code that was interrupted.
        unsafe {
            let errno = errno_location();
            let saved = *errno;
            libc::write(fd, [0u8].as_ptr().cast(), 1);
            *errno = saved;
        }
    }
}

pub fn is_pending(signal: i32) -> bool {
    PENDING.load(Ordering::Relaxed) >> (signal as u32 & 63) & 1 != 0
}
/// Returns whether it was pending.
pub fn take_pending(signal: i32) -> bool {
    let bit = 1 << (signal as u32 & 63);
    PENDING.fetch_and(!bit, Ordering::SeqCst) & bit != 0
}

/// Ends a `poll` from another thread or a signal handler.
pub struct WakePipe {
    read: OwnedFd,
    write: Arc<OwnedFd>,
}

impl WakePipe {
    fn new() -> std::io::Result<WakePipe> {
        let mut fds = [0; 2];
        // SAFETY: room for two descriptors.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        for fd in fds {
            // SAFETY: plain numbers.
            unsafe {
                libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        // SAFETY: fresh descriptors that nothing else owns.
        let [read, write] = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        Ok(WakePipe {
            read,
            write: Arc::new(write),
        })
    }

    fn drain(&self) {
        let mut buffer = [0u8; 64];
        // SAFETY: room for the bytes asked for.
        while unsafe { libc::read(self.read.as_raw_fd(), buffer.as_mut_ptr().cast(), 64) } == 64 {}
    }
}
impl Drop for WakePipe {
    fn drop(&mut self) {
        let fd = self.write.as_raw_fd();
        let _ = SIGNAL_PIPE.compare_exchange(fd, -1, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Makes the pipe if there is none. Returns whether it is new, in which case
/// messages may have arrived without a sign.
fn need_pipe(rt: &mut Runtime) -> Result<bool> {
    let mut host = host(rt);
    let is_new = host.waker.is_none();
    if is_new {
        let pipe = match WakePipe::new() {
            Ok(pipe) => pipe,
            Err(error) => return rt.throw_type(&format!("cannot make a pipe: {error}")),
        };
        let write = pipe.write.clone();
        rt.host_sender().set_waker(Some(Arc::new(move || {
            // SAFETY: the descriptor is open for as long as this closure
            // lives. A full pipe wakes just as well.
            unsafe { libc::write(write.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
        })));
        host.waker = Some(pipe);
    }
    if !host.signals.is_empty()
        && let Some(pipe) = &host.waker
    {
        SIGNAL_PIPE.store(pipe.write.as_raw_fd(), Ordering::SeqCst);
    }
    Ok(is_new)
}

/// Runs jobs until there are none. Then promises that were rejected and that
/// nobody has taken care of end the program: their reason is thrown.
pub fn run_microtasks(rt: &mut Runtime) -> Result<()> {
    while rt.run_job()? {}
    let rejected = host(rt).rejections.pop_front();
    match rejected {
        Some((_, reason)) => {
            host(rt).rejections.clear();
            host(rt).unhandled_rejection = true;
            rt.throw(reason)
        }
        None => Ok(()),
    }
}

/// Runs the handler of one signal that has arrived.
fn run_signal(rt: &mut Runtime) -> Result<bool> {
    if PENDING.load(Ordering::Relaxed) == 0 {
        return Ok(false);
    }
    let signals = &host(rt).signals;
    let Some(function) = signals.iter().find(|s| take_pending(s.0)).map(|s| s.1) else {
        return Ok(false);
    };
    rt.enter(|rt| rt.call(function, Value::UNDEFINED, &[]))?;
    Ok(true)
}

/// What `poll` found.
#[derive(PartialEq)]
enum Ready {
    Nothing,
    /// A handler ran.
    Handler,
    /// The caller's own descriptor has input.
    Input,
}

/// Polls file descriptors and runs the handler of the first that is ready.
/// Waits for one, or until a timer is due, only if `wait` is on. `input` is
/// another descriptor to watch.
fn poll(rt: &mut Runtime, wait: bool, input: Option<i32>) -> Result<Ready> {
    let host = host(rt);
    let mut fds: Vec<libc::pollfd> = host
        .fd_handlers
        .iter()
        .map(|h| {
            let read = if h.read.is_null() { 0 } else { libc::POLLIN };
            let write = if h.write.is_null() { 0 } else { libc::POLLOUT };
            libc::pollfd {
                fd: h.fd,
                events: read | write,
                revents: 0,
            }
        })
        .collect();
    if let Some(fd) = input {
        fds.push(libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    if let Some(pipe) = &host.waker {
        fds.push(libc::pollfd {
            fd: pipe.read.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
    }
    let timeout = match rt.next_deadline() {
        _ if !wait => 0,
        None => -1,
        // Up to the next millisecond, so as not to wake too early.
        Some(at) => at
            .saturating_duration_since(Instant::now())
            .as_micros()
            .div_ceil(1000)
            .min(i32::MAX as u128) as i32,
    };
    if wait {
        host.stdout.borrow_mut().flush();
    }
    // SAFETY: a valid slice of entries.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
    if ready <= 0 {
        return Ok(Ready::Nothing);
    }
    if let Some(pipe) = &host.waker
        && fds.pop().is_some_and(|p| p.revents != 0)
    {
        pipe.drain();
    }
    if input.is_some() && fds.pop().is_some_and(|p| p.revents != 0) {
        return Ok(Ready::Input);
    }
    const BROKEN: i16 = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
    for (handler, poll) in host.fd_handlers.iter().zip(&fds) {
        let function = if !handler.read.is_null() && poll.revents & (libc::POLLIN | BROKEN) != 0 {
            handler.read
        } else if !handler.write.is_null() && poll.revents & (libc::POLLOUT | BROKEN) != 0 {
            handler.write
        } else {
            continue;
        };
        // One at a time: it may change the handlers.
        rt.enter(|rt| rt.call(function, Value::UNDEFINED, &[]))?;
        return Ok(Ready::Handler);
    }
    Ok(Ready::Nothing)
}

/// Why `wait_for_input` returned.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Woken {
    Input,
    /// Code of the program ran, and may have printed something.
    Program,
}

/// Waits until the descriptor `input` has something to read, or until the
/// program has something to do, which is done after a call of `before`. For a
/// REPL, which waits for keys while its program goes on.
pub fn wait_for_input(
    rt: &mut Runtime,
    input: i32,
    mut before: impl FnMut(&mut Runtime),
) -> Result<Woken> {
    need_pipe(rt)?;
    run_microtasks(rt)?;
    loop {
        let is_due = rt.next_deadline().is_some_and(|at| at <= Instant::now());
        if is_due || PENDING.load(Ordering::Relaxed) != 0 {
            before(rt);
        }
        if run_signal(rt)? || rt.run_host_event()? {
            run_microtasks(rt)?;
            return Ok(Woken::Program);
        }
        match poll(rt, true, Some(input))? {
            Ready::Input => return Ok(Woken::Input),
            Ready::Handler => {
                run_microtasks(rt)?;
                return Ok(Woken::Program);
            }
            Ready::Nothing => {}
        }
    }
}

/// Whether there is something to wait for. Signal handlers do not count, as in
/// quickjs-ng and Node.
fn is_alive(rt: &Runtime) -> bool {
    let host = host(rt);
    rt.has_pending_host_events()
        || !host.fd_handlers.is_empty()
        || host.ports.values().any(crate::worker::Port::keeps_alive)
}

/// One turn: jobs, then a signal, a timer or message, and a file descriptor if
/// any are ready. If nothing was, waits for something unless `wait` is off.
/// Returns false when nothing is left to wait for.
pub fn turn(rt: &mut Runtime, wait: bool) -> Result<bool> {
    run_microtasks(rt)?;
    if !host(rt).signals.is_empty() && run_signal(rt)? {
        return Ok(true);
    }
    let mut ran = rt.run_host_event()?;
    if ran {
        run_microtasks(rt)?;
    }
    if !host(rt).fd_handlers.is_empty() {
        ran |= poll(rt, false, None)? == Ready::Handler;
    }
    if ran {
        return Ok(true);
    }
    if !is_alive(rt) {
        return Ok(false);
    }
    if !wait {
        return Ok(true);
    }
    let host = host(rt);
    if host.fd_handlers.is_empty() && host.signals.is_empty() {
        host.stdout.borrow_mut().flush();
        rt.wait_for_host_event(None);
    } else if !need_pipe(rt)? {
        poll(rt, true, None)?;
    }
    Ok(true)
}

/// Runs until nothing is left to wait for, or an exception that nobody
/// caught.
pub fn run_event_loop(rt: &mut Runtime) -> Result<()> {
    while turn(rt, true)? {}
    Ok(())
}

/// Runs the loop until a promise is settled. Returns its value or throws its
/// reason. `None` means that nothing is left that could settle it.
pub fn wait_for(rt: &mut Runtime, promise: opon_vm::Object) -> Result<Option<Value>> {
    use opon_vm::promise::{PromiseData, PromiseState};
    let settled = |rt: &mut Runtime| {
        let data = promise.data::<PromiseData>().expect("a promise");
        match data.state {
            PromiseState::Pending => Ok(None),
            PromiseState::Fulfilled => Ok(Some(data.value)),
            PromiseState::Rejected => rt.throw(data.value),
        }
    };
    rt.promise_handled(promise);
    loop {
        run_microtasks(rt)?;
        if let Some(value) = settled(rt)? {
            return Ok(Some(value));
        }
        if !turn(rt, true)? {
            return settled(rt);
        }
    }
}

/// The hook that remembers rejected promises until the jobs are done.
pub fn track_rejection(rt: &mut Runtime, promise: opon_vm::Object, reason: Value, handled: bool) {
    let mut host = host(rt);
    let promise = Value::from(promise);
    if handled {
        host.rejections.retain(|r| r.0 != promise);
    } else {
        host.rejections.push_back((promise, reason));
    }
}
