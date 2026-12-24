//! Time spent by this thread, to keep compiling in proportion to running.

use std::time::Duration;

/// Processor time of this thread since it started. Others may keep it from
/// running, which does not count.
#[cfg(unix)]
pub fn thread_time() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes to `t` only.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}
/// The same, but only counted in steps of about 16 ms.
#[cfg(windows)]
pub fn thread_time() -> Duration {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        // Each time is two halves of a number of 100 ns.
        fn GetThreadTimes(
            thread: *mut c_void,
            created: *mut [u32; 2],
            ended: *mut [u32; 2],
            kernel: *mut [u32; 2],
            user: *mut [u32; 2],
        ) -> i32;
    }
    let [mut created, mut ended, mut kernel, mut user] = [[0; 2]; 4];
    // SAFETY: writes to the four only.
    unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut created,
            &mut ended,
            &mut kernel,
            &mut user,
        )
    };
    let ticks = |[low, high]: [u32; 2]| (high as u64) << 32 | low as u64;
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

/// Measures a short time: that of the thread where the system counts it well
/// enough, and otherwise what a clock on the wall shows, which is no less.
pub struct Clock {
    #[cfg(unix)]
    start: Duration,
    #[cfg(windows)]
    start: std::time::Instant,
}
#[cfg(unix)]
impl Clock {
    pub fn new() -> Clock {
        Clock {
            start: thread_time(),
        }
    }
    pub fn elapsed(&self) -> Duration {
        thread_time().saturating_sub(self.start)
    }
}
#[cfg(windows)]
impl Clock {
    pub fn new() -> Clock {
        Clock {
            start: std::time::Instant::now(),
        }
    }
    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
}
