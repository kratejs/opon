//! `cares_wrap`: `dns.lookup` and `dns.lookupService` through the system, on
//! the thread pool, and everything else in `dns` through a resolver of our own
//! (`channel.rs`), with the names and errors of c-ares.

mod channel;
mod packet;

use crate::pool::queue_work;
use crate::sockaddr::{self, Raw};
use crate::support::{Binding, int_arg, object_arg, set, set_number, string_arg};
use crate::uv;
use crate::wrap::{self, NoState, Parent};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::ffi::{CStr, CString};
use std::net::{IpAddr, SocketAddr};

pub static BINDING: Binding = Binding {
    name: "cares_wrap",
    init,
};

/// The order of addresses that `lookup` returns.
const IPV4_FIRST: i32 = 1;
const IPV6_FIRST: i32 = 2;

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    crate::support::methods(
        rt,
        target,
        &[
            ("getaddrinfo", get_address_info),
            ("getnameinfo", get_name_info),
            ("canonicalizeIP", |rt, args| {
                let text = string_arg(rt, args, 0)?;
                Ok(match text.parse::<IpAddr>() {
                    Ok(ip) => rt.string_value(&ip.to_string()),
                    Err(_) => Value::UNDEFINED,
                })
            }),
            ("convertIpv6StringToBuffer", |rt, args| {
                let text = string_arg(rt, args, 0)?;
                match text.parse::<std::net::Ipv6Addr>() {
                    Ok(ip) => Ok(crate::support::new_buffer(rt, &ip.octets())?.into()),
                    Err(_) => Ok(Value::UNDEFINED),
                }
            }),
            ("strerror", |rt, args| {
                let text = channel::describe(int_arg(args, 0));
                Ok(rt.string_value(text))
            }),
        ],
    );
    for (name, value) in [
        ("AF_INET", libc::AF_INET),
        ("AF_INET6", libc::AF_INET6),
        ("AF_UNSPEC", libc::AF_UNSPEC),
        ("AI_ADDRCONFIG", libc::AI_ADDRCONFIG),
        ("AI_ALL", libc::AI_ALL),
        ("AI_V4MAPPED", libc::AI_V4MAPPED),
        ("DNS_ORDER_VERBATIM", 0),
        ("DNS_ORDER_IPV4_FIRST", IPV4_FIRST),
        ("DNS_ORDER_IPV6_FIRST", IPV6_FIRST),
    ] {
        set_number(rt, target, name, value as f64);
    }
    wrap::define_class(
        rt,
        target,
        "GetAddrInfoReqWrap",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "GETADDRINFOREQWRAP", NoState),
        &[],
    );
    wrap::define_class(
        rt,
        target,
        "GetNameInfoReqWrap",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "GETNAMEINFOREQWRAP", NoState),
        &[],
    );
    let (class, request) = channel::classes(rt);
    set(rt, target, "ChannelWrap", class.into());
    set(rt, target, "QueryReqWrap", request.into());
    Ok(())
}

/// libuv's number for an error of `getaddrinfo` or `getnameinfo`.
fn uv_error(error: i32) -> i32 {
    match error {
        0 => 0,
        libc::EAI_AGAIN => -3001,
        libc::EAI_BADFLAGS => -3002,
        libc::EAI_FAIL => -3004,
        libc::EAI_FAMILY => -3005,
        libc::EAI_MEMORY => -3006,
        libc::EAI_NODATA => -3007,
        libc::EAI_NONAME => -3008,
        libc::EAI_OVERFLOW => -3009,
        libc::EAI_SERVICE => -3010,
        libc::EAI_SOCKTYPE => -3011,
        libc::EAI_SYSTEM => uv::last_error(),
        // EAI_ADDRFAMILY of glibc
        -9 => -3000,
        _ => -3004,
    }
}

/// (request, host name, family, hints, order)
fn get_address_info(rt: &mut Runtime, args: &Args) -> Result {
    let request = object_arg(rt, args, 0)?;
    let mut host = string_arg(rt, args, 1)?;
    if !host.is_ascii()
        && let Some(ascii) = opon_std::url::domain_to_ascii(&host)
    {
        host = ascii;
    }
    let family = match int_arg(args, 2) {
        4 => libc::AF_INET,
        6 => libc::AF_INET6,
        _ => libc::AF_UNSPEC,
    };
    let (flags, order) = (int_arg(args, 3), int_arg(args, 4));
    // Longer ones are no names, and some libraries do not check.
    if host.len() > 255 {
        return Ok((-libc::ENAMETOOLONG).into());
    }
    let Ok(host) = CString::new(host) else {
        return Ok(uv::EINVAL.into());
    };
    queue_work(
        rt,
        request.into(),
        move || resolve(&host, family, flags),
        move |rt, request, found| {
            let request = request.as_object().expect("a request");
            let mut addresses = match found {
                Ok(addresses) => addresses,
                Err(error) => {
                    wrap::finish(rt, request, &[error.into(), Value::NULL]);
                    return Ok(());
                }
            };
            // The sort is stable: within a family the system's order stays.
            match order {
                IPV4_FIRST => addresses.sort_by_key(|a| !a.is_ipv4()),
                IPV6_FIRST => addresses.sort_by_key(|a| a.is_ipv4()),
                _ => {}
            }
            let array = rt.new_array_from(&[]);
            for address in &addresses {
                let text = rt.string_value(&sockaddr::ip_text(address));
                crate::support::push(rt, array, text);
            }
            // Something was found, but no address.
            let error = if addresses.is_empty() {
                Value::int(-3007)
            } else {
                Value::NULL
            };
            wrap::finish(rt, request, &[error, array.into()]);
            Ok(())
        },
    );
    Ok(Value::int(0))
}

fn resolve(host: &CStr, family: i32, flags: i32) -> std::result::Result<Vec<SocketAddr>, i32> {
    // SAFETY: all zeros is a valid value.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = family;
    hints.ai_socktype = libc::SOCK_STREAM;
    hints.ai_flags = flags;
    let mut list = std::ptr::null_mut();
    // SAFETY: a string that ends with a zero, valid hints, and room for the list.
    let error =
        uv_error(unsafe { libc::getaddrinfo(host.as_ptr(), std::ptr::null(), &hints, &mut list) });
    if error != 0 {
        return Err(error);
    }
    let mut found = Vec::new();
    let mut next = list;
    while !next.is_null() {
        // SAFETY: the system's list, until it is freed below.
        unsafe {
            found.extend(sockaddr::from_ptr((*next).ai_addr));
            next = (*next).ai_next;
        }
    }
    // SAFETY: made by `getaddrinfo`, and freed once.
    unsafe { libc::freeaddrinfo(list) };
    Ok(found)
}

/// (request, address, port)
fn get_name_info(rt: &mut Runtime, args: &Args) -> Result {
    let request = object_arg(rt, args, 0)?;
    let host = string_arg(rt, args, 1)?;
    let port = int_arg(args, 2) as u16;
    let address = match sockaddr::parse_v4(&host, port).or_else(|_| sockaddr::parse_v6(&host, port))
    {
        Ok(address) => address,
        Err(error) => return Ok(error.into()),
    };
    queue_work(
        rt,
        request.into(),
        move || {
            let raw = Raw::new(&address);
            let mut host = [0 as libc::c_char; 1025];
            let mut service = [0 as libc::c_char; 32];
            // SAFETY: a valid address, and room for as much as it says.
            let error = unsafe {
                libc::getnameinfo(
                    raw.ptr(),
                    raw.length(),
                    host.as_mut_ptr(),
                    host.len() as u32,
                    service.as_mut_ptr(),
                    service.len() as u32,
                    libc::NI_NAMEREQD,
                )
            };
            match uv_error(error) {
                // SAFETY: both end with a zero after a success.
                0 => Ok(unsafe {
                    [&host[..], &service[..]]
                        .map(|s| CStr::from_ptr(s.as_ptr()).to_string_lossy().into_owned())
                }),
                error => Err(error),
            }
        },
        |rt, request, found| {
            let request = request.as_object().expect("a request");
            match found {
                Ok([host, service]) => {
                    let (host, service) = (rt.string_value(&host), rt.string_value(&service));
                    wrap::finish(rt, request, &[Value::NULL, host, service]);
                }
                Err(error) => wrap::finish(rt, request, &[error.into()]),
            }
            Ok(())
        },
    );
    Ok(Value::int(0))
}
