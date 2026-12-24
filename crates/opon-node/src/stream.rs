//! Streams over descriptors: what terminals, pipes and sockets have in common
//! (`StreamBase` and `LibuvStreamWrap` in Node), and the `stream_wrap`
//! binding.
//!
//! A class of streams is made with [`class`], and its objects have a
//! [`Stream`] as their state, which may carry data of the class in `extra`.
//!
//! Streams that have no descriptor (`JSStream`, `TLSWrap`, `Http2Stream`) say
//! in [`Ops`] what to do instead of system calls. They pass on what they
//! receive with [`deliver`] and end requests with [`finish_request`].
//!
//! Native code reads a stream instead of JavaScript by setting its
//! [`Listener`], and writes with [`write_native`].

use crate::async_hooks::call_back;
use crate::encoding::{self, Encoding};
use crate::env::env;
use crate::event_loop::{FAILED, HANG_UP, READABLE, WRITABLE};
use crate::support::{Binding, Shared, set, set_number, slice_of};
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use opon_vm::cell::Kind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::typed_array::{BufferData, Bytes, Storage};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::any::Any;
use std::collections::VecDeque;

/// Fields of `streamBaseState`.
mod field {
    pub const READ_BYTES: usize = 0;
    pub const BUFFER_OFFSET: usize = 1;
    pub const BYTES_WRITTEN: usize = 2;
    pub const WAS_ASYNC: usize = 3;
    pub const WRITE_ERROR: usize = 4;
}

struct PendingWrite {
    data: Vec<u8>,
    at: usize,
    request: Object,
    /// A descriptor that goes with the first byte (over local sockets).
    send: Option<i32>,
}

/// What a stream without a descriptor does.
#[derive(Clone, Copy)]
pub struct Ops {
    pub read_start: fn(&mut Runtime, Object) -> i32,
    pub read_stop: fn(&mut Runtime, Object) -> i32,
    /// Takes all chunks at once. If that is not the end of it, it returns
    /// `Later` with the request (see [`write_request`]) and calls
    /// `finish_request` some time after.
    pub write: fn(&mut Runtime, Object, Option<Object>, &[&[u8]]) -> Written,
    /// Returns an error, or 0 and calls `finish_request` later, or 1 if it is
    /// done.
    pub shutdown: fn(&mut Runtime, Object, Object) -> i32,
}

pub enum Written {
    Done,
    Later(Object),
    Failed(i32),
}

/// What a stream has received: bytes, or the error or end of it.
pub type Received<'a> = std::result::Result<&'a [u8], i32>;
pub type ReadCallback = fn(&mut Runtime, Object, Object, Received);

/// Native code that takes what a stream receives, in place of `onread`.
#[derive(Clone, Copy)]
pub struct Listener {
    pub owner: Object,
    /// (owner, stream, bytes or the error that ended the stream)
    pub read: ReadCallback,
    /// The stream is being closed; it has forgotten the listener.
    pub closed: fn(&mut Runtime, Object, Object),
}

/// Called with the owner and a status when a write of native code is done.
pub type Done = fn(&mut Runtime, Object, i32);

/// State of `WriteWrap` and `ShutdownWrap`.
struct Request {
    native: Option<(Object, Done)>,
}
impl WrapState for Request {
    fn trace(&self, marker: &mut Marker) {
        self.native.iter().for_each(|n| marker.value(n.0.into()));
    }
}

pub struct Stream {
    /// -1 before it is opened and after it is closed.
    pub fd: i32,
    pub is_reading: bool,
    /// Writes wait until they are done.
    pub is_blocking: bool,
    writes: VecDeque<PendingWrite>,
    shutdown: Option<Object>,
    /// `handle.onread`
    pub on_read: Value,
    /// A buffer of the program's to read into.
    user_buffer: Value,
    pub bytes_read: f64,
    pub bytes_written: f64,
    /// Whether closing it closes the descriptor.
    pub owns_fd: bool,
    /// Set if there is no descriptor.
    pub ops: Option<Ops>,
    pub listener: Option<Listener>,
    /// The request of a `connect` that is under way.
    pub connect: Option<Object>,
    /// It has failed already, which the program hears later.
    connect_error: i32,
    /// For servers: called when there is somebody to accept.
    pub accept: Option<fn(&mut Runtime, Object)>,
    /// Descriptors may come with the data. They go into `pendingHandle`.
    pub receive: Option<fn(&mut Runtime, Object, i32)>,
    /// The file of a local server, removed when that is closed.
    pub file: Option<std::path::PathBuf>,
    /// What the class adds.
    pub extra: Box<dyn Any>,
    /// Visits the values in `extra`, unless that is a [`Traced`].
    pub trace_extra: Option<fn(&dyn Any, &mut Marker)>,
}
impl Stream {
    pub fn new(fd: i32, extra: impl Any) -> Stream {
        Stream {
            fd,
            is_reading: false,
            is_blocking: false,
            writes: VecDeque::new(),
            shutdown: None,
            on_read: Value::UNDEFINED,
            user_buffer: Value::UNDEFINED,
            bytes_read: 0.0,
            bytes_written: 0.0,
            owns_fd: true,
            ops: None,
            listener: None,
            connect: None,
            connect_error: 0,
            accept: None,
            receive: None,
            file: None,
            extra: Box::new(extra),
            trace_extra: None,
        }
    }
    /// A stream without a descriptor.
    pub fn with_ops(ops: Ops, extra: impl Any) -> Stream {
        Stream {
            ops: Some(ops),
            ..Stream::new(-1, extra)
        }
    }
    pub fn has_pending_writes(&self) -> bool {
        !self.writes.is_empty()
    }
}
impl WrapState for Stream {
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.on_read, self.user_buffer]);
        self.writes
            .iter()
            .for_each(|w| marker.value(w.request.into()));
        self.shutdown
            .iter()
            .chain(&self.connect)
            .for_each(|&r| marker.value(r.into()));
        self.listener
            .iter()
            .for_each(|l| marker.value(l.owner.into()));
        if let Some(extra) = self.extra.downcast_ref::<Traced>() {
            marker.values(&extra.0);
        }
        if let Some(trace) = self.trace_extra {
            trace(&*self.extra, marker);
        }
    }
    fn close(&mut self, rt: &mut Runtime, this: Object) {
        if let Some(file) = self.file.take() {
            let _ = std::fs::remove_file(file);
        }
        if self.fd >= 0 {
            env(rt).event_loop.unwatch(self.fd);
            if self.owns_fd {
                // SAFETY: the descriptor is this object's.
                unsafe { libc::close(self.fd) };
            }
            self.fd = -1;
        }
        self.is_reading = false;
        self.accept = None;
        if let Some(listener) = self.listener.take() {
            (listener.closed)(rt, listener.owner, this);
        }
        // Whoever waits hears that it will not happen, once the loop goes on.
        if !self.writes.is_empty() || self.shutdown.is_some() || self.connect.is_some() {
            env(rt).event_loop.add_closing(this.into(), |rt, this| {
                let this = this.as_object().expect("a stream");
                let stream = wrap::state_of::<Stream>(this).expect("a stream");
                if let Some(request) = stream.connect.take() {
                    finish_connect(rt, this, request, uv::ECANCELED);
                }
                // One at a time: the collector sees those in the queue.
                while let Some(write) = stream.writes.pop_front() {
                    finish_request(rt, this, write.request, uv::ECANCELED);
                }
                if let Some(request) = stream.shutdown.take() {
                    finish_request(rt, this, request, uv::ECANCELED);
                }
            });
        }
    }
}

/// Values a class keeps in `extra`, which the collector sees.
pub struct Traced(pub Vec<Value>);

struct Classes {
    write: Object,
    shutdown: Object,
    stream: Object,
    state: Shared<i32>,
}
impl NativeData for Classes {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[
            self.write.into(),
            self.shutdown.into(),
            self.stream.into(),
            self.state.array,
        ]);
    }
}

fn classes(rt: &mut Runtime) -> opon_vm::object::Internal<Classes> {
    if let Some(classes) = rt.extension::<Classes>() {
        return classes;
    }
    let write = wrap::class(
        rt,
        "WriteWrap",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "WRITEWRAP", Request { native: None }),
        &[],
    );
    let shutdown = wrap::class(
        rt,
        "ShutdownWrap",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "SHUTDOWNWRAP", Request { native: None }),
        &[],
    );
    let construct: NativeFn = |rt, _| crate::support::illegal(rt);
    let stream = wrap::class(rt, "LibuvStreamWrap", Parent::Handle, construct, METHODS);
    let methods = [("setBlocking", set_blocking as NativeFn)];
    let proto = crate::support::prototype_of(rt, stream);
    crate::support::methods(rt, proto, &methods);
    add_accessors(rt, stream);
    let state = Shared::int32(rt, 5);
    rt.set_extension(Classes {
        write,
        shutdown,
        stream,
        state,
    })
}

/// Gives a class that does not inherit from `LibuvStreamWrap` all that a
/// stream has. Its objects have a [`Stream`] as their state.
pub fn add_methods(rt: &mut Runtime, class: Object) {
    let proto = crate::support::prototype_of(rt, class);
    crate::support::methods(rt, proto, METHODS);
    add_accessors(rt, class);
}

fn add_accessors(rt: &mut Runtime, class: Object) {
    let proto = crate::support::prototype_of(rt, class);
    let getters: [(&str, NativeFn, Option<NativeFn>); 5] = [
        (
            "fd",
            |_, args| Ok(wrap_stream(args).map_or(-1, |s| s.fd).into()),
            None,
        ),
        (
            "bytesRead",
            |_, args| Ok(wrap_stream(args).map_or(0.0, |s| s.bytes_read).into()),
            None,
        ),
        (
            "bytesWritten",
            |_, args| Ok(wrap_stream(args).map_or(0.0, |s| s.bytes_written).into()),
            None,
        ),
        (
            "writeQueueSize",
            |_, args| {
                let size = wrap_stream(args).map_or(0, |s| {
                    s.writes.iter().map(|w| w.data.len() - w.at).sum::<usize>()
                });
                Ok(size.into())
            },
            None,
        ),
        (
            "onread",
            |_, args| Ok(wrap_stream(args).map_or(Value::UNDEFINED, |s| s.on_read)),
            Some(|_, args| {
                if let Some(stream) = wrap_stream(args) {
                    stream.on_read = args.get(0);
                }
                Ok(Value::UNDEFINED)
            }),
        ),
    ];
    for (name, get, put) in getters {
        let key = rt.key(name);
        rt.define_accessor(proto, key, Some(get), put, 0);
    }
    set(rt, proto, "isStreamBase", true.into());
}

fn set_blocking(rt: &mut Runtime, args: &Args) -> Result {
    let object = this(rt, args)?;
    let stream = wrap::state_of::<Stream>(object).expect("checked");
    stream.is_blocking = crate::support::bool_arg(args, 0);
    Ok(Value::int(0))
}

const METHODS: &[(&str, NativeFn)] = &[
    ("readStart", |rt, args| {
        let object = this(rt, args)?;
        Ok(read_start(rt, object).into())
    }),
    ("readStop", |rt, args| {
        let object = this(rt, args)?;
        Ok(read_stop(rt, object).into())
    }),
    ("useUserBuffer", |rt, args| {
        let object = this(rt, args)?;
        wrap::state_of::<Stream>(object)
            .expect("checked")
            .user_buffer = args.get(0);
        Ok(Value::int(0))
    }),
    ("shutdown", shutdown),
    ("writeBuffer", |rt, args| match slice_of(args.get(1)) {
        // Copied only if it cannot be written at once.
        Some(bytes) => {
            let object = this(rt, args)?;
            write(rt, object, args.get(0), &[bytes])
        }
        None => crate::support::throw_code(
            rt,
            opon_vm::error::ErrorKind::Type,
            "ERR_INVALID_ARG_TYPE",
            "Second argument must be a buffer",
        ),
    }),
    ("writev", writev),
    ("writeUtf8String", |rt, args| {
        write_string(rt, args, Encoding::Utf8)
    }),
    ("writeAsciiString", |rt, args| {
        write_string(rt, args, Encoding::Latin1)
    }),
    ("writeLatin1String", |rt, args| {
        write_string(rt, args, Encoding::Latin1)
    }),
    ("writeUcs2String", |rt, args| {
        write_string(rt, args, Encoding::Utf16)
    }),
];

/// Defines a class of streams. Its constructor returns
/// `wrap::construct_handle(rt, args, provider, Stream::new(..))`.
pub fn class(
    rt: &mut Runtime,
    name: &str,
    construct: NativeFn,
    methods: &[(&str, NativeFn)],
) -> Object {
    let parent = classes(rt).stream;
    wrap::class(rt, name, Parent::Class(parent), construct, methods)
}

fn wrap_stream<'a>(args: &Args) -> Option<&'a mut Stream> {
    args.this.as_object().and_then(wrap::state_of::<Stream>)
}
/// The receiver, if it is a stream.
pub fn this(rt: &mut Runtime, args: &Args) -> Result<Object> {
    match args
        .this
        .as_object()
        .filter(|o| wrap::state_of::<Stream>(*o).is_some())
    {
        Some(object) => Ok(object),
        None => rt.throw_type("Illegal invocation"),
    }
}

pub fn set_nonblocking(fd: i32, on: bool) {
    // SAFETY: plain numbers.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        let wanted = if on {
            flags | libc::O_NONBLOCK
        } else {
            flags & !libc::O_NONBLOCK
        };
        if flags >= 0 && wanted != flags {
            libc::fcntl(fd, libc::F_SETFL, wanted);
        }
    }
}

// ---------------------------------------------------------------------------
// Watching

/// Has the event loop watch for what the stream is waiting for.
pub fn update(rt: &mut Runtime, object: Object) -> i32 {
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    if stream.ops.is_some() {
        return 0;
    }
    let mut interest = 0;
    if stream.is_reading || stream.accept.is_some() {
        interest |= READABLE;
    }
    if !stream.writes.is_empty() || stream.connect.is_some() && stream.connect_error == 0 {
        interest |= WRITABLE;
    }
    let mut env = env(rt);
    if stream.fd < 0 {
        return uv::EBADF;
    }
    if interest == 0 {
        env.event_loop.unwatch(stream.fd);
    } else if env.event_loop.interest(stream.fd) != interest
        && let Err(error) = env
            .event_loop
            .watch(stream.fd, interest, ready, object.into(), false)
    {
        return uv::from_io(&error);
    }
    wrap::set_active(rt, object, interest != 0);
    0
}

fn ready(rt: &mut Runtime, object: Value, events: u32) {
    let object = object.as_object().expect("a stream");
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    if let Some(accept) = stream.accept {
        return accept(rt, object);
    }
    if let Some(request) = stream.connect {
        if stream.connect_error != 0 {
            // A socket that is not connected looks ready, and without errors.
            // `fail_connect_later` tells how it was.
            return;
        }
        let status = match crate::sockaddr::option(stream.fd, libc::SOL_SOCKET, libc::SO_ERROR) {
            Ok(error) if error == libc::EINPROGRESS => return,
            Ok(error) => -error,
            Err(error) => error,
        };
        stream.connect = None;
        if status < 0 {
            // Nothing that was queued meanwhile will be written.
            while let Some(write) = stream.writes.pop_front() {
                finish_request(rt, object, write.request, uv::ECANCELED);
            }
        }
        update(rt, object);
        return finish_connect(rt, object, request, status);
    }
    if events & (WRITABLE | HANG_UP | FAILED) != 0 {
        flush(rt, object);
    }
    if events & (READABLE | HANG_UP | FAILED) != 0 {
        read(rt, object);
    }
}

/// Tells the program how a connection attempt went.
pub fn finish_connect(rt: &mut Runtime, object: Object, request: Object, status: i32) {
    let args = [
        status.into(),
        object.into(),
        request.into(),
        true.into(),
        true.into(),
    ];
    wrap::finish(rt, request, &args);
}
/// The same, once the event loop goes on.
pub fn fail_connect_later(rt: &mut Runtime, object: Object, request: Object, status: i32) {
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    (stream.connect, stream.connect_error) = (Some(request), status);
    let done = rt.begin_operation(object.into(), true);
    done.complete(move |rt, object| {
        let object = object.as_object().expect("a stream");
        let stream = wrap::state_of::<Stream>(object).expect("a stream");
        // Closing it meanwhile has its own answer.
        if wrap::is_open(object)
            && let Some(request) = stream.connect.take()
        {
            stream.connect_error = 0;
            finish_connect(rt, object, request, status);
        }
        Ok(())
    });
}

pub fn read_start(rt: &mut Runtime, object: Object) -> i32 {
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    if let Some(ops) = stream.ops {
        stream.is_reading = true;
        return (ops.read_start)(rt, object);
    }
    if !wrap::is_open(object) {
        return uv::EINVAL;
    }
    stream.is_reading = true;
    update(rt, object)
}
pub fn read_stop(rt: &mut Runtime, object: Object) -> i32 {
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    stream.is_reading = false;
    if let Some(ops) = stream.ops {
        return (ops.read_stop)(rt, object);
    }
    if stream.fd >= 0 {
        update(rt, object);
    }
    0
}

// ---------------------------------------------------------------------------
// Reading

const CHUNK: usize = 64 << 10;

thread_local! {
    /// What is read goes here first: most reads are far smaller than the room
    /// they are offered.
    static SCRATCH: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

fn read(rt: &mut Runtime, object: Object) {
    let mut scratch = SCRATCH.take();
    scratch.resize(CHUNK, 0);
    // Not for ever, so that others have their turn.
    for _ in 0..32 {
        let stream = wrap::state_of::<Stream>(object).expect("a stream");
        if !stream.is_reading || stream.fd < 0 {
            break;
        }
        let user = if stream.listener.is_none() {
            slice_of(stream.user_buffer)
        } else {
            None
        };
        let is_user = user.is_some();
        let to = user.unwrap_or(&mut scratch);
        let mut received = None;
        let n = loop {
            let n = if stream.receive.is_some() {
                receive_message(stream.fd, to, &mut received)
            } else {
                // SAFETY: room for that many bytes.
                unsafe { libc::read(stream.fd, to.as_mut_ptr().cast(), to.len()) }
            };
            if n >= 0 || uv::last_error() != -libc::EINTR {
                break n;
            }
        };
        let room = to.len();
        if n <= 0 {
            let error = if n == 0 { uv::EOF } else { uv::last_error() };
            if error == -libc::EAGAIN {
                break;
            }
            stream.is_reading = false;
            update(rt, object);
            deliver(rt, object, Err(error));
            break;
        }
        if let (Some(fd), Some(receive)) = (received, stream.receive) {
            receive(rt, object, fd);
        }
        if is_user {
            stream.bytes_read += n as f64;
            emit_read(rt, object, n as i32, Value::UNDEFINED);
        } else {
            deliver(rt, object, Ok(&scratch[..n as usize]));
        }
        if (n as usize) < room {
            break;
        }
    }
    SCRATCH.set(scratch);
}

/// Reads from a local socket with the descriptor that may come along.
fn receive_message(fd: i32, to: &mut [u8], received: &mut Option<i32>) -> isize {
    let mut part = libc::iovec {
        iov_base: to.as_mut_ptr().cast(),
        iov_len: to.len(),
    };
    // Aligned as control messages want it, with room for many descriptors.
    let mut control = [0u64; 32];
    // SAFETY: all zeros is a valid value.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut part;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as _;
    // SAFETY: the message describes memory that is valid during the calls, and
    // the kernel wrote the control messages that the macros walk through.
    unsafe {
        let n = libc::recvmsg(fd, &mut message, libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            return n;
        }
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<i32>();
                let count =
                    ((*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<i32>();
                for i in 0..count {
                    let fd = data.add(i).read_unaligned();
                    // One goes with each message; more would only leak.
                    if received.is_none() {
                        *received = Some(fd)
                    } else {
                        libc::close(fd);
                    }
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
        n
    }
}

/// Passes on what a stream has received: bytes, or the error or end of it.
pub fn deliver(rt: &mut Runtime, object: Object, data: std::result::Result<&[u8], i32>) {
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    if let Ok(bytes) = data {
        stream.bytes_read += bytes.len() as f64;
    }
    if let Some(listener) = stream.listener {
        return (listener.read)(rt, listener.owner, object, data);
    }
    let mut bytes = match data {
        Ok(bytes) => bytes,
        Err(error) => return emit_read(rt, object, error, Value::UNDEFINED),
    };
    while let Some(to) = slice_of(stream.user_buffer).filter(|to| !to.is_empty()) {
        let n = to.len().min(bytes.len());
        to[..n].copy_from_slice(&bytes[..n]);
        bytes = &bytes[n..];
        emit_read(rt, object, n as i32, Value::UNDEFINED);
        if bytes.is_empty() {
            return;
        }
    }
    match new_array_buffer(rt, bytes) {
        Ok(buffer) => emit_read(rt, object, bytes.len() as i32, buffer.into()),
        Err(_) => crate::errors::report_uncaught(rt),
    }
}

pub fn new_array_buffer(rt: &mut Runtime, bytes: &[u8]) -> Result<Object> {
    let Some(storage) = Storage::new(bytes.len(), bytes.len()) else {
        return rt.throw_range("Array buffer allocation failed");
    };
    // SAFETY: fresh memory of that length.
    unsafe {
        storage
            .ptr()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len())
    };
    let proto = rt.intrinsic(opon_vm::realm::Intrinsic::ArrayBufferPrototype);
    Ok(rt.new_buffer_object(
        Some(proto),
        BufferData::new(Bytes::Owned(storage), None, false),
    ))
}

/// Calls `onread` with a chunk, or with an error or the end in the state.
pub fn emit_read(rt: &mut Runtime, object: Object, n: i32, buffer: Value) {
    let classes = classes(rt);
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    let function = stream.on_read;
    if !is_callable(function) {
        return;
    }
    classes.state.set(field::READ_BYTES, n);
    classes.state.set(field::BUFFER_OFFSET, 0);
    let ids = wrap::data(object).expect("a stream").ids;
    let returned = call_back(rt, object, function, &[buffer], ids);
    // The next buffer to read into.
    if let Some(next) = returned.filter(|v| slice_of(*v).is_some())
        && !stream.user_buffer.is_undefined()
    {
        stream.user_buffer = next;
    }
}

/// Calls `onread` of something that is no [`Stream`] with an error or the end.
pub fn emit_status(rt: &mut Runtime, object: Object, status: i32) {
    let classes = classes(rt);
    classes.state.set(field::READ_BYTES, status);
    classes.state.set(field::BUFFER_OFFSET, 0);
    wrap::call(rt, object, "onread", &[Value::UNDEFINED]);
}

// ---------------------------------------------------------------------------
// Writing

/// Writes what the descriptor takes at once. Returns how much, or an error.
fn try_write(
    stream: &Stream,
    chunks: &[&[u8]],
    send: &mut Option<i32>,
) -> std::result::Result<usize, i32> {
    let total: usize = chunks.iter().map(|c| c.len()).sum();
    let mut done = 0;
    // The first chunk that is not written, and how much of it is.
    let (mut i, mut at) = (0, 0);
    while done < total {
        while at == chunks[i].len() {
            (i, at) = (i + 1, 0);
        }
        let first = &chunks[i][at..];
        let n = if let Some(fd) = *send {
            send_message(stream.fd, first, fd)
        } else if i + 1 == chunks.len() {
            // SAFETY: a valid slice.
            unsafe { libc::write(stream.fd, first.as_ptr().cast(), first.len()) }
        } else {
            const MOST: usize = 64;
            let mut parts = [libc::iovec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            }; MOST];
            let mut count = 0;
            for chunk in std::iter::once(first)
                .chain(chunks[i + 1..].iter().copied())
                .take(MOST)
            {
                parts[count] = libc::iovec {
                    iov_base: chunk.as_ptr() as *mut _,
                    iov_len: chunk.len(),
                };
                count += 1;
            }
            // SAFETY: as many valid slices as it says.
            unsafe { libc::writev(stream.fd, parts.as_ptr(), count as i32) }
        };
        if n >= 0 {
            *send = None;
            let mut n = n as usize;
            done += n;
            while n > 0 {
                let step = n.min(chunks[i].len() - at);
                (at, n) = (at + step, n - step);
                if at == chunks[i].len() && i + 1 < chunks.len() {
                    (i, at) = (i + 1, 0);
                }
            }
            continue;
        }
        match uv::last_error() {
            error if error == -libc::EINTR => {}
            error if error == -libc::EAGAIN || error == -libc::ENOBUFS => {
                if !stream.is_blocking {
                    break;
                }
                let mut poll = libc::pollfd {
                    fd: stream.fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: one valid entry.
                unsafe { libc::poll(&mut poll, 1, -1) };
            }
            error => return Err(error),
        }
    }
    Ok(done)
}

/// Writes to a local socket, and sends a descriptor along.
fn send_message(socket: i32, bytes: &[u8], fd: i32) -> isize {
    let mut part = libc::iovec {
        iov_base: bytes.as_ptr() as *mut _,
        iov_len: bytes.len(),
    };
    let mut control = [0u64; 4];
    // SAFETY: the message describes valid memory with room for one descriptor.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = libc::CMSG_SPACE(size_of::<i32>() as u32) as _;
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<i32>() as u32) as _;
        libc::CMSG_DATA(header).cast::<i32>().write_unaligned(fd);
        libc::sendmsg(socket, &message, 0)
    }
}

/// The request for a write that takes a while: the one JavaScript gave, or a
/// new one.
pub fn write_request(rt: &mut Runtime, given: Option<Object>) -> Object {
    given.unwrap_or_else(|| {
        let class = classes(rt).write;
        let request = wrap::new_request(rt, class, "WRITEWRAP", Request { native: None });
        set(rt, request, "writeStatus", Value::NULL);
        request
    })
}

fn write_chunks(
    rt: &mut Runtime,
    object: Object,
    given: Option<Object>,
    chunks: &[&[u8]],
    mut send: Option<i32>,
) -> Written {
    let total: usize = chunks.iter().map(|c| c.len()).sum();
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    if let Some(ops) = stream.ops {
        stream.bytes_written += total as f64;
        return (ops.write)(rt, object, given, chunks);
    }
    if stream.fd < 0 || !wrap::is_open(object) {
        return Written::Failed(uv::EBADF);
    }
    let can_write = stream.writes.is_empty() && stream.connect.is_none();
    let written = if can_write {
        try_write(stream, chunks, &mut send)
    } else {
        Ok(0)
    };
    let mut written = match written {
        Ok(n) => n,
        Err(error) => return Written::Failed(error),
    };
    stream.bytes_written += total as f64;
    if written == total && can_write {
        return Written::Done;
    }
    let mut data = Vec::with_capacity(total - written);
    for chunk in chunks {
        let skip = written.min(chunk.len());
        written -= skip;
        data.extend_from_slice(&chunk[skip..]);
    }
    let request = write_request(rt, given);
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    stream.writes.push_back(PendingWrite {
        data,
        at: 0,
        request,
        send,
    });
    update(rt, object);
    Written::Later(request)
}

/// Writes `chunks`. Returns a number if that is done, 0 or an error, else the
/// request whose `oncomplete` will be called. `request` may be null.
pub fn write(rt: &mut Runtime, object: Object, request: Value, chunks: &[&[u8]]) -> Result {
    write_with(rt, object, request, chunks, None)
}
fn write_with(
    rt: &mut Runtime,
    object: Object,
    request: Value,
    chunks: &[&[u8]],
    send: Option<i32>,
) -> Result {
    let given = request.as_object();
    let total: usize = chunks.iter().map(|c| c.len()).sum();
    let written = write_chunks(rt, object, given, chunks, send);
    let state = &classes(rt).state;
    state.set(field::BYTES_WRITTEN, total as i32);
    state.set(
        field::WAS_ASYNC,
        matches!(written, Written::Later(_)) as i32,
    );
    state.set(field::WRITE_ERROR, 0);
    Ok(match written {
        Written::Done => Value::int(0),
        Written::Failed(error) => error.into(),
        Written::Later(_) if given.is_some() => Value::int(0),
        Written::Later(request) => request.into(),
    })
}

/// Writes for native code. `done` is called later if this returns `Later`, and
/// only then.
pub fn write_native(
    rt: &mut Runtime,
    object: Object,
    chunks: &[&[u8]],
    owner: Object,
    done: Done,
) -> Written {
    let written = write_chunks(rt, object, None, chunks, None);
    if let Written::Later(request) = written {
        wrap::state_of::<Request>(request)
            .expect("a request")
            .native = Some((owner, done));
        // It may be done already.
        let key = rt.key("writeStatus");
        if let Some(status) = rt
            .ordinary_property(request, key)
            .filter(|p| p.value.is_int())
        {
            return if status.value.as_int() == 0 {
                Written::Done
            } else {
                Written::Failed(status.value.as_int())
            };
        }
    }
    written
}
/// Ends the writing half for native code. `done` is always called later,
/// unless an error is returned.
pub fn shutdown_native(rt: &mut Runtime, object: Object, owner: Object, done: Done) -> i32 {
    let class = classes(rt).shutdown;
    let request = wrap::new_request(
        rt,
        class,
        "SHUTDOWNWRAP",
        Request {
            native: Some((owner, done)),
        },
    );
    start_shutdown(rt, object, request)
}

fn write_string(rt: &mut Runtime, args: &Args, encoding: Encoding) -> Result {
    let object = this(rt, args)?;
    let s = rt.to_string(args.get(1))?;
    // A handle to send along, for channels between processes.
    let send = args.get(2).as_object().and_then(descriptor_of);
    if let opon_vm::string::Text::Latin1(text) = s.text()
        && encoding != Encoding::Utf16
        && (text.is_ascii() || encoding == Encoding::Latin1)
    {
        return write_with(rt, object, args.get(0), &[text], send);
    }
    let bytes = encoding::encode(s, encoding);
    write_with(rt, object, args.get(0), &[&bytes], send)
}
fn descriptor_of(handle: Object) -> Option<i32> {
    if let Some(stream) = wrap::state_of::<Stream>(handle) {
        return Some(stream.fd).filter(|fd| *fd >= 0);
    }
    crate::bindings::udp_wrap::descriptor(handle)
}

/// (request, chunks, are they all buffers). Otherwise chunks and their
/// encodings take turns.
fn writev(rt: &mut Runtime, args: &Args) -> Result {
    let object = this(rt, args)?;
    let chunks = rt.list_from_array_like(args.get(1))?;
    if crate::support::bool_arg(args, 2) {
        let slices: Vec<&[u8]> = chunks
            .iter()
            .filter_map(|c| slice_of(*c))
            .map(|c| &*c)
            .collect();
        return write(rt, object, args.get(0), &slices);
    }
    let mut bytes = Vec::new();
    for pair in chunks.chunks(2) {
        let encoding = Encoding::from_value(
            pair.get(1).copied().unwrap_or(Value::UNDEFINED),
            Encoding::Utf8,
        );
        bytes.extend(encoding::bytes_or_string(rt, pair[0], encoding)?);
    }
    write(rt, object, args.get(0), &[&bytes])
}

/// Goes on with what is queued, now that the descriptor takes more.
fn flush(rt: &mut Runtime, object: Object) {
    loop {
        let stream = wrap::state_of::<Stream>(object).expect("a stream");
        let Some(mut first) = stream.writes.pop_front() else {
            break;
        };
        let status = match try_write(stream, &[&first.data[first.at..]], &mut first.send) {
            Ok(n) => {
                first.at += n;
                if first.at < first.data.len() {
                    stream.writes.push_front(first);
                    return;
                }
                0
            }
            Err(error) => error,
        };
        finish_request(rt, object, first.request, status);
        if stream.fd < 0 {
            return;
        }
    }
    let stream = wrap::state_of::<Stream>(object).expect("a stream");
    if stream.fd >= 0 {
        update(rt, object);
        if let Some(request) = stream.shutdown.take() {
            let status = shut_down(stream.fd);
            finish_request(rt, object, request, status);
        }
    }
}

/// Ends a `WriteWrap` or `ShutdownWrap`.
pub fn finish_request(rt: &mut Runtime, stream: Object, request: Object, status: i32) {
    if let Some((owner, done)) = wrap::state_of::<Request>(request).and_then(|r| r.native.take()) {
        done(rt, owner, status);
        if let Some(wrap) = wrap::data(request) {
            crate::async_hooks::emit_destroy(rt, wrap.ids.id);
        }
        return;
    }
    // If the write is done before it has even returned, the library looks for
    // the status there.
    let (complete, early) = (rt.key("oncomplete"), rt.key("writeStatus"));
    if rt
        .ordinary_property(request, early)
        .is_some_and(|p| p.value.is_null())
        && rt.ordinary_property(request, complete).is_none()
    {
        set(rt, request, "writeStatus", status.into());
        return;
    }
    wrap::finish(
        rt,
        request,
        &[status.into(), stream.into(), Value::UNDEFINED],
    );
}

fn shut_down(fd: i32) -> i32 {
    // SAFETY: a plain number.
    if unsafe { libc::shutdown(fd, libc::SHUT_WR) } == 0 {
        return 0;
    }
    match uv::last_error() {
        // Pipes and terminals have no halves.
        error if error == -libc::ENOTSOCK => 0,
        error => error,
    }
}

/// `shutdown(request)`: ends the writing half after what is queued.
fn shutdown(rt: &mut Runtime, args: &Args) -> Result {
    let object = this(rt, args)?;
    let request = crate::support::object_arg(rt, args, 0)?;
    Ok(start_shutdown(rt, object, request).into())
}
fn start_shutdown(rt: &mut Runtime, object: Object, request: Object) -> i32 {
    let stream = wrap::state_of::<Stream>(object).expect("checked");
    if let Some(ops) = stream.ops {
        return (ops.shutdown)(rt, object, request);
    }
    if stream.fd < 0 {
        return -libc::ENOTCONN;
    }
    stream.shutdown = Some(request);
    if stream.writes.is_empty() {
        // The answer comes later, as from a system call that takes a while.
        let done = rt.begin_operation(object.into(), true);
        done.complete(|rt, object| {
            let object = object.as_object().expect("a stream");
            let stream = wrap::state_of::<Stream>(object).expect("a stream");
            if let Some(request) = stream.shutdown.take() {
                let status = if stream.fd >= 0 {
                    shut_down(stream.fd)
                } else {
                    uv::ECANCELED
                };
                finish_request(rt, object, request, status);
            }
            Ok(())
        });
    }
    0
}

// ---------------------------------------------------------------------------
// The binding

pub static BINDING: Binding = Binding {
    name: "stream_wrap",
    init: |rt, target| {
        let classes = classes(rt);
        set(rt, target, "WriteWrap", classes.write.into());
        set(rt, target, "ShutdownWrap", classes.shutdown.into());
        set(rt, target, "LibuvStreamWrap", classes.stream.into());
        set(rt, target, "streamBaseState", classes.state.array);
        for (i, name) in [
            "kReadBytesOrError",
            "kArrayBufferOffset",
            "kBytesWritten",
            "kLastWriteWasAsync",
            "kLastWriteErr",
        ]
        .iter()
        .enumerate()
        {
            set_number(rt, target, name, i as f64);
        }
        Ok(())
    },
};
