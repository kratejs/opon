//! `tls_wrap`: TLS over any stream.
//!
//! A `TLSWrap` is a stream without a descriptor that reads and writes another
//! one, the stream below: it listens to that natively, gives what arrives to the
//! [`Session`], and writes what the session has to send. What the session wants
//! to tell comes as events, each of which calls a method the library has set.
//!
//! The library closes the stream below by itself, and calls `destroySSL()`
//! after that, which ends all that is still waiting.

use super::bytes;
use super::crypto::context::{context_of, is_context};
use super::crypto::errors::{invalid_arg_type, throw, to_value, unsupported};
use super::crypto::{names, x509};
use crate::env::env;
use crate::stream::{self, Listener, Ops, Stream, Written};
use crate::support::{
    Binding, bool_arg, error_with_code, methods, prototype_of, set, set_number, set_string,
};
use crate::uv;
use crate::wrap::{self, Parent};
use opon_node_crypto::error::{CryptoError, Lib, Ossl};
use opon_node_crypto::tls::context::SecureContext;
use opon_node_crypto::tls::session::{Event, Hello, Session, SessionOptions};
use opon_node_crypto::x509::Certificate;
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::any::Any;
use std::collections::VecDeque;
use std::sync::Arc;

pub static BINDING: Binding = Binding {
    name: "tls_wrap",
    init,
};

super::crypto::class_extension!(TlsClass);

/// What the library is being asked, before the handshake goes on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asking {
    Nothing,
    /// `onclienthello`, answered with `clientHelloDone()`.
    Session,
    /// `oncertcb`, answered with `certCbDone()`.
    Certificate,
}

struct Tls {
    /// The stream below.
    below: Object,
    is_below_closed: bool,
    is_server: bool,
    context: Arc<SecureContext>,
    options: SessionOptions,
    /// `None` before the start and after the end.
    session: Option<Session>,
    is_destroyed: bool,
    has_failed: bool,
    /// Set by `setKeyCert()` before the start.
    identity: Option<Arc<SecureContext>>,

    // What the library wants to hear.
    wants_sessions: bool,
    wants_certificate: bool,
    wants_alpn: bool,

    asking: Asking,
    /// What the client offers, for `ALPNCallback`.
    offered: Vec<Vec<u8>>,
    /// Events are being worked on further up the stack.
    is_busy: bool,

    /// Writes of the owner before this one are not done yet.
    must_wait: bool,
    is_writing: bool,
    /// Requests whose data is encrypted or waits for the handshake.
    writes: VecDeque<Object>,
    shutdown: Option<Object>,
    /// `close_notify` was sent, or cannot be.
    said_goodbye: bool,
    /// The stream below was asked to end, and will answer.
    is_shutting_down: bool,
    has_ended: bool,
}

fn trace(extra: &dyn Any, marker: &mut Marker) {
    let Some(tls) = extra.downcast_ref::<Tls>() else {
        return;
    };
    marker.value(tls.below.into());
    tls.writes
        .iter()
        .chain(&tls.shutdown)
        .for_each(|r| marker.value((*r).into()));
}

const OPS: Ops = Ops {
    read_start: |rt, object| {
        let tls = tls(object);
        if tls.is_destroyed || tls.is_below_closed {
            return 0;
        }
        stream::read_start(rt, tls.below)
    },
    read_stop: |rt, object| {
        let tls = tls(object);
        if tls.is_destroyed || tls.is_below_closed {
            return 0;
        }
        stream::read_stop(rt, tls.below)
    },
    write,
    shutdown,
};

fn tls<'a>(object: Object) -> &'a mut Tls {
    let stream = wrap::state_of::<Stream>(object).expect("a TLSWrap");
    stream.extra.downcast_mut::<Tls>().expect("a TLSWrap")
}
/// The receiver and its state. Do not hold on to it across calls into
/// JavaScript.
fn this<'a>(rt: &mut Runtime, args: &Args) -> Result<(Object, &'a mut Tls)> {
    let object = stream::this(rt, args)?;
    let stream = wrap::state_of::<Stream>(object).expect("checked");
    match stream.extra.downcast_mut::<Tls>() {
        Some(tls) => Ok((object, tls)),
        None => rt.throw_type("Illegal invocation"),
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    super::add_values(rt, target, "tls_wrap")?;
    let class = wrap::define_class(
        rt,
        target,
        "TLSWrap",
        Parent::Async,
        |rt, _| crate::support::illegal(rt),
        METHODS,
    );
    stream::add_methods(rt, class);
    let proto = prototype_of(rt, class);
    let key = rt.key("fd");
    let get: NativeFn = |rt, args| {
        let (_, tls) = this(rt, args)?;
        Ok(wrap::state_of::<Stream>(tls.below)
            .map_or(-1, |s| s.fd)
            .into())
    };
    rt.define_accessor(proto, key, Some(get), None, 0);
    rt.set_extension(TlsClass(class));
    methods(rt, target, &[("wrap", new)]);
    Ok(())
}

/// (stream, context, is server, has it writes that are not done)
fn new(rt: &mut Runtime, args: &Args) -> Result {
    let below = args.get(0).as_object();
    let Some(below) = below.filter(|o| wrap::state_of::<Stream>(*o).is_some()) else {
        return rt.throw_type("Must give a StreamBase as first argument");
    };
    let context = context_of(rt, args.get(1))?;
    let state = Tls {
        below,
        is_below_closed: false,
        is_server: bool_arg(args, 2),
        context,
        options: SessionOptions::default(),
        session: None,
        is_destroyed: false,
        has_failed: false,
        identity: None,
        wants_sessions: false,
        wants_certificate: false,
        wants_alpn: false,
        asking: Asking::Nothing,
        offered: Vec::new(),
        is_busy: false,
        must_wait: bool_arg(args, 3),
        is_writing: false,
        writes: VecDeque::new(),
        shutdown: None,
        said_goodbye: false,
        is_shutting_down: false,
        has_ended: false,
    };
    let mut state = Stream::with_ops(OPS, state);
    state.trace_extra = Some(trace);
    let class = rt.extension::<TlsClass>().expect("set by init").0;
    let object = wrap::new_request(rt, class, "TLSWRAP", state);
    let stream = wrap::state_of::<Stream>(below).expect("checked above");
    stream.listener = Some(Listener {
        owner: object,
        read: on_read,
        closed: on_closed,
    });
    Ok(object.into())
}

// ---------------------------------------------------------------------------
// The stream below

fn on_read(rt: &mut Runtime, object: Object, _: Object, data: std::result::Result<&[u8], i32>) {
    let state = tls(object);
    if state.is_destroyed {
        return;
    }
    match data {
        Ok(data) => receive(rt, object, data),
        Err(error) => {
            work(rt, object);
            let state = tls(object);
            if !state.is_destroyed && !state.has_ended {
                state.has_ended = true;
                stream::deliver(rt, object, Err(error));
            }
        }
    }
}
/// It has forgotten this one already. What waits is told by `destroySSL()`.
fn on_closed(_: &mut Runtime, object: Object, _: Object) {
    tls(object).is_below_closed = true;
}

/// Encrypted bytes from the peer.
fn receive(rt: &mut Runtime, object: Object, data: &[u8]) {
    if !start(rt, object) {
        return;
    }
    let state = tls(object);
    let Some(session) = &mut state.session else {
        return;
    };
    let result = session.receive(data);
    finish_step(rt, object, result);
}

/// Makes the session if there is none. Returns whether there is one.
fn start(rt: &mut Runtime, object: Object) -> bool {
    let state = tls(object);
    if state.session.is_some() {
        return true;
    }
    if state.is_destroyed || state.has_failed {
        return false;
    }
    let mut options = state.options.clone();
    options.hello_events = state.wants_sessions;
    // The protocol is chosen at the same moment as the certificate.
    options.certificate_events = state.wants_certificate || state.wants_alpn;
    let made = if state.is_server {
        Ok(Session::server(state.context.clone(), options))
    } else {
        let mut context = state.context.clone();
        if let Some(other) = state.identity.take() {
            Arc::make_mut(&mut context)
                .identities
                .clone_from(&other.identities);
        }
        Session::client(context, options)
    };
    match made {
        Ok(mut session) => {
            if let Some(other) = state.identity.take() {
                session.set_identities_from(&other);
            }
            state.session = Some(session);
            true
        }
        Err(error) => {
            fail(rt, object, &error);
            false
        }
    }
}

/// After the session has done something: sends, tells, and reports an error.
fn finish_step(rt: &mut Runtime, object: Object, result: std::result::Result<(), CryptoError>) {
    work(rt, object);
    if let Err(error) = result {
        fail(rt, object, &error);
    }
}

/// The connection cannot go on. An alert, if there is one, goes out first.
fn fail(rt: &mut Runtime, object: Object, error: &CryptoError) {
    let state = tls(object);
    if state.is_destroyed || std::mem::replace(&mut state.has_failed, true) {
        return;
    }
    send(rt, object);
    let error = to_value(rt, error);
    wrap::call(rt, object, "onerror", &[error]);
}

/// Sends what is there and works on events until there are none.
fn work(rt: &mut Runtime, object: Object) {
    if std::mem::replace(&mut tls(object).is_busy, true) {
        // Whoever is busy goes on until nothing is left.
        send(rt, object);
        return;
    }
    loop {
        send(rt, object);
        let state = tls(object);
        if state.is_destroyed {
            break;
        }
        let Some(event) = state.session.as_mut().and_then(|s| s.next_event()) else {
            break;
        };
        handle(rt, object, event);
    }
    tls(object).is_busy = false;
    complete(rt, object, 0);
}

/// Writes what the session has to say to the stream below, one write at a time.
fn send(rt: &mut Runtime, object: Object) {
    loop {
        let state = tls(object);
        if state.is_writing || state.must_wait || state.is_destroyed || state.is_below_closed {
            return;
        }
        let Some(session) = &mut state.session else {
            return;
        };
        let output = session.take_output();
        if output.is_empty() {
            return;
        }
        // Set before, as the stream below may be one of JavaScript's.
        state.is_writing = true;
        match stream::write_native(rt, state.below, &[&output], object, written) {
            Written::Done => tls(object).is_writing = false,
            Written::Later(_) => return,
            Written::Failed(error) => {
                tls(object).is_writing = false;
                return complete(rt, object, error);
            }
        }
    }
}
fn written(rt: &mut Runtime, object: Object, status: i32) {
    tls(object).is_writing = false;
    if status < 0 {
        return complete(rt, object, status);
    }
    send(rt, object);
    complete(rt, object, 0);
}

/// Ends the requests that have nothing left to wait for, or all with an error.
fn complete(rt: &mut Runtime, object: Object, status: i32) {
    if status == 0 && !is_idle(tls(object)) {
        return;
    }
    // Only those that wait now: their callbacks may write more.
    let mut count = tls(object).writes.len();
    while count > 0 {
        count -= 1;
        // One at a time: the collector sees those that are in the queue.
        let Some(request) = tls(object).writes.pop_front() else {
            break;
        };
        stream::finish_request(rt, object, request, status);
    }
    let state = tls(object);
    if state.shutdown.is_none() || state.is_shutting_down || status == 0 && !is_idle(state) {
        return;
    }
    if status == 0 && !std::mem::replace(&mut state.said_goodbye, true) {
        // After all data, also what had to wait for the handshake.
        if let Some(session) = state.session.as_mut().filter(|s| s.is_established()) {
            session.end();
            send(rt, object);
            if tls(object).is_writing {
                return;
            }
        }
    }
    let error = if status != 0 {
        status
    } else {
        shut_down_below(rt, object)
    };
    if error != 0
        && let Some(request) = tls(object).shutdown.take()
    {
        stream::finish_request(rt, object, request, error);
    }
}
/// Whether everything written has gone to the stream below.
fn is_idle(state: &Tls) -> bool {
    let established = state.session.as_ref().is_some_and(|s| s.is_established());
    !state.is_writing
        && !state.must_wait
        && !state.is_busy
        && (established || state.writes.is_empty())
}

/// Asks the stream below to end. The request stays where the collector sees it
/// until the answer comes.
fn shut_down_below(rt: &mut Runtime, object: Object) -> i32 {
    let state = tls(object);
    if state.is_below_closed || state.is_destroyed {
        return uv::ECANCELED;
    }
    state.is_shutting_down = true;
    let below = state.below;
    let error = stream::shutdown_native(rt, below, object, |rt, object, status| {
        let state = tls(object);
        state.is_shutting_down = false;
        if let Some(request) = state.shutdown.take() {
            stream::finish_request(rt, object, request, status);
        }
    });
    if error < 0 {
        tls(object).is_shutting_down = false;
    }
    error.min(0)
}

// ---------------------------------------------------------------------------
// Writing

fn write(rt: &mut Runtime, object: Object, given: Option<Object>, chunks: &[&[u8]]) -> Written {
    let state = tls(object);
    if state.is_destroyed || state.has_failed {
        return Written::Failed(-libc::EPROTO);
    }
    if !start(rt, object) {
        return Written::Failed(-libc::EPROTO);
    }
    let state = tls(object);
    let Some(session) = &mut state.session else {
        return Written::Failed(-libc::EPROTO);
    };
    for chunk in chunks {
        if let Err(error) = session.write(chunk) {
            fail(rt, object, &error);
            return Written::Failed(-libc::EPROTO);
        }
    }
    // Before the end of the handshake the session keeps the data.
    if session.is_established() {
        send(rt, object);
        let state = tls(object);
        if state.is_destroyed || state.is_below_closed {
            return Written::Failed(uv::ECANCELED);
        }
        if state.writes.is_empty() && !state.is_writing && !state.must_wait {
            return Written::Done;
        }
    }
    let request = stream::write_request(rt, given);
    tls(object).writes.push_back(request);
    Written::Later(request)
}

fn shutdown(rt: &mut Runtime, object: Object, request: Object) -> i32 {
    let state = tls(object);
    if state.is_destroyed || state.is_below_closed {
        return -libc::ENOTCONN;
    }
    state.shutdown = Some(request);
    if !state.is_busy {
        complete(rt, object, 0);
    }
    0
}

// ---------------------------------------------------------------------------
// Events

fn handle(rt: &mut Runtime, object: Object, event: Event) {
    let state = tls(object);
    let is_server = state.is_server;
    match event {
        Event::HandshakeStart => {
            let now = env(rt).started.elapsed().as_secs_f64() * 1000.0;
            wrap::call(
                rt,
                object,
                "onhandshakestart",
                &[Value::number(now.floor())],
            );
        }
        Event::HandshakeDone => {
            wrap::call(rt, object, "onhandshakedone", &[]);
            // Data that waited for this has been encrypted.
        }
        Event::ClientHello(hello) => {
            state.asking = Asking::Session;
            match hello_object(rt, &hello, true) {
                Ok(info) => drop(wrap::call(rt, object, "onclienthello", &[info])),
                Err(_) => crate::errors::report_uncaught(rt),
            }
        }
        Event::Certificate(hello) => {
            state.asking = Asking::Certificate;
            state.offered.clone_from(&hello.alpn);
            if !state.wants_certificate {
                return certificate_done(rt, object);
            }
            match hello_object(rt, &hello, false) {
                Ok(info) => drop(wrap::call(rt, object, "oncertcb", &[info])),
                Err(_) => crate::errors::report_uncaught(rt),
            }
        }
        Event::NewSession { id, data } if state.wants_sessions => {
            let made = bytes::buffer(rt, &id).and_then(|id| Ok((id, bytes::buffer(rt, &data)?)));
            match made {
                Ok((id, data)) => drop(wrap::call(rt, object, "onnewsession", &[id, data])),
                Err(_) => crate::errors::report_uncaught(rt),
            }
        }
        Event::NewSession { .. } => {}
        Event::KeyLog(line) => match bytes::buffer(rt, line.as_bytes()) {
            Ok(line) => drop(wrap::call(rt, object, "onkeylog", &[line])),
            Err(_) => crate::errors::report_uncaught(rt),
        },
        Event::Ocsp(response) if !is_server => {
            let response = match response {
                Some(response) => bytes::buffer(rt, &response),
                None => Ok(Value::NULL),
            };
            match response {
                Ok(response) => drop(wrap::call(rt, object, "onocspresponse", &[response])),
                Err(_) => crate::errors::report_uncaught(rt),
            }
        }
        Event::Ocsp(_) => {}
        Event::Readable => {
            let mut data = Vec::new();
            if let Some(session) = &mut state.session {
                session.read(&mut data);
            }
            for piece in data.chunks(64 << 10) {
                if tls(object).is_destroyed {
                    return;
                }
                stream::deliver(rt, object, Ok(piece));
            }
        }
        Event::End => {
            if !std::mem::replace(&mut state.has_ended, true) {
                stream::deliver(rt, object, Err(uv::EOF));
            }
        }
    }
}

fn hello_object(rt: &mut Runtime, hello: &Hello, with_session: bool) -> Result {
    let info = rt.new_object();
    let name = hello.server_name.as_deref().unwrap_or("");
    set_string(rt, info, "servername", name);
    if with_session {
        let id = bytes::buffer(rt, &hello.session_id)?;
        set(rt, info, "sessionId", id);
        set(rt, info, "tlsTicket", hello.has_ticket.into());
    } else {
        set(rt, info, "OCSPRequest", hello.wants_ocsp.into());
    }
    Ok(info.into())
}

/// The library has chosen the certificate, or has none of its own to choose.
fn certificate_done(rt: &mut Runtime, object: Object) {
    if tls(object).asking != Asking::Certificate {
        return;
    }
    tls(object).asking = Asking::Nothing;
    let chosen = match rt.get_str(object, "sni_context") {
        Ok(chosen) => chosen,
        Err(_) => return crate::errors::report_uncaught(rt),
    };
    if is_context(chosen) {
        match context_of(rt, chosen) {
            Ok(context) => {
                if let Some(session) = &mut tls(object).session {
                    session.set_identities_from(&context);
                }
            }
            Err(_) => return crate::errors::report_uncaught(rt),
        }
    } else if chosen.is_object() {
        // Going on with another certificate than the one meant would be wrong.
        tls(object).has_failed = true;
        let error = rt.new_error(ErrorKind::Type, "Invalid SNI context");
        wrap::call(rt, object, "onerror", &[error.into()]);
        return;
    }
    let state = tls(object);
    if state.wants_alpn && !state.offered.is_empty() {
        let offered = std::mem::take(&mut state.offered);
        let protocol = ask_alpn(rt, object, &offered);
        if let Some(session) = &mut tls(object).session {
            session.select_alpn(protocol);
        }
    }
    resume(rt, object);
}
/// Asks `ALPNCallback`, which returns where the chosen protocol begins.
fn ask_alpn(rt: &mut Runtime, object: Object, offered: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut list = Vec::new();
    for protocol in offered {
        list.push(protocol.len() as u8);
        list.extend_from_slice(protocol);
    }
    let Ok(buffer) = bytes::buffer(rt, &list) else {
        crate::errors::report_uncaught(rt);
        return None;
    };
    let answer = wrap::call(rt, object, "ALPNCallback", &[buffer])?;
    let at = answer.is_number().then(|| answer.as_number())?;
    let mut start = 0;
    for protocol in offered {
        if start as f64 == at {
            return Some(protocol.clone());
        }
        start += 1 + protocol.len();
    }
    None
}
fn resume(rt: &mut Runtime, object: Object) {
    let state = tls(object);
    if state.is_destroyed || state.has_failed {
        return;
    }
    let Some(session) = &mut state.session else {
        return;
    };
    let result = session.resume();
    finish_step(rt, object, result);
}

// ---------------------------------------------------------------------------
// Methods

const WRONG_VERSION: Ossl = Ossl::new(Lib::Ssl, 266, "wrong ssl version");
const NO_RENEGOTIATION: Ossl = Ossl::new(Lib::Ssl, 339, "no renegotiation");
const NO_PSK: &str = "Pre-shared keys are not supported";
/// Far more than any use of exported keys needs.
const MAX_EXPORT: f64 = (1 << 20) as f64;

fn no_psk(rt: &mut Runtime, _: &Args) -> Result {
    unsupported(rt, NO_PSK)
}
fn no_finished(rt: &mut Runtime, _: &Args) -> Result {
    unsupported(
        rt,
        "The Finished messages of the handshake are not available",
    )
}
fn buffer_or_undefined(rt: &mut Runtime, bytes: Option<Vec<u8>>) -> Result {
    match bytes {
        Some(bytes) => bytes::buffer(rt, &bytes),
        None => Ok(Value::UNDEFINED),
    }
}

/// A flag that the library sets before the handshake.
macro_rules! enable {
    ($set:expr) => {
        |rt, args| {
            let (_, tls) = this(rt, args)?;
            let set: fn(&mut Tls) = $set;
            set(tls);
            Ok(Value::UNDEFINED)
        }
    };
}

const METHODS: &[(&str, NativeFn)] = &[
    ("start", |rt, args| {
        let (object, _) = this(rt, args)?;
        if start(rt, object) {
            work(rt, object);
        }
        Ok(Value::UNDEFINED)
    }),
    // Encrypted data that was read before there was a TLSWrap.
    ("receive", |rt, args| {
        let (object, tls) = this(rt, args)?;
        let Some(data) = bytes::copy(args.get(0)) else {
            return invalid_arg_type(rt, "The data must be a buffer");
        };
        if !tls.is_destroyed {
            receive(rt, object, &data);
        }
        Ok(Value::UNDEFINED)
    }),
    ("destroySSL", |rt, args| {
        let (object, _) = this(rt, args)?;
        destroy(rt, object);
        Ok(Value::UNDEFINED)
    }),
    ("writesIssuedByPrevListenerDone", |rt, args| {
        let (object, tls) = this(rt, args)?;
        tls.must_wait = false;
        send(rt, object);
        complete(rt, object, 0);
        Ok(Value::UNDEFINED)
    }),
    (
        "enableSessionCallbacks",
        enable!(|tls| tls.wants_sessions = true),
    ),
    ("enableCertCb", enable!(|tls| tls.wants_certificate = true)),
    ("enableALPNCb", enable!(|tls| tls.wants_alpn = true)),
    (
        "enableKeylogCallback",
        enable!(|tls| tls.options.key_log = true),
    ),
    (
        "requestOCSP",
        enable!(|tls| tls.options.request_ocsp = true),
    ),
    // There is nothing to trace with; the connection is not touched by it.
    ("enableTrace", enable!(|_| ())),
    // The handshake does not wait for the program to store a session.
    ("newSessionDone", enable!(|_| ())),
    ("enablePskCallback", no_psk),
    ("setPskIdentityHint", no_psk),
    ("getFinished", no_finished),
    ("getPeerFinished", no_finished),
    // (ask for a certificate, refuse those without)
    ("setVerifyMode", |rt, args| {
        let (_, tls) = this(rt, args)?;
        tls.options.request_cert = bool_arg(args, 0);
        tls.options.reject_unauthorized = bool_arg(args, 1);
        Ok(Value::UNDEFINED)
    }),
    ("setServername", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let Some(name) = args.get(0).as_string() else {
            return invalid_arg_type(rt, "The servername must be a string");
        };
        tls.options.server_name = Some(name.to_rust_string());
        Ok(Value::UNDEFINED)
    }),
    ("setSession", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let Some(session) = bytes::copy(args.get(0)) else {
            return invalid_arg_type(rt, "Session argument must be a buffer");
        };
        tls.options.session = Some(session);
        Ok(Value::UNDEFINED)
    }),
    ("setALPNProtocols", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let Some(list) = bytes::copy(args.get(0)) else {
            return invalid_arg_type(rt, "Must give a Buffer as first argument");
        };
        let mut protocols = Vec::new();
        let mut rest = &list[..];
        while let Some((&length, after)) = rest.split_first() {
            let Some((protocol, after)) = after
                .split_at_checked(length as usize)
                .filter(|_| length > 0)
            else {
                return rt.throw_type("Invalid ALPN protocols");
            };
            protocols.push(protocol.to_vec());
            rest = after;
        }
        tls.options.alpn = protocols;
        Ok(Value::UNDEFINED)
    }),
    ("setKeyCert", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let context = context_of(rt, args.get(0))?;
        match &mut tls.session {
            Some(session) => session.set_identities_from(&context),
            None => tls.identity = Some(context),
        }
        Ok(Value::UNDEFINED)
    }),
    ("setOCSPResponse", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let Some(response) = bytes::copy(args.get(0)) else {
            return invalid_arg_type(rt, "OCSP response argument must be a buffer");
        };
        if let Some(session) = &mut tls.session {
            session.set_ocsp_response(&response);
        }
        Ok(Value::UNDEFINED)
    }),
    // Records have the size they have: the answer is that it was not set.
    ("setMaxSendFragment", |rt, args| {
        this(rt, args)?;
        Ok(Value::int(0))
    }),
    ("loadSession", |rt, args| {
        let (_, tls) = this(rt, args)?;
        if let (Some(data), Some(session)) = (bytes::copy(args.get(0)), &mut tls.session) {
            session.load_session(&data);
        }
        Ok(Value::UNDEFINED)
    }),
    ("clientHelloDone", |rt, args| {
        let (object, tls) = this(rt, args)?;
        if tls.asking == Asking::Session {
            tls.asking = Asking::Nothing;
            resume(rt, object);
        }
        Ok(Value::UNDEFINED)
    }),
    ("certCbDone", |rt, args| {
        let (object, _) = this(rt, args)?;
        certificate_done(rt, object);
        Ok(Value::UNDEFINED)
    }),
    ("renegotiate", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let version = tls.session.as_ref().and_then(|s| s.protocol());
        // Never done: it is where many attacks came from.
        throw(
            rt,
            &if version == Some("TLSv1.3") {
                WRONG_VERSION
            } else {
                NO_RENEGOTIATION
            }
            .into(),
        )
    }),
    // (length, label, context)
    ("exportKeyingMaterial", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let length = crate::support::number_arg(args, 0);
        let label = args
            .get(1)
            .as_string()
            .map(crate::support::to_utf8)
            .unwrap_or_default();
        let context = bytes::copy(args.get(2));
        let failed = CryptoError::failed("Unable to export keying material");
        let Some(session) = tls
            .session
            .as_ref()
            .filter(|_| (0.0..=MAX_EXPORT).contains(&length))
        else {
            return throw(rt, &failed);
        };
        match session.export_keying_material(length as usize, &label, context.as_deref()) {
            Ok(material) => bytes::buffer(rt, &zeroize::Zeroizing::new(material)),
            Err(error) => throw(rt, &error),
        }
    }),
    // --- Questions ---
    ("getProtocol", |rt, args| {
        let (_, tls) = this(rt, args)?;
        match tls.session.as_ref().and_then(|s| s.protocol()) {
            Some(protocol) => Ok(rt.string_value(protocol)),
            None => Ok(Value::NULL),
        }
    }),
    ("getCipher", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let Some(cipher) = tls.session.as_ref().and_then(|s| s.cipher()) else {
            return Ok(Value::UNDEFINED);
        };
        let object = rt.new_object();
        set_string(rt, object, "name", cipher.name);
        set_string(rt, object, "standardName", cipher.standard);
        let version = if cipher.suite.tls13().is_some() {
            "TLSv1.3"
        } else {
            "TLSv1.2"
        };
        set_string(rt, object, "version", version);
        Ok(object.into())
    }),
    ("getEphemeralKeyInfo", |rt, args| {
        let (_, tls) = this(rt, args)?;
        if tls.is_server {
            return Ok(Value::NULL);
        }
        let object = rt.new_object();
        if let Some((kind, name, size)) = tls.session.as_ref().and_then(|s| s.ephemeral_key()) {
            set_string(rt, object, "type", kind);
            set_string(rt, object, "name", name);
            set_number(rt, object, "size", size as f64);
        }
        Ok(object.into())
    }),
    ("getSharedSigalgs", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let list = tls
            .session
            .as_ref()
            .map_or(Vec::new(), |s| s.shared_sigalgs());
        names(rt, list.into_iter())
    }),
    ("getALPNNegotiatedProtocol", |rt, args| {
        let (_, tls) = this(rt, args)?;
        match tls
            .session
            .as_ref()
            .and_then(|s| s.alpn_protocol())
            .map(<[u8]>::to_vec)
        {
            Some(protocol) => Ok(rt.new_latin1(&protocol).into()),
            None => Ok(Value::FALSE),
        }
    }),
    ("getServername", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let name = match &tls.session {
            Some(session) => session.server_name().map(str::to_owned),
            None => tls.options.server_name.clone(),
        };
        match name {
            Some(name) => Ok(rt.string_value(&name)),
            None => Ok(Value::FALSE),
        }
    }),
    ("getSession", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let session = tls.session.as_ref().and_then(|s| s.session());
        buffer_or_undefined(rt, session)
    }),
    // A session is kept in memory under a name, so there is no ticket to show.
    ("getTLSTicket", |rt, args| {
        this(rt, args)?;
        Ok(Value::UNDEFINED)
    }),
    ("isSessionReused", |rt, args| {
        let (_, tls) = this(rt, args)?;
        Ok(tls.session.as_ref().is_some_and(|s| s.is_resumed()).into())
    }),
    ("verifyError", |rt, args| {
        let (_, tls) = this(rt, args)?;
        match tls.session.as_ref() {
            // Nothing was verified, which must not look like success.
            None => Ok(error_with_code(
                rt,
                ErrorKind::Error,
                "UNABLE_TO_GET_ISSUER_CERT",
                "unable to get issuer certificate",
            )),
            Some(session) => match session.verify_error() {
                Some(error) => Ok(error_with_code(
                    rt,
                    ErrorKind::Error,
                    error.code,
                    error.message,
                )),
                None => Ok(Value::NULL),
            },
        }
    }),
    ("hasPeerCertificate", |rt, args| {
        let (_, tls) = this(rt, args)?;
        Ok(tls
            .session
            .as_ref()
            .is_some_and(|s| !s.peer_certificates().is_empty())
            .into())
    }),
    // (with those above it)
    ("getPeerCertificate", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let Some(session) = &tls.session else {
            return Ok(Value::UNDEFINED);
        };
        let sent = session.peer_certificates();
        let Some(first) = sent.first() else {
            return Ok(Value::UNDEFINED);
        };
        if !bool_arg(args, 0) {
            return x509::legacy(rt, first);
        }
        legacy_chain(rt, &peer_chain(session))
    }),
    ("getCertificate", |rt, args| {
        let (_, tls) = this(rt, args)?;
        match tls.session.as_ref().and_then(|s| s.own_certificate()) {
            Some(certificate) => x509::legacy(rt, &certificate),
            None => Ok(Value::UNDEFINED),
        }
    }),
    ("getPeerX509Certificate", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let chain = tls.session.as_ref().map_or(Vec::new(), peer_chain);
        Ok(x509::new_chain(rt, &chain))
    }),
    ("getX509Certificate", |rt, args| {
        let (_, tls) = this(rt, args)?;
        let own = tls.session.as_ref().and_then(|s| s.own_certificate());
        let own: Vec<_> = own.into_iter().map(Arc::new).collect();
        Ok(x509::new_chain(rt, &own))
    }),
];

/// The peer's certificate with those above it, or just what it sent if nothing
/// was built from that.
fn peer_chain(session: &Session) -> Vec<Arc<Certificate>> {
    let chain = session.peer_chain();
    if chain.is_empty() {
        session.peer_certificates()
    } else {
        chain
    }
}
fn legacy_chain(rt: &mut Runtime, chain: &[Arc<Certificate>]) -> Result {
    let mut first = Value::UNDEFINED;
    let mut last: Option<Object> = None;
    for certificate in chain {
        let value = x509::legacy(rt, certificate)?;
        match last {
            Some(last) => set(rt, last, "issuerCertificate", value),
            None => first = value,
        }
        last = value.as_object();
    }
    // One that has issued itself ends the chain by naming itself.
    if let (Some(last), Some(certificate)) = (last, chain.last())
        && certificate.check_issued(certificate)
    {
        set(rt, last, "issuerCertificate", last.into());
    }
    Ok(first)
}

/// Ends it: nothing is sent or told any more, and what waits is cancelled.
fn destroy(rt: &mut Runtime, object: Object) {
    let state = tls(object);
    if std::mem::replace(&mut state.is_destroyed, true) {
        return;
    }
    state.session = None;
    let below = state.below;
    if let Some(stream) = wrap::state_of::<Stream>(below)
        && stream.listener.is_some_and(|l| l.owner == object)
    {
        stream.listener = None;
    }
    while let Some(request) = tls(object).writes.pop_front() {
        stream::finish_request(rt, object, request, uv::ECANCELED);
    }
    if let Some(request) = tls(object).shutdown.take() {
        stream::finish_request(rt, object, request, uv::ECANCELED);
    }
    // Whoever reads this one natively, such as HTTP/2.
    let stream = wrap::state_of::<Stream>(object).expect("a TLSWrap");
    if let Some(listener) = stream.listener.take() {
        (listener.closed)(rt, listener.owner, object);
    }
    if let Some(wrap) = wrap::data(object) {
        crate::async_hooks::emit_destroy(rt, wrap.ids.id);
    }
}
