//! `process_methods`: what `process` does.

use crate::env::env;
use crate::support::{
    Binding, Shared, bytes_arg, int_arg, methods, set, slice_of, string_arg, throw_code,
    uv_exception,
};
use crate::uv;
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::ffi::CString;

pub static BINDING: Binding = Binding {
    name: "process_methods",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let buffer = Shared::uint32(rt, 3);
    set(rt, target, "hrtimeBuffer", buffer.array);
    methods(
        rt,
        target,
        &[
            ("hrtime", |rt, args| {
                let (seconds, nanos) = monotonic();
                // Both halves of the seconds, and the rest.
                write_time(
                    rt,
                    args,
                    [(seconds >> 32) as u32, seconds as u32, nanos as u32],
                )
            }),
            ("hrtimeBigInt", |rt, args| {
                let (seconds, nanos) = monotonic();
                let total = seconds * 1_000_000_000 + nanos;
                // As one number in native byte order, over the first two.
                let words: [u32; 2] = [total as u32, (total >> 32) as u32];
                write_time(rt, args, [words[0], words[1], 0])
            }),
            ("_debugProcess", |rt, _| {
                crate::support::not_implemented(rt, "process._debugProcess")
            }),
            ("_debugEnd", |_, _| Ok(Value::UNDEFINED)),
            ("abort", |rt, _| {
                crate::stdio::finish(rt);
                std::process::abort()
            }),
            // SAFETY: ends the process, as asked.
            ("causeSegfault", |_, _| {
                Ok(unsafe { libc::raise(libc::SIGSEGV) }.into())
            }),
            ("chdir", |rt, args| {
                let path = string_arg(rt, args, 0)?;
                let from = std::env::current_dir().map(|d| d.into_os_string().into_encoded_bytes());
                match std::env::set_current_dir(&path) {
                    Ok(()) => Ok(Value::UNDEFINED),
                    Err(error) => {
                        let from = from.unwrap_or_default();
                        let error = uv_exception(
                            rt,
                            uv::from_io(&error),
                            "chdir",
                            Some(&from),
                            Some(path.as_bytes()),
                        );
                        rt.throw(error)
                    }
                }
            }),
            ("umask", |_, args| {
                // SAFETY: plain numbers. To read it, it has to be set.
                let old = unsafe {
                    if args.get(0).is_undefined() {
                        let old = libc::umask(0);
                        libc::umask(old);
                        old
                    } else {
                        libc::umask(int_arg(args, 0) as libc::mode_t)
                    }
                };
                Ok((old as i32).into())
            }),
            ("memoryUsage", |rt, args| {
                let usage = rt.memory_usage();
                let values = [rss(), usage.used as f64, usage.used as f64, 0.0, 0.0];
                fill(args, 0, &values);
                Ok(Value::UNDEFINED)
            }),
            ("constrainedMemory", |_, _| Ok(constrained_memory().into())),
            ("availableMemory", |_, _| {
                let (free, limit) = (super::os::memory("MemAvailable:"), constrained_memory());
                Ok(if limit > 0.0 {
                    (limit - rss()).max(0.0).min(free)
                } else {
                    free
                }
                .into())
            }),
            ("rss", |_, _| Ok(rss().into())),
            ("cpuUsage", |rt, args| {
                cpu_usage(rt, args, libc::RUSAGE_SELF)
            }),
            ("threadCpuUsage", |rt, args| {
                cpu_usage(rt, args, libc::RUSAGE_THREAD)
            }),
            ("resourceUsage", |_, args| {
                let u = usage(libc::RUSAGE_SELF);
                fill(
                    args,
                    0,
                    &[
                        micros(u.ru_utime),
                        micros(u.ru_stime),
                        u.ru_maxrss as f64,
                        u.ru_ixrss as f64,
                        u.ru_idrss as f64,
                        u.ru_isrss as f64,
                        u.ru_minflt as f64,
                        u.ru_majflt as f64,
                        u.ru_nswap as f64,
                        u.ru_inblock as f64,
                        u.ru_oublock as f64,
                        u.ru_msgsnd as f64,
                        u.ru_msgrcv as f64,
                        u.ru_nsignals as f64,
                        u.ru_nvcsw as f64,
                        u.ru_nivcsw as f64,
                    ],
                );
                Ok(Value::UNDEFINED)
            }),
            ("_getActiveRequests", |rt, _| Ok(rt.new_array().into())),
            ("_getActiveHandles", |rt, _| {
                let list = rt.new_array();
                for handle in env(rt).event_loop.handles.clone() {
                    if crate::wrap::keeps_alive(handle) {
                        let owner = crate::wrap::owner(rt, handle);
                        crate::support::push(rt, list, owner.into());
                    }
                }
                Ok(list.into())
            }),
            ("getActiveResourcesInfo", active_resources),
            ("_kill", |_, args| {
                // SAFETY: plain numbers.
                let failed = unsafe { libc::kill(int_arg(args, 0), int_arg(args, 1)) } != 0;
                Ok(if failed { uv::last_error() } else { 0 }.into())
            }),
            ("_rawDebug", raw_debug),
            ("cwd", |rt, _| match std::env::current_dir() {
                Ok(path) => Ok(crate::support::utf8_value(
                    rt,
                    path.as_os_str().as_encoded_bytes(),
                )),
                Err(error) => {
                    let error = std::io::Error::raw_os_error(&error).unwrap_or(0);
                    let (code, text) = uv::describe(-error);
                    let message = format!(
                        "{code}: process.cwd failed with error {text}, the current working directory was likely removed \
                     without changing the working directory, uv_cwd"
                    );
                    let value = rt.new_error(ErrorKind::Error, &message);
                    set(rt, value, "errno", Value::int(-error));
                    crate::support::set_string(rt, value, "code", code);
                    crate::support::set_string(rt, value, "syscall", "uv_cwd");
                    rt.throw(value.into())
                }
            }),
            ("dlopen", |rt, args| {
                let name = string_arg(rt, args, 1)?;
                let message =
                    format!("{name}: native add-ons are not supported by this build of opon");
                throw_code(rt, ErrorKind::Error, "ERR_DLOPEN_FAILED", &message)
            }),
            ("reallyExit", |rt, args| {
                let code = int_arg(args, 0);
                crate::process::exit(rt, code)
            }),
            ("execve", execve),
            ("uptime", |rt, _| {
                Ok(env(rt).started.elapsed().as_secs_f64().into())
            }),
            ("patchProcessObject", crate::process::patch),
            ("loadEnvFile", load_env_file),
            ("setEmitWarningSync", |rt, args| {
                env(rt).callbacks.emit_warning_sync = args.get(0);
                Ok(Value::UNDEFINED)
            }),
        ],
    );
    Ok(())
}

/// CLOCK_MONOTONIC, which other processes see too.
pub fn monotonic() -> (u64, u64) {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: room for the answer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    (time.tv_sec as u64, time.tv_nsec as u64)
}

/// The functions are called as methods of the binding, which has the buffer.
fn write_time(rt: &mut Runtime, args: &Args, words: [u32; 3]) -> Result {
    let Some(binding) = args.this.as_object() else {
        return rt.throw_type("Illegal invocation");
    };
    let buffer = rt.get_str(binding, "hrtimeBuffer")?;
    if let Some(bytes) = slice_of(buffer) {
        for (to, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            to.copy_from_slice(&word.to_ne_bytes());
        }
    }
    Ok(Value::UNDEFINED)
}

fn fill(args: &Args, i: usize, values: &[f64]) {
    if let Some(bytes) = slice_of(args.get(i)) {
        for (to, value) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(values) {
            to.copy_from_slice(&value.to_ne_bytes());
        }
    }
}

pub fn rss() -> f64 {
    let text = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages: f64 = text
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or(0.0);
    // SAFETY: a plain query.
    pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64
}
/// The limit of the control group, or 0.
pub fn constrained_memory() -> f64 {
    let read = |path: &str| {
        std::fs::read_to_string(path)
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()
    };
    let group = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let own = group
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .unwrap_or("/");
    read(&format!("/sys/fs/cgroup{own}/memory.max"))
        .or_else(|| read("/sys/fs/cgroup/memory/memory.limit_in_bytes"))
        .unwrap_or(0.0)
}

pub fn usage(who: i32) -> libc::rusage {
    // SAFETY: room for the answer; all zeros are valid.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(who, &mut usage);
        usage
    }
}
pub fn micros(time: libc::timeval) -> f64 {
    time.tv_sec as f64 * 1e6 + time.tv_usec as f64
}
fn cpu_usage(_: &mut Runtime, args: &Args, who: i32) -> Result {
    let u = usage(who);
    fill(args, 0, &[micros(u.ru_utime), micros(u.ru_stime)]);
    Ok(Value::UNDEFINED)
}

/// The names of what keeps the loop alive.
fn active_resources(rt: &mut Runtime, _: &Args) -> Result {
    let list = rt.new_array();
    let env = env(rt);
    let mut names: Vec<String> = Vec::new();
    for &handle in &env.event_loop.handles {
        if crate::wrap::keeps_alive(handle) {
            names.push(crate::wrap::resource_name(handle).to_string());
        }
    }
    names.extend((0..env.timeout_info.get(0)).map(|_| "Timeout".to_string()));
    let immediates = env
        .immediate_info
        .get(crate::env::immediate_field::REF_COUNT);
    names.extend((0..immediates).map(|_| "Immediate".to_string()));
    for name in names {
        let name = rt.string_value(&name);
        crate::support::push(rt, list, name);
    }
    Ok(list.into())
}

fn raw_debug(rt: &mut Runtime, args: &Args) -> Result {
    let mut text = string_arg(rt, args, 0)?;
    text.push('\n');
    crate::stdio::write_stderr(rt, text.as_bytes());
    Ok(Value::UNDEFINED)
}
pub fn add_raw_debug(rt: &mut Runtime, process: Object) {
    methods(rt, process, &[("_rawDebug", raw_debug)]);
}

fn load_env_file(rt: &mut Runtime, args: &Args) -> Result {
    let path = if args.is_empty() {
        b".env".to_vec()
    } else {
        bytes_arg(rt, args.get(0))?
    };
    let name = std::path::PathBuf::from(String::from_utf8_lossy(&path).into_owned());
    match std::fs::read_to_string(&name) {
        Ok(text) => {
            load_env(&text);
            Ok(Value::UNDEFINED)
        }
        Err(error) => {
            let error = uv_exception(rt, uv::from_io(&error), "open", Some(&path), None);
            rt.throw(error)
        }
    }
}
/// Adds what a `.env` file sets. What is there already wins.
pub fn load_env(text: &str) {
    for (name, value) in crate::dotenv::parse(text) {
        if super::process_env::get(&name).is_none() {
            super::process_env::set(&name, &value);
        }
    }
}

/// (path, args, env)
fn execve(rt: &mut Runtime, args: &Args) -> Result {
    let path = string_arg(rt, args, 0)?;
    let mut lists = Vec::new();
    for i in [1, 2] {
        let mut list = Vec::new();
        for &item in rt.list_from_array_like(args.get(i))?.iter() {
            let item = rt.to_string(item)?.to_rust_string();
            list.push(CString::new(item).unwrap_or_default());
        }
        lists.push(list);
    }
    let pointers = |list: &[CString]| -> Vec<*const libc::c_char> {
        list.iter()
            .map(|s| s.as_ptr())
            .chain([std::ptr::null()])
            .collect()
    };
    let (argv, envp) = (pointers(&lists[0]), pointers(&lists[1]));
    let program = CString::new(path.clone()).unwrap_or_default();
    crate::stdio::finish(rt);
    // SAFETY: lists of valid strings that end with null. The standard streams
    // stay open for the new program.
    unsafe {
        for fd in 0..3 {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
            }
        }
        libc::execve(program.as_ptr(), argv.as_ptr(), envp.as_ptr());
    }
    let errno = uv::last_error();
    let error = uv_exception(rt, errno, "execve", Some(path.as_bytes()), None);
    rt.throw(error)
}

// ---------------------------------------------------------------------------
// The title

/// Where the kernel finds the command line: it may be written over.
fn command_line_area() -> Option<(usize, usize)> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The name in parentheses may hold anything.
    let fields: Vec<&str> = stat[stat.rfind(')')? + 2..].split(' ').collect();
    // Fields 48 and 49, counted from one with the first two cut off.
    let (start, end): (usize, usize) =
        (fields.get(45)?.parse().ok()?, fields.get(46)?.parse().ok()?);
    (start != 0 && end > start).then_some((start, end - start))
}

pub fn title() -> String {
    let text = std::fs::read("/proc/self/cmdline").unwrap_or_default();
    let first = match TITLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        Some(title) => return title,
        None => text.split(|b| *b == 0).next().unwrap_or(&[]),
    };
    String::from_utf8_lossy(first).into_owned()
}
static TITLE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_title(title: &str) {
    let Some((start, length)) = command_line_area() else {
        return;
    };
    let mut end = title.len().min(length - 1);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    // SAFETY: the area holds the arguments, which Rust's standard library has
    // copied nowhere but which nobody reads after the start of `main`.
    unsafe {
        let area = start as *mut u8;
        area.write_bytes(0, length);
        area.copy_from_nonoverlapping(title.as_ptr(), end);
        if let Ok(name) = CString::new(&title[..title.len().min(15)]) {
            libc::prctl(libc::PR_SET_NAME, name.as_ptr());
        }
    }
    *TITLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(title[..end].to_string());
}
