//! `http_parser`: the parser of `machine.rs` with Node's callbacks, and the
//! list of connections that finds those that take too long.

pub mod machine;
mod responses;

use crate::async_hooks::{AsyncIds, emit_destroy, in_scope, new_resource};
use crate::env::env;
use crate::stream::{self, Listener, Stream};
use crate::support::{
    Binding, class, int_arg, number_arg, object_arg, push, set, set_number, set_string, slice_of,
};
use crate::wrap::{self, Parent, WrapState};
use machine::{Event, Kind as MessageKind, Machine, lenient};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::collections::BTreeMap;

pub static BINDING: Binding = Binding {
    name: "http_parser",
    init,
};

/// Properties of a parser that hold its callbacks.
mod callback {
    pub const MESSAGE_BEGIN: u64 = 0;
    pub const HEADERS: u64 = 1;
    pub const HEADERS_COMPLETE: u64 = 2;
    pub const BODY: u64 = 3;
    pub const MESSAGE_COMPLETE: u64 = 4;
    pub const EXECUTE: u64 = 5;
    pub const TIMEOUT: u64 = 6;
}

/// With more header fields than this they are handed over in several parts.
const MOST_FIELDS: usize = 32;
/// Names and values after the sizes of the chunks of one message. They mean
/// nothing to anybody, but somebody has to read them.
const MOST_EXTENSIONS: usize = 16 << 10;

struct Parser {
    machine: Machine,
    /// Bytes of the first line and header fields that are allowed.
    most_header: u64,
    header_read: u64,
    extensions_read: usize,
    /// Names and values one after the other, and where each ends.
    text: Vec<u8>,
    ends: Vec<usize>,
    /// The last event was about a value, so another field begins a new one.
    in_value: bool,
    url: Vec<u8>,
    status: Vec<u8>,
    /// Some fields were handed over already.
    has_flushed: bool,
    headers_completed: bool,
    /// When the message began, in nanoseconds; 0 between messages.
    message_start: u64,
    list: Option<Object>,
    /// Tells parsers in a list apart.
    number: u64,
    /// The stream this reads by itself.
    stream: Option<Object>,
    /// What is being read, while the callbacks run.
    current: Option<(*const u8, usize)>,
    /// How many times it is running.
    depth: u32,
    /// Changes when it is freed or set up again, which ends what is running.
    generation: u32,
    is_paused: bool,
    pause_soon: bool,
    /// What `executionAsyncResource()` returns in callbacks.
    resource: Value,
}
impl WrapState for Parser {
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.resource);
        self.list
            .iter()
            .chain(&self.stream)
            .for_each(|&o| marker.value(o.into()));
    }
}

/// Connections by when their message began, in two lists.
#[derive(Default)]
struct Connections {
    all: BTreeMap<(u64, u64), Object>,
    /// Those that are reading a message, or have not sent any yet.
    active: BTreeMap<(u64, u64), Object>,
}
impl NativeData for Connections {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        self.all
            .values()
            .chain(self.active.values())
            .for_each(|&p| marker.value(p.into()));
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let parser = wrap::define_class(rt, target, "HTTPParser", Parent::Async, new_parser, METHODS);
    for (name, value) in [
        ("REQUEST", 1),
        ("RESPONSE", 2),
        ("kOnMessageBegin", callback::MESSAGE_BEGIN as u32),
        ("kOnHeaders", callback::HEADERS as u32),
        ("kOnHeadersComplete", callback::HEADERS_COMPLETE as u32),
        ("kOnBody", callback::BODY as u32),
        ("kOnMessageComplete", callback::MESSAGE_COMPLETE as u32),
        ("kOnExecute", callback::EXECUTE as u32),
        ("kOnTimeout", callback::TIMEOUT as u32),
        ("kLenientNone", 0),
        ("kLenientHeaders", lenient::HEADERS),
        ("kLenientChunkedLength", lenient::CHUNKED_LENGTH),
        ("kLenientKeepAlive", lenient::KEEP_ALIVE),
        ("kLenientTransferEncoding", lenient::TRANSFER_ENCODING),
        ("kLenientVersion", lenient::VERSION),
        ("kLenientDataAfterClose", lenient::DATA_AFTER_CLOSE),
        ("kLenientOptionalLFAfterCR", lenient::OPTIONAL_LF_AFTER_CR),
        (
            "kLenientOptionalCRLFAfterChunk",
            lenient::OPTIONAL_CRLF_AFTER_CHUNK,
        ),
        ("kLenientOptionalCRBeforeLF", lenient::OPTIONAL_CR_BEFORE_LF),
        (
            "kLenientSpacesAfterChunkSize",
            lenient::SPACES_AFTER_CHUNK_SIZE,
        ),
        ("kLenientHeaderValueRelaxed", lenient::HEADER_VALUE_RELAXED),
        ("kLenientAll", lenient::ALL),
    ] {
        set_number(rt, parser, name, value as f64);
    }
    let list = class(
        rt,
        "ConnectionsList",
        None,
        new_list,
        &[
            ("all", |rt, args| {
                select(rt, args, |lists| lists.all.values().copied().collect())
            }),
            ("idle", |rt, args| {
                select(rt, args, |lists| {
                    lists
                        .all
                        .range(..(1, 0))
                        .map(|(_, &parser)| parser)
                        .collect()
                })
            }),
            ("active", |rt, args| {
                select(rt, args, |lists| lists.active.values().copied().collect())
            }),
            ("expired", expired),
        ],
    );
    set(rt, target, "ConnectionsList", list.into());
    responses::define(rt, target);
    // In the order of their numbers, and without those of RTSP.
    let methods = |rt: &mut Runtime, is_wanted: fn(&str) -> bool| {
        let array = rt.new_array_from(&[]);
        for name in machine::METHODS.iter().filter(|m| is_wanted(m)) {
            let name = rt.string_value(name);
            push(rt, array, name);
        }
        Value::from(array)
    };
    let all = methods(rt, |_| true);
    set(rt, target, "allMethods", all);
    let http = methods(rt, |name| {
        const OTHERS: &[&str] = &[
            "PRI",
            "DESCRIBE",
            "ANNOUNCE",
            "SETUP",
            "PLAY",
            "PAUSE",
            "TEARDOWN",
            "GET_PARAMETER",
            "SET_PARAMETER",
            "REDIRECT",
            "RECORD",
            "FLUSH",
        ];
        !OTHERS.contains(&name)
    });
    set(rt, target, "methods", http);
    Ok(())
}

fn new_parser(rt: &mut Runtime, args: &Args) -> Result {
    static NUMBERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let parser = Parser {
        machine: Machine::new(MessageKind::Request, 0),
        most_header: 0,
        header_read: 0,
        extensions_read: 0,
        text: Vec::new(),
        ends: Vec::new(),
        in_value: true,
        url: Vec::new(),
        status: Vec::new(),
        has_flushed: false,
        headers_completed: false,
        message_start: 0,
        list: None,
        number: NUMBERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        stream: None,
        current: None,
        depth: 0,
        generation: 0,
        is_paused: false,
        pause_soon: false,
        resource: Value::UNDEFINED,
    };
    // It has no async id before `initialize`: parsers are used again and again.
    wrap::construct_idle(rt, args, "HTTPINCOMINGMESSAGE", parser)
}

fn this<'a>(rt: &mut Runtime, args: &Args) -> Result<(Object, &'a mut Parser)> {
    let parser = wrap::state::<Parser>(rt, args.this)?;
    Ok((args.this.as_object().expect("it has a state"), parser))
}
fn state<'a>(object: Object) -> &'a mut Parser {
    wrap::state_of::<Parser>(object).expect("a parser")
}

const METHODS: &[(&str, NativeFn)] = &[
    ("initialize", initialize),
    ("execute", |rt, args| {
        let (object, parser) = this(rt, args)?;
        let Some(bytes) = slice_of(args.get(0)) else {
            return rt.throw_type("argument 1 must be a buffer");
        };
        // A callback may detach or change the buffer while this reads it.
        let bytes = bytes.to_vec();
        let before = parser.current.replace((bytes.as_ptr(), bytes.len()));
        let result = execute(rt, object, &bytes);
        state(object).current = before;
        result
    }),
    ("finish", |rt, args| {
        let (object, parser) = this(rt, args)?;
        match parser.machine.finish() {
            Ok(false) => Ok(Value::int(0)),
            Ok(true) => {
                parser.depth += 1;
                let result = message_complete(rt, object);
                state(object).depth -= 1;
                result.map(|()| Value::int(0))
            }
            Err(error) => Ok(parse_error(
                rt,
                &format!("HPE_{}", error.code),
                error.reason,
                0,
            )),
        }
    }),
    ("pause", |rt, args| pause(rt, args, true)),
    ("resume", |rt, args| pause(rt, args, false)),
    ("close", |rt, args| {
        let (object, parser) = this(rt, args)?;
        parser.generation = parser.generation.wrapping_add(1);
        release(object);
        end_resource(rt, object);
        Ok(Value::UNDEFINED)
    }),
    ("free", |rt, args| {
        let (object, parser) = this(rt, args)?;
        parser.generation = parser.generation.wrapping_add(1);
        end_resource(rt, object);
        Ok(Value::UNDEFINED)
    }),
    ("remove", |rt, args| {
        let (object, _) = this(rt, args)?;
        leave_list(object);
        state(object).list = None;
        // From here on the parser belongs to nobody.
        let parser = state(object);
        if parser.depth > 0 {
            parser.generation = parser.generation.wrapping_add(1);
        }
        Ok(Value::UNDEFINED)
    }),
    ("consume", |rt, args| {
        let (object, parser) = this(rt, args)?;
        let stream = object_arg(rt, args, 0)?;
        wrap::state::<Stream>(rt, stream.into())?.listener = Some(Listener {
            owner: object,
            read: on_read,
            closed: |_, owner, _| state(owner).stream = None,
        });
        parser.stream = Some(stream);
        Ok(Value::UNDEFINED)
    }),
    ("unconsume", |rt, args| {
        let (object, _) = this(rt, args)?;
        stop_reading(object);
        Ok(Value::UNDEFINED)
    }),
    ("getCurrentBuffer", |rt, args| {
        let (_, parser) = this(rt, args)?;
        let bytes = match parser.current {
            // SAFETY: set only while what it points to is there.
            Some((ptr, len)) => unsafe { std::slice::from_raw_parts(ptr, len) },
            None => &[],
        };
        Ok(crate::support::new_buffer(rt, bytes)?.into())
    }),
];

/// (kind, resource, limit for headers, lenient flags, list of connections)
fn initialize(rt: &mut Runtime, args: &Args) -> Result {
    let (object, _) = this(rt, args)?;
    let kind = match int_arg(args, 0) {
        1 => MessageKind::Request,
        2 => MessageKind::Response,
        _ => return rt.throw_type("invalid type of parser"),
    };
    let resource = object_arg(rt, args, 1)?;
    let limit = number_arg(args, 2);
    leave_list(object);
    end_resource(rt, object);
    let provider = if kind == MessageKind::Request {
        "HTTPINCOMINGMESSAGE"
    } else {
        "HTTPCLIENTREQUEST"
    };
    let ids = new_resource(rt, resource, provider);
    let mut wrap = wrap::data(object).expect("a parser");
    (wrap.ids, wrap.provider) = (ids, provider);
    let limit = if limit > 0.0 {
        limit as u64
    } else {
        env(rt).options.number("--max-http-header-size") as u64
    };
    let parser = state(object);
    parser.machine = Machine::new(kind, int_arg(args, 3) as u32);
    parser.most_header = limit;
    parser.generation = parser.generation.wrapping_add(1);
    parser.resource = resource.into();
    (parser.is_paused, parser.pause_soon) = (false, false);
    parser.headers_completed = false;
    parser.message_start = 0;
    parser.reset_message();
    parser.list = args
        .get(4)
        .as_object()
        .filter(|list| list.data::<Connections>().is_some());
    if parser.list.is_some() {
        // Somebody who connects and says nothing is waited for just as long.
        parser.message_start = now();
        enter_list(object, true);
    }
    Ok(Value::UNDEFINED)
}

fn pause(rt: &mut Runtime, args: &Args, on: bool) -> Result {
    let (_, parser) = this(rt, args)?;
    if parser.depth > 0 {
        parser.pause_soon = on;
    } else {
        parser.is_paused = on;
    }
    Ok(Value::UNDEFINED)
}

fn end_resource(rt: &mut Runtime, object: Object) {
    let mut wrap = wrap::data(object).expect("a parser");
    if wrap.ids.id > 0.0 {
        emit_destroy(rt, wrap.ids.id);
        wrap.ids = AsyncIds::default();
    }
    state(object).resource = Value::UNDEFINED;
}
fn stop_reading(object: Object) {
    if let Some(stream) = state(object).stream.take()
        && let Some(stream) = wrap::state_of::<Stream>(stream)
    {
        stream.listener.take_if(|l| l.owner == object);
    }
}
/// Lets go of everything.
fn release(object: Object) {
    stop_reading(object);
    leave_list(object);
    state(object).list = None;
    state(object).reset_message();
}

impl Parser {
    fn reset_message(&mut self) {
        self.text.clear();
        self.ends.clear();
        self.in_value = true;
        self.url.clear();
        self.status.clear();
        self.has_flushed = false;
        self.header_read = 0;
        self.extensions_read = 0;
        // One request with a large head must not cost memory for ever.
        const KEEP: usize = 16 << 10;
        for buffer in [&mut self.text, &mut self.url, &mut self.status] {
            buffer.shrink_to(KEEP);
        }
    }
    /// Counts what belongs to the head. Says whether it is too much.
    fn is_too_long(&mut self, bytes: usize) -> bool {
        self.header_read += bytes as u64;
        self.header_read >= self.most_header
    }
}

// ---------------------------------------------------------------------------
// Running

fn parse_error(rt: &mut Runtime, code: &str, reason: &str, read: usize) -> Value {
    let error = rt.new_error(ErrorKind::Error, "Parse Error");
    set_number(rt, error, "bytesParsed", read as f64);
    set_string(rt, error, "code", code);
    set_string(rt, error, "reason", reason);
    error.into()
}

/// Reads `data`. Returns how much of it was read, or an error of the message
/// as a value. Fails if a callback did.
fn execute(rt: &mut Runtime, object: Object, data: &[u8]) -> Result {
    let parser = state(object);
    if parser.is_paused {
        return Ok(parse_error(rt, "HPE_PAUSED", "Paused", 0));
    }
    parser.depth += 1;
    let mut at = 0;
    let result = run(rt, object, data, &mut at);
    let parser = state(object);
    parser.depth -= 1;
    if parser.depth == 0 && std::mem::take(&mut parser.pause_soon) {
        parser.is_paused = true;
    }
    match result? {
        None => Ok(at.into()),
        Some((code, reason)) => Ok(parse_error(rt, &code, reason, at)),
    }
}

type Stopped = Option<(String, &'static str)>;

fn run(rt: &mut Runtime, object: Object, data: &[u8], at: &mut usize) -> Result<Stopped> {
    let generation = state(object).generation;
    loop {
        // Looked up again each time: callbacks may do anything to the parser.
        let parser = state(object);
        if parser.generation != generation {
            // Freed or given away. What remains is not for us to read.
            *at = data.len();
            return Ok(None);
        }
        let overflow = || Ok(Some(("HPE_HEADER_OVERFLOW".to_string(), "Header overflow")));
        match parser.machine.next(data, at) {
            Event::End => return Ok(None),
            Event::Failed => {
                let error = parser.machine.error().expect("it failed");
                return Ok(Some((format!("HPE_{}", error.code), error.reason)));
            }
            Event::Upgrade => return Ok(None),
            Event::MessageBegin => {
                leave_list(object);
                parser.reset_message();
                parser.headers_completed = false;
                parser.message_start = if parser.list.is_some() { now() } else { 1 };
                enter_list(object, true);
                call(rt, object, callback::MESSAGE_BEGIN, &[])?;
            }
            Event::Url(span) => {
                let bytes = &data[span];
                if parser.is_too_long(bytes.len()) {
                    return overflow();
                }
                parser.url.extend_from_slice(bytes);
            }
            Event::Status(span) => {
                let bytes = &data[span];
                if parser.is_too_long(bytes.len()) {
                    return overflow();
                }
                parser.status.extend_from_slice(bytes);
            }
            Event::Field(span) => {
                let bytes = &data[span];
                if parser.is_too_long(bytes.len()) {
                    return overflow();
                }
                if parser.in_value {
                    parser.in_value = false;
                    if parser.ends.len() == 2 * MOST_FIELDS {
                        flush(rt, object)?;
                        if state(object).generation != generation {
                            continue;
                        }
                    }
                    let parser = state(object);
                    parser.ends.push(parser.text.len());
                }
                let parser = state(object);
                parser.text.extend_from_slice(bytes);
                *parser.ends.last_mut().expect("just pushed") = parser.text.len();
            }
            Event::Value(span) => {
                let bytes = &data[span];
                if parser.is_too_long(bytes.len()) {
                    return overflow();
                }
                if !parser.in_value {
                    parser.in_value = true;
                    parser.ends.push(parser.text.len());
                }
                parser.text.extend_from_slice(bytes);
                *parser.ends.last_mut().expect("just pushed") = parser.text.len();
            }
            Event::HeadersComplete => headers_complete(rt, object, generation)?,
            Event::Body(span) => {
                if span.is_empty() {
                    continue;
                }
                let function = rt.get_index(object, callback::BODY)?;
                if is_callable(function) {
                    let bytes = crate::support::new_buffer(rt, &data[span])?;
                    rt.call(function, object.into(), &[bytes.into()])?;
                }
            }
            Event::ChunkHeader => {
                // Trailing fields are counted anew.
                parser.header_read = 0;
                parser.extensions_read = 0;
            }
            Event::ChunkExtension(span) => {
                parser.extensions_read += span.len();
                if parser.extensions_read > MOST_EXTENSIONS {
                    return Ok(Some((
                        "HPE_CHUNK_EXTENSIONS_OVERFLOW".into(),
                        "Chunk extensions overflow",
                    )));
                }
            }
            Event::ChunkComplete => {}
            Event::MessageComplete => message_complete(rt, object)?,
        }
    }
}

fn call(rt: &mut Runtime, object: Object, which: u64, args: &[Value]) -> Result {
    let function = rt.get_index(object, which)?;
    if is_callable(function) {
        rt.call(function, object.into(), args)
    } else {
        Ok(Value::UNDEFINED)
    }
}

/// Takes the header fields as an array of names and values.
fn take_fields(rt: &mut Runtime, object: Object) -> Object {
    let parser = state(object);
    let array = rt.new_array_from(&[]);
    let mut start = 0;
    for (i, &end) in parser.ends.iter().enumerate() {
        let mut bytes = &parser.text[start..end];
        start = end;
        if i % 2 == 1 {
            while let [rest @ .., b' ' | b'\t'] = bytes {
                bytes = rest;
            }
        }
        let text = rt.new_latin1(bytes);
        push(rt, array, text.into());
    }
    parser.ends.clear();
    parser.text.clear();
    array
}
fn take_url(rt: &mut Runtime, object: Object) -> Value {
    let parser = state(object);
    let url = rt.new_latin1(&parser.url).into();
    parser.url.clear();
    url
}

/// Hands over the fields so far.
fn flush(rt: &mut Runtime, object: Object) -> Result<()> {
    state(object).has_flushed = true;
    let fields = take_fields(rt, object).into();
    let url = take_url(rt, object);
    call(rt, object, callback::HEADERS, &[fields, url])?;
    Ok(())
}

fn headers_complete(rt: &mut Runtime, object: Object, generation: u32) -> Result<()> {
    let parser = state(object);
    parser.headers_completed = true;
    parser.header_read = 0;
    let undefined = Value::UNDEFINED;
    let is_request = parser.machine.kind == MessageKind::Request;
    let (mut fields, mut url) = (undefined, undefined);
    if parser.has_flushed {
        // The rest goes the same way, so that the order is kept.
        flush(rt, object)?;
        if state(object).generation != generation {
            return Ok(());
        }
    } else {
        fields = take_fields(rt, object).into();
        if is_request {
            url = take_url(rt, object);
        }
    }
    let parser = state(object);
    let machine = &parser.machine;
    let (method, status, text) = if is_request {
        (Value::int(machine.method as i32), undefined, undefined)
    } else {
        (
            undefined,
            Value::int(machine.status as i32),
            rt.new_latin1(&parser.status).into(),
        )
    };
    let args = [
        Value::int(machine.major as i32),
        Value::int(machine.minor as i32),
        fields,
        method,
        url,
        status,
        text,
        machine.upgrade.into(),
        machine.should_keep_alive().into(),
    ];
    parser.has_flushed = false;
    let answer = call(rt, object, callback::HEADERS_COMPLETE, &args)?;
    let parser = state(object);
    if parser.generation == generation {
        match rt.to_int32(answer)? {
            0 => {}
            2 => parser.machine.expect_upgrade(),
            _ => parser.machine.skip_body(),
        }
    }
    Ok(())
}

fn message_complete(rt: &mut Runtime, object: Object) -> Result<()> {
    leave_list(object);
    let generation = state(object).generation;
    state(object).message_start = 0;
    enter_list(object, false);
    if !state(object).ends.is_empty() {
        // Fields after the body.
        flush(rt, object)?;
        if state(object).generation != generation {
            return Ok(());
        }
    }
    call(rt, object, callback::MESSAGE_COMPLETE, &[])?;
    Ok(())
}

/// Reads from a stream without going through JavaScript for each piece.
fn on_read(
    rt: &mut Runtime,
    object: Object,
    stream: Object,
    data: std::result::Result<&[u8], i32>,
) {
    let data = match data {
        Ok([]) => return,
        Ok(data) => data,
        Err(error) => return stream::emit_read(rt, stream, error, Value::UNDEFINED),
    };
    let ids = wrap::data(object).expect("a parser").ids;
    let resource = state(object).resource;
    let resource = if resource.is_undefined() {
        object.into()
    } else {
        resource
    };
    state(object).current = Some((data.as_ptr(), data.len()));
    let result = in_scope(rt, resource, ids, |rt| {
        let read = execute(rt, object, data)?;
        call(rt, object, callback::EXECUTE, &[read])
    });
    state(object).current = None;
    if result.is_err() {
        crate::errors::report_uncaught(rt);
    }
}

// ---------------------------------------------------------------------------
// The list of connections

/// Nanoseconds since some time before now.
fn now() -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    // A second ahead, so that no real time is 0.
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as u64
        + 1_000_000_000
}

fn enter_list(object: Object, is_active: bool) {
    let parser = state(object);
    let key = (parser.message_start, parser.number);
    if let Some(mut lists) = parser.list.and_then(|list| list.data::<Connections>()) {
        lists.all.insert(key, object);
        if is_active {
            lists.active.insert(key, object);
        }
    }
}
/// Must come before the time changes, by which it is found.
fn leave_list(object: Object) {
    let parser = state(object);
    let key = (parser.message_start, parser.number);
    if let Some(mut lists) = parser.list.and_then(|list| list.data::<Connections>()) {
        lists.all.remove(&key);
        lists.active.remove(&key);
    }
}

fn new_list(rt: &mut Runtime, args: &Args) -> Result {
    let proto = crate::support::new_target_prototype(rt, args)?;
    Ok(rt.new_native(Some(proto), Connections::default()).into())
}
fn select(rt: &mut Runtime, args: &Args, f: fn(&mut Connections) -> Vec<Object>) -> Result {
    let Some(mut lists) = args.this.as_object().and_then(|o| o.data::<Connections>()) else {
        return rt.throw_type("Illegal invocation");
    };
    // All of them stay in the list while the array is made.
    let found = f(&mut lists);
    let array = rt.new_array_from(&[]);
    for parser in found {
        push(rt, array, parser.into());
    }
    Ok(array.into())
}

/// (time for headers, time for requests), in milliseconds. Finds connections
/// that have taken longer, once each.
fn expired(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut lists) = args.this.as_object().and_then(|o| o.data::<Connections>()) else {
        return rt.throw_type("Illegal invocation");
    };
    let now = now();
    let deadline = |i| match number_arg(args, i) {
        ms if ms > 0.0 => now.saturating_sub((ms * 1e6) as u64),
        _ => 0,
    };
    let (headers, request) = (deadline(0), deadline(1));
    let late: Vec<(u64, u64)> = lists
        .active
        .range(..(headers.max(request), 0))
        .filter(|((start, _), parser)| {
            *start < request || *start < headers && !state(**parser).headers_completed
        })
        .map(|(key, _)| *key)
        .collect();
    let array = rt.new_array_from(&[]);
    for key in late {
        if let Some(parser) = lists.active.remove(&key) {
            push(rt, array, parser.into());
        }
    }
    Ok(array.into())
}
