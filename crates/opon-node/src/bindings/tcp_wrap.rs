//! `tcp_wrap`: TCP servers and connections. `lib/net.js` decides what to try
//! and when (happy eyeballs, time limits); this makes the system calls, with
//! libuv's idea of which errors are told at once and which later.

use crate::sockaddr::{self, Raw};
use crate::stream::{self, Stream, this};
use crate::support::{Binding, bool_arg, int_arg, numbers, object_arg, set, string_arg};
use crate::uv;
use crate::wrap::{self, NoState, Parent};
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};

pub static BINDING: Binding = Binding {
    name: "tcp_wrap",
    init,
};

const SOCKET: i32 = 0;
const SERVER: i32 = 1;
const IPV6ONLY: i32 = 1;
const REUSEPORT: i32 = 2;

/// Options that may be set before there is a descriptor.
#[derive(Default)]
struct Tcp {
    /// An error of `bind` that `listen` or `connect` reports.
    delayed_error: i32,
    no_delay: bool,
    keep_alive: Option<[i32; 3]>,
}

struct TcpClass(Object);
impl NativeData for TcpClass {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.into());
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let class = class(rt);
    set(rt, target, "TCP", class.into());
    wrap::define_class(
        rt,
        target,
        "TCPConnectWrap",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "TCPCONNECTWRAP", NoState),
        &[],
    );
    let constants = numbers(
        rt,
        &[
            ("SOCKET", 0.0),
            ("SERVER", 1.0),
            ("UV_TCP_IPV6ONLY", 1.0),
            ("UV_TCP_REUSEPORT", 2.0),
        ],
    );
    set(rt, target, "constants", constants.into());
    Ok(())
}

fn class(rt: &mut Runtime) -> Object {
    if let Some(class) = rt.extension::<TcpClass>() {
        return class.0;
    }
    let class = stream::class(
        rt,
        "TCP",
        |rt, args| {
            let kind = int_arg(args, 0);
            if kind != SOCKET && kind != SERVER {
                return rt.throw_type("invalid type of TCP handle");
            }
            let provider = if kind == SERVER {
                "TCPSERVERWRAP"
            } else {
                "TCPWRAP"
            };
            wrap::construct_handle(rt, args, provider, Stream::new(-1, Tcp::default()))
        },
        &[
            ("open", |rt, args| {
                let object = this(rt, args)?;
                Ok(open(object, int_arg(args, 0)).into())
            }),
            ("bind", |rt, args| bind(rt, args, false)),
            ("bind6", |rt, args| bind(rt, args, true)),
            ("listen", listen),
            ("connect", |rt, args| connect(rt, args, false)),
            ("connect6", |rt, args| connect(rt, args, true)),
            ("getsockname", |rt, args| name(rt, args, false)),
            ("getpeername", |rt, args| name(rt, args, true)),
            ("setNoDelay", |rt, args| {
                let object = this(rt, args)?;
                let (fd, tcp) = parts(object);
                tcp.no_delay = bool_arg(args, 0);
                Ok(apply(fd, tcp, true, false).into())
            }),
            ("setKeepAlive", |rt, args| {
                let object = this(rt, args)?;
                let (fd, tcp) = parts(object);
                let on = bool_arg(args, 0);
                let or = |n: i32, default| if n > 0 { n } else { default };
                let times = [
                    int_arg(args, 1),
                    or(int_arg(args, 2), 1),
                    or(int_arg(args, 3), 10),
                ];
                if on && times[0] < 1 {
                    // The system's defaults are kept.
                    tcp.keep_alive = Some([0; 3]);
                } else {
                    tcp.keep_alive = on.then_some(times);
                }
                Ok(apply(fd, tcp, false, true).into())
            }),
            ("setTypeOfService", |rt, args| {
                let object = this(rt, args)?;
                let fd = parts(object).0;
                if fd < 0 {
                    return Ok(uv::EBADF.into());
                }
                let (level, name) = type_of_service(fd);
                Ok(sockaddr::set_option(fd, level, name, int_arg(args, 0)).into())
            }),
            ("getTypeOfService", |rt, args| {
                let object = this(rt, args)?;
                let fd = parts(object).0;
                if fd < 0 {
                    return Ok(uv::EBADF.into());
                }
                let (level, name) = type_of_service(fd);
                Ok(sockaddr::option(fd, level, name)
                    .unwrap_or_else(|error| error)
                    .into())
            }),
            ("reset", |rt, args| {
                let object = this(rt, args)?;
                if !wrap::is_open(object) {
                    return Ok(Value::int(0));
                }
                let fd = parts(object).0;
                if fd >= 0 {
                    // Closing it then sends RST instead of FIN.
                    let linger = libc::linger {
                        l_onoff: 1,
                        l_linger: 0,
                    };
                    // SAFETY: a valid structure of the size given.
                    let result = unsafe {
                        let size = size_of::<libc::linger>() as libc::socklen_t;
                        libc::setsockopt(
                            fd,
                            libc::SOL_SOCKET,
                            libc::SO_LINGER,
                            (&raw const linger).cast(),
                            size,
                        )
                    };
                    if result != 0 {
                        return Ok(uv::last_error().into());
                    }
                }
                wrap::close_handle(rt, object, args.get(0))?;
                Ok(Value::int(0))
            }),
        ],
    );
    rt.set_extension(TcpClass(class));
    class
}

/// The descriptor and options of a checked receiver.
fn parts<'a>(object: Object) -> (i32, &'a mut Tcp) {
    let stream = wrap::state_of::<Stream>(object).expect("checked");
    let fd = stream.fd;
    (
        fd,
        stream
            .extra
            .downcast_mut::<Tcp>()
            .expect("the methods are only on TCP"),
    )
}

fn type_of_service(fd: i32) -> (i32, i32) {
    match sockaddr::name_of(fd, false) {
        Ok(raw) if raw.family() == libc::AF_INET6 => (libc::IPPROTO_IPV6, libc::IPV6_TCLASS),
        _ => (libc::IPPROTO_IP, libc::IP_TOS),
    }
}

/// Sets options on the descriptor, if there is one.
fn apply(fd: i32, tcp: &Tcp, no_delay: bool, keep_alive: bool) -> i32 {
    if fd < 0 {
        return 0;
    }
    if no_delay {
        let error = sockaddr::set_option(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            tcp.no_delay as i32,
        );
        if error != 0 {
            return error;
        }
    }
    if keep_alive {
        let on = tcp.keep_alive.is_some() as i32;
        let error = sockaddr::set_option(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, on);
        if error != 0 {
            return error;
        }
        if let Some([idle, interval, count]) = tcp.keep_alive.filter(|k| k[0] > 0) {
            for (name, value) in [
                (libc::TCP_KEEPIDLE, idle),
                (libc::TCP_KEEPINTVL, interval),
                (libc::TCP_KEEPCNT, count),
            ] {
                let error = sockaddr::set_option(fd, libc::IPPROTO_TCP, name, value);
                if error != 0 {
                    return error;
                }
            }
        }
    }
    0
}

fn open(object: Object, fd: i32) -> i32 {
    // SAFETY: a plain number.
    if unsafe { libc::fcntl(fd, libc::F_GETFL) } < 0 {
        return uv::last_error();
    }
    stream::set_nonblocking(fd, true);
    wrap::state_of::<Stream>(object).expect("checked").fd = fd;
    let tcp = parts(object).1;
    apply(fd, tcp, tcp.no_delay, tcp.keep_alive.is_some())
}

/// Makes the socket if there is none yet.
fn need_socket(object: Object, v6: bool) -> i32 {
    if parts(object).0 >= 0 {
        return 0;
    }
    let family = if v6 { libc::AF_INET6 } else { libc::AF_INET };
    match sockaddr::new_socket(family, libc::SOCK_STREAM) {
        Ok(fd) => {
            wrap::state_of::<Stream>(object).expect("checked").fd = fd;
            let tcp = parts(object).1;
            apply(fd, tcp, tcp.no_delay, tcp.keep_alive.is_some())
        }
        Err(error) => error,
    }
}

/// (address, port, flags)
fn bind(rt: &mut Runtime, args: &Args, v6: bool) -> Result {
    let object = this(rt, args)?;
    let host = string_arg(rt, args, 0)?;
    let address = match sockaddr::parse(&host, int_arg(args, 1) as u16, v6) {
        Ok(address) => address,
        Err(error) => return Ok(error.into()),
    };
    let flags = int_arg(args, 2);
    Ok(bind_to(object, &Raw::new(&address), v6, flags).into())
}
fn bind_to(object: Object, address: &Raw, v6: bool, flags: i32) -> i32 {
    let error = need_socket(object, v6);
    if error != 0 {
        return error;
    }
    let (fd, tcp) = parts(object);
    let mut options = vec![(libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)];
    if flags & REUSEPORT != 0 {
        options.push((libc::SOL_SOCKET, libc::SO_REUSEPORT, 1));
    }
    if v6 {
        options.push((
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            (flags & IPV6ONLY != 0) as i32,
        ));
    }
    for (level, name, value) in options {
        let error = sockaddr::set_option(fd, level, name, value);
        if error != 0 {
            return error;
        }
    }
    // SAFETY: a valid address and its length.
    if unsafe { libc::bind(fd, address.ptr(), address.length()) } != 0 {
        match uv::last_error() {
            // This one is told by what comes next.
            error if error == -libc::EADDRINUSE => tcp.delayed_error = error,
            error if error == -libc::EAFNOSUPPORT => return uv::EINVAL,
            error => return error,
        }
    } else {
        tcp.delayed_error = 0;
    }
    0
}

fn listen(rt: &mut Runtime, args: &Args) -> Result {
    let object = this(rt, args)?;
    let error = parts(object).1.delayed_error;
    if error != 0 {
        return Ok(error.into());
    }
    let error = need_socket(object, false);
    if error != 0 {
        return Ok(error.into());
    }
    let fd = parts(object).0;
    keep_reserve();
    // SAFETY: plain numbers.
    if unsafe { libc::listen(fd, int_arg(args, 0)) } != 0 {
        return Ok(uv::last_error().into());
    }
    wrap::state_of::<Stream>(object).expect("checked").accept = Some(|rt, server| {
        accept(rt, server, |rt, fd| {
            let class = class(rt);
            wrap::new_handle(rt, class, "TCPWRAP", Stream::new(fd, Tcp::default()))
        });
    });
    Ok(stream::update(rt, object).into())
}

/// Accepts who is waiting, and calls `onconnection` with a new handle for
/// each.
pub fn accept(rt: &mut Runtime, server: Object, new_client: fn(&mut Runtime, i32) -> Object) {
    // Not for ever, so that others have their turn.
    for _ in 0..64 {
        let stream = wrap::state_of::<Stream>(server).expect("a stream");
        if stream.fd < 0 || stream.accept.is_none() {
            return;
        }
        match accept_one(stream.fd) {
            Ok(fd) => {
                let id = wrap::data(server).expect("a stream").ids.id;
                let client = crate::async_hooks::with_trigger(rt, id, |rt| new_client(rt, fd));
                wrap::call(rt, server, "onconnection", &[Value::int(0), client.into()]);
            }
            Err(error) if error == -libc::EAGAIN => return,
            // Gone before we came.
            Err(error) if error == -libc::ECONNABORTED || error == -libc::EINTR => {}
            Err(error) => {
                if (error == -libc::EMFILE || error == -libc::ENFILE) && turn_away(stream.fd) {
                    return;
                }
                wrap::call(
                    rt,
                    server,
                    "onconnection",
                    &[error.into(), Value::UNDEFINED],
                );
                return;
            }
        }
    }
}
fn accept_one(fd: i32) -> std::result::Result<i32, i32> {
    let none = std::ptr::null_mut();
    // SAFETY: the address of the peer is not asked for.
    let client = unsafe {
        libc::accept4(
            fd,
            none,
            std::ptr::null_mut(),
            libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
        )
    };
    if client >= 0 {
        Ok(client)
    } else {
        Err(uv::last_error())
    }
}

static RESERVE: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);
/// Keeps a descriptor for when there are none left. Every server calls it.
pub fn keep_reserve() {
    let mut reserve = RESERVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if reserve.is_none() {
        *reserve = std::fs::File::open("/dev/null").ok();
    }
}

/// Out of descriptors: accepts and closes everybody who waits, with one that
/// was kept for this. Otherwise the event loop would spin, as they stay in the
/// queue, and they would wait for nothing. Says whether that worked.
fn turn_away(fd: i32) -> bool {
    let mut reserve = RESERVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let had_one = reserve.take().is_some();
    let mut worked = false;
    if had_one {
        loop {
            match accept_one(fd) {
                // SAFETY: the descriptor is new, and nobody else's.
                Ok(client) => unsafe {
                    drop(<std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(client))
                },
                Err(error) if error == -libc::EINTR => {}
                Err(error) => {
                    worked = error == -libc::EAGAIN;
                    break;
                }
            }
        }
    }
    // For the next time; there may be room again by then.
    *reserve = std::fs::File::open("/dev/null").ok();
    worked
}

/// (request, address, port)
fn connect(rt: &mut Runtime, args: &Args, v6: bool) -> Result {
    let object = this(rt, args)?;
    let request = object_arg(rt, args, 0)?;
    let host = string_arg(rt, args, 1)?;
    let address = match sockaddr::parse(&host, int_arg(args, 2) as u16, v6) {
        Ok(address) => Raw::new(&address),
        Err(error) => return Ok(error.into()),
    };
    if wrap::state_of::<Stream>(object)
        .expect("checked")
        .connect
        .is_some()
    {
        return Ok((-libc::EALREADY).into());
    }
    let error = need_socket(object, v6);
    if error != 0 {
        return Ok(error.into());
    }
    let (fd, tcp) = parts(object);
    let delayed = std::mem::take(&mut tcp.delayed_error);
    if delayed != 0 {
        stream::fail_connect_later(rt, object, request, delayed);
        return Ok(Value::int(0));
    }
    let error = loop {
        // SAFETY: a valid address and its length.
        if unsafe { libc::connect(fd, address.ptr(), address.length()) } == 0 {
            break 0;
        }
        match uv::last_error() {
            error if error == -libc::EINTR => {}
            error => break error,
        }
    };
    match -error {
        // The socket becomes writable when it is decided.
        0 | libc::EINPROGRESS => {
            wrap::state_of::<Stream>(object).expect("checked").connect = Some(request);
            Ok(stream::update(rt, object).into())
        }
        libc::ECONNREFUSED => {
            stream::fail_connect_later(rt, object, request, error);
            Ok(Value::int(0))
        }
        _ => Ok(error.into()),
    }
}

fn name(rt: &mut Runtime, args: &Args, peer: bool) -> Result {
    let object = this(rt, args)?;
    let out = object_arg(rt, args, 0)?;
    let (fd, tcp) = parts(object);
    if tcp.delayed_error != 0 {
        return Ok(tcp.delayed_error.into());
    }
    if fd < 0 {
        return Ok(uv::EINVAL.into());
    }
    match sockaddr::name_of(fd, peer) {
        Ok(raw) => {
            sockaddr::fill_raw(rt, out, &raw);
            Ok(Value::int(0))
        }
        Err(error) => Ok(error.into()),
    }
}

/// A handle for a connection that came from elsewhere (another process).
pub fn from_descriptor(rt: &mut Runtime, fd: i32) -> Object {
    stream::set_nonblocking(fd, true);
    let class = class(rt);
    wrap::new_handle(rt, class, "TCPWRAP", Stream::new(fd, Tcp::default()))
}
