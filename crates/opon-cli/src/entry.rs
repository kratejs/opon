//! Where the process starts.
//!
//! Before `main`, Rust's library looks for the end of the main thread's stack,
//! to print a message when it overflows. For that the C library reads and parses
//! a list of all mappings, which takes a quarter of a megabyte of its code and
//! data into every process. The engine has limits of its own for the stack. So
//! on Linux the C library calls the command directly.

#[unsafe(no_mangle)]
extern "C" fn main(_: libc::c_int, _: *const *const libc::c_char) -> libc::c_int {
    open_standard_files();
    super::start();
    // Writes out what is buffered, as the end of Rust's `main` does.
    std::process::exit(0)
}

/// Makes sure that the first three descriptors are open, as Rust does: a file
/// that is opened later must not become the standard output.
fn open_standard_files() {
    for descriptor in 0..3 {
        // SAFETY: neither call touches memory of ours. The lowest descriptor
        // that is free is this one, as those below are open.
        unsafe {
            if libc::fcntl(descriptor, libc::F_GETFD) == -1 {
                libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
            }
        }
    }
}
