//! `fs`: files. See `request` for how calls answer.

mod copy;
pub mod directory;
pub mod handle;
mod request;
mod watch;

pub use watch::EVENT_BINDING;

use crate::encoding::{self, Encoding};
use crate::support::{
    Binding, Shared, bool_arg, bytes_arg, int_arg, methods, number_arg, set, set_number, slice_of,
    throw_code,
};
use crate::uv;
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Object, Result, Runtime, Value};
use request::{Done, Failure, Outcome, STAT_FIELDS, StatArrays, answer, simple};
use std::ffi::CString;

pub static BINDING: Binding = Binding { name: "fs", init };

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let arrays = StatArrays {
        numbers: Shared::float64(rt, STAT_FIELDS * 2),
        bigints: Shared::bigint64(rt, STAT_FIELDS * 2),
        fs_numbers: Shared::float64(rt, 8),
        fs_bigints: Shared::bigint64(rt, 8),
    };
    set(rt, target, "statValues", arrays.numbers.array);
    set(rt, target, "bigintStatValues", arrays.bigints.array);
    set(rt, target, "statFsValues", arrays.fs_numbers.array);
    set(rt, target, "bigintStatFsValues", arrays.fs_bigints.array);
    rt.set_extension(arrays);
    set_number(rt, target, "kFsStatsFieldsNumber", STAT_FIELDS as f64);
    let promises = crate::env::env(rt).symbol("fs_use_promises_symbol");
    set(rt, target, "kUsePromises", promises.into());
    methods(
        rt,
        target,
        &[
            ("access", |rt, args| {
                let (path, mode) = (bytes_arg(rt, args.get(0))?, int_arg(args, 1));
                // SAFETY (here and below): valid strings and plain numbers.
                on_path(rt, args.get(2), path, "access", move |p| unsafe {
                    libc::access(p, mode)
                })
            }),
            ("close", |rt, args| {
                on_fd(rt, args, 1, "close", |fd| unsafe { libc::close(fd) })
            }),
            ("existsSync", |rt, args| {
                let path = bytes_arg(rt, args.get(0))?;
                Ok(cstring(&path, "access")
                    .is_ok_and(|p| unsafe { libc::access(p.as_ptr(), 0) } == 0)
                    .into())
            }),
            ("open", |rt, args| {
                let (path, flags, mode) = open_args(rt, args)?;
                simple(rt, args.get(3), move || {
                    open(&path, flags, mode).map(|fd| Outcome::Number(fd as f64))
                })
            }),
            ("openFileHandle", |rt, args| {
                let (path, flags, mode) = open_args(rt, args)?;
                simple(rt, args.get(3), move || {
                    open(&path, flags, mode).map(Outcome::Handle)
                })
            }),
            ("read", read),
            ("readBuffers", read_buffers),
            ("readFileUtf8", read_file_utf8),
            ("writeFileUtf8", write_file_utf8),
            ("writeBuffer", write_buffer),
            ("writeBuffers", write_buffers),
            ("writeString", write_string),
            ("fdatasync", |rt, args| {
                on_fd(rt, args, 1, "fdatasync", |fd| unsafe {
                    libc::fdatasync(fd)
                })
            }),
            ("fsync", |rt, args| {
                on_fd(rt, args, 1, "fsync", |fd| unsafe { libc::fsync(fd) })
            }),
            ("rename", |rt, args| {
                on_two(rt, args, 2, "rename", |a, b| unsafe { libc::rename(a, b) })
            }),
            ("link", |rt, args| {
                on_two(rt, args, 2, "link", |a, b| unsafe { libc::link(a, b) })
            }),
            // (target, path, flags, request)
            ("symlink", |rt, args| {
                on_two(rt, args, 3, "symlink", |a, b| unsafe {
                    libc::symlink(a, b)
                })
            }),
            ("ftruncate", |rt, args| {
                let length = number_arg(args, 1) as i64;
                on_fd(rt, args, 2, "ftruncate", move |fd| unsafe {
                    libc::ftruncate(fd, length)
                })
            }),
            ("rmdir", |rt, args| {
                let path = bytes_arg(rt, args.get(0))?;
                on_path(rt, args.get(1), path, "rmdir", |p| unsafe {
                    libc::rmdir(p)
                })
            }),
            ("unlink", |rt, args| {
                let path = bytes_arg(rt, args.get(0))?;
                on_path(rt, args.get(1), path, "unlink", |p| unsafe {
                    libc::unlink(p)
                })
            }),
            ("rmSync", copy::remove_sync),
            ("mkdir", |rt, args| {
                let (path, mode, recursive) = (
                    bytes_arg(rt, args.get(0))?,
                    int_arg(args, 1) as u32,
                    bool_arg(args, 2),
                );
                simple(rt, args.get(3), move || {
                    make_directory(&path, mode, recursive)
                })
            }),
            ("readdir", |rt, args| {
                let (path, encoding) = (bytes_arg(rt, args.get(0))?, encoding_arg(args, 1));
                let with_types = bool_arg(args, 2);
                simple(rt, args.get(3), move || {
                    read_directory(&path, encoding, with_types)
                })
            }),
            ("internalModuleStat", |rt, args| {
                // Some callers pass the binding first.
                let path = if args.get(0).is_string() {
                    args.get(0)
                } else {
                    args.get(1)
                };
                let path = bytes_arg(rt, path)?;
                Ok(module_stat(&path).into())
            }),
            ("stat", |rt, args| stat(rt, args, "stat")),
            ("lstat", |rt, args| stat(rt, args, "lstat")),
            ("fstat", |rt, args| {
                let (fd, big) = (int_arg(args, 0), bool_arg(args, 1));
                let is_quiet = args.get(2).is_undefined() && bool_arg(args, 3);
                let result = simple(rt, args.get(2), move || {
                    match request::stat(fd, None, true) {
                        Ok(stat) => Ok(Outcome::Stat(stat, big)),
                        Err(errno) => Err(Failure::new(errno, "fstat")),
                    }
                });
                match result {
                    Err(_) if is_quiet && !rt.is_uncatchable() => {
                        rt.take_exception();
                        Ok(Value::UNDEFINED)
                    }
                    result => result,
                }
            }),
            ("statfs", |rt, args| {
                let (path, big) = (bytes_arg(rt, args.get(0))?, bool_arg(args, 1));
                simple(rt, args.get(2), move || {
                    let name = cstring(&path, "statfs")?;
                    let mut stat = Box::new(unsafe { std::mem::zeroed::<libc::statfs>() });
                    match unsafe { libc::statfs(name.as_ptr(), &mut *stat) } {
                        0 => Ok(Outcome::StatFs(stat, big)),
                        _ => Err(Failure::new(uv::last_error(), "statfs").at(&path)),
                    }
                })
            }),
            ("readlink", |rt, args| {
                let (path, encoding) = (bytes_arg(rt, args.get(0))?, encoding_arg(args, 1));
                simple(rt, args.get(2), move || {
                    let target =
                        read_link(&path).map_err(|e| Failure::new(e, "readlink").at(&path))?;
                    Ok(Outcome::Text(target, encoding))
                })
            }),
            ("realpath", |rt, args| {
                let (path, encoding) = (bytes_arg(rt, args.get(0))?, encoding_arg(args, 1));
                simple(rt, args.get(2), move || {
                    let real =
                        real_path(&path).map_err(|e| Failure::new(e, "realpath").at(&path))?;
                    Ok(Outcome::Text(real, encoding))
                })
            }),
            ("copyFile", |rt, args| {
                let (from, to) = (bytes_arg(rt, args.get(0))?, bytes_arg(rt, args.get(1))?);
                let mode = int_arg(args, 2);
                simple(rt, args.get(3), move || {
                    copy::copy_file(&from, &to, mode)
                        .map(|()| Outcome::Nothing)
                        .map_err(|errno| Failure::new(errno, "copyfile").at(&from).to(&to))
                })
            }),
            ("chmod", |rt, args| {
                let (path, mode) = (bytes_arg(rt, args.get(0))?, int_arg(args, 1) as u32);
                on_path(rt, args.get(2), path, "chmod", move |p| unsafe {
                    libc::chmod(p, mode)
                })
            }),
            ("fchmod", |rt, args| {
                let mode = int_arg(args, 1) as u32;
                on_fd(rt, args, 2, "fchmod", move |fd| unsafe {
                    libc::fchmod(fd, mode)
                })
            }),
            ("chown", |rt, args| {
                let (path, uid, gid) = owner_args(rt, args)?;
                on_path(rt, args.get(3), path, "chown", move |p| unsafe {
                    libc::chown(p, uid, gid)
                })
            }),
            ("lchown", |rt, args| {
                let (path, uid, gid) = owner_args(rt, args)?;
                on_path(rt, args.get(3), path, "lchown", move |p| unsafe {
                    libc::lchown(p, uid, gid)
                })
            }),
            ("fchown", |rt, args| {
                let (uid, gid) = (
                    number_arg(args, 1) as i64 as u32,
                    number_arg(args, 2) as i64 as u32,
                );
                on_fd(rt, args, 3, "fchown", move |fd| unsafe {
                    libc::fchown(fd, uid, gid)
                })
            }),
            ("utimes", |rt, args| {
                let (path, times) = (bytes_arg(rt, args.get(0))?, times_arg(args));
                on_path(rt, args.get(3), path, "utime", move |p| unsafe {
                    libc::utimensat(libc::AT_FDCWD, p, times.as_ptr(), 0)
                })
            }),
            ("lutimes", |rt, args| {
                let (path, times) = (bytes_arg(rt, args.get(0))?, times_arg(args));
                on_path(rt, args.get(3), path, "lutime", move |p| unsafe {
                    libc::utimensat(libc::AT_FDCWD, p, times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW)
                })
            }),
            ("futimes", |rt, args| {
                let times = times_arg(args);
                on_fd(rt, args, 3, "futime", move |fd| unsafe {
                    libc::futimens(fd, times.as_ptr())
                })
            }),
            ("mkdtemp", |rt, args| {
                let (prefix, encoding) = (bytes_arg(rt, args.get(0))?, encoding_arg(args, 1));
                simple(rt, args.get(2), move || {
                    let template = [&prefix[..], b"XXXXXX"].concat();
                    let name = cstring(&template, "mkdtemp")?.into_raw();
                    // SAFETY: the function writes over the last six characters.
                    let (made, name) =
                        unsafe { (!libc::mkdtemp(name).is_null(), CString::from_raw(name)) };
                    if !made {
                        return Err(Failure::new(uv::last_error(), "mkdtemp").at(&template));
                    }
                    Ok(Outcome::Text(name.into_bytes(), encoding))
                })
            }),
            ("cpSyncCheckPaths", copy::check_paths),
            ("cpSyncOverrideFile", copy::override_file),
            ("cpSyncCopyDir", copy::copy_directory),
            ("legacyMainResolve", legacy_main_resolve),
            ("getFormatOfExtensionlessFile", |rt, args| {
                use std::io::Read;
                let path = bytes_arg(rt, args.get(0))?;
                let mut magic = [0; 4];
                let read =
                    std::fs::File::open(as_path(&path)).and_then(|mut f| f.read_exact(&mut magic));
                // WebAssembly begins so; all else counts as JavaScript.
                Ok(((read.is_ok() && magic == *b"\0asm") as i32).into())
            }),
        ],
    );
    request::define_request(rt, target);
    handle::define(rt, target);
    watch::define_stat_watcher(rt, target);
    Ok(())
}

// ---------------------------------------------------------------------------
// Arguments

pub fn cstring(path: &[u8], syscall: &'static str) -> std::result::Result<CString, Failure> {
    CString::new(path).map_err(|_| Failure::new(uv::EINVAL, syscall).at(path))
}
pub fn as_path(path: &[u8]) -> &std::path::Path {
    use std::os::unix::ffi::OsStrExt;
    std::path::Path::new(std::ffi::OsStr::from_bytes(path))
}
pub fn encoding_arg(args: &Args, i: usize) -> Encoding {
    Encoding::from_value(args.get(i), Encoding::Utf8)
}
fn open_args(rt: &mut Runtime, args: &Args) -> Result<(Vec<u8>, i32, u32)> {
    Ok((
        bytes_arg(rt, args.get(0))?,
        int_arg(args, 1),
        int_arg(args, 2) as u32,
    ))
}
fn owner_args(rt: &mut Runtime, args: &Args) -> Result<(Vec<u8>, u32, u32)> {
    // -1 leaves one as it is.
    let id = |i| number_arg(args, i) as i64 as u32;
    Ok((bytes_arg(rt, args.get(0))?, id(1), id(2)))
}
/// Seconds as arguments 1 and 2.
fn times_arg(args: &Args) -> [libc::timespec; 2] {
    [1, 2].map(|i| {
        let time = number_arg(args, i);
        if time.is_infinite() {
            return libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_NOW,
            };
        }
        if time.is_nan() {
            return libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            };
        }
        // As exact as microseconds, as libuv has it.
        let micros = (time * 1e6).floor();
        let seconds = (micros / 1e6).floor();
        let nanos = ((micros - seconds * 1e6) * 1000.0) as i64;
        libc::timespec {
            tv_sec: seconds as i64,
            tv_nsec: nanos.clamp(0, 999_999_999),
        }
    })
}
/// An offset in a file; `None` is where the file is now.
fn position_arg(value: Value) -> Option<i64> {
    let position = if value.is_bigint() {
        opon_vm::bigint::to_i64(value).unwrap_or(-1)
    } else if value.is_number() {
        value.as_number() as i64
    } else {
        -1
    };
    (position >= 0).then_some(position)
}

// ---------------------------------------------------------------------------
// Common forms

fn on_path(
    rt: &mut Runtime,
    request: Value,
    path: Vec<u8>,
    syscall: &'static str,
    f: impl FnOnce(*const libc::c_char) -> i32 + Send + 'static,
) -> Result {
    simple(rt, request, move || {
        let name = cstring(&path, syscall)?;
        match f(name.as_ptr()) {
            0 => Ok(Outcome::Nothing),
            _ => Err(Failure::new(uv::last_error(), syscall).at(&path)),
        }
    })
}
/// Two paths as the first arguments and the request as argument `i`.
fn on_two(
    rt: &mut Runtime,
    args: &Args,
    i: usize,
    syscall: &'static str,
    f: fn(*const libc::c_char, *const libc::c_char) -> i32,
) -> Result {
    let (from, to) = (bytes_arg(rt, args.get(0))?, bytes_arg(rt, args.get(1))?);
    simple(rt, args.get(i), move || {
        let (a, b) = (cstring(&from, syscall)?, cstring(&to, syscall)?);
        match f(a.as_ptr(), b.as_ptr()) {
            0 => Ok(Outcome::Nothing),
            _ => Err(Failure::new(uv::last_error(), syscall).at(&from).to(&to)),
        }
    })
}
/// A descriptor as the first argument and the request as argument `i`.
fn on_fd(
    rt: &mut Runtime,
    args: &Args,
    i: usize,
    syscall: &'static str,
    f: impl FnOnce(i32) -> i32 + Send + 'static,
) -> Result {
    let fd = int_arg(args, 0);
    simple(rt, args.get(i), move || match f(fd) {
        0 => Ok(Outcome::Nothing),
        _ => Err(Failure::new(uv::last_error(), syscall)),
    })
}

/// Calls `f` again as long as a signal interrupts it.
pub fn retry(mut f: impl FnMut() -> isize) -> std::result::Result<usize, i32> {
    loop {
        let n = f();
        if n >= 0 {
            return Ok(n as usize);
        }
        let error = uv::last_error();
        if error != -libc::EINTR {
            return Err(error);
        }
    }
}

pub fn open(path: &[u8], flags: i32, mode: u32) -> std::result::Result<i32, Failure> {
    let name = cstring(path, "open")?;
    // SAFETY: a valid string.
    retry(|| unsafe { libc::open(name.as_ptr(), flags | libc::O_CLOEXEC, mode) } as isize)
        .map(|fd| fd as i32)
        .map_err(|errno| Failure::new(errno, "open").at(path))
}

// ---------------------------------------------------------------------------
// Reading and writing

fn read_some(
    fd: i32,
    bytes: *mut u8,
    length: usize,
    position: Option<i64>,
) -> std::result::Result<usize, i32> {
    // SAFETY (both): the callers have that much room.
    retry(|| match position {
        Some(at) => unsafe { libc::pread(fd, bytes.cast(), length, at) },
        None => unsafe { libc::read(fd, bytes.cast(), length) },
    })
}
fn write_some(fd: i32, bytes: &[u8], position: Option<i64>) -> std::result::Result<usize, i32> {
    // SAFETY (both): a valid slice.
    retry(|| match position {
        Some(at) => unsafe { libc::pwrite(fd, bytes.as_ptr().cast(), bytes.len(), at) },
        None => unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) },
    })
}

#[cold]
fn out_of_bounds<T>(rt: &mut Runtime) -> Result<T> {
    throw_code(
        rt,
        ErrorKind::Range,
        "ERR_OUT_OF_RANGE",
        "The range is outside of the buffer",
    )
}

/// (fd, buffer, offset, length, position, request)
fn read(rt: &mut Runtime, args: &Args) -> Result {
    let (fd, offset, length) = (
        int_arg(args, 0),
        number_arg(args, 2) as usize,
        number_arg(args, 3) as usize,
    );
    let position = position_arg(args.get(4));
    let room = slice_of(args.get(1)).and_then(|b| b.get_mut(offset..offset.checked_add(length)?));
    let Some(room) = room else {
        return out_of_bounds(rt);
    };
    let request = args.get(5);
    if !request::is_async(rt, request) {
        return match read_some(fd, room.as_mut_ptr(), length, position) {
            Ok(n) => Ok(n.into()),
            Err(errno) => {
                let error = Failure::new(errno, "read").to_error(rt);
                rt.throw(error)
            }
        };
    }
    let held = rt.new_array_from(&[args.get(1)]);
    // Not into the buffer itself: the program can take that away meanwhile.
    answer(rt, request, held.into(), move || {
        let mut data = Vec::with_capacity(length);
        let n = read_some(fd, data.as_mut_ptr(), length, position)
            .map_err(|e| Failure::new(e, "read"))?;
        // SAFETY: that much was filled.
        unsafe { data.set_len(n) };
        Ok(Outcome::Read {
            data: vec![data],
            offsets: vec![offset],
            count: n,
        })
    })
}

/// (fd, buffers, position, request)
fn read_buffers(rt: &mut Runtime, args: &Args) -> Result {
    let fd = int_arg(args, 0);
    let list = rt.list_from_array_like(args.get(1))?;
    let position = position_arg(args.get(2));
    let lengths: Vec<usize> = list
        .iter()
        .map(|b| slice_of(*b).map_or(0, |b| b.len()))
        .collect();
    let held = list.into_array(rt);
    answer(rt, args.get(3), held.into(), move || {
        let mut data: Vec<Vec<u8>> = lengths.iter().map(|&n| Vec::with_capacity(n)).collect();
        let mut count = 0;
        for part in &mut data {
            let at = position.map(|p| p + count as i64);
            let length = part.capacity();
            let n = read_some(fd, part.as_mut_ptr(), length, at)
                .map_err(|e| Failure::new(e, "read"))?;
            // SAFETY: that much was filled.
            unsafe { part.set_len(n) };
            count += n;
            if n < length {
                break;
            }
        }
        let offsets = vec![0; data.len()];
        Ok(Outcome::Read {
            data,
            offsets,
            count,
        })
    })
}

/// Writes at once for a synchronous call, whose errors may go into an object
/// that is argument `ctx`.
fn write_now(
    rt: &mut Runtime,
    args: &Args,
    ctx: usize,
    fd: i32,
    bytes: &[u8],
    position: Option<i64>,
) -> Result {
    match write_some(fd, bytes, position) {
        Ok(n) => Ok(n.into()),
        Err(errno) => match args.get(ctx).as_object() {
            Some(ctx) => {
                uv::fill_context(rt, ctx, errno, "write");
                Ok(Value::UNDEFINED)
            }
            None => {
                let error = Failure::new(errno, "write").to_error(rt);
                rt.throw(error)
            }
        },
    }
}
fn write_later(
    rt: &mut Runtime,
    request: Value,
    fd: i32,
    bytes: Vec<u8>,
    position: Option<i64>,
) -> Result {
    simple(rt, request, move || {
        let n = write_some(fd, &bytes, position).map_err(|e| Failure::new(e, "write"))?;
        Ok(Outcome::Number(n as f64))
    })
}

/// (fd, buffer, offset, length, position, request, ctx)
fn write_buffer(rt: &mut Runtime, args: &Args) -> Result {
    let (fd, offset, length) = (
        int_arg(args, 0),
        number_arg(args, 2) as usize,
        number_arg(args, 3) as usize,
    );
    let position = position_arg(args.get(4));
    let bytes = slice_of(args.get(1)).and_then(|b| b.get(offset..offset.checked_add(length)?));
    let Some(bytes) = bytes else {
        return out_of_bounds(rt);
    };
    let request = args.get(5);
    if request::is_async(rt, request) {
        return write_later(rt, request, fd, bytes.to_vec(), position);
    }
    write_now(rt, args, 6, fd, bytes, position)
}
/// (fd, buffers, position, request)
fn write_buffers(rt: &mut Runtime, args: &Args) -> Result {
    let fd = int_arg(args, 0);
    let mut bytes = Vec::new();
    for &part in rt.list_from_array_like(args.get(1))?.iter() {
        bytes.extend_from_slice(slice_of(part).map_or(&[], |b| b));
    }
    let (position, request) = (position_arg(args.get(2)), args.get(3));
    if request::is_async(rt, request) {
        return write_later(rt, request, fd, bytes, position);
    }
    write_now(rt, args, 4, fd, &bytes, position)
}
/// (fd, string, position, encoding, request, ctx)
fn write_string(rt: &mut Runtime, args: &Args) -> Result {
    let fd = int_arg(args, 0);
    let s = rt.to_string(args.get(1))?;
    let bytes = encoding::encode(s, encoding_arg(args, 3));
    let (position, request) = (position_arg(args.get(2)), args.get(4));
    if request::is_async(rt, request) {
        return write_later(rt, request, fd, bytes, position);
    }
    write_now(rt, args, 5, fd, &bytes, position)
}

/// A path or descriptor as the first argument. `f` gets an open file.
fn with_file(
    rt: &mut Runtime,
    args: &Args,
    flags: i32,
    mode: u32,
    f: impl FnOnce(i32) -> Done,
) -> Result {
    if args.get(0).is_number() {
        let fd = int_arg(args, 0);
        return simple_now(rt, || f(fd));
    }
    let path = bytes_arg(rt, args.get(0))?;
    simple_now(rt, || {
        let fd = open(&path, flags, mode)?;
        let done = f(fd);
        // SAFETY: opened above.
        unsafe { libc::close(fd) };
        done
    })
}
fn simple_now(rt: &mut Runtime, work: impl FnOnce() -> Done) -> Result {
    let done = work();
    simple(rt, Value::UNDEFINED, move || done)
}

/// (path or fd, flags)
fn read_file_utf8(rt: &mut Runtime, args: &Args) -> Result {
    with_file(rt, args, int_arg(args, 1), 0o666, |fd| {
        // SAFETY: room for the answer; all zeros are valid.
        let size = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            if libc::fstat(fd, &mut stat) == 0 {
                stat.st_size.max(0) as usize
            } else {
                0
            }
        };
        // One more byte, so that the end shows without growing.
        let mut data: Vec<u8> = Vec::with_capacity(size + 1);
        loop {
            if data.capacity() - data.len() < 1 {
                data.reserve(8192.max(data.len()));
            }
            let room = data.capacity() - data.len();
            // SAFETY: inside the capacity, and `read` fills what it says.
            unsafe {
                let n = read_some(fd, data.as_mut_ptr().add(data.len()), room, None)
                    .map_err(|e| Failure::new(e, "read"))?;
                if n == 0 {
                    break;
                }
                data.set_len(data.len() + n);
            }
        }
        Ok(Outcome::Text(data, Encoding::Utf8))
    })
}
/// (path or fd, text, flags, mode)
fn write_file_utf8(rt: &mut Runtime, args: &Args) -> Result {
    let s = rt.to_string(args.get(1))?;
    let bytes = encoding::encode(s, Encoding::Utf8);
    with_file(rt, args, int_arg(args, 2), int_arg(args, 3) as u32, |fd| {
        let mut at = 0;
        while at < bytes.len() {
            at += write_some(fd, &bytes[at..], None).map_err(|e| Failure::new(e, "write"))?;
        }
        Ok(Outcome::Nothing)
    })
}

// ---------------------------------------------------------------------------
// Looking at files

/// (path, bigint, request, throwIfNoEntry)
fn stat(rt: &mut Runtime, args: &Args, syscall: &'static str) -> Result {
    let (path, big) = (bytes_arg(rt, args.get(0))?, bool_arg(args, 1));
    let request = args.get(2);
    let may_be_missing = args.len() > 3 && !bool_arg(args, 3);
    let work = move || {
        let name = cstring(&path, syscall)?;
        let errno = match request::stat(libc::AT_FDCWD, Some(&name), syscall == "stat") {
            Ok(stat) => return Ok(Outcome::Stat(stat, big)),
            Err(errno) => errno,
        };
        if may_be_missing && (errno == -libc::ENOENT || errno == -libc::ENOTDIR) {
            return Ok(Outcome::Nothing);
        }
        Err(Failure::new(errno, syscall).at(&path))
    };
    simple(rt, request, work)
}

/// 0 for a file, 1 for a directory, negative for neither.
pub fn module_stat(path: &[u8]) -> i32 {
    let Ok(name) = CString::new(path) else {
        return uv::EINVAL;
    };
    // SAFETY: a valid string, and room for the answer.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::stat(name.as_ptr(), &mut stat) != 0 {
            return uv::last_error();
        }
        (stat.st_mode & libc::S_IFMT == libc::S_IFDIR) as i32
    }
}

fn read_link(path: &[u8]) -> std::result::Result<Vec<u8>, i32> {
    use std::os::unix::ffi::OsStringExt;
    let target = std::fs::read_link(as_path(path)).map_err(|e| uv::from_io(&e))?;
    Ok(target.into_os_string().into_vec())
}
fn real_path(path: &[u8]) -> std::result::Result<Vec<u8>, i32> {
    use std::os::unix::ffi::OsStringExt;
    let real = std::fs::canonicalize(as_path(path)).map_err(|e| uv::from_io(&e))?;
    Ok(real.into_os_string().into_vec())
}

/// `UV_DIRENT_*` for the type in a directory entry.
fn entry_type(kind: u8) -> i32 {
    match kind {
        libc::DT_REG => 1,
        libc::DT_DIR => 2,
        libc::DT_LNK => 3,
        libc::DT_FIFO => 4,
        libc::DT_SOCK => 5,
        libc::DT_CHR => 6,
        libc::DT_BLK => 7,
        _ => 0,
    }
}

fn read_directory(path: &[u8], encoding: Encoding, with_types: bool) -> Done {
    let fail = |errno| Failure::new(errno, "scandir").at(path);
    let name = cstring(path, "scandir")?;
    let mut entries = Vec::new();
    // SAFETY: the stream is open until it is closed; an entry is copied before
    // the next one is read.
    unsafe {
        let stream = libc::opendir(name.as_ptr());
        if stream.is_null() {
            return Err(fail(uv::last_error()));
        }
        loop {
            *libc::__errno_location() = 0;
            let entry = libc::readdir(stream);
            if entry.is_null() {
                let errno = uv::last_error();
                libc::closedir(stream);
                if errno != 0 {
                    return Err(fail(errno));
                }
                break;
            }
            let name = std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes();
            if name != b"." && name != b".." {
                entries.push((name.to_vec(), entry_type((*entry).d_type)));
            }
        }
    }
    entries.sort();
    let types = with_types.then(|| entries.iter().map(|e| e.1).collect());
    Ok(Outcome::Entries {
        names: entries.into_iter().map(|e| e.0).collect(),
        types,
        encoding,
    })
}

/// With `recursive`, results in the first directory that had to be made.
fn make_directory(path: &[u8], mode: u32, recursive: bool) -> Done {
    let make = |path: &[u8]| {
        let name = cstring(path, "mkdir")?;
        // SAFETY: a valid string.
        match unsafe { libc::mkdir(name.as_ptr(), mode) } {
            0 => Ok(0),
            _ => Ok(uv::last_error()),
        }
    };
    let fail = |errno, path: &[u8]| Err(Failure::new(errno, "mkdir").at(path));
    if !recursive {
        return match make(path)? {
            0 => Ok(Outcome::Nothing),
            errno => fail(errno, path),
        };
    }
    let mut first = None;
    let mut waiting = vec![path.to_vec()];
    while let Some(next) = waiting.pop() {
        match make(&next)? {
            0 => first = first.or(Some(next)),
            errno if errno == -libc::ENOENT => {
                let end = next.iter().rposition(|b| *b == b'/').unwrap_or(0);
                let parent = next[..end].to_vec();
                if parent.is_empty() || parent == next {
                    return fail(errno, &next);
                }
                waiting.extend([next, parent]);
            }
            errno if errno == -libc::EACCES || errno == -libc::ENOSPC || errno == -libc::EPERM => {
                return fail(errno, &next);
            }
            errno => match module_stat(&next) {
                1 => {}
                // Something else is there: as an error of the whole path if
                // that is below it.
                0 if waiting.is_empty() => return fail(errno, &next),
                0 => return fail(-libc::ENOTDIR, path),
                error => return fail(error, &next),
            },
        }
    }
    Ok(match first {
        Some(first) => Outcome::Text(first, Encoding::Utf8),
        None => Outcome::Nothing,
    })
}

/// (directory of the package, main, base): which of ten places the main file
/// is in.
fn legacy_main_resolve(rt: &mut Runtime, args: &Args) -> Result {
    let directory = bytes_arg(rt, args.get(0))?;
    let is_file = |name: &str| {
        module_stat(
            as_path(&directory)
                .join(name)
                .as_os_str()
                .as_encoded_bytes(),
        ) == 0
    };
    if let Some(main) = args.get(1).as_string() {
        let main = main.to_rust_string();
        let endings = [
            "",
            ".js",
            ".json",
            ".node",
            "/index.js",
            "/index.json",
            "/index.node",
        ];
        // Relative to the package even if it looks absolute.
        let main = format!("./{main}");
        if let Some(i) = endings
            .iter()
            .position(|end| is_file(&format!("{main}{end}")))
        {
            return Ok(i.into());
        }
    }
    if let Some(i) = ["index.js", "index.json", "index.node"]
        .iter()
        .position(|name| is_file(name))
    {
        return Ok((i + 7).into());
    }
    let mut message = format!(
        "Cannot find package '{}'",
        String::from_utf8_lossy(&directory)
    );
    if let Some(base) = args.get(2).as_string() {
        let base = base.to_rust_string();
        let base = opon_std::url::Url::parse(&base, None)
            .filter(|u| u.scheme == "file")
            .map_or(base, |u| {
                String::from_utf8_lossy(&opon_std::url::percent_decode(u.path_text().as_bytes()))
                    .into_owned()
            });
        message.push_str(&format!(" imported from {base}"));
    }
    throw_code(rt, ErrorKind::Error, "ERR_MODULE_NOT_FOUND", &message)
}
