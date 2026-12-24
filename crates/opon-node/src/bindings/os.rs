//! `os`: the machine.

use crate::support::{Binding, int_arg, methods, set, slice_of, utf8_value};
use crate::uv;
use opon_vm::{Args, Object, Result, Runtime, Value};

pub static BINDING: Binding = Binding { name: "os", init };

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("getHostname", |rt, args| {
                let mut buffer = [0u8; 256];
                // SAFETY: room for the name, with a zero at the end.
                if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), 255) } != 0 {
                    return failed(rt, args, 0, "uv_os_gethostname", uv::last_error());
                }
                let length = buffer.iter().position(|b| *b == 0).unwrap_or(255);
                Ok(utf8_value(rt, &buffer[..length]))
            }),
            ("getLoadAvg", |_, args| {
                let mut load = [0f64; 3];
                // SAFETY: room for three numbers.
                unsafe { libc::getloadavg(load.as_mut_ptr(), 3) };
                fill(args, 0, &load);
                Ok(Value::UNDEFINED)
            }),
            ("getUptime", |rt, args| match uptime() {
                Some(seconds) => Ok(seconds.into()),
                None => failed(rt, args, 0, "uv_uptime", uv::last_error()),
            }),
            ("getTotalMem", |_, _| Ok(memory("MemTotal:").into())),
            ("getFreeMem", |_, _| Ok(memory("MemAvailable:").into())),
            ("getCPUs", get_cpus),
            ("getInterfaceAddresses", get_interfaces),
            ("getHomeDirectory", |rt, args| {
                let home = super::process_env::get("HOME").filter(|h| !h.is_empty());
                // SAFETY: a plain query.
                let home = home.or_else(|| user(unsafe { libc::getuid() }).map(|u| u.home));
                match home {
                    Some(home) => Ok(utf8_value(rt, &home)),
                    None => failed(rt, args, 0, "uv_os_homedir", -libc::ENOENT),
                }
            }),
            ("getUserInfo", get_user_info),
            ("setPriority", |rt, args| {
                let (pid, priority) = (int_arg(args, 0), int_arg(args, 1));
                // SAFETY: plain numbers.
                if unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as u32, priority) } != 0 {
                    let errno = uv::last_error();
                    failed(rt, args, 2, "uv_os_setpriority", errno)?;
                    return Ok(errno.into());
                }
                Ok(Value::int(0))
            }),
            ("getPriority", |rt, args| {
                // -1 is also an answer, so `errno` tells.
                // SAFETY: plain numbers.
                let priority = unsafe {
                    *libc::__errno_location() = 0;
                    libc::getpriority(libc::PRIO_PROCESS, int_arg(args, 0) as u32)
                };
                let errno = uv::last_error();
                if priority == -1 && errno != 0 {
                    return failed(rt, args, 1, "uv_os_getpriority", errno);
                }
                Ok(priority.into())
            }),
            ("getAvailableParallelism", |_, _| {
                Ok(std::thread::available_parallelism()
                    .map_or(1, |n| n.get())
                    .into())
            }),
            ("getOSInformation", |rt, _| {
                // SAFETY: room for the answer, whose fields end with zeros.
                let parts = unsafe {
                    let mut name: libc::utsname = std::mem::zeroed();
                    libc::uname(&mut name);
                    [name.sysname, name.version, name.release, name.machine]
                        .map(|part| std::ffi::CStr::from_ptr(part.as_ptr()).to_bytes().to_vec())
                };
                let list = rt.new_array();
                for part in parts {
                    let part = utf8_value(rt, &part);
                    crate::support::push(rt, list, part);
                }
                Ok(list.into())
            }),
        ],
    );
    set(
        rt,
        target,
        "isBigEndian",
        cfg!(target_endian = "big").into(),
    );
    Ok(())
}

/// Writes numbers into the array that is argument `i`.
fn fill(args: &Args, i: usize, values: &[f64]) {
    if let Some(bytes) = slice_of(args.get(i)) {
        for (to, value) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(values) {
            to.copy_from_slice(&value.to_ne_bytes());
        }
    }
}

/// Tells what went wrong through the object that is argument `i`.
fn failed(rt: &mut Runtime, args: &Args, i: usize, syscall: &str, errno: i32) -> Result {
    if let Some(ctx) = args.get(i).as_object() {
        uv::fill_context(rt, ctx, errno, syscall);
    }
    Ok(Value::UNDEFINED)
}

fn uptime() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    text.split_whitespace().next()?.parse().ok()
}
/// A line of `/proc/meminfo`, in bytes.
pub fn memory(name: &str) -> f64 {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let line = text.lines().find_map(|line| line.strip_prefix(name));
    let kilobytes: Option<f64> = line.and_then(|l| l.split_whitespace().next()?.parse().ok());
    kilobytes.unwrap_or(0.0) * 1024.0
}

pub struct Cpu {
    pub model: String,
    /// In MHz.
    pub speed: f64,
    /// Milliseconds: user, nice, sys, idle, irq.
    pub times: [f64; 5],
}
pub fn cpus() -> Vec<Cpu> {
    let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let field = |name: &str| -> Vec<&str> {
        let lines = info.lines().filter(|line| line.starts_with(name));
        lines
            .filter_map(|line| Some(line.split_once(':')?.1.trim()))
            .collect()
    };
    let (models, speeds) = (field("model name"), field("cpu MHz"));
    // SAFETY: a plain query.
    let tick = 1000.0 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let is_cpu = |l: &&str| l.starts_with("cpu") && !l.starts_with("cpu ");
    let cpu = |(i, line): (usize, &str)| {
        let times: Vec<f64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|n| n.parse().ok())
            .collect();
        let time = |i: usize| times.get(i).copied().unwrap_or(0.0) * tick;
        Cpu {
            model: models.get(i).unwrap_or(&"unknown").to_string(),
            speed: speeds
                .get(i)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
                .trunc(),
            times: [time(0), time(1), time(2), time(3), time(5)],
        }
    };
    stat.lines().filter(is_cpu).enumerate().map(cpu).collect()
}
/// Seven values for each processor: model, speed and times.
fn get_cpus(rt: &mut Runtime, _: &Args) -> Result {
    let list = rt.new_array();
    for cpu in cpus() {
        let model = rt.string_value(&cpu.model);
        crate::support::push(rt, list, model);
        for value in [cpu.speed].into_iter().chain(cpu.times) {
            crate::support::push(rt, list, Value::number(value));
        }
    }
    Ok(list.into())
}

pub struct Interface {
    pub name: Vec<u8>,
    pub address: String,
    pub netmask: String,
    pub family: &'static str,
    pub mac: String,
    pub is_internal: bool,
    /// Of an IPv6 address, or -1.
    pub scope: i32,
}
/// The addresses of interfaces that are up, or the error.
pub fn interfaces() -> std::result::Result<Vec<Interface>, i32> {
    let mut first = std::ptr::null_mut();
    let (mut entries, mut macs) = (Vec::new(), Vec::new());
    // SAFETY: the list is valid until it is freed below, and each family
    // proves the type of its address.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return Err(uv::last_error());
        }
        let mut next = first;
        while let Some(entry) = next.as_ref() {
            next = entry.ifa_next;
            let up = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
            if entry.ifa_flags & up != up || entry.ifa_addr.is_null() {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(entry.ifa_name).to_bytes().to_vec();
            let is_internal = entry.ifa_flags & libc::IFF_LOOPBACK as u32 != 0;
            let mut add = |ip: &dyn Fn(*const libc::sockaddr) -> String, family, scope| {
                let (address, netmask) = (ip(entry.ifa_addr), ip(entry.ifa_netmask));
                let (name, mac) = (name.clone(), String::new());
                entries.push(Interface {
                    name,
                    address,
                    netmask,
                    family,
                    mac,
                    is_internal,
                    scope,
                });
            };
            match (*entry.ifa_addr).sa_family as i32 {
                libc::AF_INET => {
                    let ip = |a: *const libc::sockaddr| {
                        let raw = (*(a as *const libc::sockaddr_in)).sin_addr.s_addr;
                        std::net::Ipv4Addr::from(u32::from_be(raw)).to_string()
                    };
                    add(&ip, "IPv4", -1);
                }
                libc::AF_INET6 => {
                    let ip = |a: *const libc::sockaddr| {
                        std::net::Ipv6Addr::from(
                            (*(a as *const libc::sockaddr_in6)).sin6_addr.s6_addr,
                        )
                        .to_string()
                    };
                    let scope =
                        (*(entry.ifa_addr as *const libc::sockaddr_in6)).sin6_scope_id as i32;
                    add(&ip, "IPv6", scope);
                }
                libc::AF_PACKET => {
                    let raw = (*(entry.ifa_addr as *const libc::sockaddr_ll)).sll_addr;
                    let mac: Vec<String> = raw[..6].iter().map(|b| format!("{b:02x}")).collect();
                    macs.push((name, mac.join(":")));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(first);
    }
    for entry in &mut entries {
        let mac = macs.iter().find(|m| m.0 == entry.name);
        entry.mac = mac.map_or_else(|| "00:00:00:00:00:00".into(), |m| m.1.clone());
    }
    Ok(entries)
}

/// Seven values for each address: name, address, netmask, family, MAC,
/// whether it is internal, and the scope of an IPv6 one or -1.
fn get_interfaces(rt: &mut Runtime, args: &Args) -> Result {
    let entries = match interfaces() {
        Ok(entries) => entries,
        Err(errno) => return failed(rt, args, 0, "uv_interface_addresses", errno),
    };
    let list = rt.new_array();
    for entry in entries {
        let name = utf8_value(rt, &entry.name);
        crate::support::push(rt, list, name);
        for text in [&*entry.address, &*entry.netmask, entry.family, &*entry.mac] {
            let text = rt.string_value(text);
            crate::support::push(rt, list, text);
        }
        crate::support::push(rt, list, entry.is_internal.into());
        crate::support::push(rt, list, entry.scope.into());
    }
    Ok(list.into())
}

pub struct User {
    pub name: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub home: Vec<u8>,
    pub shell: Vec<u8>,
}
pub fn user(id: u32) -> Option<User> {
    let mut buffer = vec![0; 16 << 10];
    // SAFETY: room for the answer, whose strings are in the buffer.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        libc::getpwuid_r(
            id,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        );
        if found.is_null() {
            return None;
        }
        let text = |p: *const libc::c_char| std::ffi::CStr::from_ptr(p).to_bytes().to_vec();
        Some(User {
            name: text(entry.pw_name),
            uid: entry.pw_uid,
            gid: entry.pw_gid,
            home: text(entry.pw_dir),
            shell: text(entry.pw_shell),
        })
    }
}

/// (options, ctx)
fn get_user_info(rt: &mut Runtime, args: &Args) -> Result {
    let as_buffer = match args.get(0).as_object() {
        Some(options) => {
            let encoding = rt.get_str(options, "encoding")?;
            encoding
                .as_string()
                .is_some_and(|e| e.to_rust_string() == "buffer")
        }
        None => false,
    };
    // SAFETY: a plain query.
    let Some(user) = user(unsafe { libc::getuid() }) else {
        return failed(rt, args, 1, "uv_os_get_passwd", -libc::ENOENT);
    };
    let info = rt.new_object_with_proto(None);
    set(rt, info, "uid", user.uid.into());
    set(rt, info, "gid", user.gid.into());
    for (name, bytes) in [
        ("username", user.name),
        ("homedir", user.home),
        ("shell", user.shell),
    ] {
        let value = if as_buffer {
            crate::support::new_buffer(rt, &bytes)?.into()
        } else {
            utf8_value(rt, &bytes)
        };
        set(rt, info, name, value);
    }
    Ok(info.into())
}
