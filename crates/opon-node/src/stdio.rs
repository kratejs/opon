//! Writing to the standard streams from the native side.

use crate::uv;
use opon_vm::Runtime;

/// Writes everything, waiting where the descriptor does not block. Returns 0
/// or an error of libuv.
pub fn write_all(fd: i32, mut bytes: &[u8]) -> i32 {
    while !bytes.is_empty() {
        // SAFETY: a valid slice.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if n >= 0 {
            bytes = &bytes[n as usize..];
            continue;
        }
        match -uv::last_error() {
            libc::EINTR => {}
            libc::EAGAIN => {
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: one valid entry.
                unsafe { libc::poll(&mut poll, 1, -1) };
            }
            errno => return -errno,
        }
    }
    0
}

pub fn write_stderr(_: &mut Runtime, bytes: &[u8]) {
    write_all(2, bytes);
}

/// Before the process ends: gives the terminal back as it was.
pub fn finish(_: &mut Runtime) {
    crate::bindings::tty_wrap::restore();
}
