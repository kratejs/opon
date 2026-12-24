//! Socket addresses, between Rust, the system's structures and JavaScript.

use crate::support::{set, set_number, set_string};
use crate::uv;
use opon_vm::{Object, Runtime};
use std::ffi::CString;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

/// An address as system calls take it.
pub struct Raw {
    storage: libc::sockaddr_storage,
    length: libc::socklen_t,
}
impl Raw {
    pub fn empty() -> Raw {
        // SAFETY: all zeros is a valid value of this plain structure.
        Raw {
            storage: unsafe { std::mem::zeroed() },
            length: size_of::<libc::sockaddr_storage>() as u32,
        }
    }
    pub fn new(address: &SocketAddr) -> Raw {
        let mut raw = Raw::empty();
        let at = &raw mut raw.storage;
        match address {
            SocketAddr::V4(v4) => {
                let value = libc::sockaddr_in {
                    sin_family: libc::AF_INET as libc::sa_family_t,
                    sin_port: v4.port().to_be(),
                    sin_addr: libc::in_addr {
                        s_addr: u32::from_ne_bytes(v4.ip().octets()),
                    },
                    sin_zero: [0; 8],
                };
                // SAFETY: the storage is large enough and aligned for every kind of address.
                unsafe { at.cast::<libc::sockaddr_in>().write(value) };
                raw.length = size_of::<libc::sockaddr_in>() as u32;
            }
            SocketAddr::V6(v6) => {
                let value = libc::sockaddr_in6 {
                    sin6_family: libc::AF_INET6 as libc::sa_family_t,
                    sin6_port: v6.port().to_be(),
                    sin6_flowinfo: v6.flowinfo().to_be(),
                    sin6_addr: libc::in6_addr {
                        s6_addr: v6.ip().octets(),
                    },
                    sin6_scope_id: v6.scope_id(),
                };
                // SAFETY: as above.
                unsafe { at.cast::<libc::sockaddr_in6>().write(value) };
                raw.length = size_of::<libc::sockaddr_in6>() as u32;
            }
        }
        raw
    }
    pub fn ptr(&self) -> *const libc::sockaddr {
        (&raw const self.storage).cast()
    }
    pub fn mut_ptr(&mut self) -> *mut libc::sockaddr {
        (&raw mut self.storage).cast()
    }
    pub fn length(&self) -> libc::socklen_t {
        self.length
    }
    pub fn length_mut(&mut self) -> &mut libc::socklen_t {
        &mut self.length
    }
    pub fn storage(&self) -> libc::sockaddr_storage {
        self.storage
    }
    pub fn family(&self) -> i32 {
        self.storage.ss_family as i32
    }
    /// `None` for families that are not of the internet.
    pub fn address(&self) -> Option<SocketAddr> {
        // SAFETY: the pointer is one to an address of the family it says.
        unsafe { from_ptr(self.ptr()) }
    }
}

/// Reads an address.
///
/// # Safety
/// `ptr` is null, or points to an address as long as its family needs.
pub unsafe fn from_ptr(ptr: *const libc::sockaddr) -> Option<SocketAddr> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: promised by the caller.
    unsafe {
        match (*ptr).sa_family as i32 {
            libc::AF_INET => {
                let a = ptr.cast::<libc::sockaddr_in>().read_unaligned();
                let ip = Ipv4Addr::from(a.sin_addr.s_addr.to_ne_bytes());
                Some(SocketAddrV4::new(ip, u16::from_be(a.sin_port)).into())
            }
            libc::AF_INET6 => {
                let a = ptr.cast::<libc::sockaddr_in6>().read_unaligned();
                let ip = Ipv6Addr::from(a.sin6_addr.s6_addr);
                let flow = u32::from_be(a.sin6_flowinfo);
                Some(SocketAddrV6::new(ip, u16::from_be(a.sin6_port), flow, a.sin6_scope_id).into())
            }
            _ => None,
        }
    }
}

/// `uv_ip4_addr`
pub fn parse_v4(text: &str, port: u16) -> Result<SocketAddr, i32> {
    let ip: Ipv4Addr = text.parse().map_err(|_| uv::EINVAL)?;
    Ok(SocketAddrV4::new(ip, port).into())
}
/// `uv_ip6_addr`: with a zone (`fe80::1%eth0`), as a name or a number.
pub fn parse_v6(text: &str, port: u16) -> Result<SocketAddr, i32> {
    let (address, zone) = text
        .split_once('%')
        .map_or((text, None), |(a, z)| (a, Some(z)));
    let ip: Ipv6Addr = address.parse().map_err(|_| uv::EINVAL)?;
    let scope = zone.map_or(0, scope_of);
    Ok(SocketAddrV6::new(ip, port, 0, scope).into())
}
pub fn parse(text: &str, port: u16, v6: bool) -> Result<SocketAddr, i32> {
    if v6 {
        parse_v6(text, port)
    } else {
        parse_v4(text, port)
    }
}
fn scope_of(zone: &str) -> u32 {
    let Ok(name) = CString::new(zone) else {
        return 0;
    };
    // SAFETY: a string that ends with a zero.
    match unsafe { libc::if_nametoindex(name.as_ptr()) } {
        0 => zone.parse().unwrap_or(0),
        index => index,
    }
}

/// The address without its port, with the zone if it is local to a link.
pub fn ip_text(address: &SocketAddr) -> String {
    match address {
        SocketAddr::V4(v4) => v4.ip().to_string(),
        SocketAddr::V6(v6) if v6.ip().segments()[0] & 0xffc0 == 0xfe80 && v6.scope_id() != 0 => {
            let mut name = [0 as libc::c_char; libc::IF_NAMESIZE];
            // SAFETY: room for the longest name.
            let found =
                unsafe { !libc::if_indextoname(v6.scope_id(), name.as_mut_ptr()).is_null() };
            let zone = if found {
                // SAFETY: the call wrote a string.
                unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            } else {
                v6.scope_id().to_string()
            };
            format!("{}%{zone}", v6.ip())
        }
        SocketAddr::V6(v6) => v6.ip().to_string(),
    }
}

/// `AddressToJS`: fills in `address`, `family` and `port`.
pub fn fill(rt: &mut Runtime, object: Object, address: &SocketAddr) {
    set_string(rt, object, "address", &ip_text(address));
    set_string(
        rt,
        object,
        "family",
        if address.is_ipv4() { "IPv4" } else { "IPv6" },
    );
    set_number(rt, object, "port", address.port() as f64);
}
/// The same for an address that may be of another family.
pub fn fill_raw(rt: &mut Runtime, object: Object, raw: &Raw) {
    match raw.address() {
        Some(address) => fill(rt, object, &address),
        None => {
            let empty = rt.string_value("");
            set(rt, object, "address", empty);
        }
    }
}

/// `getsockname` or `getpeername`.
pub fn name_of(fd: i32, peer: bool) -> Result<Raw, i32> {
    let mut raw = Raw::empty();
    let (address, length) = ((&raw mut raw.storage).cast(), &raw mut raw.length);
    // SAFETY: room for an address of any kind, and its true size.
    let result = unsafe {
        if peer {
            libc::getpeername(fd, address, length)
        } else {
            libc::getsockname(fd, address, length)
        }
    };
    if result == 0 {
        Ok(raw)
    } else {
        Err(uv::last_error())
    }
}

/// A socket that neither blocks nor outlives `exec`.
pub fn new_socket(family: i32, kind: i32) -> Result<i32, i32> {
    // SAFETY: plain numbers.
    let fd = unsafe { libc::socket(family, kind | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) };
    if fd >= 0 {
        Ok(fd)
    } else {
        Err(uv::last_error())
    }
}
/// Sets a socket option that is a number. Returns 0 or the error.
pub fn set_option(fd: i32, level: i32, name: i32, value: i32) -> i32 {
    // SAFETY: a valid number of the size given.
    let result = unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            (&raw const value).cast(),
            size_of::<i32>() as libc::socklen_t,
        )
    };
    if result == 0 { 0 } else { uv::last_error() }
}
pub fn option(fd: i32, level: i32, name: i32) -> Result<i32, i32> {
    let mut value = 0i32;
    let mut length = size_of::<i32>() as libc::socklen_t;
    // SAFETY: room for a number, and its true size.
    let result = unsafe { libc::getsockopt(fd, level, name, (&raw mut value).cast(), &mut length) };
    if result == 0 {
        Ok(value)
    } else {
        Err(uv::last_error())
    }
}
