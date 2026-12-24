//! Where the native stack of the running thread is.
//!
//! The collector reads the stack from below to a little above where the runtime
//! was entered, and must not read past its end: that can be less than a page
//! away, on the main thread of a process with a short environment, or in a thread
//! that enters the runtime at once.

/// The lowest address of this thread's stack, and the first above it. Zero and
/// the highest there is if unknown.
///
/// On the main thread of Linux this can be slow and take memory, once: the C
/// library reads the list of all mappings. `end` does not.
pub fn bounds() -> (usize, usize) {
    thread_local!(static BOUNDS: (usize, usize) = find());
    BOUNDS.with(|bounds| *bounds)
}

/// An address above everything that functions have on this thread's stack, up to
/// which it can be read. The highest there is if unknown. Not always that of
/// `bounds`, which the C library rounds for the main thread.
#[inline]
pub(crate) fn end() -> usize {
    thread_local!(static END: usize = find_end());
    END.with(|end| *end)
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn find_end() -> usize {
    // SAFETY: plain calls, which only say something about the process. Threads
    // have numbers of their own, but for the first.
    let (is_main, random) = unsafe {
        (
            libc::syscall(libc::SYS_gettid) == libc::c_long::from(libc::getpid()),
            libc::getauxval(libc::AT_RANDOM) as usize,
        )
    };
    // The system puts some random bytes onto the main thread's stack for each
    // process, above everything that it starts with but the texts of arguments
    // and environment.
    if is_main && random != 0 {
        return random;
    }
    bounds().1
}
#[cfg(not(all(any(target_os = "linux", target_os = "android"), not(miri))))]
fn find_end() -> usize {
    bounds().1
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn find() -> (usize, usize) {
    // SAFETY: plain calls of the C library with room for their results.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return (0, usize::MAX);
        }
        let (mut low, mut size) = (std::ptr::null_mut(), 0);
        libc::pthread_attr_getstack(&attr, &mut low, &mut size);
        libc::pthread_attr_destroy(&mut attr);
        (low as usize, low as usize + size)
    }
}
#[cfg(all(target_vendor = "apple", not(miri)))]
fn find() -> (usize, usize) {
    // SAFETY: plain calls about the running thread.
    let (end, size) = unsafe {
        let thread = libc::pthread_self();
        (
            libc::pthread_get_stackaddr_np(thread) as usize,
            libc::pthread_get_stacksize_np(thread),
        )
    };
    (end.saturating_sub(size), end)
}
#[cfg(all(windows, not(miri)))]
fn find() -> (usize, usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let (mut low, mut high) = (0, 0);
    // SAFETY: a plain call with room for its results.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    (low, high)
}
#[cfg(any(
    miri,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        windows
    ))
))]
fn find() -> (usize, usize) {
    (0, usize::MAX)
}

#[cfg(all(test, not(miri)))]
mod tests {
    /// What functions have is inside, and all of it can be read. The two ends may
    /// differ: the C library rounds that of the main thread to a page, and the
    /// environment goes on behind it.
    #[test]
    fn is_around_us() {
        let look = || {
            let here = crate::runtime::stack_address();
            let ((low, high), end) = (super::bounds(), super::end());
            assert!(
                low < here && here < high && here < end,
                "{low:x} {here:x} {high:x} {end:x}"
            );
            if end != usize::MAX {
                for at in (here.next_multiple_of(8)..end - 8).step_by(8) {
                    // SAFETY: that this is so is what the test is about.
                    unsafe { (at as *const usize).read_volatile() };
                }
            }
        };
        look();
        std::thread::spawn(look).join().expect("no panic");
    }
}
