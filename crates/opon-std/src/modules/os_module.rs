//! `qjs:os`: system calls. They return minus the error number when they fail,
//! or a pair of a result and an error number.

use super::{Export, Exports, function, with_magic};
use crate::event_loop::signal_arrived;
use crate::file::{check, errno};
use crate::host::{FdHandler, array_buffer, array_of, host, text_value, to_c_string, to_int64};
use crate::{exec, timers, worker};
use opon_vm::function::is_callable;
use opon_vm::shape::attr;
use opon_vm::{Args, List, Result, Runtime, Value};
use std::ffi::{CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;

macro_rules! constants {
    ($($name:ident)*) => { [$((stringify!($name), Export::Int(libc::$name as i64))),*] };
}

const PLATFORM: &str = match std::env::consts::OS.as_bytes() {
    b"macos" | b"ios" => "darwin",
    b"linux" | b"android" => "linux",
    b"freebsd" => "freebsd",
    b"netbsd" => "netbsd",
    b"openbsd" => "openbsd",
    _ => "unknown",
};

const FUNCTIONS: [(&str, Export); 48] = [
    ("open", function(open, 2)),
    ("close", function(close, 1)),
    ("seek", function(seek, 3)),
    ("read", with_magic(read_write, 4, 0)),
    ("write", with_magic(read_write, 4, 1)),
    ("isatty", function(isatty, 1)),
    ("ttyGetWinSize", function(tty_get_win_size, 1)),
    ("ttySetRaw", function(tty_set_raw, 1)),
    ("remove", function(remove, 1)),
    ("rename", function(rename, 2)),
    ("setReadHandler", with_magic(set_handler, 2, 0)),
    ("setWriteHandler", with_magic(set_handler, 2, 1)),
    ("signal", function(signal, 2)),
    ("cputime", function(cputime, 0)),
    ("exePath", function(exe_path, 0)),
    ("now", function(now, 0)),
    ("setTimeout", with_magic(timers::os_set_timeout, 2, 0)),
    ("setInterval", with_magic(timers::os_set_timeout, 2, 1)),
    ("clearTimeout", function(timers::os_clear_timeout, 1)),
    ("clearInterval", function(timers::os_clear_timeout, 1)),
    ("sleepAsync", function(timers::os_sleep_async, 1)),
    ("platform", Export::Text(PLATFORM)),
    ("getcwd", function(getcwd, 0)),
    ("chdir", function(chdir, 1)),
    ("mkdir", function(mkdir, 1)),
    ("readdir", function(readdir, 1)),
    ("mkdtemp", with_magic(make_temporary, 0, DIRECTORY)),
    ("mkstemp", with_magic(make_temporary, 0, FILE)),
    ("stat", with_magic(stat, 1, 0)),
    ("lstat", with_magic(stat, 1, 1)),
    ("utimes", function(utimes, 3)),
    ("sleep", function(sleep, 1)),
    ("realpath", function(realpath, 1)),
    ("symlink", function(symlink, 2)),
    ("readlink", function(readlink, 1)),
    ("exec", function(exec::exec, 1)),
    ("getpid", function(getpid, 0)),
    ("waitpid", function(waitpid, 2)),
    ("pipe", function(pipe, 0)),
    ("kill", function(kill, 2)),
    ("dup", function(dup, 1)),
    ("dup2", function(dup2, 2)),
    ("Worker", Export::Make(worker::constructor)),
    ("WNOHANG", Export::Int(libc::WNOHANG as i64)),
    ("S_IFSOCK", Export::Int(libc::S_IFSOCK as i64)),
    ("S_IFLNK", Export::Int(libc::S_IFLNK as i64)),
    ("S_ISGID", Export::Int(libc::S_ISGID as i64)),
    ("S_ISUID", Export::Int(libc::S_ISUID as i64)),
];
const CONSTANTS: [(&str, Export); 30] = constants! {
    O_RDONLY O_WRONLY O_RDWR O_APPEND O_CREAT O_EXCL O_TRUNC
    SIGINT SIGABRT SIGFPE SIGILL SIGSEGV SIGTERM SIGQUIT SIGPIPE SIGALRM SIGUSR1 SIGUSR2
    SIGCHLD SIGCONT SIGSTOP SIGTSTP SIGTTIN SIGTTOU
    S_IFMT S_IFIFO S_IFCHR S_IFDIR S_IFBLK S_IFREG
};

pub(super) const EXPORTS: Exports = &{
    const NONE: (&str, Export) = ("", Export::Int(0));
    let mut all = [NONE; FUNCTIONS.len() + CONSTANTS.len()];
    let mut i = 0;
    while i < FUNCTIONS.len() {
        all[i] = FUNCTIONS[i];
        i += 1;
    }
    while i < all.len() {
        all[i] = CONSTANTS[i - FUNCTIONS.len()];
        i += 1;
    }
    all
};
/// `[result, errorNumber]`
fn pair(rt: &mut Runtime, value: Value, error: i32) -> Result {
    Ok(array_of(rt, &[value, error.into()]))
}
fn path_pair(rt: &mut Runtime, path: std::io::Result<impl AsRef<OsStr>>) -> Result {
    match path {
        Ok(path) => {
            let path = text_value(rt, path.as_ref().as_bytes());
            pair(rt, path, 0)
        }
        Err(error) => {
            let empty = rt.empty_string().into();
            pair(rt, empty, error_number(&error))
        }
    }
}
fn error_number(error: &std::io::Error) -> i32 {
    error.raw_os_error().unwrap_or(libc::EIO)
}
/// 0, or minus the error number.
fn status(result: std::io::Result<()>) -> Result {
    Ok(result.map_or_else(|e| -error_number(&e), |()| 0).into())
}
fn number(n: i64) -> Result {
    Ok(Value::number(n as f64))
}
fn path(text: &CStr) -> &Path {
    Path::new(OsStr::from_bytes(text.to_bytes()))
}

// --- Descriptors ------------------------------------------------------------------

fn open(rt: &mut Runtime, args: &Args) -> Result {
    let path = to_c_string(rt, args.get(0))?;
    let flags = rt.to_int32(args.get(1))?;
    let mode = match args.get(2) {
        Value::UNDEFINED => 0o666,
        value => rt.to_int32(value)?,
    };
    // SAFETY: a C string and plain numbers.
    number(check(
        unsafe { libc::open(path.as_ptr(), flags, mode) } as i64
    ))
}

fn close(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    // SAFETY: a plain number. Closing what Rust code uses is up to the program,
    // as in C.
    number(check(unsafe { libc::close(fd) } as i64))
}

fn seek(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    let position = to_int64(rt, args.get(1))?;
    let whence = rt.to_int32(args.get(2))?;
    // SAFETY: plain numbers.
    let result = check(unsafe { libc::lseek(fd, position as libc::off_t, whence) } as i64);
    if args.get(1).is_bigint() {
        return Ok(opon_vm::bigint::from_i64(rt, result));
    }
    number(result)
}

fn read_write(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    let position = rt.to_index(args.get(2))? as usize;
    let length = rt.to_index(args.get(3))? as usize;
    let (ptr, size) = array_buffer(rt, args.get(1))?;
    if position.checked_add(length).is_none_or(|end| end > size) {
        return rt.throw_range("read/write array buffer overflow");
    }
    let ptr = ptr.wrapping_add(position);
    if args.magic() != 0 {
        host(rt).stdout.borrow_mut().flush();
        // SAFETY: inside the buffer.
        return number(check(unsafe { libc::write(fd, ptr.cast(), length) } as i64));
    }
    if args
        .get(1)
        .as_object()
        .is_some_and(opon_vm::typed_array::is_immutable)
    {
        return rt.throw_type("ArrayBuffer is immutable");
    }
    if fd == 0 {
        host(rt).stdout.borrow_mut().flush();
    }
    // SAFETY: inside the buffer, which is not used meanwhile.
    number(check(unsafe { libc::read(fd, ptr.cast(), length) } as i64))
}

fn isatty(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    // SAFETY: a plain number.
    Ok((unsafe { libc::isatty(fd) } == 1).into())
}

fn dup(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    // SAFETY: a plain number.
    number(check(unsafe { libc::dup(fd) } as i64))
}
fn dup2(rt: &mut Runtime, args: &Args) -> Result {
    let (from, to) = (rt.to_int32(args.get(0))?, rt.to_int32(args.get(1))?);
    host(rt).flush_all();
    // SAFETY: plain numbers.
    number(check(unsafe { libc::dup2(from, to) } as i64))
}

fn pipe(rt: &mut Runtime, _: &Args) -> Result {
    let mut fds = [0; 2];
    // SAFETY: room for two descriptors.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
        return Ok(Value::NULL);
    }
    Ok(array_of(rt, &[fds[0].into(), fds[1].into()]))
}

// --- Terminals --------------------------------------------------------------------

/// Columns and rows, if that is known.
pub fn terminal_size(fd: i32) -> Option<(u16, u16)> {
    // SAFETY: all zeros is a valid value, which the call may fill in.
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        let known = libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) == 0;
        (known && size.ws_col >= 4 && size.ws_row >= 4).then_some((size.ws_col, size.ws_row))
    }
}

fn tty_get_win_size(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    Ok(match terminal_size(fd) {
        Some((columns, rows)) => array_of(rt, &[(columns as i32).into(), (rows as i32).into()]),
        None => Value::NULL,
    })
}

/// The settings a terminal had before the first `set_raw`. Terminals belong to
/// the process, and so does this.
static ORIGINAL: Mutex<Option<(i32, libc::termios)>> = Mutex::new(None);

/// Lets the program see every key; with `signals`, those like Ctrl-C still
/// interrupt it. Returns false if this is no terminal.
pub fn set_raw(fd: i32, signals: bool) -> bool {
    // SAFETY: all zeros is a valid value, which the call fills in.
    let mut settings: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: a valid pointer.
    if unsafe { libc::tcgetattr(fd, &mut settings) } != 0 {
        return false;
    }
    ORIGINAL.lock().unwrap().get_or_insert((fd, settings));
    settings.c_iflag &= !(libc::IGNBRK
        | libc::BRKINT
        | libc::PARMRK
        | libc::ISTRIP
        | libc::INLCR
        | libc::IGNCR
        | libc::ICRNL
        | libc::IXON);
    settings.c_oflag |= libc::OPOST;
    settings.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::IEXTEN);
    if !signals {
        settings.c_lflag &= !libc::ISIG;
    }
    settings.c_cflag &= !(libc::CSIZE | libc::PARENB);
    settings.c_cflag |= libc::CS8;
    settings.c_cc[libc::VMIN] = 1;
    settings.c_cc[libc::VTIME] = 0;
    // SAFETY: a valid pointer.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &settings) == 0 }
}

/// Undoes `set_raw`. Called when the program ends.
pub fn restore_terminal() {
    if let Ok(mut original) = ORIGINAL.lock()
        && let Some((fd, settings)) = original.take()
    {
        // SAFETY: a valid pointer.
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &settings) };
    }
}

fn tty_set_raw(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    set_raw(fd, true);
    Ok(Value::UNDEFINED)
}

// --- Handlers ---------------------------------------------------------------------

fn set_handler(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    let function = args.get(1);
    if !function.is_null() && !is_callable(function) {
        return rt.throw_type("not a function");
    }
    let mut host = host(rt);
    let handlers = &mut host.fd_handlers;
    let at = match handlers.iter().position(|h| h.fd == fd) {
        Some(at) => at,
        None if function.is_null() => return Ok(Value::UNDEFINED),
        None => {
            handlers.push(FdHandler {
                fd,
                read: Value::NULL,
                write: Value::NULL,
            });
            handlers.len() - 1
        }
    };
    let handler = &mut handlers[at];
    *(if args.magic() == 0 {
        &mut handler.read
    } else {
        &mut handler.write
    }) = function;
    if handler.read.is_null() && handler.write.is_null() {
        handlers.remove(at);
    }
    Ok(Value::UNDEFINED)
}

/// `signal(number, function)`: null is the system's default, undefined
/// ignores the signal.
fn signal(rt: &mut Runtime, args: &Args) -> Result {
    if host(rt).parent.is_some() {
        return rt.throw_type("signal handler can only be set in the main thread");
    }
    let signal = rt.to_uint32(args.get(0))?;
    if signal >= 64 {
        return rt.throw_range("invalid signal number");
    }
    let signal = signal as i32;
    let function = args.get(1);
    if !function.is_nullish() && !is_callable(function) {
        return rt.throw_type("not a function");
    }
    let mut host = host(rt);
    host.signals.retain(|s| s.0 != signal);
    let handler = match function {
        Value::NULL => libc::SIG_DFL,
        Value::UNDEFINED => libc::SIG_IGN,
        _ => {
            host.signals.push((signal, function));
            signal_arrived as *const () as libc::sighandler_t
        }
    };
    // SAFETY: the handler does only what one may do.
    unsafe { libc::signal(signal, handler) };
    Ok(Value::UNDEFINED)
}

// --- Time -------------------------------------------------------------------------

fn cputime(_: &mut Runtime, _: &Args) -> Result {
    // SAFETY: all zeros is a valid value, which the call fills in.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    number(usage.ru_utime.tv_sec as i64 * 1_000_000 + usage.ru_utime.tv_usec as i64)
}

/// Microseconds from some fixed moment, the same for every thread.
fn now(_: &mut Runtime, _: &Args) -> Result {
    // SAFETY: all zeros is a valid value, which the call fills in.
    let time = unsafe {
        let mut time: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time);
        time
    };
    number(time.tv_sec as i64 * 1_000_000 + time.tv_nsec as i64 / 1000)
}

fn sleep(rt: &mut Runtime, args: &Args) -> Result {
    let ms = to_int64(rt, args.get(0))?.max(0);
    host(rt).stdout.borrow_mut().flush();
    let time = libc::timespec {
        tv_sec: (ms / 1000) as libc::time_t,
        tv_nsec: (ms % 1000 * 1_000_000) as _,
    };
    // SAFETY: a valid pointer. A signal ends it early, which the caller sees.
    number(check(
        unsafe { libc::nanosleep(&time, std::ptr::null_mut()) } as i64,
    ))
}

// --- The file system --------------------------------------------------------------

fn remove(rt: &mut Runtime, args: &Args) -> Result {
    let path = to_c_string(rt, args.get(0))?;
    // SAFETY: a C string.
    number(check(unsafe { libc::remove(path.as_ptr()) } as i64))
}
fn rename(rt: &mut Runtime, args: &Args) -> Result {
    let (from, to) = (to_c_string(rt, args.get(0))?, to_c_string(rt, args.get(1))?);
    status(std::fs::rename(path(&from), path(&to)))
}
fn exe_path(rt: &mut Runtime, _: &Args) -> Result {
    Ok(match std::env::current_exe() {
        Ok(path) => text_value(rt, path.as_os_str().as_bytes()),
        Err(_) => Value::UNDEFINED,
    })
}
fn getcwd(rt: &mut Runtime, _: &Args) -> Result {
    path_pair(rt, std::env::current_dir())
}
fn chdir(rt: &mut Runtime, args: &Args) -> Result {
    let target = to_c_string(rt, args.get(0))?;
    status(std::env::set_current_dir(path(&target)))
}
fn mkdir(rt: &mut Runtime, args: &Args) -> Result {
    let mode = if args.len() >= 2 {
        rt.to_int32(args.get(1))?
    } else {
        0o777
    };
    let path = to_c_string(rt, args.get(0))?;
    // SAFETY: a C string and a plain number.
    number(check(
        unsafe { libc::mkdir(path.as_ptr(), mode as libc::mode_t) } as i64,
    ))
}

fn readdir(rt: &mut Runtime, args: &Args) -> Result {
    let directory = to_c_string(rt, args.get(0))?;
    let mut names = List::new(rt);
    let mut error = 0;
    match std::fs::read_dir(path(&directory)) {
        Ok(entries) => {
            // Rust leaves these out, C does not.
            for name in [&b"."[..], b".."] {
                let name = text_value(rt, name);
                names.push(rt, name);
            }
            for entry in entries {
                match entry {
                    Ok(entry) => {
                        let name = text_value(rt, entry.file_name().as_bytes());
                        names.push(rt, name);
                    }
                    Err(e) => {
                        error = error_number(&e);
                        break;
                    }
                }
            }
        }
        Err(e) => error = error_number(&e),
    }
    let names = names.into_array(rt).into();
    pair(rt, names, error)
}

const DIRECTORY: i32 = 0;
const FILE: i32 = 1;

fn make_temporary(rt: &mut Runtime, args: &Args) -> Result {
    let mut template = match args.is_empty() {
        true => b"tmpXXXXXX".to_vec(),
        false => to_c_string(rt, args.get(0))?.into_bytes(),
    };
    if !template.ends_with(b"XXXXXX") {
        template.extend_from_slice(b"XXXXXX");
    }
    let template = CString::new(template).expect("checked above").into_raw();
    // SAFETY: a writable C string that ends with the six letters. Its length
    // does not change, so it can be taken back.
    let (name, result) = unsafe {
        let result = if args.magic() == FILE {
            check(libc::mkstemp(template) as i64) as i32
        } else if libc::mkdtemp(template).is_null() {
            -errno()
        } else {
            0
        };
        (CString::from_raw(template), result)
    };
    let name = text_value(rt, name.as_bytes());
    pair(rt, name, result)
}

fn stat(rt: &mut Runtime, args: &Args) -> Result {
    use std::os::unix::fs::MetadataExt;
    let name = to_c_string(rt, args.get(0))?;
    let is_lstat = args.magic() != 0;
    let metadata = if is_lstat {
        std::fs::symlink_metadata(path(&name))
    } else {
        std::fs::metadata(path(&name))
    };
    let m = match metadata {
        Ok(metadata) => metadata,
        Err(error) => return pair(rt, Value::NULL, error_number(&error)),
    };
    let ms = |seconds: i64, nanoseconds: i64| (seconds * 1000 + nanoseconds / 1_000_000) as f64;
    let o = rt.new_object();
    for (name, value) in [
        ("dev", m.dev() as f64),
        ("ino", m.ino() as f64),
        ("mode", m.mode() as f64),
        ("nlink", m.nlink() as f64),
        ("uid", m.uid() as f64),
        ("gid", m.gid() as f64),
        ("rdev", m.rdev() as f64),
        ("size", m.size() as f64),
        ("blocks", m.blocks() as f64),
        ("atime", ms(m.atime(), m.atime_nsec())),
        ("mtime", ms(m.mtime(), m.mtime_nsec())),
        ("ctime", ms(m.ctime(), m.ctime_nsec())),
    ] {
        rt.define_builtin(o, name, Value::number(value), attr::ALL);
    }
    pair(rt, o.into(), 0)
}

fn utimes(rt: &mut Runtime, args: &Args) -> Result {
    let mut time = |i| -> Result<libc::timeval> {
        let ms = to_int64(rt, args.get(i))?;
        Ok(libc::timeval {
            tv_sec: ms.div_euclid(1000) as libc::time_t,
            tv_usec: (ms.rem_euclid(1000) * 1000) as libc::suseconds_t,
        })
    };
    let times = [time(1)?, time(2)?];
    let path = to_c_string(rt, args.get(0))?;
    // SAFETY: a C string and two valid times.
    number(check(
        unsafe { libc::utimes(path.as_ptr(), times.as_ptr()) } as i64,
    ))
}

fn realpath(rt: &mut Runtime, args: &Args) -> Result {
    let name = to_c_string(rt, args.get(0))?;
    path_pair(rt, std::fs::canonicalize(path(&name)))
}
fn symlink(rt: &mut Runtime, args: &Args) -> Result {
    let (target, link) = (to_c_string(rt, args.get(0))?, to_c_string(rt, args.get(1))?);
    status(std::os::unix::fs::symlink(path(&target), path(&link)))
}
fn readlink(rt: &mut Runtime, args: &Args) -> Result {
    let name = to_c_string(rt, args.get(0))?;
    path_pair(rt, std::fs::read_link(path(&name)))
}

// --- Processes --------------------------------------------------------------------

fn getpid(_: &mut Runtime, _: &Args) -> Result {
    Ok((std::process::id() as i32).into())
}

fn waitpid(rt: &mut Runtime, args: &Args) -> Result {
    let pid = rt.to_int32(args.get(0))?;
    let options = rt.to_int32(args.get(1))?;
    host(rt).stdout.borrow_mut().flush();
    let mut status = 0;
    // SAFETY: a valid pointer.
    let mut result = unsafe { libc::waitpid(pid, &mut status, options) };
    if result < 0 {
        (result, status) = (-errno(), 0);
    }
    Ok(array_of(rt, &[result.into(), status.into()]))
}

fn kill(rt: &mut Runtime, args: &Args) -> Result {
    let (pid, signal) = (rt.to_int32(args.get(0))?, rt.to_int32(args.get(1))?);
    host(rt).flush_all();
    // SAFETY: plain numbers.
    number(check(unsafe { libc::kill(pid, signal) } as i64))
}
