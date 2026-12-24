//! Child processes with limits, and waiting for them without extra threads.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// How much of the end of stderr is kept.
const STDERR_TAIL: usize = 64 << 10;
/// How often memory use is looked at.
const MEMORY_CHECK: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    /// Resident memory in bytes, polled. Works with engines that reserve lots
    /// of address space, but only on Linux.
    pub rss: Option<u64>,
    /// `RLIMIT_AS` in bytes.
    pub address_space: Option<u64>,
}

/// A program and its leading arguments.
#[derive(Clone, Debug)]
pub struct CommandLine(Vec<String>);

impl CommandLine {
    /// Takes the path of an existing file as it is, and splits anything else
    /// into words at spaces outside of quotes.
    pub fn parse(text: &str) -> Result<CommandLine, String> {
        if Path::new(text).is_file() {
            return Ok(CommandLine(vec![text.to_owned()]));
        }
        let mut words = Vec::new();
        let mut word: Option<String> = None;
        let mut quote = None;
        for c in text.chars() {
            match (quote, c) {
                (Some(q), _) if c == q => quote = None,
                (None, '"' | '\'') => {
                    quote = Some(c);
                    word.get_or_insert_default();
                }
                (None, c) if c.is_whitespace() => words.extend(word.take()),
                _ => word.get_or_insert_default().push(c),
            }
        }
        if quote.is_some() {
            return Err(format!("unbalanced quote in: {text}"));
        }
        words.extend(word);
        if words.is_empty() {
            return Err("empty command".to_owned());
        }
        Ok(CommandLine(words))
    }

    pub fn command(&self) -> Command {
        let program = Path::new(&self.0[0]);
        let mut command = Command::new(program);
        command.args(&self.0[1..]);
        command
    }
}

/// Why [`Process::wait`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The caller has seen enough output.
    Done,
    /// The process has closed its output, most likely by dying.
    Closed,
    TimedOut,
    /// With the resident size in bytes.
    OverMemory(u64),
}

/// A running child. Killed when dropped, along with its process group.
pub struct Process {
    child: Child,
    pub stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    stderr: Option<ChildStderr>,
    /// What has been read from stdout. The caller may take from it.
    pub output: Vec<u8>,
    errors: VecDeque<u8>,
    limits: Limits,
}

impl Process {
    pub fn spawn(mut command: Command, limits: Limits, with_stdin: bool) -> io::Result<Process> {
        command
            .stdin(if with_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        // SAFETY: the closure only makes async-signal-safe system calls.
        unsafe {
            command.pre_exec(move || {
                set_limit(libc::RLIMIT_CORE, 0)?;
                if let Some(bytes) = limits.address_space {
                    set_limit(libc::RLIMIT_AS, bytes)?;
                }
                // Being in its own process group, the child would survive a
                // Ctrl-C of the runner. "Parent" means the spawning thread,
                // which owns this `Process` and so outlives the child.
                #[cfg(target_os = "linux")]
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let process = Process {
            child,
            stdin,
            stdout,
            stderr: Some(stderr),
            output: Vec::new(),
            errors: VecDeque::new(),
            limits,
        };
        set_nonblocking(process.stdout.as_raw_fd())?;
        if let Some(stderr) = &process.stderr {
            set_nonblocking(stderr.as_raw_fd())?;
        }
        Ok(process)
    }

    /// Reads output until `done` accepts it or something else happens.
    pub fn wait(
        &mut self,
        deadline: Instant,
        mut done: impl FnMut(&[u8]) -> bool,
    ) -> io::Result<Event> {
        let mut next_check = Instant::now() + MEMORY_CHECK;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(Event::TimedOut);
            }
            let mut until = deadline;
            if let Some(limit) = self.limits.rss {
                if now >= next_check {
                    next_check = now + MEMORY_CHECK;
                    if let Some(rss) = resident_bytes(self.child.id()).filter(|rss| *rss > limit) {
                        return Ok(Event::OverMemory(rss));
                    }
                }
                until = until.min(next_check);
            }
            if self.poll(until - now)? {
                let open = read_available(&mut self.stdout, &mut self.output)?;
                if done(&self.output) {
                    return Ok(Event::Done);
                }
                if !open {
                    return Ok(Event::Closed);
                }
            }
        }
    }

    /// Waits for output, and drains stderr. Tells whether stdout has something
    /// to read, be it its end.
    fn poll(&mut self, timeout: Duration) -> io::Result<bool> {
        let entry = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // A negative descriptor is ignored.
        let stderr = self.stderr.as_ref().map_or(-1, |s| s.as_raw_fd());
        let mut fds = [entry(self.stdout.as_raw_fd()), entry(stderr)];
        // Rounded up, so as not to spin during the last millisecond.
        let millis = i32::try_from(timeout.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
        // SAFETY: `fds` is valid for the call and its length is given.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(error);
        }
        let [out, err] = fds.map(|fd| fd.revents != 0);
        if err {
            self.drain_errors()?;
        }
        Ok(out)
    }

    fn drain_errors(&mut self) -> io::Result<()> {
        if let Some(stderr) = &mut self.stderr {
            let mut bytes = Vec::new();
            if !read_available(stderr, &mut bytes)? {
                self.stderr = None;
            }
            self.errors.extend(bytes);
            let excess = self.errors.len().saturating_sub(STDERR_TAIL);
            self.errors.drain(..excess);
        }
        Ok(())
    }

    /// Whether the process has closed stdout. Does not wait.
    pub fn is_closed(&mut self) -> io::Result<bool> {
        Ok(self.poll(Duration::ZERO)? && !read_available(&mut self.stdout, &mut self.output)?)
    }

    /// The end of what was written to stderr since the last call.
    pub fn take_errors(&mut self) -> String {
        // A failed read only means less to show.
        let _ = self.drain_errors();
        let text = String::from_utf8_lossy(self.errors.make_contiguous()).into_owned();
        self.errors.clear();
        text
    }

    /// The status of a process that has closed its output, which should be
    /// about to end. If it does not end, it is killed and there is no status.
    pub fn finish(&mut self, patience: Duration) -> io::Result<Option<ExitStatus>> {
        let deadline = Instant::now() + patience;
        let mut pause = Duration::from_micros(50);
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                self.kill();
                return Ok(None);
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(5));
        }
    }

    pub fn kill(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            // SAFETY: plain system call. The child has not been waited for, so
            // its process group still exists and is ours.
            unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Reads until there is nothing more for now (`true`) or for good (`false`).
fn read_available(source: &mut impl Read, into: &mut Vec<u8>) -> io::Result<bool> {
    let mut buffer = [0; 16 << 10];
    loop {
        match source.read(&mut buffer) {
            Ok(0) => return Ok(false),
            Ok(n) => {
                into.extend_from_slice(&buffer[..n]);
                // Come back later rather than read a babbling child forever.
                if n < buffer.len() || into.len() > 1 << 20 {
                    return Ok(true);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain system calls on a descriptor the caller owns.
    let result = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK)
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
type Resource = libc::__rlimit_resource_t;
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
type Resource = libc::c_int;

fn set_limit(resource: Resource, value: u64) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: value as libc::rlim_t,
        rlim_max: value as libc::rlim_t,
    };
    // SAFETY: `limit` is valid for the call.
    if unsafe { libc::setrlimit(resource, &limit) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn resident_bytes(pid: u32) -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: u64 = statm.split(' ').nth(1)?.parse().ok()?;
    // SAFETY: plain query.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages * u64::try_from(page_size).ok()?)
}

/// "SIGSEGV" or "exit code 3".
pub fn describe_status(status: Option<ExitStatus>) -> String {
    let Some(status) = status else {
        return "closed its output without exiting".to_owned();
    };
    match (status.signal(), status.code()) {
        (Some(signal), _) => signal_name(signal),
        (None, Some(code)) => format!("exit code {code}"),
        (None, None) => status.to_string(),
    }
}

fn signal_name(signal: i32) -> String {
    let name = match signal {
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGILL => "SIGILL",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGSYS => "SIGSYS",
        libc::SIGTERM => "SIGTERM",
        libc::SIGTRAP => "SIGTRAP",
        _ => return format!("signal {signal}"),
    };
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines() {
        let parse = |text: &str| CommandLine::parse(text).map(|c| c.0);
        assert_eq!(
            parse("a  b 'c d' e\"f g\" ''").unwrap(),
            ["a", "b", "c d", "ef g", ""]
        );
        assert!(parse(" ").is_err());
        assert!(parse("a 'b").is_err());
    }

    fn sh(script: &str, limits: Limits) -> Process {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        Process::spawn(command, limits, false).unwrap()
    }

    fn soon(millis: u64) -> Instant {
        Instant::now() + Duration::from_millis(millis)
    }

    #[test]
    fn output_and_status() {
        let mut p = sh("echo out; echo err >&2; exit 3", Limits::default());
        assert_eq!(p.wait(soon(5000), |_| false).unwrap(), Event::Closed);
        let status = p.finish(Duration::from_secs(5)).unwrap();
        assert_eq!(describe_status(status), "exit code 3");
        assert_eq!(p.output, b"out\n");
        assert_eq!(p.take_errors(), "err\n");
    }

    #[test]
    fn timeout_kills_the_group() {
        let mut p = sh("sleep 100 & echo $!; wait", Limits::default());
        assert_eq!(
            p.wait(soon(5000), |o| o.ends_with(b"\n")).unwrap(),
            Event::Done
        );
        let grandchild: i32 = String::from_utf8_lossy(&p.output).trim().parse().unwrap();
        assert_eq!(p.wait(soon(20), |_| false).unwrap(), Event::TimedOut);
        p.kill();
        // It is now a zombie or gone; either way it stops running.
        let state = || {
            std::fs::read_to_string(format!("/proc/{grandchild}/stat"))
                .ok()
                .filter(|s| !s.contains(") Z"))
        };
        let deadline = soon(5000);
        while state().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(state(), None);
    }

    #[test]
    fn signals() {
        let mut p = sh("kill -SEGV $$", Limits::default());
        assert_eq!(p.wait(soon(5000), |_| false).unwrap(), Event::Closed);
        let status = p.finish(Duration::from_secs(5)).unwrap();
        assert_eq!(describe_status(status), "SIGSEGV");
    }
}
