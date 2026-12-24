//! Signals, and the `signal_wrap` binding. The handler only notes what has
//! arrived and wakes the event loop through a pipe.

use crate::env::env;
use crate::event_loop::READABLE;
use crate::support::{Binding, int_arg};
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

/// Signals that have arrived, as bits. They belong to the process.
static PENDING: AtomicU64 = AtomicU64::new(0);
/// How many want each signal.
static WATCHERS: [AtomicU32; 65] = [const { AtomicU32::new(0) }; 65];
/// Where the handler writes; -1 before there is a pipe.
static PIPE: AtomicI32 = AtomicI32::new(-1);
static PIPE_READ: AtomicI32 = AtomicI32::new(-1);

extern "C" fn arrived(signal: libc::c_int) {
    PENDING.fetch_or(1 << (signal as u32 & 63), Ordering::SeqCst);
    let fd = PIPE.load(Ordering::SeqCst);
    // SAFETY: `write` may be called in handlers; `errno` is put back for the
    // code that was interrupted.
    unsafe {
        let errno = libc::__errno_location();
        let saved = *errno;
        libc::write(fd, [0u8].as_ptr().cast(), 1);
        *errno = saved;
    }
}

pub fn is_pending(signal: i32) -> bool {
    PENDING.load(Ordering::Relaxed) >> (signal as u32 & 63) & 1 != 0
}
/// Returns whether it was pending.
pub fn take(signal: i32) -> bool {
    let bit = 1 << (signal as u32 & 63);
    PENDING.fetch_and(!bit, Ordering::SeqCst) & bit != 0
}

/// Has a signal noted instead of doing what it does by default, or stops that.
/// Calls count. Returns an error of libuv or 0.
pub fn watch(rt: &mut Runtime, signal: i32, on: bool) -> i32 {
    let Some(count) = WATCHERS.get(signal as usize).filter(|_| signal > 0) else {
        return uv::EINVAL;
    };
    if on {
        need_pipe(rt);
        if count.fetch_add(1, Ordering::SeqCst) > 0 {
            return 0;
        }
    } else if count.fetch_sub(1, Ordering::SeqCst) > 1 {
        return 0;
    }
    // SAFETY: a handler that does only what handlers may.
    let failed = unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = if on {
            arrived as extern "C" fn(libc::c_int) as usize
        } else {
            libc::SIG_DFL
        };
        action.sa_flags = libc::SA_RESTART;
        libc::sigfillset(&mut action.sa_mask);
        libc::sigaction(signal, &action, std::ptr::null_mut()) != 0
    };
    if failed {
        let error = uv::last_error();
        count.fetch_sub(on as u32, Ordering::SeqCst);
        return error;
    }
    0
}

fn need_pipe(rt: &mut Runtime) {
    if PIPE.load(Ordering::SeqCst) < 0 {
        let mut fds = [0; 2];
        // SAFETY: room for two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return;
        }
        PIPE_READ.store(fds[0], Ordering::SeqCst);
        PIPE.store(fds[1], Ordering::SeqCst);
    }
    let fd = PIPE_READ.load(Ordering::SeqCst);
    let mut env = env(rt);
    if env.event_loop.interest(fd) == 0 {
        let _ = env
            .event_loop
            .watch(fd, READABLE, deliver, Value::UNDEFINED, false);
    }
}

/// Calls the handlers of what has arrived.
fn deliver(rt: &mut Runtime, _: Value, _: u32) {
    let fd = PIPE_READ.load(Ordering::SeqCst);
    let mut buffer = [0u8; 64];
    // SAFETY: room for the bytes asked for.
    while unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), 64) } == 64 {}
    for signal in 1..64 {
        if !is_pending(signal) {
            continue;
        }
        let handles = env(rt).event_loop.handles.clone();
        let wanted: Vec<Object> = handles
            .into_iter()
            .filter(|h| wrap::state_of::<Signal>(*h).is_some_and(|s| s.number == signal))
            .collect();
        if wanted.is_empty() {
            // Somebody else looks at it.
            continue;
        }
        take(signal);
        for handle in wanted {
            wrap::call(rt, handle, "onsignal", &[signal.into()]);
        }
    }
}

// ---------------------------------------------------------------------------

struct Signal {
    /// 0 when it is stopped.
    number: i32,
}
impl WrapState for Signal {
    fn close(&mut self, rt: &mut Runtime, _: Object) {
        if self.number != 0 {
            watch(rt, self.number, false);
            self.number = 0;
        }
    }
}

pub static BINDING: Binding = Binding {
    name: "signal_wrap",
    init: |rt, target| {
        let construct = |rt: &mut Runtime, args: &Args| -> Result {
            wrap::construct_handle(rt, args, "SIGNALWRAP", Signal { number: 0 })
        };
        wrap::define_class(
            rt,
            target,
            "Signal",
            Parent::Handle,
            construct,
            &[
                ("start", |rt, args| {
                    let signal = wrap::state::<Signal>(rt, args.this)?;
                    let number = int_arg(args, 0);
                    if signal.number != 0 {
                        watch(rt, signal.number, false);
                        signal.number = 0;
                    }
                    let error = watch(rt, number, true);
                    if error == 0 {
                        signal.number = number;
                        wrap::set_active(rt, args.this.as_object().expect("it has state"), true);
                    }
                    Ok(error.into())
                }),
                ("stop", |rt, args| {
                    let signal = wrap::state::<Signal>(rt, args.this)?;
                    let object = args.this.as_object().expect("it has state");
                    signal.close(rt, object);
                    wrap::set_active(rt, object, false);
                    Ok(Value::int(0))
                }),
            ],
        );
        Ok(())
    },
};
