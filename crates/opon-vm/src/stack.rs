//! Where the native stack of the running thread is.
//!
//! The collector reads the stack from below to a little above where the runtime
//! was entered, and must not read past its end: that can be less than a page
//! away, on the main thread of a process with a short environment, or in a thread
//! that enters the runtime at once.

/// The lowest address of this thread's stack, and the first above it. Zero and
/// the highest there is if unknown.
pub fn bounds() -> (usize, usize) {
    thread_local!(static BOUNDS: (usize, usize) = find());
    BOUNDS.with(|bounds| *bounds)
}

/// An address above everything that functions have on this thread's stack, up to
/// which it can be read. The highest there is if unknown. On the main thread
/// less than that of `bounds`.
#[inline]
pub(crate) fn end() -> usize {
    thread_local!(static END: usize = find_end());
    END.with(|end| *end)
}

/// The first thread's stack: how far down it may grow, where the functions on it
/// begin, and its end. `None` on other threads.
///
/// The C library is not asked, since they do not agree: musl tells how much of
/// the stack is there so far, which is little, and glibc reads the list of all
/// mappings, which can be slow.
#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn main_stack() -> Option<(usize, usize, usize)> {
    // SAFETY: plain calls. Threads have numbers of their own, but for the first.
    let is_first = unsafe { libc::syscall(libc::SYS_gettid) == libc::c_long::from(libc::getpid()) };
    let (low, functions, end) = first_stack().filter(|_| is_first)?;
    // After a `fork` in another thread, that thread is the first one.
    let here = crate::runtime::stack_address();
    (low < here && here < functions).then_some((low, functions, end))
}

/// As above, on any thread.
#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn first_stack() -> Option<(usize, usize, usize)> {
    /// The system keeps at least twice this free for the stack to grow, whatever
    /// the limit is, so nothing else lies there.
    const MOST: usize = 64 << 20;
    // SAFETY: plain calls, which only say something about the process, with
    // room for their results.
    let (random, name, limit, page) = unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_STACK, &mut limit) != 0 {
            return None;
        }
        (
            libc::getauxval(libc::AT_RANDOM) as usize,
            libc::getauxval(libc::AT_EXECFN) as usize,
            usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX),
            libc::sysconf(libc::_SC_PAGESIZE) as usize,
        )
    };
    if random == 0 || name < random {
        return None;
    }
    // The system starts a stack with a word of zeros and the program's name at its
    // very end, puts the environment and the arguments below, then some random
    // bytes, and the functions come below those. The limit is for all of it.
    // SAFETY: a text that the system put there.
    let length = unsafe { std::ffi::CStr::from_ptr(name as *const _) }.count_bytes();
    let end = (name + length + 1).next_multiple_of(page);
    Some((end - limit.min(MOST), random, end))
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn find_end() -> usize {
    main_stack().map_or_else(|| bounds().1, |(_, functions, _)| functions)
}
#[cfg(not(all(any(target_os = "linux", target_os = "android"), not(miri))))]
fn find_end() -> usize {
    bounds().1
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn find() -> (usize, usize) {
    if let Some((low, _, end)) = main_stack() {
        return (low, end);
    }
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
    /// What functions have is inside, and all of it can be read. (Those of the
    /// main thread are tested in `opon/tests/main_thread.rs`.)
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

    /// What is worked out about the first thread's stack is what the system says.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_first_stack_ends_there() {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let Some(line) = maps.lines().find(|l| l.ends_with("[stack]")) else {
            return;
        };
        let (range, _) = line.split_once(' ').unwrap();
        let (start, end) = range.split_once('-').unwrap();
        let number = |text| usize::from_str_radix(text, 16).unwrap();
        let (low, functions, found) = super::first_stack().unwrap();
        assert_eq!(found, number(end), "{line}");
        assert!(low < number(start) && number(start) < functions && functions < found);
    }
}
