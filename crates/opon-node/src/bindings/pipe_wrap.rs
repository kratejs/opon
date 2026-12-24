//! `pipe_wrap`: pipes and local sockets, and channels between processes, which
//! carry descriptors as well.

use crate::stream::{self, Stream, this};
use crate::support::{Binding, int_arg, numbers, object_arg, set, throw_uv};
use crate::uv;
use crate::wrap::{self, NoState, Parent};
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::os::unix::ffi::OsStringExt;

pub static BINDING: Binding = Binding {
    name: "pipe_wrap",
    init,
};

const SERVER: i32 = 1;
const IPC: i32 = 2;

pub struct Pipe {
    /// The argument of the constructor.
    pub kind: i32,
}

struct PipeClass(Object);
impl NativeData for PipeClass {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.into());
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let class = class(rt);
    set(rt, target, "Pipe", class.into());
    wrap::define_class(
        rt,
        target,
        "PipeConnectWrap",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "PIPECONNECTWRAP", NoState),
        &[],
    );
    let constants = numbers(
        rt,
        &[
            ("SOCKET", 0.0),
            ("SERVER", 1.0),
            ("IPC", 2.0),
            ("UV_READABLE", 1.0),
            ("UV_WRITABLE", 2.0),
        ],
    );
    set(rt, target, "constants", constants.into());
    Ok(())
}

/// A stream for a descriptor. `kind` is that of the constructor.
pub fn new_stream(fd: i32, kind: i32) -> Stream {
    let mut stream = Stream::new(fd, Pipe { kind });
    if kind == IPC {
        stream.receive = Some(received);
    }
    stream
}

fn class(rt: &mut Runtime) -> Object {
    if let Some(class) = rt.extension::<PipeClass>() {
        return class.0;
    }
    let class = stream::class(
        rt,
        "Pipe",
        |rt, args| {
            let kind = int_arg(args, 0);
            if !(0..=IPC).contains(&kind) {
                return rt.throw_type("invalid type of pipe");
            }
            let provider = if kind == SERVER {
                "PIPESERVERWRAP"
            } else {
                "PIPEWRAP"
            };
            wrap::construct_handle(rt, args, provider, new_stream(-1, kind))
        },
        &[
            ("open", |rt, args| {
                let object = this(rt, args)?;
                let fd = int_arg(args, 0);
                // SAFETY: a plain number.
                if unsafe { libc::fcntl(fd, libc::F_GETFL) } < 0 {
                    let error = uv::last_error();
                    return throw_uv(rt, error, "open");
                }
                let stream = wrap::state_of::<Stream>(object).expect("checked");
                stream.fd = fd;
                stream::set_nonblocking(fd, true);
                Ok(Value::int(0))
            }),
            ("bind", |rt, args| {
                let object = this(rt, args)?;
                let path = crate::support::bytes_arg(rt, args.get(0))?;
                Ok(bind(object, path).into())
            }),
            ("listen", |rt, args| {
                let object = this(rt, args)?;
                let stream = wrap::state_of::<Stream>(object).expect("checked");
                if stream.fd < 0 {
                    return Ok(uv::EINVAL.into());
                }
                super::tcp_wrap::keep_reserve();
                // SAFETY: plain numbers.
                if unsafe { libc::listen(stream.fd, int_arg(args, 0)) } != 0 {
                    return Ok(uv::last_error().into());
                }
                stream.accept = Some(|rt, server| {
                    super::tcp_wrap::accept(rt, server, |rt, fd| {
                        let class = class(rt);
                        wrap::new_handle(rt, class, "PIPEWRAP", new_stream(fd, 0))
                    });
                });
                Ok(stream::update(rt, object).into())
            }),
            ("connect", connect),
            ("fchmod", |rt, args| {
                let object = this(rt, args)?;
                let fd = wrap::state_of::<Stream>(object).expect("checked").fd;
                Ok(change_mode(fd, int_arg(args, 0)).into())
            }),
        ],
    );
    rt.set_extension(PipeClass(class));
    class
}

/// The address of a path. One that begins with a zero byte is a name in
/// Linux's abstract namespace.
fn address(path: &[u8]) -> std::result::Result<(libc::sockaddr_un, libc::socklen_t), i32> {
    // SAFETY: all zeros is a valid value.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let is_abstract = path.first() == Some(&0);
    if path.is_empty() || path.len() > address.sun_path.len() || !is_abstract && path.contains(&0) {
        return Err(uv::EINVAL);
    }
    for (to, from) in address.sun_path.iter_mut().zip(path) {
        *to = *from as libc::c_char;
    }
    let base = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let length = if is_abstract {
        base + path.len()
    } else {
        size_of::<libc::sockaddr_un>()
    };
    Ok((address, length as libc::socklen_t))
}

fn bind(object: Object, path: Vec<u8>) -> i32 {
    let stream = wrap::state_of::<Stream>(object).expect("checked");
    if stream.fd >= 0 {
        return uv::EINVAL;
    }
    let (address, length) = match address(&path) {
        Ok(address) => address,
        Err(error) => return error,
    };
    let fd = match crate::sockaddr::new_socket(libc::AF_UNIX, libc::SOCK_STREAM) {
        Ok(fd) => fd,
        Err(error) => return error,
    };
    // SAFETY: a valid address and its length.
    if unsafe { libc::bind(fd, (&raw const address).cast(), length) } != 0 {
        let error = uv::last_error();
        // SAFETY: the descriptor is ours.
        unsafe { libc::close(fd) };
        // As on Windows, says libuv.
        return if error == -libc::ENOENT {
            -libc::EACCES
        } else {
            error
        };
    }
    stream.fd = fd;
    if path[0] != 0 {
        stream.file = Some(std::ffi::OsString::from_vec(path).into());
    }
    0
}

/// (request, path)
fn connect(rt: &mut Runtime, args: &Args) -> Result {
    let object = this(rt, args)?;
    let request = object_arg(rt, args, 0)?;
    let path = crate::support::bytes_arg(rt, args.get(1))?;
    let (address, length) = match address(&path) {
        Ok(address) => address,
        Err(error) => return Ok(error.into()),
    };
    let stream = wrap::state_of::<Stream>(object).expect("checked");
    if stream.connect.is_some() {
        return Ok((-libc::EALREADY).into());
    }
    if stream.fd < 0 {
        match crate::sockaddr::new_socket(libc::AF_UNIX, libc::SOCK_STREAM) {
            Ok(fd) => stream.fd = fd,
            Err(error) => {
                stream::fail_connect_later(rt, object, request, error);
                return Ok(Value::int(0));
            }
        }
    }
    let error = loop {
        // SAFETY: a valid address and its length.
        if unsafe { libc::connect(stream.fd, (&raw const address).cast(), length) } == 0 {
            break 0;
        }
        match uv::last_error() {
            error if error == -libc::EINTR => {}
            error => break error,
        }
    };
    if error == 0 || error == -libc::EINPROGRESS {
        stream.connect = Some(request);
        return Ok(stream::update(rt, object).into());
    }
    stream::fail_connect_later(rt, object, request, error);
    Ok(Value::int(0))
}

/// Lets everybody read from or write to the file of a server.
fn change_mode(fd: i32, mode: i32) -> i32 {
    const READABLE: i32 = 1;
    const WRITABLE: i32 = 2;
    if fd < 0 {
        return uv::EBADF;
    }
    if !(1..=READABLE | WRITABLE).contains(&mode) {
        return uv::EINVAL;
    }
    // SAFETY: all zeros is a valid value.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let mut length = size_of::<libc::sockaddr_un>() as libc::socklen_t;
    // SAFETY: room for a local address, and its true size.
    if unsafe { libc::getsockname(fd, (&raw mut address).cast(), &mut length) } != 0 {
        return uv::last_error();
    }
    let path: Vec<u8> = address
        .sun_path
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    let Ok(path) = std::ffi::CString::new(path) else {
        return uv::EINVAL;
    };
    let mut wanted = 0;
    if mode & READABLE != 0 {
        wanted |= libc::S_IRUSR | libc::S_IRGRP | libc::S_IROTH;
    }
    if mode & WRITABLE != 0 {
        wanted |= libc::S_IWUSR | libc::S_IWGRP | libc::S_IWOTH;
    }
    // SAFETY: a path that ends with a zero, and room for what is found.
    unsafe {
        let mut found: libc::stat = std::mem::zeroed();
        if libc::stat(path.as_ptr(), &mut found) != 0 {
            return uv::last_error();
        }
        if found.st_mode & wanted == wanted {
            return 0;
        }
        if libc::chmod(path.as_ptr(), found.st_mode & 0o7777 | wanted) != 0 {
            uv::last_error()
        } else {
            0
        }
    }
}

/// A descriptor came over a channel: makes the handle for what it is.
fn received(rt: &mut Runtime, channel: Object, fd: i32) {
    use crate::sockaddr::{name_of, option};
    let kind = option(fd, libc::SOL_SOCKET, libc::SO_TYPE);
    let family = name_of(fd, false).map(|raw| raw.family());
    let handle = match (kind, family) {
        (Ok(libc::SOCK_STREAM), Ok(libc::AF_INET | libc::AF_INET6)) => {
            super::tcp_wrap::from_descriptor(rt, fd)
        }
        (Ok(libc::SOCK_DGRAM), Ok(libc::AF_INET | libc::AF_INET6)) => {
            super::udp_wrap::from_descriptor(rt, fd)
        }
        _ => {
            stream::set_nonblocking(fd, true);
            let class = class(rt);
            wrap::new_handle(rt, class, "PIPEWRAP", new_stream(fd, 0))
        }
    };
    set(rt, channel, "pendingHandle", handle.into());
}
