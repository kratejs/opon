//! What this crate keeps per runtime.

use crate::file::Stream;
use crate::globals::Options;
use crate::timers::Timer;
use crate::worker::Port;
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::{Internal, NativeData, Object};
use opon_vm::{Result, Runtime, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};
use std::time::Instant;

pub type SharedStream = Rc<RefCell<Stream>>;

/// Functions waiting for a file descriptor; null where there is none.
pub struct FdHandler {
    pub fd: i32,
    pub read: Value,
    pub write: Value,
}

/// Names for the classes of this crate, whose prototypes are made on first use.
pub mod class {
    pub struct File;
    pub struct Worker;
    pub struct Timeout;
    pub struct Immediate;
    pub struct TextEncoder;
    pub struct TextDecoder;
    pub struct Url;
    pub struct UrlSearchParams;
    pub struct UrlSearchParamsIterator;
    pub struct DomException;
    pub struct Code;
}

pub struct Host {
    pub options: Options,
    /// When the runtime was set up: the origin of `performance.now()`.
    pub start: Instant,
    /// By number.
    pub timers: BTreeMap<i64, Timer>,
    pub next_timer: i64,
    pub fd_handlers: Vec<FdHandler>,
    /// Signal numbers and functions.
    pub signals: Vec<(i32, Value)>,
    pub ports: BTreeMap<u64, Port>,
    pub next_port: u64,
    /// On a worker's thread: how it talks to its parent.
    pub parent: Option<crate::worker::Link>,
    /// Promises that were rejected while nobody waited for them, and reasons.
    pub rejections: VecDeque<(Value, Value)>,
    /// The program ends because of one of these.
    pub unhandled_rejection: bool,
    pub waker: Option<crate::event_loop::WakePipe>,
    pub stdin: SharedStream,
    pub stdout: SharedStream,
    pub stderr: SharedStream,
    /// Every open file, to flush them at the end.
    pub streams: Vec<Weak<RefCell<Stream>>>,
    /// Texts of scripts that are no files, by name, for error messages.
    pub sources: std::collections::HashMap<String, String>,
    pub dom_exception_symbols: Option<[Value; 2]>,
    pub console: crate::console::State,
    pub commonjs: crate::commonjs::State,
}

impl NativeData for Host {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.timers.values().for_each(|t| t.trace(marker));
        for handler in &self.fd_handlers {
            marker.values(&[handler.read, handler.write]);
        }
        self.signals.iter().for_each(|s| marker.value(s.1));
        self.ports.values().for_each(|p| p.trace(marker));
        self.rejections
            .iter()
            .for_each(|r| marker.values(&[r.0, r.1]));
        self.dom_exception_symbols
            .iter()
            .for_each(|s| marker.values(s));
        self.commonjs.trace(marker);
    }
}

impl Host {
    pub fn new(options: Options) -> Host {
        Host {
            options,
            start: Instant::now(),
            timers: BTreeMap::new(),
            next_timer: 1,
            fd_handlers: Vec::new(),
            signals: Vec::new(),
            ports: BTreeMap::new(),
            next_port: 1,
            parent: None,
            rejections: VecDeque::new(),
            unhandled_rejection: false,
            waker: None,
            stdin: Rc::new(RefCell::new(Stream::standard(0))),
            stdout: Rc::new(RefCell::new(Stream::standard(1))),
            stderr: Rc::new(RefCell::new(Stream::standard(2))),
            streams: Vec::new(),
            sources: Default::default(),
            dom_exception_symbols: None,
            console: Default::default(),
            commonjs: Default::default(),
        }
    }

    /// Writes out what is still in buffers.
    pub fn flush_all(&mut self) {
        for stream in &self.streams {
            if let Some(stream) = stream.upgrade()
                && let Ok(mut stream) = stream.try_borrow_mut()
            {
                stream.flush();
            }
        }
        self.stdout.borrow_mut().flush();
        self.stderr.borrow_mut().flush();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.flush_all();
    }
}

/// The host state of a runtime that [`crate::install`] was called on.
pub fn host(rt: &Runtime) -> Internal<Host> {
    rt.extension::<Host>()
        .expect("opon_std::install was called")
}

/// The prototype of a class in the current realm, filled in by `init` when it
/// is new. `T` is one of [`class`].
pub fn prototype<T: 'static>(rt: &mut Runtime, init: fn(&mut Runtime, Object)) -> Object {
    let id = std::any::TypeId::of::<T>();
    if let Some(proto) = rt
        .realm
        .class_prototypes
        .get(&id)
        .and_then(|p| p.as_object())
    {
        return proto;
    }
    let proto = rt.new_object();
    rt.realm.class_prototypes.insert(id, proto.into());
    init(rt, proto);
    proto
}

/// The function `console.log` and `print` write with, and `std.out`.
pub fn write_stdout(rt: &Runtime, bytes: &[u8]) {
    let stdout = host(rt).stdout.clone();
    stdout.borrow_mut().write_soon(bytes);
}

/// Writes to the standard error stream, after what came before it on the
/// other one.
pub fn write_stderr(rt: &Runtime, bytes: &[u8]) {
    let host = host(rt);
    host.stdout.borrow_mut().flush();
    let mut stderr = host.stderr.borrow_mut();
    stderr.write(bytes);
    stderr.flush();
}

// --- Arguments --------------------------------------------------------------------

/// A string argument as the bytes a C function takes. Lone surrogates are
/// kept as three bytes.
pub fn to_bytes(rt: &mut Runtime, value: Value) -> Result<Vec<u8>> {
    Ok(opon_vm::eval::to_wtf8(rt.to_string(value)?))
}

/// A path or name for the system.
pub fn to_c_string(rt: &mut Runtime, value: Value) -> Result<std::ffi::CString> {
    let bytes = to_bytes(rt, value)?;
    match std::ffi::CString::new(bytes) {
        Ok(s) => Ok(s),
        Err(_) => rt.throw_type("the string must not contain null bytes"),
    }
}

/// `JS_ToInt64Ext`: also takes BigInts, and wraps around.
pub fn to_int64(rt: &mut Runtime, value: Value) -> Result<i64> {
    if value.is_bigint() {
        return Ok(opon_vm::bigint::int(value).to_i64_wrapping());
    }
    let n = rt.to_number(value)?;
    if !n.is_finite() {
        return Ok(0);
    }
    const TWO_64: f64 = 18_446_744_073_709_551_616.0;
    Ok((n.trunc() % TWO_64) as i128 as i64)
}

/// Text that came from the system. Invalid UTF-8 becomes U+FFFD.
pub fn text_value(rt: &mut Runtime, bytes: &[u8]) -> Value {
    if bytes.is_ascii() {
        return rt.new_latin1(bytes).into();
    }
    rt.string_value(&String::from_utf8_lossy(bytes))
}

pub fn array_of(rt: &mut Runtime, values: &[Value]) -> Value {
    rt.new_array_from(values).into()
}

/// The option `name`, if the options say anything about it.
pub fn option(rt: &mut Runtime, options: Value, name: &str) -> Result<Option<Value>> {
    if options.is_nullish() {
        return Ok(None);
    }
    let key = rt.key(name);
    let value = rt.get_v(options, key)?;
    Ok((!value.is_undefined()).then_some(value))
}
pub fn bool_option(rt: &mut Runtime, options: Value, name: &str, default: bool) -> Result<bool> {
    Ok(option(rt, options, name)?.map_or(default, opon_vm::convert::to_boolean))
}

/// The bytes of an `ArrayBuffer` argument. They stay valid until user code
/// runs.
pub fn array_buffer(rt: &mut Runtime, value: Value) -> Result<(*mut u8, usize)> {
    use opon_vm::typed_array::{buffer_bytes, is_buffer};
    let Some(buffer) = value.as_object().filter(|&o| is_buffer(o)) else {
        return rt.throw_type("ArrayBuffer object expected");
    };
    let (ptr, len, detached) = buffer_bytes(buffer);
    if detached {
        return rt.throw_type("ArrayBuffer is detached");
    }
    Ok((ptr, len))
}

/// The bytes a buffer or a view of one refers to.
pub fn view_bytes(value: Value) -> Option<(*mut u8, usize)> {
    use opon_vm::typed_array::{buffer_bytes, data_view, is_buffer, view};
    let o = value.as_object()?;
    if is_buffer(o) {
        let (ptr, len, _) = buffer_bytes(o);
        return Some((ptr, len));
    }
    let view = match o.kind() {
        Kind::TypedArray => view(o)?,
        Kind::DataView => data_view(o)?,
        _ => return None,
    };
    let len = view.current_length().unwrap_or(0) * view.element.size();
    Some((view.ptr, len))
}

/// A slice of memory that JavaScript code can reach.
///
/// # Safety
/// `ptr` is valid for `len` bytes, and no code runs while the slice is used.
pub unsafe fn slice<'a>(ptr: *mut u8, len: usize) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    // SAFETY: by the contract.
    unsafe { std::slice::from_raw_parts(ptr, len) }
}

/// Throws what Node does for a callback that is no function.
pub fn throw_no_callback<T>(rt: &mut Runtime, value: Value) -> Result<T> {
    let shown = crate::inspect::inspect(rt, value, &crate::inspect::InspectOptions::default());
    let what = match value.as_object() {
        None if value.is_nullish() => shown,
        None => {
            let kind = rt.type_of(value).to_rust_string();
            format!("type {kind} ({shown})")
        }
        Some(_) => format!(
            "an instance of {}",
            shown.split([' ', '(']).next().unwrap_or("Object")
        ),
    };
    let message = format!("The \"callback\" argument must be of type function. Received {what}");
    crate::module_loader::throw_code(
        rt,
        opon_vm::error::ErrorKind::Type,
        "ERR_INVALID_ARG_TYPE",
        &message,
    )
}
