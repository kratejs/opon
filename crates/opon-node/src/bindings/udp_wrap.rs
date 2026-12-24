//! `udp_wrap`: datagram sockets.

use crate::async_hooks::call_back;
use crate::env::env;
use crate::event_loop::{READABLE, WRITABLE};
use crate::sockaddr::{self, Raw, set_option};
use crate::support::{Binding, bool_arg, int_arg, numbers, object_arg, set, slice_of, string_arg};
use crate::uv;
use crate::wrap::{self, NoState, Parent, WrapState};
use opon_vm::cell::Kind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub static BINDING: Binding = Binding {
    name: "udp_wrap",
    init,
};

const IPV6ONLY: i32 = 1;
const REUSEADDR: i32 = 4;
const REUSEPORT: i32 = 64;

struct PendingSend {
    data: Vec<u8>,
    /// `None` for the peer it is connected to.
    to: Option<Raw>,
    request: Object,
}

struct Udp {
    fd: i32,
    is_v6: bool,
    is_receiving: bool,
    is_connected: bool,
    queue: VecDeque<PendingSend>,
}
impl WrapState for Udp {
    fn trace(&self, marker: &mut Marker) {
        self.queue
            .iter()
            .for_each(|s| marker.value(s.request.into()));
    }
    fn close(&mut self, rt: &mut Runtime, this: Object) {
        self.is_receiving = false;
        if self.fd >= 0 {
            env(rt).event_loop.unwatch(self.fd);
            // SAFETY: the descriptor is this object's.
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
        if !self.queue.is_empty() {
            env(rt).event_loop.add_closing(this.into(), |rt, this| {
                let udp = state(this.as_object().expect("a socket"));
                while let Some(send) = udp.queue.pop_front() {
                    finish_send(rt, send.request, uv::ECANCELED, 0);
                }
            });
        }
    }
}

struct UdpClass(Object);
impl NativeData for UdpClass {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.into());
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let class = class(rt);
    set(rt, target, "UDP", class.into());
    wrap::define_class(
        rt,
        target,
        "SendWrap",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "UDPSENDWRAP", NoState),
        &[],
    );
    let constants = numbers(
        rt,
        &[
            ("UV_UDP_IPV6ONLY", 1.0),
            ("UV_UDP_REUSEADDR", 4.0),
            ("UV_UDP_REUSEPORT", 64.0),
        ],
    );
    set(rt, target, "constants", constants.into());
    Ok(())
}

fn class(rt: &mut Runtime) -> Object {
    if let Some(class) = rt.extension::<UdpClass>() {
        return class.0;
    }
    let class = wrap::class(
        rt,
        "UDP",
        Parent::Handle,
        |rt, args| wrap::construct_handle(rt, args, "UDPWRAP", new_state(-1, false)),
        METHODS,
    );
    let proto = crate::support::prototype_of(rt, class);
    let key = rt.key("fd");
    let get: NativeFn = |_, args| {
        let udp = args.this.as_object().and_then(wrap::state_of::<Udp>);
        Ok(udp.map_or(uv::EBADF, |udp| udp.fd).into())
    };
    rt.define_accessor(proto, key, Some(get), None, 0);
    rt.set_extension(UdpClass(class));
    class
}

fn new_state(fd: i32, is_v6: bool) -> Udp {
    Udp {
        fd,
        is_v6,
        is_receiving: false,
        is_connected: false,
        queue: VecDeque::new(),
    }
}
fn state<'a>(object: Object) -> &'a mut Udp {
    wrap::state_of::<Udp>(object).expect("a UDP socket")
}
fn this<'a>(rt: &mut Runtime, args: &Args) -> Result<(Object, &'a mut Udp)> {
    let udp = wrap::state::<Udp>(rt, args.this)?;
    Ok((args.this.as_object().expect("it has a state"), udp))
}

const METHODS: &[(&str, NativeFn)] = &[
    ("recvStart", |rt, args| {
        let (object, udp) = this(rt, args)?;
        let error = need_socket(udp, false, true);
        if error != 0 {
            return Ok(error.into());
        }
        udp.is_receiving = true;
        Ok(update(rt, object).into())
    }),
    ("recvStop", |rt, args| {
        let (object, udp) = this(rt, args)?;
        udp.is_receiving = false;
        if udp.fd >= 0 {
            update(rt, object);
        }
        Ok(Value::int(0))
    }),
    ("open", |rt, args| {
        let (_, udp) = this(rt, args)?;
        let fd = int_arg(args, 0);
        if udp.fd >= 0 {
            return Ok((-libc::EBUSY).into());
        }
        match sockaddr::name_of(fd, false) {
            Ok(name) => udp.is_v6 = name.family() == libc::AF_INET6,
            Err(error) => return Ok(error.into()),
        }
        crate::stream::set_nonblocking(fd, true);
        udp.fd = fd;
        udp.is_connected = sockaddr::name_of(fd, true).is_ok();
        Ok(Value::int(0))
    }),
    ("bind", |rt, args| bind(rt, args, false)),
    ("bind6", |rt, args| bind(rt, args, true)),
    ("connect", |rt, args| connect(rt, args, false)),
    ("connect6", |rt, args| connect(rt, args, true)),
    ("disconnect", |rt, args| {
        let (_, udp) = this(rt, args)?;
        if !udp.is_connected {
            return Ok((-libc::ENOTCONN).into());
        }
        // An address without a family takes the peer away.
        let none = Raw::empty();
        // SAFETY: a valid address and its length.
        if unsafe { libc::connect(udp.fd, none.ptr(), none.length()) } != 0 {
            return Ok(uv::last_error().into());
        }
        udp.is_connected = false;
        Ok(Value::int(0))
    }),
    ("send", |rt, args| send(rt, args, false)),
    ("send6", |rt, args| send(rt, args, true)),
    ("getsockname", |rt, args| name(rt, args, false)),
    ("getpeername", |rt, args| name(rt, args, true)),
    ("addMembership", |rt, args| membership(rt, args, true)),
    ("dropMembership", |rt, args| membership(rt, args, false)),
    ("addSourceSpecificMembership", |rt, args| {
        source_membership(rt, args, true)
    }),
    ("dropSourceSpecificMembership", |rt, args| {
        source_membership(rt, args, false)
    }),
    ("setMulticastInterface", |rt, args| {
        let (_, udp) = this(rt, args)?;
        let text = string_arg(rt, args, 0)?;
        Ok(set_multicast_interface(udp, &text).into())
    }),
    ("setMulticastTTL", |rt, args| {
        numeric_option(rt, args, libc::IP_MULTICAST_TTL, libc::IPV6_MULTICAST_HOPS)
    }),
    ("setMulticastLoopback", |rt, args| {
        numeric_option(rt, args, libc::IP_MULTICAST_LOOP, libc::IPV6_MULTICAST_LOOP)
    }),
    ("setTTL", |rt, args| {
        if !(1..=255).contains(&int_arg(args, 0)) {
            return Ok(uv::EINVAL.into());
        }
        numeric_option(rt, args, libc::IP_TTL, libc::IPV6_UNICAST_HOPS)
    }),
    ("setBroadcast", |rt, args| {
        let (_, udp) = this(rt, args)?;
        if udp.fd < 0 {
            return Ok(uv::EBADF.into());
        }
        let on = (int_arg(args, 0) != 0) as i32;
        Ok(set_option(udp.fd, libc::SOL_SOCKET, libc::SO_BROADCAST, on).into())
    }),
    ("bufferSize", |rt, args| {
        let (_, udp) = this(rt, args)?;
        let (size, is_receive) = (args.get(0), bool_arg(args, 1));
        let (option, syscall) = if is_receive {
            (libc::SO_RCVBUF, "uv_recv_buffer_size")
        } else {
            (libc::SO_SNDBUF, "uv_send_buffer_size")
        };
        let wanted = size.as_number();
        let result = if wanted > i32::MAX as f64 {
            Err(uv::EINVAL)
        } else if udp.fd < 0 {
            Err(uv::EBADF)
        } else if wanted == 0.0 {
            sockaddr::option(udp.fd, libc::SOL_SOCKET, option)
        } else {
            match set_option(udp.fd, libc::SOL_SOCKET, option, wanted as i32) {
                0 => Ok(wanted as i32),
                error => Err(error),
            }
        };
        match result {
            Ok(size) => Ok(size.into()),
            Err(error) => {
                if let Some(ctx) = args.get(2).as_object() {
                    uv::fill_context(rt, ctx, error, syscall);
                }
                Ok(Value::UNDEFINED)
            }
        }
    }),
    ("getSendQueueSize", |rt, args| {
        let udp = this(rt, args)?.1;
        Ok(udp.queue.iter().map(|s| s.data.len()).sum::<usize>().into())
    }),
    ("getSendQueueCount", |rt, args| {
        Ok(this(rt, args)?.1.queue.len().into())
    }),
];

/// Makes the socket if there is none yet. With `bind` it gets a port as well.
fn need_socket(udp: &mut Udp, v6: bool, bind: bool) -> i32 {
    if udp.fd >= 0 {
        return 0;
    }
    let family = if v6 { libc::AF_INET6 } else { libc::AF_INET };
    match sockaddr::new_socket(family, libc::SOCK_DGRAM) {
        Ok(fd) => {
            udp.fd = fd;
            udp.is_v6 = v6;
        }
        Err(error) => return error,
    }
    if !bind {
        return 0;
    }
    let any = if v6 {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    };
    bind_to(udp, &Raw::new(&SocketAddr::new(any, 0)))
}
fn bind_to(udp: &Udp, address: &Raw) -> i32 {
    // SAFETY: a valid address and its length.
    if unsafe { libc::bind(udp.fd, address.ptr(), address.length()) } == 0 {
        return 0;
    }
    match uv::last_error() {
        error if error == -libc::EAFNOSUPPORT => uv::EINVAL,
        error => error,
    }
}

/// (address, port, flags)
fn bind(rt: &mut Runtime, args: &Args, v6: bool) -> Result {
    let (_, udp) = this(rt, args)?;
    let host = string_arg(rt, args, 0)?;
    let address = match sockaddr::parse(&host, int_arg(args, 1) as u16, v6) {
        Ok(address) => Raw::new(&address),
        Err(error) => return Ok(error.into()),
    };
    let flags = int_arg(args, 2);
    if flags & !(IPV6ONLY | REUSEADDR | REUSEPORT) != 0 || flags & IPV6ONLY != 0 && !v6 {
        return Ok(uv::EINVAL.into());
    }
    let error = need_socket(udp, v6, false);
    if error != 0 {
        return Ok(error.into());
    }
    let options = [
        (flags & REUSEADDR, libc::SOL_SOCKET, libc::SO_REUSEADDR),
        (flags & REUSEPORT, libc::SOL_SOCKET, libc::SO_REUSEPORT),
        (flags & IPV6ONLY, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY),
    ];
    for (wanted, level, name) in options {
        if wanted != 0 {
            let error = set_option(udp.fd, level, name, 1);
            if error != 0 {
                return Ok(error.into());
            }
        }
    }
    Ok(bind_to(udp, &address).into())
}

/// (address, port)
fn connect(rt: &mut Runtime, args: &Args, v6: bool) -> Result {
    let (_, udp) = this(rt, args)?;
    let host = string_arg(rt, args, 0)?;
    let address = match sockaddr::parse(&host, int_arg(args, 1) as u16, v6) {
        Ok(address) => Raw::new(&address),
        Err(error) => return Ok(error.into()),
    };
    if udp.is_connected {
        return Ok((-libc::EISCONN).into());
    }
    let error = need_socket(udp, v6, true);
    if error != 0 {
        return Ok(error.into());
    }
    // SAFETY: a valid address and its length.
    if unsafe { libc::connect(udp.fd, address.ptr(), address.length()) } != 0 {
        return Ok(uv::last_error().into());
    }
    udp.is_connected = true;
    Ok(Value::int(0))
}

fn name(rt: &mut Runtime, args: &Args, peer: bool) -> Result {
    let (_, udp) = this(rt, args)?;
    let out = object_arg(rt, args, 0)?;
    if udp.fd < 0 {
        return Ok(uv::EBADF.into());
    }
    match sockaddr::name_of(udp.fd, peer) {
        Ok(raw) => {
            sockaddr::fill_raw(rt, out, &raw);
            Ok(Value::int(0))
        }
        Err(error) => Ok(error.into()),
    }
}

// ---------------------------------------------------------------------------
// Options

fn numeric_option(rt: &mut Runtime, args: &Args, v4: i32, v6: i32) -> Result {
    let (_, udp) = this(rt, args)?;
    if udp.fd < 0 {
        return Ok(uv::EBADF.into());
    }
    let (level, name) = if udp.is_v6 {
        (libc::IPPROTO_IPV6, v6)
    } else {
        (libc::IPPROTO_IP, v4)
    };
    Ok(set_option(udp.fd, level, name, int_arg(args, 0)).into())
}

/// Sets an option that is a structure.
fn set_structure<T>(fd: i32, level: i32, name: i32, value: &T) -> i32 {
    let size = size_of::<T>() as libc::socklen_t;
    // SAFETY: a valid value of the size given.
    if unsafe { libc::setsockopt(fd, level, name, (value as *const T).cast(), size) } == 0 {
        0
    } else {
        uv::last_error()
    }
}
fn in_addr(ip: Ipv4Addr) -> libc::in_addr {
    libc::in_addr {
        s_addr: u32::from_ne_bytes(ip.octets()),
    }
}

/// An address of either family, as libuv's functions for groups try them.
fn parse_any(text: &str) -> Option<SocketAddr> {
    sockaddr::parse_v4(text, 0)
        .or_else(|_| sockaddr::parse_v6(text, 0))
        .ok()
}

fn set_multicast_interface(udp: &Udp, text: &str) -> i32 {
    if udp.fd < 0 {
        return uv::EBADF;
    }
    match parse_any(text) {
        Some(SocketAddr::V4(v4)) => set_structure(
            udp.fd,
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            &in_addr(*v4.ip()),
        ),
        Some(SocketAddr::V6(v6)) => set_option(
            udp.fd,
            libc::IPPROTO_IPV6,
            libc::IPV6_MULTICAST_IF,
            v6.scope_id() as i32,
        ),
        None => uv::EINVAL,
    }
}

/// A string argument, if there is one.
fn optional_string(rt: &mut Runtime, args: &Args, i: usize) -> Result<Option<String>> {
    if args.get(i).is_undefined() || args.get(i).is_null() {
        return Ok(None);
    }
    string_arg(rt, args, i).map(Some)
}

/// (group, interface)
fn membership(rt: &mut Runtime, args: &Args, join: bool) -> Result {
    let (_, udp) = this(rt, args)?;
    let group = string_arg(rt, args, 0)?;
    let interface = optional_string(rt, args, 1)?;
    let Some(group) = parse_any(&group) else {
        return Ok(uv::EINVAL.into());
    };
    let error = need_socket(udp, group.is_ipv6(), true);
    if error != 0 {
        return Ok(error.into());
    }
    let result = match group {
        SocketAddr::V4(group) => {
            let interface = match interface.map(|i| i.parse::<Ipv4Addr>()) {
                None => Ipv4Addr::UNSPECIFIED,
                Some(Ok(ip)) => ip,
                Some(Err(_)) => return Ok(uv::EINVAL.into()),
            };
            let request = libc::ip_mreq {
                imr_multiaddr: in_addr(*group.ip()),
                imr_interface: in_addr(interface),
            };
            let name = if join {
                libc::IP_ADD_MEMBERSHIP
            } else {
                libc::IP_DROP_MEMBERSHIP
            };
            set_structure(udp.fd, libc::IPPROTO_IP, name, &request)
        }
        SocketAddr::V6(group) => {
            let scope = match interface.map(|i| sockaddr::parse_v6(&i, 0)) {
                None => 0,
                Some(Ok(SocketAddr::V6(v6))) => v6.scope_id(),
                Some(_) => return Ok(uv::EINVAL.into()),
            };
            let request = libc::ipv6_mreq {
                ipv6mr_multiaddr: libc::in6_addr {
                    s6_addr: group.ip().octets(),
                },
                ipv6mr_interface: scope,
            };
            let name = if join {
                libc::IPV6_ADD_MEMBERSHIP
            } else {
                libc::IPV6_DROP_MEMBERSHIP
            };
            set_structure(udp.fd, libc::IPPROTO_IPV6, name, &request)
        }
    };
    Ok(result.into())
}

/// `struct group_source_req`
#[repr(C)]
struct GroupSource {
    interface: u32,
    group: Raw128,
    source: Raw128,
}
/// `struct sockaddr_storage`, by itself.
#[repr(C)]
struct Raw128(libc::sockaddr_storage);

/// (source, group, interface)
fn source_membership(rt: &mut Runtime, args: &Args, join: bool) -> Result {
    let (_, udp) = this(rt, args)?;
    let source = string_arg(rt, args, 0)?;
    let group = string_arg(rt, args, 1)?;
    let interface = optional_string(rt, args, 2)?;
    let (source, group) = match (parse_any(&source), parse_any(&group)) {
        (Some(source), Some(group)) if source.is_ipv4() == group.is_ipv4() => (source, group),
        _ => return Ok(uv::EINVAL.into()),
    };
    let error = need_socket(udp, group.is_ipv6(), true);
    if error != 0 {
        return Ok(error.into());
    }
    if let (SocketAddr::V4(source), SocketAddr::V4(group)) = (&source, &group) {
        let interface = match interface.map(|i| i.parse::<Ipv4Addr>()) {
            None => Ipv4Addr::UNSPECIFIED,
            Some(Ok(ip)) => ip,
            Some(Err(_)) => return Ok(uv::EINVAL.into()),
        };
        let request = libc::ip_mreq_source {
            imr_multiaddr: in_addr(*group.ip()),
            imr_interface: in_addr(interface),
            imr_sourceaddr: in_addr(*source.ip()),
        };
        let name = if join {
            libc::IP_ADD_SOURCE_MEMBERSHIP
        } else {
            libc::IP_DROP_SOURCE_MEMBERSHIP
        };
        return Ok(set_structure(udp.fd, libc::IPPROTO_IP, name, &request).into());
    }
    let interface = match interface.map(|i| sockaddr::parse_v6(&i, 0)) {
        None => 0,
        Some(Ok(SocketAddr::V6(v6))) => v6.scope_id(),
        Some(_) => return Ok(uv::EINVAL.into()),
    };
    let request = GroupSource {
        interface,
        group: Raw128(Raw::new(&group).storage()),
        source: Raw128(Raw::new(&source).storage()),
    };
    // MCAST_JOIN_SOURCE_GROUP and MCAST_LEAVE_SOURCE_GROUP
    let name = if join { 46 } else { 47 };
    Ok(set_structure(udp.fd, libc::IPPROTO_IPV6, name, &request).into())
}

// ---------------------------------------------------------------------------
// Sending

/// (request, chunks, count, port, address, has a callback), or without port
/// and address on a connected socket. Returns the length and one if it is
/// sent, 0 if that comes later, or an error.
fn send(rt: &mut Runtime, args: &Args, v6: bool) -> Result {
    let (object, udp) = this(rt, args)?;
    let request = object_arg(rt, args, 0)?;
    let chunks = rt.list_from_array_like(args.get(1))?;
    let to = match args.get(4).as_string() {
        Some(host) => match sockaddr::parse(&host.to_rust_string(), int_arg(args, 3) as u16, v6) {
            Ok(address) => Some(Raw::new(&address)),
            Err(error) => return Ok(error.into()),
        },
        None => None,
    };
    if to.is_some() == udp.is_connected {
        let error = if udp.is_connected {
            libc::EISCONN
        } else {
            libc::EDESTADDRREQ
        };
        return Ok((-error).into());
    }
    let error = need_socket(udp, v6, true);
    if error != 0 {
        return Ok(error.into());
    }
    let slices: Vec<&[u8]> = chunks
        .iter()
        .filter_map(|c| slice_of(*c))
        .map(|c| &*c)
        .collect();
    let total: usize = slices.iter().map(|s| s.len()).sum();
    if udp.queue.is_empty() {
        match send_one(udp.fd, &slices, to.as_ref()) {
            Ok(_) => return Ok((total + 1).into()),
            Err(error) if error == -libc::EAGAIN || error == -libc::ENOBUFS => {}
            Err(error) => return Ok(error.into()),
        }
    }
    udp.queue.push_back(PendingSend {
        data: slices.concat(),
        to,
        request,
    });
    Ok(update(rt, object).into())
}

fn send_one(fd: i32, chunks: &[&[u8]], to: Option<&Raw>) -> std::result::Result<(), i32> {
    let parts: Vec<libc::iovec> = chunks
        .iter()
        .map(|c| libc::iovec {
            iov_base: c.as_ptr() as *mut _,
            iov_len: c.len(),
        })
        .collect();
    // SAFETY: all zeros is a valid value.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = parts.as_ptr() as *mut _;
    message.msg_iovlen = parts.len() as _;
    if let Some(to) = to {
        message.msg_name = to.ptr() as *mut _;
        message.msg_namelen = to.length();
    }
    loop {
        // SAFETY: the message describes memory that is valid during the call.
        if unsafe { libc::sendmsg(fd, &message, 0) } >= 0 {
            return Ok(());
        }
        match uv::last_error() {
            error if error == -libc::EINTR => {}
            error => return Err(error),
        }
    }
}

fn finish_send(rt: &mut Runtime, request: Object, status: i32, sent: usize) {
    wrap::finish(rt, request, &[status.into(), sent.into()]);
}

fn flush(rt: &mut Runtime, object: Object) {
    // A callback may send more; that waits for the next turn.
    for _ in 0..state(object).queue.len() {
        let udp = state(object);
        let Some(first) = udp.queue.front() else {
            break;
        };
        let status = match send_one(udp.fd, &[&first.data], first.to.as_ref()) {
            Ok(()) => 0,
            Err(error) if error == -libc::EAGAIN || error == -libc::ENOBUFS => break,
            Err(error) => error,
        };
        let first = udp.queue.pop_front().expect("just seen");
        finish_send(rt, first.request, status, first.data.len());
        if state(object).fd < 0 {
            return;
        }
    }
    update(rt, object);
}

// ---------------------------------------------------------------------------
// Receiving

fn update(rt: &mut Runtime, object: Object) -> i32 {
    let udp = state(object);
    let mut interest = 0;
    if udp.is_receiving {
        interest |= READABLE;
    }
    if !udp.queue.is_empty() {
        interest |= WRITABLE;
    }
    let mut env = env(rt);
    if interest == 0 {
        env.event_loop.unwatch(udp.fd);
    } else if env.event_loop.interest(udp.fd) != interest
        && let Err(error) = env
            .event_loop
            .watch(udp.fd, interest, ready, object.into(), false)
    {
        return uv::from_io(&error);
    }
    wrap::set_active(rt, object, interest != 0);
    0
}

fn ready(rt: &mut Runtime, object: Value, events: u32) {
    let object = object.as_object().expect("a socket");
    if events & !WRITABLE != 0 {
        receive(rt, object);
    }
    if events & WRITABLE != 0 && state(object).fd >= 0 {
        flush(rt, object);
    }
}

fn receive(rt: &mut Runtime, object: Object) {
    let mut buffer = vec![0u8; 64 << 10];
    // Not for ever, so that others have their turn.
    for _ in 0..32 {
        let udp = state(object);
        if !udp.is_receiving || udp.fd < 0 {
            return;
        }
        let mut from = Raw::empty();
        let (address, length) = (from.mut_ptr(), from.length_mut() as *mut _);
        // SAFETY: room for a datagram and for an address, with their true sizes.
        let n = unsafe {
            libc::recvfrom(
                udp.fd,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
                address,
                length,
            )
        };
        if n < 0 {
            match uv::last_error() {
                error if error == -libc::EINTR => continue,
                error if error == -libc::EAGAIN => return,
                error => {
                    message(rt, object, error, Value::UNDEFINED, Value::UNDEFINED);
                    return;
                }
            }
        }
        let bytes = match crate::support::new_buffer(rt, &buffer[..n as usize]) {
            Ok(bytes) => bytes,
            Err(_) => {
                let error = rt.take_exception();
                let args = [(-libc::ENOBUFS).into(), object.into(), error];
                wrap::call(rt, object, "onerror", &args);
                return;
            }
        };
        let info = rt.new_object();
        sockaddr::fill_raw(rt, info, &from);
        message(rt, object, n as i32, bytes.into(), info.into());
    }
}
fn message(rt: &mut Runtime, object: Object, n: i32, bytes: Value, info: Value) {
    let Ok(function) = rt.get_str(object, "onmessage") else {
        return crate::errors::report_uncaught(rt);
    };
    if is_callable(function) {
        let ids = wrap::data(object).expect("a socket").ids;
        call_back(
            rt,
            object,
            function,
            &[n.into(), object.into(), bytes, info],
            ids,
        );
    }
}

/// The descriptor of a socket, to send it to another process.
pub fn descriptor(handle: Object) -> Option<i32> {
    wrap::state_of::<Udp>(handle)
        .map(|udp| udp.fd)
        .filter(|fd| *fd >= 0)
}
/// A handle for a socket that came from another process.
pub fn from_descriptor(rt: &mut Runtime, fd: i32) -> Object {
    crate::stream::set_nonblocking(fd, true);
    let is_v6 = sockaddr::name_of(fd, false).is_ok_and(|name| name.family() == libc::AF_INET6);
    let class = class(rt);
    wrap::new_handle(rt, class, "UDPWRAP", new_state(fd, is_v6))
}
