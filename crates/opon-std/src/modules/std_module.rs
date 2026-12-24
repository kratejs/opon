//! `qjs:std`: files, the environment and scripts.

use super::{Export, Exports, function, with_magic};
use crate::file::Stream;
use crate::format::format;
use crate::host::{
    SharedStream, array_buffer, bool_option, class, host, prototype, slice, text_value, to_bytes,
    to_c_string, to_int64,
};
use crate::script;
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::object::{NativeData, Object};
use opon_vm::shape::attr;
use opon_vm::{Args, Result, Runtime, Value};
use std::cell::RefCell;
use std::os::fd::IntoRawFd;
use std::process::{Command, Stdio};
use std::rc::Rc;

pub(super) const EXPORTS: Exports = &[
    ("exit", function(exit, 1)),
    ("gc", function(gc, 0)),
    ("evalScript", function(script::eval_script, 1)),
    ("loadScript", function(script::load_script, 1)),
    ("getenv", function(getenv, 1)),
    ("setenv", function(setenv, 2)),
    ("unsetenv", function(unsetenv, 1)),
    ("getenviron", function(getenviron, 1)),
    ("urlGet", function(crate::http::url_get, 1)),
    ("loadFile", function(load_file, 1)),
    ("writeFile", function(write_file, 2)),
    ("strerror", function(strerror, 1)),
    ("open", function(open, 2)),
    ("popen", function(popen, 2)),
    ("tmpfile", function(tmpfile, 0)),
    ("fdopen", function(fdopen, 2)),
    ("puts", with_magic(puts, 1, TO_STDOUT)),
    ("printf", with_magic(printf, 1, TO_STDOUT)),
    ("sprintf", function(sprintf, 1)),
    ("SEEK_SET", Export::Int(libc::SEEK_SET as i64)),
    ("SEEK_CUR", Export::Int(libc::SEEK_CUR as i64)),
    ("SEEK_END", Export::Int(libc::SEEK_END as i64)),
    ("Error", Export::Make(error_object)),
    (
        "in",
        Export::Make(|rt| standard(rt, host(rt).stdin.clone())),
    ),
    (
        "out",
        Export::Make(|rt| standard(rt, host(rt).stdout.clone())),
    ),
    (
        "err",
        Export::Make(|rt| standard(rt, host(rt).stderr.clone())),
    ),
];

const TO_STDOUT: i32 = 0;
const TO_THIS: i32 = 1;

fn error_object(rt: &mut Runtime) -> Result {
    let o = rt.new_object();
    for (name, code) in [
        ("EINVAL", libc::EINVAL),
        ("EIO", libc::EIO),
        ("EACCES", libc::EACCES),
        ("EEXIST", libc::EEXIST),
        ("ENOSPC", libc::ENOSPC),
        ("ENOSYS", libc::ENOSYS),
        ("EBUSY", libc::EBUSY),
        ("ENOENT", libc::ENOENT),
        ("EPERM", libc::EPERM),
        ("EPIPE", libc::EPIPE),
        ("EBADF", libc::EBADF),
    ] {
        rt.define_builtin(o, name, code.into(), attr::CONFIGURABLE);
    }
    Ok(o.into())
}

// --- The process ------------------------------------------------------------------

fn exit(rt: &mut Runtime, args: &Args) -> Result {
    let status = rt.to_int32(args.get(0)).unwrap_or(-1);
    host(rt).flush_all();
    crate::modules::os_module::restore_terminal();
    std::process::exit(status)
}

pub(super) fn gc(rt: &mut Runtime, _: &Args) -> Result {
    rt.collect();
    Ok(Value::UNDEFINED)
}

/// An environment variable's name, unless no variable can have it.
fn variable(rt: &mut Runtime, value: Value) -> Result<Option<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStringExt;
    let name = to_bytes(rt, value)?;
    let is_valid = !name.is_empty() && !name.contains(&0) && !name.contains(&b'=');
    Ok(is_valid.then(|| std::ffi::OsString::from_vec(name)))
}

fn getenv(rt: &mut Runtime, args: &Args) -> Result {
    use std::os::unix::ffi::OsStrExt;
    let Some(name) = variable(rt, args.get(0))? else {
        return Ok(Value::UNDEFINED);
    };
    Ok(match std::env::var_os(name) {
        Some(value) => text_value(rt, value.as_bytes()),
        None => Value::UNDEFINED,
    })
}

fn setenv(rt: &mut Runtime, args: &Args) -> Result {
    use std::os::unix::ffi::OsStringExt;
    let name = variable(rt, args.get(0))?;
    let value = to_c_string(rt, args.get(1))?.into_bytes();
    if let Some(name) = name {
        // SAFETY: Rust's own readers take the same lock. C code that reads the
        // environment on another thread is as unprotected as in quickjs-ng.
        unsafe { std::env::set_var(name, std::ffi::OsString::from_vec(value)) };
    }
    Ok(Value::UNDEFINED)
}

fn unsetenv(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(name) = variable(rt, args.get(0))? {
        // SAFETY: as above.
        unsafe { std::env::remove_var(name) };
    }
    Ok(Value::UNDEFINED)
}

fn getenviron(rt: &mut Runtime, _: &Args) -> Result {
    use std::os::unix::ffi::OsStrExt;
    let o = rt.new_object();
    for (name, value) in std::env::vars_os() {
        let name = text_value(rt, name.as_bytes());
        let key = rt.to_property_key(name)?;
        let value = text_value(rt, value.as_bytes());
        rt.put_own(o, key, value, attr::ALL);
    }
    Ok(o.into())
}

fn strerror(rt: &mut Runtime, args: &Args) -> Result {
    let code = rt.to_int32(args.get(0))?;
    let mut buffer = [0; 256];
    // SAFETY: room for as many bytes as it is told, of which the last stays 0.
    unsafe { libc::strerror_r(code, buffer.as_mut_ptr(), buffer.len() - 1) };
    let text: Vec<u8> = buffer
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    Ok(text_value(rt, &text))
}

// --- Whole files ------------------------------------------------------------------

fn path_of(rt: &mut Runtime, value: Value) -> Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Ok(std::ffi::OsString::from_vec(to_c_string(rt, value)?.into_bytes()).into())
}

fn load_file(rt: &mut Runtime, args: &Args) -> Result {
    let is_binary = bool_option(rt, args.get(1), "binary", false)?;
    let path = path_of(rt, args.get(0))?;
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(Value::NULL);
    };
    if is_binary {
        return Ok(rt.new_uint8_array(&bytes)?.into());
    }
    Ok(text_value(rt, &bytes))
}

fn write_file(rt: &mut Runtime, args: &Args) -> Result {
    let path = path_of(rt, args.get(0))?;
    let data = args.get(1);
    let mut buffer = data;
    if let Some(o) = data.as_object() {
        // As quickjs-ng: the whole buffer of a view.
        let whole = rt.get_str(o, "buffer")?;
        if whole
            .as_object()
            .is_some_and(opon_vm::typed_array::is_buffer)
        {
            buffer = whole;
        }
    }
    let is_buffer = buffer
        .as_object()
        .is_some_and(opon_vm::typed_array::is_buffer);
    let bytes = if is_buffer {
        let (ptr, len) = array_buffer(rt, buffer)?;
        // SAFETY: the buffer's bytes; copied before anything else runs.
        unsafe { slice(ptr, len) }.to_vec()
    } else if data.is_undefined() {
        Vec::new()
    } else {
        to_bytes(rt, data)?
    };
    match std::fs::write(&path, bytes) {
        Ok(()) => Ok(Value::UNDEFINED),
        Err(error) => {
            let message = format!("error opening {} for writing: {error}", path.display());
            rt.throw_error(ErrorKind::Error, &message)
        }
    }
}

// --- FILE -------------------------------------------------------------------------

/// A `FILE` object. The stream is gone once it is closed.
struct File(Option<SharedStream>);
impl NativeData for File {
    const KIND: Kind = Kind::Native;
}

fn standard(rt: &mut Runtime, stream: SharedStream) -> Result {
    let proto = prototype::<class::File>(rt, init_file);
    Ok(rt.new_native(Some(proto), File(Some(stream))).into())
}

/// The object for a new stream, or null. The error number goes into the
/// object `error`, if there is one.
fn new_file(rt: &mut Runtime, stream: std::result::Result<Stream, i32>, error: Value) -> Result {
    if let Some(o) = error.as_object() {
        let code = stream.as_ref().err().copied().unwrap_or(0);
        rt.set_str(o, "errno", code.into())?;
    }
    let Ok(stream) = stream else {
        return Ok(Value::NULL);
    };
    let stream = Rc::new(RefCell::new(stream));
    let mut host = host(rt);
    host.streams.retain(|s| s.strong_count() > 0);
    host.streams.push(Rc::downgrade(&stream));
    standard(rt, stream)
}

fn mode_of(rt: &mut Runtime, value: Value, letters: &str) -> Result<String> {
    let mode = rt.to_string(value)?.to_rust_string();
    if mode.chars().any(|c| !letters.contains(c)) {
        return rt.throw_type("invalid file mode");
    }
    Ok(mode)
}

fn open(rt: &mut Runtime, args: &Args) -> Result {
    let path = to_c_string(rt, args.get(0))?;
    let mode = mode_of(rt, args.get(1), "rwa+bx")?;
    new_file(rt, Stream::open(&path, &mode), args.get(2))
}

fn fdopen(rt: &mut Runtime, args: &Args) -> Result {
    let fd = rt.to_int32(args.get(0))?;
    let mode = mode_of(rt, args.get(1), "rwa+")?;
    new_file(rt, Stream::from_fd(fd, &mode), args.get(2))
}

fn popen(rt: &mut Runtime, args: &Args) -> Result {
    use std::os::unix::ffi::OsStringExt;
    let command = std::ffi::OsString::from_vec(to_c_string(rt, args.get(0))?.into_bytes());
    let mode = rt.to_string(args.get(1))?.to_rust_string();
    if mode != "r" && mode != "w" {
        return rt.throw_type("invalid file mode");
    }
    let is_input = mode == "r";
    host(rt).flush_all();
    let mut shell = Command::new("/bin/sh");
    shell.arg("-c").arg(command);
    if is_input {
        shell.stdout(Stdio::piped());
    } else {
        shell.stdin(Stdio::piped());
    }
    let stream = match shell.spawn() {
        Ok(mut child) => {
            let fd = if is_input {
                child.stdout.take().expect("piped").into_raw_fd()
            } else {
                child.stdin.take().expect("piped").into_raw_fd()
            };
            Ok(Stream::from_child(child, fd, is_input))
        }
        Err(error) => Err(error.raw_os_error().unwrap_or(libc::EIO)),
    };
    new_file(rt, stream, args.get(2))
}

fn tmpfile(rt: &mut Runtime, args: &Args) -> Result {
    let directory = std::env::temp_dir();
    let mut template = directory
        .join("oponXXXXXX")
        .into_os_string()
        .into_encoded_bytes();
    template.push(0);
    // SAFETY: a writable string that ends with the six letters and a null
    // byte. The name is removed at once: only the descriptor is left.
    let stream = unsafe {
        let fd = libc::mkstemp(template.as_mut_ptr().cast());
        if fd < 0 {
            Err(crate::file::errno())
        } else {
            libc::unlink(template.as_ptr().cast());
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            Stream::from_fd(fd, "w+")
        }
    };
    new_file(rt, stream, args.get(0))
}

fn init_file(rt: &mut Runtime, proto: Object) {
    for (name, length, f, magic) in [
        ("close", 0, file_close as opon_vm::function::NativeFn, 0),
        ("puts", 1, puts, TO_THIS),
        ("printf", 1, printf, TO_THIS),
        ("flush", 0, flush, 0),
        ("tell", 0, tell, 0),
        ("tello", 0, tell, 1),
        ("seek", 2, seek, 0),
        ("eof", 0, eof, 0),
        ("fileno", 0, fileno, 0),
        ("error", 0, error, 0),
        ("clearerr", 0, clear_error, 0),
        ("read", 1, read, 0),
        ("write", 1, write, 0),
        ("getline", 0, get_line, 0),
        ("readAsArrayBuffer", 0, read_as, 0),
        ("readAsString", 0, read_as, 1),
        ("getByte", 0, get_byte, 0),
        ("putByte", 1, put_byte, 0),
    ] {
        rt.define_method_fn(proto, name, length, f, magic);
    }
    rt.define_tag(proto, "FILE");
}

fn this_file(rt: &mut Runtime, args: &Args) -> Result<SharedStream> {
    let Some(file) = args.this.as_object().and_then(|o| o.data::<File>()) else {
        return rt.throw_type("FILE object expected");
    };
    match &file.0 {
        Some(stream) => Ok(stream.clone()),
        None => rt.throw_type("invalid file handle"),
    }
}

/// Where `puts` and `printf` write.
fn output(rt: &mut Runtime, args: &Args) -> Result<SharedStream> {
    if args.magic() == TO_STDOUT {
        Ok(host(rt).stdout.clone())
    } else {
        this_file(rt, args)
    }
}

fn puts(rt: &mut Runtime, args: &Args) -> Result {
    let stream = output(rt, args)?;
    for &value in args.list {
        let bytes = to_bytes(rt, value)?;
        stream.borrow_mut().write(&bytes);
    }
    Ok(Value::UNDEFINED)
}

fn printf(rt: &mut Runtime, args: &Args) -> Result {
    let stream = output(rt, args)?;
    let bytes = format(rt, args.list)?;
    let written = stream.borrow_mut().write(&bytes);
    Ok(written.into())
}

fn sprintf(rt: &mut Runtime, args: &Args) -> Result {
    let bytes = format(rt, args.list)?;
    Ok(text_value(rt, &bytes))
}

fn file_close(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    if stream.borrow().is_standard() {
        return rt.throw_type("cannot close stdio");
    }
    let mut file = args
        .this
        .as_object()
        .and_then(|o| o.data::<File>())
        .expect("just checked");
    file.0 = None;
    let status = stream.borrow_mut().close();
    Ok(status.into())
}

fn flush(rt: &mut Runtime, args: &Args) -> Result {
    this_file(rt, args)?.borrow_mut().flush();
    Ok(Value::UNDEFINED)
}

fn tell(rt: &mut Runtime, args: &Args) -> Result {
    let position = this_file(rt, args)?.borrow_mut().tell();
    if args.magic() != 0 {
        return Ok(opon_vm::bigint::from_i64(rt, position));
    }
    Ok(Value::number(position as f64))
}

fn seek(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    let offset = to_int64(rt, args.get(0))?;
    let whence = rt.to_int32(args.get(1))?;
    let result = stream.borrow_mut().seek(offset, whence);
    Ok(result.into())
}

fn eof(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_file(rt, args)?.borrow().at_eof().into())
}
fn error(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_file(rt, args)?.borrow().has_error().into())
}
fn clear_error(rt: &mut Runtime, args: &Args) -> Result {
    this_file(rt, args)?.borrow_mut().clear_error();
    Ok(Value::UNDEFINED)
}
fn fileno(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_file(rt, args)?.borrow().fd().into())
}

/// The part of `size` bytes that the arguments `position` and `length` name.
fn part(rt: &mut Runtime, args: &Args) -> Result<impl Fn(usize) -> (usize, usize) + use<>> {
    let position = if args.len() > 1 {
        rt.to_index(args.get(1))? as usize
    } else {
        0
    };
    let length = if args.len() > 2 {
        Some(rt.to_index(args.get(2))? as usize)
    } else {
        None
    };
    Ok(move |size: usize| {
        let position = position.min(size);
        (position, length.unwrap_or(usize::MAX).min(size - position))
    })
}

fn read(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    let part = part(rt, args)?;
    let (ptr, size) = array_buffer(rt, args.get(0))?;
    let (position, length) = part(size);
    if args
        .get(0)
        .as_object()
        .is_some_and(opon_vm::typed_array::is_immutable)
    {
        return rt.throw_type("ArrayBuffer is immutable");
    }
    // SAFETY: inside the buffer, which nothing else touches meanwhile.
    let n = unsafe { stream.borrow_mut().read(ptr.wrapping_add(position), length) };
    Ok(n.into())
}

fn write(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    let part = part(rt, args)?;
    if args.get(0).is_string() {
        let bytes = to_bytes(rt, args.get(0))?;
        let (position, length) = part(bytes.len());
        let written = stream
            .borrow_mut()
            .write(&bytes[position..position + length]);
        return Ok(written.into());
    }
    let (ptr, size) = array_buffer(rt, args.get(0))?;
    let (position, length) = part(size);
    // SAFETY: inside the buffer; no code runs while it is written.
    let bytes = unsafe { slice(ptr.wrapping_add(position), length) };
    let written = stream.borrow_mut().write(bytes);
    Ok(written.into())
}

/// Makes prompts visible before the program waits for an answer.
fn before_input(rt: &Runtime, stream: &SharedStream) {
    if stream.borrow().fd() == 0 {
        host(rt).stdout.borrow_mut().flush();
    }
}

fn get_line(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    before_input(rt, &stream);
    let line = stream.borrow_mut().read_line();
    Ok(match line {
        Some(line) => text_value(rt, &line),
        None => Value::NULL,
    })
}

fn read_as(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    let max = match args.get(0) {
        Value::UNDEFINED => usize::MAX,
        value => rt.to_index(value)? as usize,
    };
    before_input(rt, &stream);
    let bytes = stream.borrow_mut().read_up_to(max);
    if args.magic() != 0 {
        return Ok(text_value(rt, &bytes));
    }
    Ok(rt.new_array_buffer(&bytes)?.into())
}

fn get_byte(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    before_input(rt, &stream);
    let byte = stream.borrow_mut().read_byte();
    Ok(byte.map_or(-1, i32::from).into())
}

fn put_byte(rt: &mut Runtime, args: &Args) -> Result {
    let stream = this_file(rt, args)?;
    let byte = rt.to_int32(args.get(0))? as u8;
    let written = stream.borrow_mut().write(&[byte]);
    Ok(if written == 1 {
        (byte as i32).into()
    } else {
        (-1).into()
    })
}
