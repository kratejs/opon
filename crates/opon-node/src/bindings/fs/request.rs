//! How calls of the `fs` binding answer. Each takes a request as its last
//! argument:
//!
//! - undefined: the work is done at once, and errors are thrown;
//! - an `FSReqCallback`: it is done on the thread pool, then
//!   `request.oncomplete(error, result)` is called;
//! - `kUsePromises`: the same, but the call returns a promise.

use crate::encoding::{self, Encoding};
use crate::env::env;
use crate::support::{Shared, uv_exception};
use crate::wrap;
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Object, Result, Runtime, Value};

/// A failed system call.
#[derive(Debug, Clone)]
pub struct Failure {
    pub errno: i32,
    pub syscall: &'static str,
    pub path: Option<Vec<u8>>,
    pub dest: Option<Vec<u8>>,
}
impl Failure {
    pub fn new(errno: i32, syscall: &'static str) -> Failure {
        Failure {
            errno,
            syscall,
            path: None,
            dest: None,
        }
    }
    pub fn at(mut self, path: &[u8]) -> Failure {
        self.path = Some(path.to_vec());
        self
    }
    pub fn to(mut self, dest: &[u8]) -> Failure {
        self.dest = Some(dest.to_vec());
        self
    }
    pub fn to_error(&self, rt: &mut Runtime) -> Value {
        uv_exception(
            rt,
            self.errno,
            self.syscall,
            self.path.as_deref(),
            self.dest.as_deref(),
        )
    }
}

/// What a call results in, made on any thread.
pub enum Outcome {
    Nothing,
    Number(f64),
    /// Text or, with `Encoding::Buffer`, bytes.
    Text(Vec<u8>, Encoding),
    Stat(Stat, bool),
    StatFs(Box<libc::statfs>, bool),
    /// Names and, if asked for, types of directory entries.
    Entries {
        names: Vec<Vec<u8>>,
        types: Option<Vec<i32>>,
        encoding: Encoding,
    },
    /// Names and types in turn, or null at the end.
    Stream(Option<Vec<(Vec<u8>, i32)>>, Encoding),
    /// Bytes for a buffer, from an offset on. The result is their count.
    Read {
        data: Vec<Vec<u8>>,
        offsets: Vec<usize>,
        count: usize,
    },
    /// A descriptor to wrap.
    Handle(i32),
    Directory(super::directory::Directory),
}
pub type Done = std::result::Result<Outcome, Failure>;

/// The arrays that `stat` answers in.
pub struct StatArrays {
    pub numbers: Shared<f64>,
    pub bigints: Shared<i64>,
    pub fs_numbers: Shared<f64>,
    pub fs_bigints: Shared<i64>,
}
impl NativeData for StatArrays {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[
            self.numbers.array,
            self.bigints.array,
            self.fs_numbers.array,
            self.fs_bigints.array,
        ]);
    }
}
pub const STAT_FIELDS: usize = 18;

/// The fields in the order of the arrays.
pub type Stat = [i64; STAT_FIELDS];

/// What the system knows about a file. Without `path`, `fd` is the file.
pub fn stat(
    fd: i32,
    path: Option<&std::ffi::CStr>,
    follow: bool,
) -> std::result::Result<Stat, i32> {
    let mut flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    if path.is_none() {
        flags |= libc::AT_EMPTY_PATH;
    }
    let wanted = libc::STATX_BASIC_STATS | libc::STATX_BTIME;
    // SAFETY: a valid string, and room for the answer.
    let s = unsafe {
        let mut s: libc::statx = std::mem::zeroed();
        if libc::statx(fd, path.unwrap_or(c"").as_ptr(), flags, wanted, &mut s) != 0 {
            return Err(crate::uv::last_error());
        }
        s
    };
    Ok([
        libc::makedev(s.stx_dev_major, s.stx_dev_minor) as i64,
        s.stx_mode as i64,
        s.stx_nlink as i64,
        s.stx_uid as i64,
        s.stx_gid as i64,
        libc::makedev(s.stx_rdev_major, s.stx_rdev_minor) as i64,
        s.stx_blksize as i64,
        s.stx_ino as i64,
        s.stx_size as i64,
        s.stx_blocks as i64,
        s.stx_atime.tv_sec,
        s.stx_atime.tv_nsec as i64,
        s.stx_mtime.tv_sec,
        s.stx_mtime.tv_nsec as i64,
        s.stx_ctime.tv_sec,
        s.stx_ctime.tv_nsec as i64,
        s.stx_btime.tv_sec,
        s.stx_btime.tv_nsec as i64,
    ])
}

/// Writes numbers into one of two arrays, from `at` on, and returns it.
pub fn write_fields(
    numbers: &Shared<f64>,
    bigints: &Shared<i64>,
    fields: &[i64],
    at: usize,
    big: bool,
) -> Value {
    for (i, &field) in fields.iter().enumerate() {
        if big {
            bigints.set(at + i, field)
        } else {
            numbers.set(at + i, field as f64)
        }
    }
    if big { bigints.array } else { numbers.array }
}

impl Outcome {
    /// Makes the value. `shared` lets `stat` use the arrays of the binding,
    /// which the caller then reads at once.
    fn to_value(self, rt: &mut Runtime, held: Value, shared: bool) -> Result {
        Ok(match self {
            Outcome::Nothing => Value::UNDEFINED,
            Outcome::Number(n) => Value::number(n),
            Outcome::Text(bytes, encoding) => encoding::decode(rt, &bytes, encoding)?,
            Outcome::Stat(fields, big) => {
                if shared {
                    let arrays = rt.extension::<StatArrays>().expect("made with the binding");
                    write_fields(&arrays.numbers, &arrays.bigints, &fields, 0, big)
                } else {
                    own_array(rt, &fields, big)
                }
            }
            Outcome::StatFs(s, big) => {
                // Three of them have another type in musl.
                let fields: [i64; 8] = [
                    s.f_type as _,
                    s.f_bsize as _,
                    s.f_blocks as i64,
                    s.f_bfree as i64,
                    s.f_bavail as i64,
                    s.f_files as i64,
                    s.f_ffree as i64,
                    s.f_frsize as _,
                ];
                if shared {
                    let arrays = rt.extension::<StatArrays>().expect("made with the binding");
                    write_fields(&arrays.fs_numbers, &arrays.fs_bigints, &fields, 0, big)
                } else {
                    own_array(rt, &fields, big)
                }
            }
            Outcome::Entries {
                names,
                types,
                encoding,
            } => {
                let list = rt.new_array();
                rt.reserve_elements(list, names.len());
                for name in &names {
                    let name = encoding::decode(rt, name, encoding)?;
                    crate::support::push(rt, list, name);
                }
                match types {
                    None => list.into(),
                    Some(types) => {
                        let types: Vec<Value> = types.into_iter().map(Value::int).collect();
                        let types = rt.new_array_from(&types);
                        rt.new_array_from(&[list.into(), types.into()]).into()
                    }
                }
            }
            Outcome::Stream(None, _) => Value::NULL,
            Outcome::Stream(Some(entries), encoding) => {
                let list = rt.new_array();
                for (name, kind) in &entries {
                    let name = encoding::decode(rt, name, encoding)?;
                    crate::support::push(rt, list, name);
                    crate::support::push(rt, list, Value::int(*kind));
                }
                list.into()
            }
            Outcome::Read {
                data,
                offsets,
                count,
            } => {
                // `held` starts with the buffers that were to be filled.
                let buffers = held.as_object();
                for (i, bytes) in data.iter().enumerate() {
                    let buffer = buffers
                        .and_then(|b| b.dense(i as u32))
                        .and_then(crate::support::slice_of);
                    if let Some(buffer) = buffer
                        && let Some(room) = buffer.get_mut(offsets[i]..)
                    {
                        // The buffer may have been detached meanwhile.
                        let length = bytes.len().min(room.len());
                        room[..length].copy_from_slice(&bytes[..length]);
                    }
                }
                count.into()
            }
            Outcome::Handle(fd) => super::handle::new(rt, fd)?.into(),
            Outcome::Directory(directory) => super::directory::new(rt, directory).into(),
        })
    }
}

fn own_array(rt: &mut Runtime, fields: &[i64], big: bool) -> Value {
    if big {
        let array = Shared::bigint64(rt, fields.len());
        fields
            .iter()
            .enumerate()
            .for_each(|(i, &f)| array.set(i, f));
        array.array
    } else {
        let array = Shared::float64(rt, fields.len());
        fields
            .iter()
            .enumerate()
            .for_each(|(i, &f)| array.set(i, f as f64));
        array.array
    }
}

/// Whether a request argument asks for work to be done elsewhere.
pub fn is_async(rt: &Runtime, request: Value) -> bool {
    request.is_object() || request == env(rt).symbol("fs_use_promises_symbol").into()
}

/// Does `work` as `request` says. `held` is an array whose first elements are
/// buffers to fill, if the work reads into any.
pub fn answer(
    rt: &mut Runtime,
    request: Value,
    held: Value,
    work: impl FnOnce() -> Done + Send + 'static,
) -> Result {
    if let Some(object) = request.as_object() {
        let all = rt.new_array_from(&[object.into(), held]);
        crate::pool::queue_work(rt, all.into(), work, |rt, all, done| {
            let all = all.as_object().expect("made above");
            let request = all
                .dense(0)
                .and_then(|r| r.as_object())
                .expect("made above");
            let held = all.dense(1).expect("made above");
            match done {
                Ok(outcome) => match outcome.to_value(rt, held, true) {
                    Ok(Value::UNDEFINED) => wrap::finish(rt, request, &[Value::NULL]),
                    Ok(value) => wrap::finish(rt, request, &[Value::NULL, value]),
                    Err(_) => {
                        let error = rt.take_exception();
                        wrap::finish(rt, request, &[error]);
                    }
                },
                Err(failure) => {
                    let error = failure.to_error(rt);
                    wrap::finish(rt, request, &[error]);
                }
            }
            Ok(())
        });
        return Ok(Value::UNDEFINED);
    }
    if is_async(rt, request) {
        let promise = rt.new_promise();
        let ids = crate::async_hooks::new_resource(rt, promise, "FSREQPROMISE");
        let all = rt.new_array_from(&[promise.into(), held]);
        crate::pool::queue_work(rt, all.into(), work, move |rt, all, done| {
            let all = all.as_object().expect("made above");
            let promise = all
                .dense(0)
                .and_then(|p| p.as_object())
                .expect("made above");
            let held = all.dense(1).expect("made above");
            let value = match done {
                Ok(outcome) => outcome.to_value(rt, held, false),
                Err(failure) => {
                    let error = failure.to_error(rt);
                    rt.throw(error)
                }
            };
            let result = crate::async_hooks::in_scope(rt, promise.into(), ids, |rt| {
                match rt.catch(value)? {
                    Ok(value) => rt.resolve_promise(promise, value),
                    Err(error) => rt.reject_promise(promise, error),
                }
                Ok(Value::UNDEFINED)
            });
            crate::async_hooks::emit_destroy(rt, ids.id);
            result.map(drop)
        });
        return Ok(promise.into());
    }
    match work() {
        Ok(outcome) => outcome.to_value(rt, held, true),
        Err(failure) => {
            let error = failure.to_error(rt);
            rt.throw(error)
        }
    }
}

/// `answer` for work without buffers.
pub fn simple(
    rt: &mut Runtime,
    request: Value,
    work: impl FnOnce() -> Done + Send + 'static,
) -> Result {
    answer(rt, request, Value::UNDEFINED, work)
}

/// `FSReqCallback`: a request of the callback API.
pub fn define_request(rt: &mut Runtime, target: Object) {
    wrap::define_class(
        rt,
        target,
        "FSReqCallback",
        wrap::Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "FSREQCALLBACK", wrap::NoState),
        &[],
    );
}
