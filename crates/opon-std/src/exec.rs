//! `os.exec`.

use crate::host::{bool_option, host, option, to_c_string};
use opon_vm::props::KeyFilter;
use opon_vm::{Args, Result, Runtime, Value};
use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;

/// Everything the child needs, made before there is one: between `fork` and
/// `execve` it may not even allocate.
struct Plan {
    /// Files to try, in this order.
    candidates: Vec<CString>,
    args: Vec<CString>,
    env: Option<Vec<CString>>,
    cwd: Option<CString>,
    fds: [i32; 3],
    uid: Option<u32>,
    gid: Option<u32>,
    groups: Option<Vec<libc::gid_t>>,
}

pub fn exec(rt: &mut Runtime, args: &Args) -> Result {
    let list = args.get(0);
    let length = rt.names.length;
    let count = rt.get_v(list, length)?;
    let count = rt.to_uint32(count)?;
    if !(1..=65535).contains(&count) {
        return rt.throw_type("invalid number of arguments");
    }
    let mut arguments = Vec::new();
    for i in 0..count {
        let key = rt.index_key(i as u64);
        let value = rt.get_v(list, key)?;
        arguments.push(to_c_string(rt, value)?);
    }
    let options = args.get(1);
    let block = bool_option(rt, options, "block", true)?;
    let use_path = bool_option(rt, options, "usePath", true)?;
    let text = |rt: &mut Runtime, name| -> Result<Option<CString>> {
        option(rt, options, name)?
            .map(|value| to_c_string(rt, value))
            .transpose()
    };
    let file = text(rt, "file")?;
    let cwd = text(rt, "cwd")?;
    let mut fds = [0, 1, 2];
    for (fd, name) in fds.iter_mut().zip(["stdin", "stdout", "stderr"]) {
        if let Some(value) = option(rt, options, name)? {
            *fd = rt.to_int32(value)?;
        }
    }
    let env = option(rt, options, "env")?
        .map(|env| environment(rt, env))
        .transpose()?;
    let uid = option(rt, options, "uid")?
        .map(|id| rt.to_uint32(id))
        .transpose()?;
    let gid = option(rt, options, "gid")?
        .map(|id| rt.to_uint32(id))
        .transpose()?;
    let groups = match option(rt, options, "groups")? {
        Some(value) => Some(group_list(rt, value)?),
        None => None,
    };
    let file = file.unwrap_or_else(|| arguments[0].clone());
    let candidates = if use_path {
        search_path(&file)
    } else {
        vec![file]
    };
    let plan = Plan {
        candidates,
        args: arguments,
        env,
        cwd,
        fds,
        uid,
        gid,
        groups,
    };
    host(rt).flush_all();
    let pid = spawn(&plan);
    if pid < 0 {
        return rt.throw_type("fork error");
    }
    if !block {
        return Ok(pid.into());
    }
    loop {
        let mut status = 0;
        // SAFETY: a valid pointer.
        let result = unsafe { libc::waitpid(pid, &mut status, 0) };
        if result == pid && libc::WIFEXITED(status) {
            return Ok(libc::WEXITSTATUS(status).into());
        }
        if result == pid && libc::WIFSIGNALED(status) {
            return Ok((-libc::WTERMSIG(status)).into());
        }
        if result < 0 && crate::file::errno() != libc::EINTR {
            return Ok((-crate::file::errno()).into());
        }
    }
}

fn environment(rt: &mut Runtime, value: Value) -> Result<Vec<CString>> {
    let o = rt.to_object(value)?;
    let mut out = Vec::new();
    for &name in rt.own_keys(o, KeyFilter::Strings)?.iter() {
        let key = rt.to_property_key(name)?;
        if !rt
            .get_own_property(o, key)?
            .is_some_and(|p| p.is_enumerable())
        {
            continue;
        }
        let value = rt.get(o, key)?;
        let (value, name) = (to_c_string(rt, value)?, to_c_string(rt, name)?);
        let pair = [name.as_bytes(), b"=", value.as_bytes()].concat();
        out.push(CString::new(pair).expect("neither part has a null byte"));
    }
    Ok(out)
}

fn group_list(rt: &mut Runtime, value: Value) -> Result<Vec<libc::gid_t>> {
    let o = rt.to_object(value)?;
    let mut groups = Vec::new();
    for i in 0..rt.length_of(o)? {
        let id = rt.get_index(o, i)?;
        if id.is_undefined() {
            continue;
        }
        if groups.len() == 64 {
            return rt.throw_range("too many groups");
        }
        groups.push(rt.to_uint32(id)? as libc::gid_t);
    }
    Ok(groups)
}

/// Where a program may be: as it is if it has a slash, else in each directory
/// of `PATH`.
fn search_path(file: &CStr) -> Vec<CString> {
    let name = file.to_bytes();
    if name.is_empty() || name.contains(&b'/') {
        return vec![file.to_owned()];
    }
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    path.as_bytes()
        .split(|&b| b == b':')
        .filter_map(|directory| {
            let directory = if directory.is_empty() {
                b"."
            } else {
                directory
            };
            CString::new([directory, b"/", name].concat()).ok()
        })
        .collect()
}

fn pointers(strings: &[CString]) -> Vec<*const libc::c_char> {
    strings
        .iter()
        .map(|s| s.as_ptr())
        .chain([std::ptr::null()])
        .collect()
}

/// Returns the number of the new process, or -1.
fn spawn(plan: &Plan) -> i32 {
    unsafe extern "C" {
        static environ: *const *const libc::c_char;
    }
    let args = pointers(&plan.args);
    let env = plan.env.as_deref().map(pointers);
    // SAFETY: the pointer is read before the process splits; `env` outlives
    // the call.
    let env = unsafe { env.as_ref().map_or(environ, |e| e.as_ptr()) };
    // SAFETY: the child calls nothing but functions that are allowed after
    // `fork` in a program with threads, and never returns. The pointers are to
    // null-terminated lists of C strings that `plan` holds.
    unsafe {
        let pid = libc::fork();
        if pid != 0 {
            return pid;
        }
        run_child(plan, args.as_ptr(), env);
        libc::_exit(127)
    }
}

/// Returns if anything fails.
///
/// # Safety
/// Only in the child, with null-terminated lists.
unsafe fn run_child(
    plan: &Plan,
    args: *const *const libc::c_char,
    env: *const *const libc::c_char,
) {
    // SAFETY: by the contract; plain system calls.
    unsafe {
        for (to, &from) in plan.fds.iter().enumerate() {
            if from != to as i32 && libc::dup2(from, to as i32) < 0 {
                return;
            }
        }
        close_from(3);
        if plan
            .cwd
            .as_ref()
            .is_some_and(|cwd| libc::chdir(cwd.as_ptr()) < 0)
        {
            return;
        }
        if plan
            .groups
            .as_ref()
            .is_some_and(|g| libc::setgroups(g.len() as _, g.as_ptr()) < 0)
        {
            return;
        }
        // The group first: without the user's rights it cannot be changed any
        // more. (quickjs-ng has it the wrong way round.)
        if plan.gid.is_some_and(|gid| libc::setgid(gid) < 0)
            || plan.uid.is_some_and(|uid| libc::setuid(uid) < 0)
        {
            return;
        }
        // Rust ignores this signal; programs expect that nobody does.
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        for candidate in &plan.candidates {
            libc::execve(candidate.as_ptr(), args, env);
            if !matches!(
                crate::file::errno(),
                libc::EACCES | libc::ENOENT | libc::ENOTDIR
            ) {
                return;
            }
        }
    }
}

/// Closes all descriptors from `first` on.
///
/// # Safety
/// Only in the child.
unsafe fn close_from(first: i32) {
    // SAFETY: by the contract.
    unsafe {
        #[cfg(target_os = "linux")]
        if libc::syscall(libc::SYS_close_range, first, u32::MAX, 0) == 0 {
            return;
        }
        for fd in first..libc::sysconf(libc::_SC_OPEN_MAX).min(65536) as i32 {
            libc::close(fd);
        }
    }
}
