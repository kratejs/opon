//! Buffered files: what C's `FILE` is to quickjs-ng.

use std::os::fd::RawFd;
use std::process::Child;
use std::time::{Duration, Instant};

const BUFFER: usize = 64 << 10;
/// Output of `console.log` that is not for a terminal waits this long at most,
/// so that a loop of them is fast and a reader still sees them as they come.
const SOON: Duration = Duration::from_millis(5);

pub struct Stream {
    fd: RawFd,
    /// What was read and not yet taken: `input[taken..]`.
    input: Vec<u8>,
    taken: usize,
    output: Vec<u8>,
    can_read: bool,
    can_write: bool,
    /// Never closed: one of the three standard streams.
    is_standard: bool,
    is_terminal: Option<bool>,
    eof: bool,
    error: bool,
    /// The other end of a pipe from `popen`.
    child: Option<Child>,
    last_flush: Option<Instant>,
}

pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// The result of a system call, or minus the error number.
pub fn check(result: i64) -> i64 {
    if result == -1 {
        -(errno() as i64)
    } else {
        result
    }
}

/// Repeats a system call that a signal interrupted.
fn retry(mut f: impl FnMut() -> isize) -> isize {
    loop {
        let n = f();
        if n != -1 || errno() != libc::EINTR {
            return n;
        }
    }
}

/// Writes all of it, waiting if a non-blocking descriptor is full.
pub fn write_all(fd: RawFd, mut bytes: &[u8]) -> Result<(), i32> {
    while !bytes.is_empty() {
        // SAFETY: the pointer and length are those of a slice.
        let n = retry(|| unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) });
        if n < 0 {
            let error = errno();
            if error != libc::EAGAIN {
                return Err(error);
            }
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: one valid entry.
            unsafe { libc::poll(&mut poll, 1, -1) };
            continue;
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}

impl Stream {
    fn new(fd: RawFd, can_read: bool, can_write: bool) -> Stream {
        Stream {
            fd,
            input: Vec::new(),
            taken: 0,
            output: Vec::new(),
            can_read,
            can_write,
            is_standard: false,
            is_terminal: None,
            eof: false,
            error: false,
            child: None,
            last_flush: None,
        }
    }
    pub fn standard(fd: RawFd) -> Stream {
        let mut stream = Stream::new(fd, fd == 0, fd != 0);
        stream.is_standard = true;
        stream
    }

    /// `fopen`. The mode has been checked to consist of known letters.
    pub fn open(path: &std::ffi::CStr, mode: &str) -> Result<Stream, i32> {
        let update = mode.contains('+');
        let (access, create) = match mode.as_bytes().first() {
            Some(b'r') => (0, 0),
            Some(b'w') => (1, libc::O_CREAT | libc::O_TRUNC),
            Some(b'a') => (1, libc::O_CREAT | libc::O_APPEND),
            _ => return Err(libc::EINVAL),
        };
        let access = match (update, access) {
            (true, _) => libc::O_RDWR,
            (false, 0) => libc::O_RDONLY,
            _ => libc::O_WRONLY,
        };
        let exclusive = if mode.contains('x') { libc::O_EXCL } else { 0 };
        let flags = access | create | exclusive | libc::O_CLOEXEC;
        // SAFETY: a C string and plain numbers.
        let fd = unsafe { libc::open(path.as_ptr(), flags, 0o666) };
        if fd < 0 {
            return Err(errno());
        }
        Ok(Stream::new(
            fd,
            access != libc::O_WRONLY,
            access != libc::O_RDONLY,
        ))
    }

    /// `fdopen`
    pub fn from_fd(fd: RawFd, mode: &str) -> Result<Stream, i32> {
        let first = mode.as_bytes().first();
        if !matches!(first, Some(b'r' | b'w' | b'a')) {
            return Err(libc::EINVAL);
        }
        // SAFETY: plain numbers.
        if unsafe { libc::fcntl(fd, libc::F_GETFL) } == -1 {
            return Err(errno());
        }
        let update = mode.contains('+');
        Ok(Stream::new(
            fd,
            update || first == Some(&b'r'),
            update || first != Some(&b'r'),
        ))
    }

    /// `popen`
    pub fn from_child(mut child: Child, fd: RawFd, is_input: bool) -> Stream {
        // The descriptor is the stream's now.
        std::mem::forget(child.stdin.take());
        std::mem::forget(child.stdout.take());
        let mut stream = Stream::new(fd, is_input, !is_input);
        stream.child = Some(child);
        stream
    }

    pub fn fd(&self) -> RawFd {
        self.fd
    }
    pub fn is_standard(&self) -> bool {
        self.is_standard
    }
    pub fn at_eof(&self) -> bool {
        self.eof
    }
    pub fn has_error(&self) -> bool {
        self.error
    }
    pub fn clear_error(&mut self) {
        (self.eof, self.error) = (false, false);
    }
    pub fn is_terminal(&mut self) -> bool {
        let fd = self.fd;
        // SAFETY: a plain number.
        *self
            .is_terminal
            .get_or_insert_with(|| unsafe { libc::isatty(fd) } == 1)
    }

    // --- Writing ------------------------------------------------------------------

    /// Puts bytes into the buffer. Returns how many were taken.
    pub fn write(&mut self, bytes: &[u8]) -> usize {
        if !self.can_write {
            self.error = true;
            return 0;
        }
        self.forget_input();
        if self.output.len() + bytes.len() > BUFFER {
            if !self.flush() {
                return 0;
            }
            if bytes.len() >= BUFFER {
                let result = write_all(self.fd, bytes);
                self.error |= result.is_err();
                return if result.is_ok() { bytes.len() } else { 0 };
            }
        }
        self.output.extend_from_slice(bytes);
        // As C's: the error stream has no buffer, terminals get whole lines.
        if self.is_standard && (self.fd == 2 || bytes.contains(&b'\n') && self.is_terminal()) {
            self.flush();
        }
        bytes.len()
    }

    /// As `write`, for output that should be seen soon.
    pub fn write_soon(&mut self, bytes: &[u8]) {
        self.write(bytes);
        if self.output.is_empty() {
            return;
        }
        if self.is_terminal() || self.last_flush.is_none_or(|t| t.elapsed() > SOON) {
            self.flush();
        }
    }

    /// Returns false if that failed.
    pub fn flush(&mut self) -> bool {
        if self.output.is_empty() {
            return true;
        }
        let result = write_all(self.fd, &self.output);
        self.output.clear();
        self.last_flush = Some(Instant::now());
        self.error |= result.is_err();
        result.is_ok()
    }

    /// Moves back to where the program has read to.
    fn forget_input(&mut self) {
        let unread = self.input.len() - self.taken;
        if unread > 0 {
            // SAFETY: plain numbers. Fails for pipes, which have no position.
            unsafe { libc::lseek(self.fd, -(unread as libc::off_t), libc::SEEK_CUR) };
        }
        self.input.clear();
        self.taken = 0;
    }

    // --- Reading ------------------------------------------------------------------

    fn read_raw(&mut self, ptr: *mut u8, len: usize) -> usize {
        // SAFETY: the callers pass room for `len` bytes.
        let n = retry(|| unsafe { libc::read(self.fd, ptr.cast(), len) });
        match n {
            0 => self.eof = true,
            n if n < 0 => self.error = true,
            _ => return n as usize,
        }
        0
    }

    /// The unread part of the buffer, filled if it was empty. Empty at the
    /// end or after an error.
    fn available(&mut self) -> &[u8] {
        if self.taken == self.input.len() {
            self.taken = 0;
            self.input.clear();
            if !self.can_read {
                self.error = true;
                return &[];
            }
            self.flush();
            self.input.reserve(BUFFER);
            let ptr = self.input.as_mut_ptr();
            let n = self.read_raw(ptr, BUFFER);
            // SAFETY: `n` bytes were written there.
            unsafe { self.input.set_len(n) };
        }
        &self.input[self.taken..]
    }

    /// Reads until there are `len` bytes, the end, or an error.
    ///
    /// # Safety
    /// `ptr` is valid for writes of `len` bytes.
    pub unsafe fn read(&mut self, ptr: *mut u8, len: usize) -> usize {
        let mut done = 0;
        while done < len {
            let left = len - done;
            // SAFETY: inside the range that the caller vouches for.
            let to = unsafe { ptr.add(done) };
            let n = if self.taken == self.input.len() && left >= BUFFER && self.can_read {
                self.flush();
                self.read_raw(to, left)
            } else {
                let available = self.available();
                let n = available.len().min(left);
                // SAFETY: as above; the buffer is elsewhere.
                unsafe { available.as_ptr().copy_to_nonoverlapping(to, n) };
                self.taken += n;
                n
            };
            if n == 0 {
                break;
            }
            done += n;
        }
        done
    }

    pub fn read_byte(&mut self) -> Option<u8> {
        let byte = *self.available().first()?;
        self.taken += 1;
        Some(byte)
    }

    /// Up to `max` bytes, or all there are.
    pub fn read_up_to(&mut self, max: usize) -> Vec<u8> {
        let mut out = Vec::new();
        while out.len() < max {
            let left = max - out.len();
            let available = self.available();
            let n = available.len().min(left);
            if n == 0 {
                break;
            }
            out.extend_from_slice(&available[..n]);
            self.taken += n;
        }
        out
    }

    /// A line without its end; `None` when there are no more.
    pub fn read_line(&mut self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut is_empty = true;
        loop {
            let available = self.available();
            if available.is_empty() {
                return (!is_empty).then_some(out);
            }
            is_empty = false;
            if let Some(end) = available.iter().position(|&b| b == b'\n') {
                out.extend_from_slice(&available[..end]);
                self.taken += end + 1;
                return Some(out);
            }
            out.extend_from_slice(available);
            self.taken = self.input.len();
        }
    }

    // --- Position -----------------------------------------------------------------

    pub fn tell(&mut self) -> i64 {
        // SAFETY: plain numbers.
        let position = unsafe { libc::lseek(self.fd, 0, libc::SEEK_CUR) } as i64;
        if position == -1 {
            return -1;
        }
        position - (self.input.len() - self.taken) as i64 + self.output.len() as i64
    }

    /// Returns 0 or minus the error number.
    pub fn seek(&mut self, offset: i64, whence: i32) -> i32 {
        if !self.flush() {
            return -libc::EIO;
        }
        self.forget_input();
        // SAFETY: plain numbers.
        if unsafe { libc::lseek(self.fd, offset as libc::off_t, whence) } == -1 {
            return -errno();
        }
        self.eof = false;
        0
    }

    /// `fclose` or `pclose`: 0, the status of the child, or minus the error
    /// number.
    pub fn close(&mut self) -> i32 {
        if self.fd < 0 {
            return -libc::EBADF;
        }
        let flushed = self.flush();
        // SAFETY: the descriptor belongs to the stream.
        let closed = if unsafe { libc::close(self.fd) } == 0 {
            0
        } else {
            -errno()
        };
        self.fd = -1;
        if let Some(mut child) = self.child.take() {
            use std::os::unix::process::ExitStatusExt;
            return match child.wait() {
                Ok(status) => status.into_raw(),
                Err(error) => -error.raw_os_error().unwrap_or(libc::ECHILD),
            };
        }
        if flushed { closed } else { -libc::EIO }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.is_standard {
            self.flush();
        } else if self.fd >= 0 {
            self.close();
        }
    }
}
