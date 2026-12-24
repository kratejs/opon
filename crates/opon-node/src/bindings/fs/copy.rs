//! Copying and removing whole trees, and the checks of `fs.cpSync`.

use super::request::{Failure, stat};
use super::{as_path, cstring, open, retry};
use crate::support::{bool_arg, bytes_arg, int_arg, number_arg, throw_code};
use crate::uv;
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Result, Runtime, Value};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

const EXCLUSIVE: i32 = 1;
const CLONE: i32 = 2;
const FORCE_CLONE: i32 = 4;

/// Copies the bytes and permissions of a file. Returns an error of libuv.
pub fn copy_file(from: &[u8], to: &[u8], mode: i32) -> std::result::Result<(), i32> {
    let source = open(from, libc::O_RDONLY, 0).map_err(|f| f.errno)?;
    let result = (|| {
        let info = stat(source, None, true)?;
        let (permissions, size) = (info[1] as u32 & 0o777, info[8]);
        let mut flags = libc::O_WRONLY | libc::O_CREAT;
        if mode & EXCLUSIVE != 0 {
            flags |= libc::O_EXCL;
        }
        let target = open(to, flags, permissions).map_err(|f| f.errno)?;
        let copied = (|| {
            let there = stat(target, None, true)?;
            // The same file: nothing to do, and emptying it would lose it.
            if (there[0], there[7]) == (info[0], info[7]) {
                return Ok(());
            }
            // SAFETY (all below): plain numbers and open descriptors.
            if unsafe { libc::ftruncate(target, 0) } != 0 {
                return Err(uv::last_error());
            }
            if unsafe { libc::fchmod(target, permissions) } != 0 && uv::last_error() != -libc::EPERM
            {
                return Err(uv::last_error());
            }
            if mode & (CLONE | FORCE_CLONE) != 0 {
                if unsafe { libc::ioctl(target, libc::FICLONE as _, source) } == 0 {
                    return Ok(());
                }
                if mode & FORCE_CLONE != 0 {
                    return Err(uv::last_error());
                }
            }
            copy_bytes(source, target, size)
        })();
        // SAFETY: opened above.
        unsafe { libc::close(target) };
        if copied.is_err()
            && let Ok(name) = cstring(to, "unlink")
        {
            // SAFETY: a valid string. Half a file is of no use.
            unsafe { libc::unlink(name.as_ptr()) };
        }
        copied
    })();
    // SAFETY: opened above.
    unsafe { libc::close(source) };
    result
}

fn copy_bytes(source: i32, target: i32, size: i64) -> std::result::Result<(), i32> {
    let mut left = size;
    while left > 0 {
        // SAFETY: open descriptors; the offsets are those of the files.
        let n = retry(|| unsafe {
            libc::copy_file_range(
                source,
                std::ptr::null_mut(),
                target,
                std::ptr::null_mut(),
                left as usize,
                0,
            )
        });
        match n {
            Ok(0) => break,
            Ok(n) => left -= n as i64,
            // Not between these file systems.
            Err(_) if left == size => break,
            Err(errno) => return Err(errno),
        }
    }
    // Files of `/proc` say that they are empty, so the end is where `read` says.
    let mut buffer = vec![0u8; 64 << 10];
    loop {
        // SAFETY: room for the bytes asked for.
        let n = retry(|| unsafe { libc::read(source, buffer.as_mut_ptr().cast(), buffer.len()) })?;
        if n == 0 {
            return Ok(());
        }
        let error = crate::stdio::write_all(target, &buffer[..n]);
        if error != 0 {
            return Err(error);
        }
    }
}

// ---------------------------------------------------------------------------
// rm

/// (path, maxRetries, recursive, retryDelay)
pub fn remove_sync(rt: &mut Runtime, args: &Args) -> Result {
    let path = bytes_arg(rt, args.get(0))?;
    let (retries, recursive, delay) = (
        int_arg(args, 1),
        bool_arg(args, 2),
        number_arg(args, 3) as u64,
    );
    let text = String::from_utf8_lossy(&path).into_owned();
    let is_directory = std::fs::symlink_metadata(as_path(&path)).is_ok_and(|m| m.is_dir());
    if is_directory && !recursive {
        let message = format!("Path is a directory: {text}");
        return throw_code(rt, ErrorKind::Error, "ERR_FS_EISDIR", &message);
    }
    let mut tries = 0;
    loop {
        let result = if is_directory {
            std::fs::remove_dir_all(as_path(&path))
        } else {
            std::fs::remove_file(as_path(&path))
        };
        let Err(error) = result else {
            return Ok(Value::UNDEFINED);
        };
        let errno = uv::from_io(&error);
        if errno == -libc::ENOENT {
            return Ok(Value::UNDEFINED);
        }
        let may_pass = [
            libc::EBUSY,
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOTEMPTY,
            libc::EPERM,
        ]
        .contains(&-errno);
        if !may_pass || tries >= retries {
            let error = Failure::new(errno, "rm").at(&path).to_error(rt);
            return rt.throw(error);
        }
        tries += 1;
        std::thread::sleep(std::time::Duration::from_millis(delay * tries as u64));
    }
}

// ---------------------------------------------------------------------------
// cp

fn cp_error<T>(rt: &mut Runtime, code: &str, message: String) -> Result<T> {
    throw_code(rt, ErrorKind::Error, code, &message)
}

/// `path.resolve`, without looking at the file system.
fn resolve(path: &Path) -> PathBuf {
    let mut out = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

/// (from, to, dereference, recursive): throws if this cannot be done.
pub fn check_paths(rt: &mut Runtime, args: &Args) -> Result {
    let (from, to) = (bytes_arg(rt, args.get(0))?, bytes_arg(rt, args.get(1))?);
    let (dereference, recursive) = (bool_arg(args, 2), bool_arg(args, 3));
    let (source, target) = (as_path(&from), as_path(&to));
    let look = |path: &Path| {
        if dereference {
            path.metadata()
        } else {
            path.symlink_metadata()
        }
    };
    let info = match look(source) {
        Ok(info) => info,
        Err(error) => {
            let error = Failure::new(uv::from_io(&error), "cp")
                .at(&from)
                .to(&to)
                .to_error(rt);
            return rt.throw(error);
        }
    };
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let there = look(target).ok();
    if there
        .as_ref()
        .is_some_and(|t| (t.dev(), t.ino()) == (info.dev(), info.ino()))
    {
        return cp_error(
            rt,
            "ERR_FS_CP_EINVAL",
            "src and dest cannot be the same".into(),
        );
    }
    let (from_text, to_text) = (source.display(), target.display());
    let to_directory = there.as_ref().is_some_and(|t| t.is_dir());
    if info.is_dir() {
        if there.is_some() && !to_directory {
            let message =
                format!("Cannot overwrite non-directory {to_text} with directory {from_text}");
            return cp_error(rt, "ERR_FS_CP_DIR_TO_NON_DIR", message);
        }
        let (a, b) = (resolve(source), resolve(target));
        if b.starts_with(&a) && a != b {
            let message = format!("Cannot copy {from_text} to a subdirectory of self {to_text}");
            return cp_error(rt, "ERR_FS_CP_EINVAL", message);
        }
        if !recursive {
            let message =
                format!("Recursive option not enabled, cannot copy a directory: {from_text}");
            return cp_error(rt, "ERR_FS_EISDIR", message);
        }
    } else if to_directory {
        let message =
            format!("Cannot overwrite directory {to_text} with non-directory {from_text}");
        return cp_error(rt, "ERR_FS_CP_NON_DIR_TO_DIR", message);
    }
    // No parent of the target may be the source, by whatever name.
    if info.is_dir() {
        let mut parent = resolve(target);
        while parent.pop() {
            if parent
                .metadata()
                .is_ok_and(|p| (p.dev(), p.ino()) == (info.dev(), info.ino()))
            {
                let message =
                    format!("Cannot copy {from_text} to a subdirectory of self {to_text}");
                return cp_error(rt, "ERR_FS_CP_EINVAL", message);
            }
        }
    }
    let kind = info.file_type();
    if kind.is_socket() {
        return cp_error(
            rt,
            "ERR_FS_CP_SOCKET",
            format!("Cannot copy a socket file: {to_text}"),
        );
    }
    if kind.is_fifo() {
        return cp_error(
            rt,
            "ERR_FS_CP_FIFO_PIPE",
            format!("Cannot copy a FIFO pipe: {to_text}"),
        );
    }
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        // Errors show when something is copied into it.
        let _ = std::fs::create_dir_all(parent);
    }
    Ok(Value::UNDEFINED)
}

fn copy_times(from: &Path, to: &Path) -> std::io::Result<()> {
    let info = from.metadata()?;
    let times = std::fs::FileTimes::new()
        .set_accessed(info.accessed()?)
        .set_modified(info.modified()?);
    std::fs::File::options()
        .write(true)
        .open(to)?
        .set_times(times)
}

/// (from, to, mode, preserveTimestamps): puts a copy in the place of a file.
pub fn override_file(rt: &mut Runtime, args: &Args) -> Result {
    let (from, to) = (bytes_arg(rt, args.get(0))?, bytes_arg(rt, args.get(1))?);
    let removed = std::fs::remove_file(as_path(&to)).map_err(|e| uv::from_io(&e));
    let result = removed
        .and_then(|()| copy_file(&from, &to, int_arg(args, 2)))
        .and_then(|()| match bool_arg(args, 3) {
            true => copy_times(as_path(&from), as_path(&to)).map_err(|e| uv::from_io(&e)),
            false => Ok(()),
        });
    match result {
        Ok(()) => Ok(Value::UNDEFINED),
        Err(errno) => {
            let error = Failure::new(errno, "cp").at(&from).to(&to).to_error(rt);
            rt.throw(error)
        }
    }
}

struct Options {
    force: bool,
    dereference: bool,
    error_on_exist: bool,
    verbatim_links: bool,
    preserve_times: bool,
}
enum Problem {
    System(i32, PathBuf, PathBuf),
    Node(&'static str, String),
}

/// (from, to, force, dereference, errorOnExist, verbatimSymlinks,
/// preserveTimestamps)
pub fn copy_directory(rt: &mut Runtime, args: &Args) -> Result {
    let (from, to) = (bytes_arg(rt, args.get(0))?, bytes_arg(rt, args.get(1))?);
    let options = Options {
        force: bool_arg(args, 2),
        dereference: bool_arg(args, 3),
        error_on_exist: bool_arg(args, 4),
        verbatim_links: bool_arg(args, 5),
        preserve_times: bool_arg(args, 6),
    };
    match copy_tree(as_path(&from), as_path(&to), &options) {
        Ok(()) => Ok(Value::UNDEFINED),
        Err(Problem::Node(code, message)) => cp_error(rt, code, message),
        Err(Problem::System(errno, from, to)) => {
            let (from, to) = (from.as_os_str().as_bytes(), to.as_os_str().as_bytes());
            let error = Failure::new(errno, "cp").at(from).to(to).to_error(rt);
            rt.throw(error)
        }
    }
}

fn copy_tree(from: &Path, to: &Path, options: &Options) -> std::result::Result<(), Problem> {
    let system = |e: std::io::Error, a: &Path, b: &Path| {
        Problem::System(uv::from_io(&e), a.to_path_buf(), b.to_path_buf())
    };
    let info = from.metadata().map_err(|e| system(e, from, to))?;
    if !to.is_dir() {
        std::fs::create_dir_all(to).map_err(|e| system(e, from, to))?;
    }
    for entry in std::fs::read_dir(from).map_err(|e| system(e, from, to))? {
        let entry = entry.map_err(|e| system(e, from, to))?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = if options.dereference {
            source.metadata()
        } else {
            source.symlink_metadata()
        };
        let kind = kind.map_err(|e| system(e, &source, &target))?.file_type();
        if kind.is_dir() {
            copy_tree(&source, &target, options)?;
        } else if kind.is_symlink() {
            copy_link(&source, &target, options)?;
        } else if kind.is_file() {
            if target.symlink_metadata().is_ok() {
                if !options.force {
                    if options.error_on_exist {
                        let message = format!(
                            "[ERR_FS_CP_EEXIST]: Target already exists: cp returned EEXIST ({} already exists) {}",
                            target.display(),
                            target.display()
                        );
                        return Err(Problem::Node("ERR_FS_CP_EEXIST", message));
                    }
                    continue;
                }
                std::fs::remove_file(&target).map_err(|e| system(e, &source, &target))?;
            }
            copy_file(
                source.as_os_str().as_bytes(),
                target.as_os_str().as_bytes(),
                0,
            )
            .map_err(|errno| Problem::System(errno, source.clone(), target.clone()))?;
            if options.preserve_times {
                copy_times(&source, &target).map_err(|e| system(e, &source, &target))?;
            }
        }
    }
    let _ = std::fs::set_permissions(to, info.permissions());
    Ok(())
}

fn copy_link(from: &Path, to: &Path, options: &Options) -> std::result::Result<(), Problem> {
    let system =
        |e: std::io::Error| Problem::System(uv::from_io(&e), from.to_path_buf(), to.to_path_buf());
    let mut points_to = std::fs::read_link(from).map_err(system)?;
    if !options.verbatim_links && !points_to.is_absolute() {
        points_to = resolve(&from.parent().unwrap_or(Path::new(".")).join(points_to));
    }
    if to.symlink_metadata().is_ok() {
        if let Ok(old) = std::fs::read_link(to) {
            let old = resolve(&to.parent().unwrap_or(Path::new(".")).join(old));
            if points_to.is_dir() && old != points_to && old.starts_with(&points_to) {
                let message = format!(
                    "Cannot copy {} to a subdirectory of self {}",
                    points_to.display(),
                    old.display()
                );
                return Err(Problem::Node("ERR_FS_CP_EINVAL", message));
            }
            if old.is_dir() && old != points_to && points_to.starts_with(&old) {
                let message = format!(
                    "cannot overwrite {} with {}",
                    old.display(),
                    points_to.display()
                );
                return Err(Problem::Node("ERR_FS_CP_SYMLINK_TO_SUBDIRECTORY", message));
            }
        }
        std::fs::remove_file(to).map_err(system)?;
    }
    std::os::unix::fs::symlink(points_to, to).map_err(system)
}
