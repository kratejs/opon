//! The resolver behind `dns.Resolver`: asks name servers over UDP, and over
//! TCP what does not fit there.
//!
//! Every question has a socket of its own, and with it a port that the system
//! picks at random, besides a random id: an answer has to be guessed to be
//! forged. The socket is connected, so that only the server is heard.

use super::packet::{self, Answer, Data, Record, Unread, kind};
use crate::env::env;
use crate::event_loop::{READABLE, WRITABLE};
use crate::sockaddr::{self, Raw};
use crate::support::{
    int_arg, object_arg, push, set, set_number, set_string, string_arg, throw_code,
};
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Errors of c-ares that can happen here: number, code, text.
const ERRORS: &[(i32, &str, &str)] = &[
    (0, "SUCCESS", "Successful completion"),
    (1, "ENODATA", "DNS server returned answer with no data"),
    (2, "EFORMERR", "DNS server claims query was misformatted"),
    (3, "ESERVFAIL", "DNS server returned general failure"),
    (4, "ENOTFOUND", "Domain name not found"),
    (
        5,
        "ENOTIMP",
        "DNS server does not implement requested operation",
    ),
    (6, "EREFUSED", "DNS server refused query"),
    (7, "EBADQUERY", "Misformatted DNS query"),
    (8, "EBADNAME", "Misformatted domain name"),
    (9, "EBADFAMILY", "Unsupported address family"),
    (10, "EBADRESP", "Misformatted DNS reply"),
    (11, "ECONNREFUSED", "Could not contact DNS servers"),
    (12, "ETIMEOUT", "Timeout while contacting DNS servers"),
    (13, "EOF", "End of file"),
    (14, "EFILE", "Error reading file"),
    (15, "ENOMEM", "Out of memory"),
    (16, "EDESTRUCTION", "Channel is being destroyed"),
    (17, "EBADSTR", "Misformatted string"),
    (18, "EBADFLAGS", "Illegal flags specified"),
    (19, "ENONAME", "Given hostname is not numeric"),
    (20, "EBADHINTS", "Illegal hints flags specified"),
    (
        21,
        "ENOTINITIALIZED",
        "c-ares library initialization not yet performed",
    ),
    (22, "ELOADIPHLPAPI", "Error loading iphlpapi.dll"),
    (
        23,
        "EADDRGETNETWORKPARAMS",
        "Could not find GetNetworkParams function",
    ),
    (24, "ECANCELLED", "DNS query cancelled"),
    (PENDING, "ESETSRVPENDING", "There are pending queries."),
];
/// `setServers` while something is being asked.
const PENDING: i32 = -1000;

pub fn describe(error: i32) -> &'static str {
    ERRORS
        .iter()
        .find(|e| e.0 == error)
        .map_or("unknown", |e| e.2)
}

struct Channel {
    /// Milliseconds for a first attempt.
    timeout: u64,
    max_timeout: u64,
    tries: u32,
    /// `None` until they are needed: reading the configuration takes time.
    servers: Option<Vec<SocketAddr>>,
    /// The program has set them.
    has_own_servers: bool,
    last_failed: bool,
    local_v4: Option<Ipv4Addr>,
    local_v6: Option<std::net::Ipv6Addr>,
    /// Requests under way.
    active: Vec<Object>,
}
impl WrapState for Channel {
    fn trace(&self, marker: &mut Marker) {
        self.active.iter().for_each(|&q| marker.value(q.into()));
    }
}
impl Channel {
    fn servers(&mut self) -> &[SocketAddr] {
        // Without a server at the start there may be one by now.
        let is_fallback = |s: &[SocketAddr]| s.len() == 1 && s[0].ip() == Ipv4Addr::LOCALHOST;
        if !self.has_own_servers
            && self.last_failed
            && self.servers.as_deref().is_some_and(is_fallback)
        {
            self.servers = None;
        }
        self.servers.get_or_insert_with(|| {
            let text = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
            configured_servers(&text)
        })
    }
}

/// The servers of a `resolv.conf`.
fn configured_servers(text: &str) -> Vec<SocketAddr> {
    let mut servers: Vec<SocketAddr> = Vec::new();
    for line in text.lines() {
        let line = line.split(['#', ';']).next().unwrap_or_default();
        let mut words = line.split_ascii_whitespace();
        if words.next() == Some("nameserver")
            && let Some(address) = words.next()
            && let Ok(address) =
                sockaddr::parse_v4(address, 53).or_else(|_| sockaddr::parse_v6(address, 53))
            && !servers.contains(&address)
        {
            servers.push(address);
        }
    }
    if servers.is_empty() {
        servers.push(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 53));
    }
    servers
}

enum Phase {
    /// Nothing is sent, or it is over.
    Idle,
    Udp,
    /// Writes the question, from `at` on.
    TcpWrite {
        at: usize,
    },
    /// Reads an answer with its length before it.
    TcpRead {
        got: Vec<u8>,
    },
}

struct Query {
    channel: Option<Object>,
    kind: u16,
    is_reverse: bool,
    message: Vec<u8>,
    servers: Vec<SocketAddr>,
    attempt: u32,
    phase: Phase,
    fd: i32,
    timer: Option<(u64, u32)>,
    /// Why the last attempt failed.
    error: i32,
}
impl WrapState for Query {
    fn trace(&self, marker: &mut Marker) {
        self.channel.iter().for_each(|&c| marker.value(c.into()));
    }
}

struct Classes {
    channel: Object,
    request: Object,
}
impl NativeData for Classes {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.channel.into(), self.request.into()]);
    }
}

pub fn classes(rt: &mut Runtime) -> (Object, Object) {
    if let Some(classes) = rt.extension::<Classes>() {
        return (classes.channel, classes.request);
    }
    let request = wrap::class(
        rt,
        "QueryReqWrap",
        Parent::Async,
        |rt, args| {
            let query = Query {
                channel: None,
                kind: 0,
                is_reverse: false,
                message: Vec::new(),
                servers: Vec::new(),
                attempt: 0,
                phase: Phase::Idle,
                fd: -1,
                timer: None,
                error: 12,
            };
            wrap::construct_request(rt, args, "QUERYWRAP", query)
        },
        &[],
    );
    let channel = wrap::class(rt, "ChannelWrap", Parent::Async, new_channel, METHODS);
    rt.set_extension(Classes { channel, request });
    (channel, request)
}

/// (timeout, tries, longest timeout); -1 and 0 stand for the defaults.
fn new_channel(rt: &mut Runtime, args: &Args) -> Result {
    let or = |n: i32, default: u64| if n > 0 { n as u64 } else { default };
    let channel = Channel {
        timeout: or(int_arg(args, 0), 2000),
        max_timeout: or(int_arg(args, 2), u64::MAX),
        tries: or(int_arg(args, 1), 4) as u32,
        servers: None,
        has_own_servers: false,
        last_failed: true,
        local_v4: None,
        local_v6: None,
        active: Vec::new(),
    };
    wrap::construct_request(rt, args, "DNSCHANNEL", channel)
}

const METHODS: &[(&str, NativeFn)] = &[
    ("queryAny", |rt, args| ask(rt, args, kind::ANY)),
    ("queryA", |rt, args| ask(rt, args, kind::A)),
    ("queryAaaa", |rt, args| ask(rt, args, kind::AAAA)),
    ("queryCaa", |rt, args| ask(rt, args, kind::CAA)),
    ("queryCname", |rt, args| ask(rt, args, kind::CNAME)),
    ("queryMx", |rt, args| ask(rt, args, kind::MX)),
    ("queryNs", |rt, args| ask(rt, args, kind::NS)),
    ("queryTlsa", |rt, args| ask(rt, args, kind::TLSA)),
    ("queryTxt", |rt, args| ask(rt, args, kind::TXT)),
    ("querySrv", |rt, args| ask(rt, args, kind::SRV)),
    ("queryPtr", |rt, args| ask(rt, args, kind::PTR)),
    ("queryNaptr", |rt, args| ask(rt, args, kind::NAPTR)),
    ("querySoa", |rt, args| ask(rt, args, kind::SOA)),
    ("getHostByAddr", |rt, args| {
        let text = string_arg(rt, args, 1)?;
        let Ok(ip) = text.parse::<IpAddr>() else {
            return Ok(uv::EINVAL.into());
        };
        let request = object_arg(rt, args, 0)?;
        let channel = this(rt, args)?;
        wrap::state::<Query>(rt, request.into())?.is_reverse = true;
        // The machine's own list comes before any server.
        let hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
        let names = names_in_hosts(&hosts, ip);
        if !names.is_empty() {
            wrap::state::<Query>(rt, request.into())?.channel = Some(channel);
            state(channel).active.push(request);
            let records = names
                .into_iter()
                .map(|name| Record {
                    ttl: 0,
                    data: Data::Ptr(name),
                })
                .collect();
            finish(rt, request, Ok(records));
            return Ok(Value::int(0));
        }
        start(rt, channel, request, &packet::reverse_name(ip), kind::PTR)
    }),
    ("getServers", |rt, args| {
        let channel = this(rt, args)?;
        let servers = state(channel).servers().to_vec();
        let array = rt.new_array_from(&[]);
        for server in servers {
            let ip = rt.string_value(&sockaddr::ip_text(&server));
            let pair = rt.new_array_from(&[ip, (server.port() as i32).into()]);
            push(rt, array, pair.into());
        }
        Ok(array.into())
    }),
    ("setServers", |rt, args| {
        // [[4 or 6, address, port], ...]
        let channel = this(rt, args)?;
        if !state(channel).active.is_empty() {
            return Ok(PENDING.into());
        }
        let list = rt.list_from_array_like(args.get(0))?;
        let mut servers = Vec::with_capacity(list.len());
        for &server in list.iter() {
            let parts = rt.list_from_array_like(server)?;
            let part = |i: usize| parts.get(i).copied().unwrap_or(Value::UNDEFINED);
            let address = rt.to_string(part(1))?.to_rust_string();
            let port = part(2).as_number() as u16;
            match sockaddr::parse(&address, port, part(0).as_number() == 6.0) {
                Ok(address) => servers.push(address),
                // EBADSTR
                Err(_) => return Ok(Value::int(17)),
            }
        }
        let channel = state(channel);
        channel.servers = Some(servers);
        channel.has_own_servers = true;
        Ok(Value::int(0))
    }),
    ("setLocalAddress", |rt, args| {
        let channel = this(rt, args)?;
        let first = string_arg(rt, args, 0)?;
        let invalid = |rt: &mut Runtime, message: &str| {
            throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_VALUE", message)
        };
        let Ok(first) = first.parse::<IpAddr>() else {
            return invalid(rt, "Invalid IP address.");
        };
        let mut second = None;
        if !args.get(1).is_undefined() {
            let text = string_arg(rt, args, 1)?;
            let Ok(ip) = text.parse::<IpAddr>() else {
                return invalid(rt, "Invalid IP address.");
            };
            if ip.is_ipv4() == first.is_ipv4() {
                let version = if ip.is_ipv4() { 4 } else { 6 };
                return invalid(rt, &format!("Cannot specify two IPv{version} addresses."));
            }
            second = Some(ip);
        }
        let channel = state(channel);
        (channel.local_v4, channel.local_v6) = (None, None);
        for ip in std::iter::once(first).chain(second) {
            match ip {
                IpAddr::V4(v4) => channel.local_v4 = Some(v4),
                IpAddr::V6(v6) => channel.local_v6 = Some(v6),
            }
        }
        Ok(Value::UNDEFINED)
    }),
    ("cancel", |rt, args| {
        let channel = this(rt, args)?;
        for request in state(channel).active.clone() {
            finish(rt, request, Err(24));
        }
        Ok(Value::UNDEFINED)
    }),
];

fn this(rt: &mut Runtime, args: &Args) -> Result<Object> {
    wrap::state::<Channel>(rt, args.this)?;
    Ok(args.this.as_object().expect("it has a state"))
}
fn state<'a>(channel: Object) -> &'a mut Channel {
    wrap::state_of::<Channel>(channel).expect("a channel")
}
fn query_of<'a>(request: Object) -> &'a mut Query {
    wrap::state_of::<Query>(request).expect("a query")
}

fn names_in_hosts(text: &str, ip: IpAddr) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default();
        let mut words = line.split_ascii_whitespace();
        if words.next().and_then(|a| a.parse::<IpAddr>().ok()) == Some(ip) {
            for name in words {
                if !names.iter().any(|n| n == name) {
                    names.push(name.into());
                }
            }
        }
    }
    names
}

// ---------------------------------------------------------------------------
// Asking

/// (request, name)
fn ask(rt: &mut Runtime, args: &Args, kind: u16) -> Result {
    let channel = this(rt, args)?;
    let request = object_arg(rt, args, 0)?;
    let name = string_arg(rt, args, 1)?;
    start(rt, channel, request, &name, kind)
}

fn random_id() -> u16 {
    let mut bytes = [0u8; 2];
    // SAFETY: room for two bytes.
    if unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), 2, 0) } != 2 {
        // Only before the system has any randomness. Keys of hash maps are
        // the next best.
        use std::hash::{BuildHasher, Hasher};
        return std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish() as u16;
    }
    u16::from_ne_bytes(bytes)
}

fn start(rt: &mut Runtime, channel: Object, request: Object, name: &str, kind: u16) -> Result {
    let query = wrap::state::<Query>(rt, request.into())?;
    query.channel = Some(channel);
    query.kind = kind;
    query.servers = state(channel).servers().to_vec();
    state(channel).active.push(request);
    let encoded = packet::encode_name(name);
    // RFC 7686: names of the Tor network must not leave the machine.
    let is_onion = name
        .trim_end_matches('.')
        .rsplit('.')
        .next()
        .is_some_and(|l| l.eq_ignore_ascii_case("onion"));
    match encoded {
        _ if is_onion => finish(rt, request, Err(4)),
        _ if query.servers.is_empty() => finish(rt, request, Err(11)),
        Err(_) => finish(rt, request, Err(8)),
        Ok(name) => {
            query.message = packet::query(random_id(), &name, kind);
            attempt(rt, request);
        }
    }
    Ok(Value::int(0))
}

/// Sends the question to the next server in turn, until one takes it or there
/// have been enough attempts.
fn attempt(rt: &mut Runtime, request: Object) {
    loop {
        stop(rt, request);
        let query = query_of(request);
        let channel = state(query.channel.expect("it has begun"));
        let servers = query.servers.len() as u32;
        if query.attempt >= channel.tries.saturating_mul(servers) {
            let error = query.error;
            return finish(rt, request, Err(error));
        }
        let server = query.servers[(query.attempt % servers) as usize];
        // Twice as long each time round.
        let round = (query.attempt / servers).min(20);
        let wait = (channel.timeout << round).min(channel.max_timeout);
        query.attempt += 1;
        match connect(channel, &server, libc::SOCK_DGRAM) {
            Ok(fd) => query.fd = fd,
            Err(_) => {
                query.error = 11;
                continue;
            }
        }
        // SAFETY: a valid slice.
        let sent = unsafe {
            libc::send(
                query.fd,
                query.message.as_ptr().cast(),
                query.message.len(),
                0,
            )
        };
        if sent != query.message.len() as isize {
            query.error = 11;
            continue;
        }
        query.phase = Phase::Udp;
        let mut env = env(rt);
        if env
            .event_loop
            .watch(query.fd, READABLE, ready, request.into(), true)
            .is_err()
        {
            query.error = 11;
            continue;
        }
        query.timer = Some(
            env.event_loop
                .add_timer(wait, request.into(), |rt, request| {
                    let request = request.as_object().expect("a request");
                    let query = query_of(request);
                    query.timer = None;
                    query.error = 12;
                    attempt(rt, request);
                }),
        );
        return;
    }
}

fn connect(channel: &Channel, server: &SocketAddr, kind: i32) -> std::result::Result<i32, i32> {
    let family = if server.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    let fd = sockaddr::new_socket(family, kind)?;
    let local = match server {
        SocketAddr::V4(_) => channel.local_v4.map(IpAddr::V4),
        SocketAddr::V6(_) => channel.local_v6.map(IpAddr::V6),
    };
    let to = Raw::new(server);
    // SAFETY: valid addresses and their lengths.
    let result = unsafe {
        let bound = local.is_none_or(|ip| {
            let local = Raw::new(&SocketAddr::new(ip, 0));
            libc::bind(fd, local.ptr(), local.length()) == 0
        });
        if bound {
            libc::connect(fd, to.ptr(), to.length())
        } else {
            -1
        }
    };
    if result != 0 {
        let error = uv::last_error();
        if error != -libc::EINPROGRESS {
            // SAFETY: the descriptor is ours.
            unsafe { libc::close(fd) };
            return Err(error);
        }
    }
    Ok(fd)
}

/// Ends an attempt.
fn stop(rt: &mut Runtime, request: Object) {
    let query = query_of(request);
    let mut env = env(rt);
    if let Some(timer) = query.timer.take() {
        env.event_loop.cancel_timer(timer);
    }
    if query.fd >= 0 {
        env.event_loop.unwatch(query.fd);
        // SAFETY: the descriptor is the query's.
        unsafe { libc::close(query.fd) };
        query.fd = -1;
    }
    query.phase = Phase::Idle;
}

fn fail(rt: &mut Runtime, request: Object, error: i32) {
    query_of(request).error = error;
    attempt(rt, request);
}

fn ready(rt: &mut Runtime, request: Value, _: u32) {
    let request = request.as_object().expect("a request");
    let query = query_of(request);
    match &mut query.phase {
        Phase::Idle => {}
        Phase::Udp => {
            let mut buffer = vec![0u8; 64 << 10];
            loop {
                // SAFETY: room for that many bytes.
                let n =
                    unsafe { libc::recv(query.fd, buffer.as_mut_ptr().cast(), buffer.len(), 0) };
                if n < 0 {
                    match uv::last_error() {
                        error if error == -libc::EINTR => continue,
                        error if error == -libc::EAGAIN => return,
                        // Nobody listens there.
                        _ => return fail(rt, request, 11),
                    }
                }
                match packet::read_answer(&buffer[..n as usize], &query.message) {
                    Ok(answer) if answer.is_truncated => return switch_to_tcp(rt, request),
                    Ok(answer) => return answered(rt, request, answer),
                    // Forged or broken. The true one may still come.
                    Err(Unread::Foreign | Unread::Malformed) => {}
                }
            }
        }
        Phase::TcpWrite { at } => {
            let mut framed = (query.message.len() as u16).to_be_bytes().to_vec();
            framed.extend_from_slice(&query.message);
            let rest = &framed[*at..];
            // SAFETY: a valid slice.
            let n = unsafe {
                libc::send(
                    query.fd,
                    rest.as_ptr().cast(),
                    rest.len(),
                    libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                match uv::last_error() {
                    error if error == -libc::EINTR || error == -libc::EAGAIN => return,
                    _ => return fail(rt, request, 11),
                }
            }
            *at += n as usize;
            if *at == framed.len() {
                query.phase = Phase::TcpRead { got: Vec::new() };
                if env(rt)
                    .event_loop
                    .watch(query.fd, READABLE, ready, request.into(), true)
                    .is_err()
                {
                    fail(rt, request, 11);
                }
            }
        }
        Phase::TcpRead { got } => {
            let mut buffer = [0u8; 4096];
            // SAFETY: room for that many bytes.
            let n = unsafe { libc::recv(query.fd, buffer.as_mut_ptr().cast(), buffer.len(), 0) };
            if n < 0 {
                match uv::last_error() {
                    error if error == -libc::EINTR || error == -libc::EAGAIN => return,
                    _ => return fail(rt, request, 11),
                }
            }
            got.extend_from_slice(&buffer[..n as usize]);
            if let Some(length) = got
                .first_chunk::<2>()
                .map(|l| u16::from_be_bytes(*l) as usize)
                && let Some(message) = got.get(2..2 + length)
            {
                match packet::read_answer(message, &query.message) {
                    Ok(answer) => answered(rt, request, answer),
                    Err(_) => fail(rt, request, 10),
                }
            } else if n == 0 {
                // It has hung up before the end.
                fail(rt, request, 11);
            }
        }
    }
}

/// Asks the same server again, over TCP. The time limit stays.
fn switch_to_tcp(rt: &mut Runtime, request: Object) {
    let query = query_of(request);
    let channel = state(query.channel.expect("it has begun"));
    let server = query.servers[((query.attempt - 1) as usize) % query.servers.len()];
    env(rt).event_loop.unwatch(query.fd);
    // SAFETY: the descriptor is the query's.
    unsafe { libc::close(query.fd) };
    query.fd = -1;
    match connect(channel, &server, libc::SOCK_STREAM) {
        Ok(fd) => {
            query.fd = fd;
            query.phase = Phase::TcpWrite { at: 0 };
            if env(rt)
                .event_loop
                .watch(fd, WRITABLE, ready, request.into(), true)
                .is_err()
            {
                fail(rt, request, 11);
            }
        }
        Err(_) => fail(rt, request, 11),
    }
}

fn answered(rt: &mut Runtime, request: Object, answer: Answer) {
    let error = match answer.code {
        0 if answer.records.is_empty() => 1,
        0 => return finish(rt, request, Ok(answer.records)),
        1 => 2,
        2 => 3,
        3 => 4,
        4 => 5,
        5 => 6,
        _ => 1,
    };
    finish(rt, request, Err(error));
}

// ---------------------------------------------------------------------------
// Answering

/// Ends a query. The program hears of it when the event loop goes on, even if
/// it was over at once.
fn finish(rt: &mut Runtime, request: Object, result: std::result::Result<Vec<Record>, i32>) {
    stop(rt, request);
    let done = rt.begin_operation(request.into(), true);
    // Cancelling must not end it a second time.
    if let Some(channel) = query_of(request).channel.take() {
        let channel = state(channel);
        channel.active.retain(|r| *r != request);
        // An answer that says no is an answer all the same.
        channel.last_failed = matches!(result, Err(11 | 12));
    }
    done.complete(move |rt, request| {
        let request = request.as_object().expect("a request");
        let query = query_of(request);
        let (asked, is_reverse) = (query.kind, query.is_reverse);
        let result = result.and_then(|records| {
            let (list, ttls) = to_values(rt, records, asked, is_reverse).map_err(|_| {
                rt.take_exception();
                15
            })?;
            if list.elements().is_empty() {
                Err(1)
            } else {
                Ok((list, ttls))
            }
        });
        match result {
            Ok((list, ttls)) => {
                // There is one SOA record, and it comes by itself.
                let is_single = asked == kind::SOA && !is_reverse;
                let value = if is_single {
                    list.elements()[0]
                } else {
                    list.into()
                };
                wrap::finish(rt, request, &[Value::int(0), value, ttls]);
            }
            Err(error) => {
                let code = ERRORS
                    .iter()
                    .find(|e| e.0 == error)
                    .map_or("UNKNOWN_ARES_ERROR", |e| e.1);
                let code = rt.string_value(code);
                wrap::finish(rt, request, &[code]);
            }
        }
        Ok(())
    });
}

/// What the program gets: a list, and lifetimes for addresses.
fn to_values(
    rt: &mut Runtime,
    records: Vec<Record>,
    asked: u16,
    is_reverse: bool,
) -> Result<(Object, Value)> {
    let array = rt.new_array_from(&[]);
    let ttls = rt.new_array_from(&[]);
    // An address does not live longer than the alias that leads to it.
    let alias_ttl = records
        .iter()
        .filter(|r| matches!(r.data, Data::Cname(_)))
        .map(|r| r.ttl)
        .min()
        .unwrap_or(u32::MAX);
    let any = asked == kind::ANY;
    for record in records {
        let ttl = record.ttl;
        let (name, found) = match &record.data {
            Data::A(_) => ("A", kind::A),
            Data::Aaaa(_) => ("AAAA", kind::AAAA),
            Data::Ns(_) => ("NS", kind::NS),
            Data::Cname(_) => ("CNAME", kind::CNAME),
            Data::Ptr(_) => ("PTR", kind::PTR),
            Data::Mx { .. } => ("MX", kind::MX),
            Data::Txt(_) => ("TXT", kind::TXT),
            Data::Srv { .. } => ("SRV", kind::SRV),
            Data::Soa { .. } => ("SOA", kind::SOA),
            Data::Naptr { .. } => ("NAPTR", kind::NAPTR),
            Data::Caa { .. } => ("CAA", kind::CAA),
            Data::Tlsa { .. } => ("TLSA", kind::TLSA),
        };
        if !any && !is_reverse && found != asked {
            continue;
        }
        let object = rt.new_object();
        let text = |rt: &mut Runtime, bytes: &[u8]| crate::support::utf8_value(rt, bytes);
        // `plain` is the whole result unless all kinds were asked for.
        let mut plain = None;
        match record.data {
            Data::A(_) | Data::Aaaa(_) => {
                let ip = match record.data {
                    Data::A(ip) => ip.to_string(),
                    Data::Aaaa(ip) => ip.to_string(),
                    _ => unreachable!(),
                };
                let ip = rt.string_value(&ip);
                if any {
                    set(rt, object, "address", ip);
                    set_number(rt, object, "ttl", ttl as f64);
                } else {
                    push(rt, ttls, Value::number(ttl.min(alias_ttl) as f64));
                    plain = Some(ip);
                }
            }
            Data::Ns(value) | Data::Cname(value) | Data::Ptr(value) => {
                let value = rt.string_value(&value);
                if any {
                    set(rt, object, "value", value)
                } else {
                    plain = Some(value)
                }
            }
            Data::Mx { priority, exchange } => {
                set_string(rt, object, "exchange", &exchange);
                set_number(rt, object, "priority", priority as f64);
            }
            Data::Txt(parts) => {
                let list = rt.new_array_from(&[]);
                for part in parts {
                    let part = text(rt, &part);
                    push(rt, list, part);
                }
                if any {
                    set(rt, object, "entries", list.into())
                } else {
                    plain = Some(list.into())
                }
            }
            Data::Srv {
                priority,
                weight,
                port,
                name,
            } => {
                set_string(rt, object, "name", &name);
                for (key, value) in [("port", port), ("priority", priority), ("weight", weight)] {
                    set_number(rt, object, key, value as f64);
                }
            }
            Data::Soa {
                nsname,
                hostmaster,
                numbers,
            } => {
                set_string(rt, object, "nsname", &nsname);
                set_string(rt, object, "hostmaster", &hostmaster);
                for (key, value) in ["serial", "refresh", "retry", "expire", "minttl"]
                    .iter()
                    .zip(numbers)
                {
                    set_number(rt, object, key, value as f64);
                }
            }
            Data::Naptr {
                order,
                preference,
                flags,
                service,
                regexp,
                replacement,
            } => {
                for (key, value) in [("flags", flags), ("service", service), ("regexp", regexp)] {
                    let value = text(rt, &value);
                    set(rt, object, key, value);
                }
                set_string(rt, object, "replacement", &replacement);
                set_number(rt, object, "order", order as f64);
                set_number(rt, object, "preference", preference as f64);
            }
            Data::Caa {
                critical,
                property,
                value,
            } => {
                set_number(rt, object, "critical", critical as f64);
                let value = text(rt, &value);
                set(rt, object, &String::from_utf8_lossy(&property), value);
            }
            Data::Tlsa {
                usage,
                selector,
                matching,
                data,
            } => {
                for (key, value) in [
                    ("certUsage", usage),
                    ("selector", selector),
                    ("match", matching),
                ] {
                    set_number(rt, object, key, value as f64);
                }
                let data = crate::stream::new_array_buffer(rt, &data)?;
                set(rt, object, "data", data.into());
            }
        }
        if any {
            set_string(rt, object, "type", name);
        } else if asked == kind::SOA {
            // Any others would say the same.
            let list = rt.new_array_from(&[object.into()]);
            return Ok((list, Value::UNDEFINED));
        }
        push(rt, array, plain.unwrap_or(object.into()));
    }
    let has_ttls = matches!(asked, kind::A | kind::AAAA);
    Ok((
        array,
        if has_ttls {
            ttls.into()
        } else {
            Value::UNDEFINED
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration() {
        let text = "# x\nnameserver 1.2.3.4 # y\nsearch a.b\nnameserver ::1\nnameserver bad\n;nameserver 9.9.9.9\n";
        let servers = configured_servers(text);
        assert_eq!(
            servers,
            ["1.2.3.4:53".parse().unwrap(), "[::1]:53".parse().unwrap()]
        );
        assert_eq!(configured_servers(""), ["127.0.0.1:53".parse().unwrap()]);
        let hosts = "127.0.0.1 localhost me # not this\n::1 localhost ip6\n127.0.0.1 me other";
        assert_eq!(
            names_in_hosts(hosts, "127.0.0.1".parse().unwrap()),
            ["localhost", "me", "other"]
        );
    }
}
