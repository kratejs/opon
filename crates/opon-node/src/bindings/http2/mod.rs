//! `http2`: `Http2Session` and `Http2Stream` for `lib/internal/http2`, over
//! the protocol in `session.rs`.
//!
//! Nothing is sent at once: methods change the session and ask for [`work`]
//! in the next immediate, which hands events to JavaScript and sends all there
//! is in as few writes as possible.

mod hpack;
mod session;

use crate::async_hooks::call_back;
use crate::env::env;
use crate::stream::{self, Listener, Ops, Stream, Traced, Written};
use crate::support::{
    Binding, Shared, int_arg, methods, new_buffer, number_arg, object_arg, push, set, set_number,
    slice_of, string_arg,
};
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use hpack::Field;
use opon_vm::cell::Kind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::object::{Internal, NativeData};
use opon_vm::{Args, Object, Result, Runtime, Value};
use session::{Event, Limits, Padding, Session, Settings, lib_error};
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

pub static BINDING: Binding = Binding {
    name: "http2",
    init,
};

/// The functions of `setCallbackFunctions`, in their order.
#[derive(Clone, Copy)]
enum Callback {
    Error,
    Priority,
    Settings,
    Ping,
    Headers,
    FrameError,
    GoAway,
    AltSvc,
    Origin,
    Trailers,
    Close,
}

/// Places in `settingsBuffer`, with the numbers they have on the wire.
const SETTINGS: [(usize, u16); 7] = [(0, 1), (1, 2), (4, 3), (2, 4), (3, 5), (5, 6), (6, 8)];
const SETTINGS_FLAGS: usize = 7;
/// How many settings of other kinds follow, and then their numbers and values.
const CUSTOM_COUNT: usize = 8;
const MOST_CUSTOM: usize = 10;

/// Bits of the first of a session's `fields`, set for events with listeners.
const HAS_REMOTE_SETTINGS_LISTENERS: u8 = 1 << 0;
const REMOTE_SETTINGS_UP_TO_DATE: u8 = 1 << 1;
const HAS_PING_LISTENERS: u8 = 1 << 2;
const HAS_ALTSVC_LISTENERS: u8 = 1 << 3;

/// Options of `request` and `respond`.
const EMPTY_PAYLOAD: i32 = 1;
const GET_TRAILERS: i32 = 2;

/// About how much goes into one write.
const BATCH: usize = 64 << 10;

/// What all sessions share.
struct Shares {
    callbacks: Vec<Value>,
    session_state: Shared<f64>,
    stream_state: Shared<f64>,
    settings: Shared<u32>,
    options: Shared<u32>,
    stream_class: Object,
}
impl NativeData for Shares {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&self.callbacks);
        marker.values(&[
            self.session_state.array,
            self.stream_state.array,
            self.settings.array,
            self.options.array,
            self.stream_class.into(),
        ]);
    }
}
fn shares(rt: &Runtime) -> Internal<Shares> {
    rt.extension::<Shares>().expect("the binding is loaded")
}

struct Http2 {
    session: Session,
    /// The connection.
    socket: Option<Object>,
    /// Handles of streams, and how much of their data was received while they
    /// were not reading.
    streams: HashMap<u32, (Object, usize)>,
    /// Writes of streams that have not gone out: the stream and the request.
    writes: HashMap<u64, (Object, Object)>,
    next_token: u64,
    /// Those in the write that is under way.
    sending: Vec<u64>,
    is_writing: bool,
    is_scheduled: bool,
    is_working: bool,
    /// Events that wait for the write to end.
    late: Vec<Event>,
    pings: VecDeque<(Value, Instant)>,
    settings: VecDeque<(Value, Instant)>,
    most_pings: usize,
    most_settings: usize,
    fields: Shared<u8>,
    invalid_frames: u32,
    rejected_streams: u32,
    is_closed: bool,
    /// `ondone` is to be called after the write.
    done_after_write: bool,
    is_graceful: bool,
    /// The connection does not take any more.
    is_broken: bool,
    chunks_sent: u32,
}
impl WrapState for Http2 {
    fn trace(&self, marker: &mut Marker) {
        self.socket.iter().for_each(|&s| marker.value(s.into()));
        self.streams.values().for_each(|s| marker.value(s.0.into()));
        self.writes
            .values()
            .for_each(|w| marker.values(&[w.0.into(), w.1.into()]));
        self.pings
            .iter()
            .chain(&self.settings)
            .for_each(|p| marker.value(p.0));
        marker.value(self.fields.array);
    }
}
impl Http2 {
    /// A limit that JavaScript has put into `fields`.
    fn limit(&self, at: usize) -> u32 {
        u32::from_ne_bytes([0, 1, 2, 3].map(|i| self.fields.get(at + i)))
    }
    fn listens(&self, bit: u8) -> bool {
        self.fields.get(0) & bit != 0
    }
}
fn state<'a>(session: Object) -> &'a mut Http2 {
    wrap::state_of::<Http2>(session).expect("a session")
}
fn this<'a>(rt: &mut Runtime, args: &Args) -> Result<(Object, &'a mut Http2)> {
    let state = wrap::state::<Http2>(rt, args.this)?;
    Ok((args.this.as_object().expect("it has a state"), state))
}

// ---------------------------------------------------------------------------
// The binding

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    super::add_values(rt, target, "http2")?;
    if let Some(constants) = rt.get_str(target, "constants")?.as_object() {
        // These are for the library only, so programs do not see them listed.
        for (name, value) in [
            ("NGHTTP2_HCAT_REQUEST", 0),
            ("NGHTTP2_HCAT_RESPONSE", 1),
            ("NGHTTP2_HCAT_PUSH_RESPONSE", 2),
            ("NGHTTP2_HCAT_HEADERS", 3),
            ("NGHTTP2_NV_FLAG_NONE", 0),
            ("NGHTTP2_NV_FLAG_NO_INDEX", 1),
            ("NGHTTP2_ERR_DEFERRED", -508),
            ("NGHTTP2_ERR_NOMEM", -901),
            (
                "NGHTTP2_ERR_STREAM_ID_NOT_AVAILABLE",
                lib_error::STREAM_ID_NOT_AVAILABLE,
            ),
            ("NGHTTP2_ERR_INVALID_ARGUMENT", lib_error::INVALID_ARGUMENT),
            ("NGHTTP2_ERR_STREAM_CLOSED", lib_error::STREAM_CLOSED),
            ("STREAM_OPTION_EMPTY_PAYLOAD", EMPTY_PAYLOAD),
            ("STREAM_OPTION_GET_TRAILERS", GET_TRAILERS),
        ] {
            let key = rt.key(name);
            rt.put_own(constants, key, value.into(), opon_vm::shape::attr::HIDDEN);
        }
    }
    let stream_class = wrap::define_class(
        rt,
        target,
        "Http2Stream",
        Parent::Async,
        |rt, _| crate::support::illegal(rt),
        STREAM_METHODS,
    );
    stream::add_methods(rt, stream_class);
    wrap::define_class(
        rt,
        target,
        "Http2Session",
        Parent::Async,
        new_session,
        SESSION_METHODS,
    );
    let made = Shares {
        callbacks: vec![Value::UNDEFINED; 11],
        session_state: Shared::float64(rt, 9),
        stream_state: Shared::float64(rt, 6),
        settings: Shared::uint32(rt, CUSTOM_COUNT + 1 + 2 * MOST_CUSTOM),
        options: Shared::uint32(rt, 14),
        stream_class,
    };
    set(rt, target, "sessionState", made.session_state.array);
    set(rt, target, "streamState", made.stream_state.array);
    set(rt, target, "settingsBuffer", made.settings.array);
    set(rt, target, "optionsBuffer", made.options.array);
    let (stream_stats, session_stats) = (Shared::float64(rt, 6), Shared::float64(rt, 9));
    set(rt, target, "streamStats", stream_stats.array);
    set(rt, target, "sessionStats", session_stats.array);
    rt.set_extension(made);
    methods(
        rt,
        target,
        &[
            ("nghttp2ErrorString", |rt, args| {
                let text = error_text(int_arg(args, 0));
                Ok(rt.string_value(text))
            }),
            ("refreshDefaultSettings", |rt, _| {
                let shares = shares(rt);
                let defaults = Settings {
                    max_header_list_size: 65535,
                    ..Settings::INITIAL
                };
                fill_settings(&shares.settings, &defaults, &[]);
                shares.settings.set(SETTINGS_FLAGS, 0x7f);
                Ok(Value::UNDEFINED)
            }),
            ("packSettings", |rt, _| {
                let packed = session::pack_settings(&read_settings(&shares(rt).settings));
                Ok(new_buffer(rt, &packed)?.into())
            }),
            ("setCallbackFunctions", |rt, args| {
                shares(rt).callbacks = (0..11).map(|i| args.get(i)).collect();
                Ok(Value::UNDEFINED)
            }),
        ],
    );
    Ok(())
}

fn error_text(error: i32) -> &'static str {
    match error {
        0 => "Success",
        -501 => "Invalid argument",
        -502 => "Out of buffer space",
        -503 => "Unsupported SPDY version",
        -504 => "Operation would block",
        -505 => "Protocol error",
        -506 => "Invalid frame octets",
        -507 => "EOF",
        -508 => "Data transfer deferred",
        -509 => "No more Stream ID available",
        -510 => "Stream was already closed or invalid",
        -511 => "Stream is closing",
        -512 => "The transmission is not allowed for this stream",
        -513 => "Stream ID is invalid",
        -514 => "Invalid stream state",
        -515 => "Another DATA frame has already been deferred",
        -516 => "request HEADERS is not allowed",
        -517 => "GOAWAY has already been sent",
        -518 => "Invalid header block",
        -519 => "Invalid state",
        -521 => "The user callback function failed due to the temporal error",
        -522 => "The length of the frame is invalid",
        -523 => "Header compression/decompression error",
        -524 => "Flow control error",
        -525 => "Insufficient buffer size given to function",
        -526 => "Callback was paused by the application",
        -527 => "Too many inflight SETTINGS",
        -528 => "Server push is disabled by peer",
        -529 => "DATA or HEADERS frame has already been submitted for the stream",
        -530 => "The current session is closing",
        -531 => "Invalid HTTP header field was received",
        -532 => "Violation in HTTP messaging rule",
        -533 => "Stream was refused",
        -534 => "Internal error",
        -535 => "Cancel",
        -536 => {
            "When a local endpoint expects to receive SETTINGS frame, it receives an other type of frame"
        }
        -901 => "Out of memory",
        -902 => "The user callback function failed",
        -903 => "Received bad client magic byte string",
        -904 => "Flooding was detected in this HTTP/2 session, and it must be closed",
        _ => "Unknown error code",
    }
}

/// Settings that JavaScript has put into the buffer.
fn read_settings(buffer: &Shared<u32>) -> Vec<(u16, u32)> {
    let flags = buffer.get(SETTINGS_FLAGS);
    let known = SETTINGS
        .iter()
        .filter(|(i, _)| flags & 1 << i != 0)
        .map(|&(i, id)| (id, buffer.get(i)));
    let count = (buffer.get(CUSTOM_COUNT) as usize).min(MOST_CUSTOM);
    let at = |i: usize| CUSTOM_COUNT + 1 + 2 * i;
    known
        .chain((0..count).map(|i| (buffer.get(at(i)) as u16, buffer.get(at(i) + 1))))
        .collect()
}
fn fill_settings(buffer: &Shared<u32>, settings: &Settings, custom: &[(u16, u32)]) {
    let values = [
        settings.header_table_size,
        settings.enable_push,
        settings.initial_window_size,
        settings.max_frame_size,
        settings.max_concurrent_streams,
        settings.max_header_list_size,
        settings.enable_connect_protocol,
    ];
    values
        .iter()
        .enumerate()
        .for_each(|(i, &value)| buffer.set(i, value));
    let count = custom.len().min(MOST_CUSTOM);
    buffer.set(CUSTOM_COUNT, count as u32);
    for (i, &(id, value)) in custom[..count].iter().enumerate() {
        buffer.set(CUSTOM_COUNT + 1 + 2 * i, id as u32);
        buffer.set(CUSTOM_COUNT + 2 + 2 * i, value);
    }
}

// ---------------------------------------------------------------------------
// Sessions

/// 0 makes a server, 1 a client. The options are in their buffer.
fn new_session(rt: &mut Runtime, args: &Args) -> Result {
    let is_server = int_arg(args, 0) == 0;
    let shares = shares(rt);
    let flags = shares.options.get(13);
    let option = |i: usize| (flags & 1 << i != 0).then(|| shares.options.get(i));
    let defaults = Limits::default();
    let limits = Limits {
        header_table: option(0).map_or(defaults.header_table, |n| n as usize),
        reserved_streams: option(1).map_or(defaults.reserved_streams, |n| n as usize),
        send_header_block: option(2).map_or(defaults.send_header_block, |n| n as usize),
        peer_streams: option(3).unwrap_or(defaults.peer_streams),
        // Fewer than a request must have make no sense.
        header_pairs: option(5)
            .map_or(defaults.header_pairs, |n| n as usize)
            .max(if is_server { 4 } else { 1 }),
        memory: option(8).map_or(defaults.memory, |n| n as usize * 1_000_000),
        settings: option(9).map_or(defaults.settings, |n| n as usize),
        reset_rate: option(10).map_or(defaults.reset_rate, |n| n as f64),
        reset_burst: option(11).map_or(defaults.reset_burst, |n| n as f64),
        allow_padding_of_values: option(12) == Some(1),
    };
    let padding = match option(4) {
        Some(1) => Padding::Aligned,
        Some(2) => Padding::Most,
        _ => Padding::None,
    };
    let mut session = Session::new(is_server, limits, padding);
    let custom = (shares.settings.get(CUSTOM_COUNT) as usize).min(MOST_CUSTOM);
    session.remote_custom = (0..custom)
        .map(|i| (shares.settings.get(CUSTOM_COUNT + 1 + 2 * i) as u16, None))
        .collect();
    let fields = Shared::uint8(rt, 12);
    for (at, value) in [(4, 1000u32), (8, 100)] {
        value
            .to_ne_bytes()
            .iter()
            .enumerate()
            .for_each(|(i, &byte)| fields.set(at + i, byte));
    }
    let array = fields.array;
    let state = Http2 {
        session,
        socket: None,
        streams: HashMap::new(),
        writes: HashMap::new(),
        next_token: 0,
        sending: Vec::new(),
        is_writing: false,
        is_scheduled: false,
        is_working: false,
        late: Vec::new(),
        pings: VecDeque::new(),
        settings: VecDeque::new(),
        most_pings: option(6).map_or(10, |n| n as usize),
        most_settings: option(7).map_or(10, |n| n as usize),
        fields,
        invalid_frames: 0,
        rejected_streams: 0,
        is_closed: false,
        done_after_write: false,
        is_graceful: false,
        is_broken: false,
        chunks_sent: 0,
    };
    let object = wrap::construct_request(rt, args, "HTTP2SESSION", state)?;
    set(rt, object.as_object().expect("just made"), "fields", array);
    Ok(object)
}

const SESSION_METHODS: &[(&str, NativeFn)] = &[
    ("consume", |rt, args| {
        let (object, http2) = this(rt, args)?;
        let socket = object_arg(rt, args, 0)?;
        wrap::state::<Stream>(rt, socket.into())?.listener = Some(Listener {
            owner: object,
            read: on_read,
            closed: |_, session, _| state(session).socket = None,
        });
        http2.socket = Some(socket);
        stream::read_start(rt, socket);
        schedule(rt, object);
        Ok(Value::UNDEFINED)
    }),
    // What had arrived before the session was there.
    ("receive", |rt, args| {
        let (object, _) = this(rt, args)?;
        if let Some(bytes) = slice_of(args.get(0)) {
            state(object).session.receive(bytes);
            schedule(rt, object);
        }
        Ok(Value::UNDEFINED)
    }),
    ("destroy", |rt, args| {
        let (object, http2) = this(rt, args)?;
        if http2.is_closed {
            return Ok(Value::UNDEFINED);
        }
        if !crate::support::bool_arg(args, 1) {
            http2.session.terminate(int_arg(args, 0) as u32);
            send(rt, object);
        }
        let http2 = state(object);
        http2.is_closed = true;
        http2.done_after_write = http2.is_writing;
        env(rt)
            .event_loop
            .add_immediate(object.into(), |rt, session| {
                let session = session.as_object().expect("a session");
                // Nobody will answer these any more.
                while let Some((callback, _)) = state(session).pings.pop_front() {
                    call(
                        rt,
                        session,
                        callback,
                        &[false.into(), 0.0.into(), Value::UNDEFINED],
                    );
                }
                while let Some((callback, _)) = state(session).settings.pop_front() {
                    call(rt, session, callback, &[false.into(), 0.0.into()]);
                }
                if !state(session).done_after_write {
                    wrap::call(rt, session, "ondone", &[]);
                }
            });
        Ok(Value::UNDEFINED)
    }),
    ("goaway", |rt, args| {
        let (object, http2) = this(rt, args)?;
        let data = slice_of(args.get(2))
            .map(|b| b.to_vec())
            .unwrap_or_default();
        let last = number_arg(args, 1).max(0.0) as u32;
        http2
            .session
            .submit_go_away(int_arg(args, 0) as u32, last, &data);
        schedule(rt, object);
        Ok(Value::UNDEFINED)
    }),
    ("setGracefulClose", |rt, args| {
        let (object, http2) = this(rt, args)?;
        http2.is_graceful = true;
        schedule(rt, object);
        Ok(Value::UNDEFINED)
    }),
    ("hasPendingData", |rt, args| {
        let http2 = this(rt, args)?.1;
        Ok((http2.is_writing || http2.session.wants_write()).into())
    }),
    ("settings", |rt, args| {
        let (object, http2) = this(rt, args)?;
        if http2.settings.len() >= http2.most_settings {
            return Ok(false.into());
        }
        let entries = read_settings(&shares(rt).settings);
        for &(id, value) in entries
            .iter()
            .filter(|e| !SETTINGS.iter().any(|s| s.1 == e.0))
        {
            http2.session.local_custom.retain(|c| c.0 != id);
            http2.session.local_custom.push((id, value));
        }
        http2.session.submit_settings(entries);
        http2.settings.push_back((args.get(0), Instant::now()));
        schedule(rt, object);
        Ok(true.into())
    }),
    ("ping", |rt, args| {
        let (object, http2) = this(rt, args)?;
        let payload = slice_of(args.get(0)).and_then(|b| <[u8; 8]>::try_from(&*b).ok());
        let callback = args.get(1);
        if http2.pings.len() >= http2.most_pings {
            call(
                rt,
                object,
                callback,
                &[false.into(), 0.0.into(), args.get(0)],
            );
            return Ok(false.into());
        }
        let payload = payload.unwrap_or_else(|| {
            env(rt).started.elapsed().as_nanos().to_be_bytes()[8..]
                .try_into()
                .expect("8 bytes")
        });
        http2.session.submit_ping(payload);
        http2.pings.push_back((callback, Instant::now()));
        schedule(rt, object);
        Ok(true.into())
    }),
    ("request", |rt, args| {
        // (header fields, options, parent, weight, exclusive)
        let (object, http2) = this(rt, args)?;
        let fields = fields_arg(rt, args, 0)?;
        let options = int_arg(args, 1);
        let (end, trailers) = (options & EMPTY_PAYLOAD != 0, options & GET_TRAILERS != 0);
        match http2
            .session
            .request(fields, end, trailers, int_arg(args, 2) as u32)
        {
            Ok(id) => {
                schedule(rt, object);
                Ok(new_stream(rt, object, id).into())
            }
            Err(error) => Ok(error.into()),
        }
    }),
    ("setNextStreamID", |rt, args| {
        let session = &mut this(rt, args)?.1.session;
        let id = number_arg(args, 0) as u32;
        let is_valid =
            id >= session.next_id && id % 2 == session.next_id % 2 && id <= i32::MAX as u32;
        if is_valid {
            session.next_id = id;
        }
        Ok(is_valid.into())
    }),
    ("setLocalWindowSize", |rt, args| {
        let (object, http2) = this(rt, args)?;
        http2.session.set_local_window_size(int_arg(args, 0));
        schedule(rt, object);
        Ok(Value::int(0))
    }),
    ("updateChunksSent", |rt, args| {
        let (object, http2) = this(rt, args)?;
        let count = http2.chunks_sent;
        set_number(rt, object, "chunksSentSinceLastWrite", count as f64);
        Ok(Value::number(count as f64))
    }),
    ("refreshState", |rt, args| {
        let http2 = this(rt, args)?.1;
        let shares = shares(rt);
        http2
            .session
            .state()
            .iter()
            .enumerate()
            .for_each(|(i, &n)| shares.session_state.set(i, n));
        Ok(Value::UNDEFINED)
    }),
    ("localSettings", |rt, args| {
        let session = &this(rt, args)?.1.session;
        fill_settings(&shares(rt).settings, &session.local, &session.local_custom);
        Ok(Value::UNDEFINED)
    }),
    ("remoteSettings", |rt, args| {
        let session = &this(rt, args)?.1.session;
        let custom: Vec<_> = session
            .remote_custom
            .iter()
            .filter_map(|c| Some((c.0, c.1?)))
            .collect();
        fill_settings(&shares(rt).settings, &session.remote, &custom);
        Ok(Value::UNDEFINED)
    }),
    ("altsvc", |rt, args| {
        let (object, http2) = this(rt, args)?;
        let (origin, value) = (string_arg(rt, args, 1)?, string_arg(rt, args, 2)?);
        let id = number_arg(args, 0) as u32;
        // It is for a stream or an origin, and no answer to a client's.
        if http2.session.is_server
            && origin.len() + value.len() <= 16382
            && (id == 0) != origin.is_empty()
        {
            http2
                .session
                .submit_alt_svc(id, origin.as_bytes(), value.as_bytes());
            schedule(rt, object);
        }
        Ok(Value::UNDEFINED)
    }),
    ("origin", |rt, args| {
        // Each ends with a zero.
        let (object, http2) = this(rt, args)?;
        let origins = string_arg(rt, args, 0)?;
        let list: Vec<&[u8]> = origins.split_terminator('\0').map(str::as_bytes).collect();
        if http2.session.is_server {
            http2.session.submit_origins(&list);
            schedule(rt, object);
        }
        Ok(Value::UNDEFINED)
    }),
];

/// Header fields as `[string, count]`: name, zero, value, zero, and a byte
/// that is 1 for those that must not be kept.
fn fields_arg(rt: &mut Runtime, args: &Args, i: usize) -> Result<Vec<Field>> {
    let list = object_arg(rt, args, i)?;
    let text = rt.get_index(list, 0)?;
    let text = rt.to_string(text)?;
    let bytes = crate::encoding::encode(text, crate::encoding::Encoding::Latin1);
    let mut fields = Vec::new();
    let mut rest = &bytes[..];
    while !rest.is_empty() {
        let end_of = |bytes: &[u8]| bytes.iter().position(|&b| b == 0);
        let parts = end_of(rest).and_then(|name| {
            let after = &rest[name + 1..];
            let value = end_of(after)?;
            let flags = *after.get(value + 1)?;
            Some((&rest[..name], &after[..value], flags, &after[value + 2..]))
        });
        let Some((name, value, flags, after)) = parts else {
            return rt.throw_type("malformed list of header fields");
        };
        fields.push(Field {
            name: name.to_vec(),
            value: value.to_vec(),
            is_sensitive: flags & 1 != 0,
        });
        rest = after;
    }
    Ok(fields)
}

fn call(rt: &mut Runtime, this: Object, function: Value, args: &[Value]) -> Option<Value> {
    if !is_callable(function) {
        return None;
    }
    let ids = wrap::data(this)?.ids;
    call_back(rt, this, function, args, ids)
}
fn notify(rt: &mut Runtime, this: Object, callback: Callback, args: &[Value]) -> Option<Value> {
    let function = shares(rt).callbacks[callback as usize];
    call(rt, this, function, args)
}

fn on_read(
    rt: &mut Runtime,
    session: Object,
    socket: Object,
    data: std::result::Result<&[u8], i32>,
) {
    match data {
        Ok(_) if state(session).is_closed => {}
        Ok(bytes) => {
            state(session).session.receive(bytes);
            work(rt, session);
        }
        // The socket deals with its end.
        Err(error) => stream::emit_read(rt, socket, error, Value::UNDEFINED),
    }
}

/// Has the session go on soon.
fn schedule(rt: &mut Runtime, session: Object) {
    let http2 = state(session);
    if !http2.is_scheduled && !http2.is_working {
        http2.is_scheduled = true;
        env(rt)
            .event_loop
            .add_immediate(session.into(), |rt, session| {
                let session = session.as_object().expect("a session");
                state(session).is_scheduled = false;
                work(rt, session);
            });
    }
}

/// Tells JavaScript what has happened and sends what there is, until neither
/// leads to more.
fn work(rt: &mut Runtime, session: Object) {
    if std::mem::replace(&mut state(session).is_working, true) {
        return;
    }
    loop {
        while !state(session).is_closed {
            let Some(event) = state(session).session.next_event() else {
                break;
            };
            tell(rt, session, event);
        }
        if state(session).is_closed {
            break;
        }
        send(rt, session);
        if !state(session).session.has_events() {
            break;
        }
    }
    let http2 = state(session);
    http2.is_working = false;
    if http2.is_graceful && !http2.is_closed && !http2.is_writing && http2.session.is_finished() {
        wrap::call(rt, session, "ongracefulclosecomplete", &[]);
    }
}

/// Writes to the connection, as long as that takes it at once.
fn send(rt: &mut Runtime, session: Object) {
    loop {
        let http2 = state(session);
        let Some(socket) = http2
            .socket
            .filter(|_| !http2.is_writing && !http2.is_broken)
        else {
            return;
        };
        let mut out = Vec::new();
        let done = http2.session.collect(&mut out, BATCH);
        if out.is_empty() {
            return sent(rt, session, &done, 0);
        }
        http2.chunks_sent = http2.chunks_sent.wrapping_add(1);
        // Set before: the write may be over, and have called back, when the
        // call returns.
        http2.is_writing = true;
        http2.sending = done;
        let written = stream::write_native(rt, socket, &[&out], session, |rt, session, status| {
            write_ended(rt, session, status);
            work(rt, session);
        });
        match written {
            Written::Later(_) => return,
            Written::Done => write_ended(rt, session, 0),
            Written::Failed(error) => {
                state(session).is_broken = true;
                return write_ended(rt, session, error);
            }
        }
    }
}
fn write_ended(rt: &mut Runtime, session: Object, status: i32) {
    let http2 = state(session);
    http2.is_writing = false;
    let done = std::mem::take(&mut http2.sending);
    sent(rt, session, &done, status);
    for event in std::mem::take(&mut state(session).late) {
        tell(rt, session, event);
    }
    if std::mem::take(&mut state(session).done_after_write) {
        wrap::call(rt, session, "ondone", &[]);
    }
}
/// Ends the writes of streams that have gone out.
fn sent(rt: &mut Runtime, session: Object, tokens: &[u64], status: i32) {
    for token in tokens {
        // Taken out one by one: what is in the table stays alive.
        if let Some((stream, request)) = state(session).writes.remove(token) {
            stream::finish_request(rt, stream, request, status);
        }
    }
}

fn handle_of(session: Object, id: u32) -> Option<Object> {
    state(session).streams.get(&id).map(|s| s.0)
}

fn tell(rt: &mut Runtime, session: Object, event: Event) {
    let http2 = state(session);
    if http2.is_closed {
        return;
    }
    let number = |n: u32| Value::number(n as f64);
    match event {
        Event::Headers {
            id,
            category,
            flags,
            fields,
        } => {
            let handle = match handle_of(session, id) {
                Some(handle) => handle,
                None if category == session::category::REQUEST => {
                    http2.rejected_streams = 0;
                    new_stream(rt, session, id)
                }
                // Destroyed by the program.
                None => return,
            };
            let (list, sensitive) = (rt.new_array_from(&[]), rt.new_array_from(&[]));
            for field in &fields {
                let (name, value) = (rt.new_latin1(&field.name), rt.new_latin1(&field.value));
                push(rt, list, name.into());
                push(rt, list, value.into());
                if field.is_sensitive {
                    push(rt, sensitive, name.into());
                }
            }
            let args = [
                handle.into(),
                number(id),
                category.into(),
                Value::int(flags as i32),
                list.into(),
                sensitive.into(),
            ];
            notify(rt, session, Callback::Headers, &args);
        }
        Event::Data { id, bytes } => {
            let Some(handle) = handle_of(session, id) else {
                // Nobody wants it, but the peer may go on.
                return http2.session.consume(id, bytes.len());
            };
            stream::deliver(rt, handle, Ok(&bytes));
            let is_reading = wrap::state_of::<Stream>(handle).is_some_and(|s| s.is_reading);
            let http2 = state(session);
            if is_reading {
                http2.session.consume(id, bytes.len());
            } else if let Some(stream) = http2.streams.get_mut(&id) {
                stream.1 += bytes.len();
            }
        }
        Event::End { id } => {
            if let Some(handle) = handle_of(session, id) {
                stream::deliver(rt, handle, Err(uv::EOF));
            }
        }
        Event::EmptyData { .. } | Event::Invalid => {
            http2.invalid_frames += 1;
            if http2.invalid_frames > http2.limit(4) {
                break_down(
                    rt,
                    session,
                    lib_error::CALLBACK_FAILURE,
                    Some("ERR_HTTP2_TOO_MANY_INVALID_FRAMES"),
                );
            }
        }
        Event::Rejected => {
            http2.rejected_streams += 1;
            if http2.rejected_streams > http2.limit(8) {
                break_down(rt, session, lib_error::CALLBACK_FAILURE, None);
            }
        }
        Event::Priority {
            id,
            parent,
            weight,
            exclusive,
        } => {
            if http2.fields.get(1) > 0 {
                let args = [number(id), number(parent), weight.into(), exclusive.into()];
                notify(rt, session, Callback::Priority, &args);
            }
        }
        Event::Settings => {
            http2
                .fields
                .set(0, http2.fields.get(0) & !REMOTE_SETTINGS_UP_TO_DATE);
            if http2.listens(HAS_REMOTE_SETTINGS_LISTENERS) {
                notify(rt, session, Callback::Settings, &[]);
            }
        }
        Event::SettingsAcknowledged => {
            if let Some((callback, at)) = http2.settings.pop_front() {
                let duration = at.elapsed().as_secs_f64() * 1e3;
                call(rt, session, callback, &[true.into(), duration.into()]);
            }
        }
        Event::Ping(payload) => {
            if http2.listens(HAS_PING_LISTENERS) {
                with_buffer(rt, &payload, |rt, payload| {
                    notify(rt, session, Callback::Ping, &[payload]);
                });
            }
        }
        Event::PingAcknowledged(payload) => match http2.pings.pop_front() {
            Some((callback, at)) => {
                let duration = at.elapsed().as_secs_f64() * 1e3;
                with_buffer(rt, &payload, |rt, payload| {
                    call(
                        rt,
                        session,
                        callback,
                        &[true.into(), duration.into(), payload],
                    );
                });
            }
            None => break_down(rt, session, lib_error::PROTO, None),
        },
        Event::GoAway { code, last, data } => {
            let numbers = [number(code), number(last)];
            if data.is_empty() {
                notify(
                    rt,
                    session,
                    Callback::GoAway,
                    &[numbers[0], numbers[1], Value::UNDEFINED],
                );
            } else {
                with_buffer(rt, &data, |rt, data| {
                    notify(
                        rt,
                        session,
                        Callback::GoAway,
                        &[numbers[0], numbers[1], data],
                    );
                });
            }
        }
        Event::AltSvc { id, origin, value } => {
            if http2.listens(HAS_ALTSVC_LISTENERS) {
                let args = [
                    number(id),
                    rt.new_latin1(&origin).into(),
                    rt.new_latin1(&value).into(),
                ];
                notify(rt, session, Callback::AltSvc, &args);
            }
        }
        Event::Origins(origins) => {
            let list = rt.new_array_from(&[]);
            for origin in &origins {
                let origin = rt.new_latin1(origin);
                push(rt, list, origin.into());
            }
            notify(rt, session, Callback::Origin, &[list.into()]);
        }
        Event::WantTrailers { id } => {
            if let Some(handle) = handle_of(session, id) {
                notify(rt, handle, Callback::Trailers, &[]);
            }
        }
        // Its last data is still on the way out; the program would take its
        // writes for lost.
        Event::Closed { code: 0, .. } if http2.is_writing => http2.late.push(event),
        Event::Closed { id, code, by_peer } => {
            let Some(handle) = handle_of(session, id) else {
                return;
            };
            let answer = notify(rt, handle, Callback::Close, &[number(code), by_peer.into()]);
            if answer.is_none_or(|a| a.is_bool() && !a.as_bool()) {
                // Nobody on the other side of it.
                destroy_stream(rt, handle);
            }
        }
        Event::NotSent { id, kind, code } => {
            notify(
                rt,
                session,
                Callback::FrameError,
                &[number(id), Value::int(kind as i32), number(code)],
            );
        }
        Event::Broken(reason) => break_down(rt, session, reason, None),
    }
}
/// The connection cannot go on.
fn break_down(rt: &mut Runtime, session: Object, reason: i32, code: Option<&str>) {
    // What there is to say goes out before the program closes it.
    send(rt, session);
    let code = code.map_or(Value::UNDEFINED, |code| rt.string_value(code));
    notify(rt, session, Callback::Error, &[reason.into(), code]);
}
fn with_buffer(rt: &mut Runtime, bytes: &[u8], f: impl FnOnce(&mut Runtime, Value)) {
    match new_buffer(rt, bytes) {
        Ok(buffer) => f(rt, buffer.into()),
        Err(_) => crate::errors::report_uncaught(rt),
    }
}

// ---------------------------------------------------------------------------
// Streams

const OPS: Ops = Ops {
    read_start: |rt, handle| {
        if let Some((session, id)) = link(handle) {
            // What came while it was stopped counts as read only now.
            let http2 = state(session);
            let held = http2
                .streams
                .get_mut(&id)
                .map_or(0, |s| std::mem::take(&mut s.1));
            if held > 0 {
                http2.session.consume(id, held);
                schedule(rt, session);
            }
        }
        0
    },
    read_stop: |_, _| 0,
    write: |rt, handle, given, chunks| {
        let Some((session, id)) = link(handle) else {
            return Written::Failed(uv::EOF);
        };
        let http2 = state(session);
        let token = http2.next_token;
        if http2.is_closed || !http2.session.write(id, chunks.concat(), token) {
            return Written::Failed(uv::EOF);
        }
        http2.next_token += 1;
        let request = stream::write_request(rt, given);
        state(session).writes.insert(token, (handle, request));
        schedule(rt, session);
        Written::Later(request)
    },
    shutdown: |rt, handle, _| {
        let Some((session, id)) = link(handle) else {
            return -libc::EPIPE;
        };
        state(session).session.end(id);
        schedule(rt, session);
        // Done: the end goes out with or after the last data.
        1
    },
};

fn new_stream(rt: &mut Runtime, session: Object, id: u32) -> Object {
    let class = shares(rt).stream_class;
    let link = Traced(vec![session.into(), Value::number(id as f64)]);
    let trigger = wrap::data(session).expect("a session").ids.id;
    let handle = crate::async_hooks::with_trigger(rt, trigger, |rt| {
        wrap::new_request(rt, class, "HTTP2STREAM", Stream::with_ops(OPS, link))
    });
    state(session).streams.insert(id, (handle, 0));
    handle
}
/// The session and number of a stream that is not destroyed.
fn link(handle: Object) -> Option<(Object, u32)> {
    let link = wrap::state_of::<Stream>(handle)?
        .extra
        .downcast_ref::<Traced>()?;
    Some((
        link.0.first()?.as_object()?,
        link.0.get(1)?.as_number() as u32,
    ))
}

fn destroy_stream(rt: &mut Runtime, handle: Object) {
    let Some((session, id)) = link(handle) else {
        return;
    };
    let stream = wrap::state_of::<Stream>(handle).expect("it has a link");
    stream.extra = Box::new(Traced(Vec::new()));
    if let Some(listener) = stream.listener.take() {
        (listener.closed)(rt, listener.owner, handle);
    }
    state(session).streams.remove(&id);
    // Writes that have not gone out never will. This may be called in the
    // middle of one, so it is told later.
    let list = Traced(vec![session.into(), handle.into()]);
    let pair = rt.new_array_from(&list.0);
    env(rt).event_loop.add_immediate(pair.into(), |rt, pair| {
        let pair = pair.as_object().expect("an array").elements();
        let (Some(session), Some(handle)) = (pair[0].as_object(), pair[1].as_object()) else {
            return;
        };
        let http2 = state(session);
        let lost: Vec<u64> = http2
            .writes
            .iter()
            .filter(|(token, write)| write.0 == handle && !http2.sending.contains(token))
            .map(|(token, _)| *token)
            .collect();
        sent(rt, session, &lost, uv::ECANCELED);
    });
}

/// The session and number of the receiver; `None` once it is destroyed.
fn this_stream(rt: &mut Runtime, args: &Args) -> Result<Option<(Object, u32)>> {
    let handle = stream::this(rt, args)?;
    Ok(link(handle))
}

const STREAM_METHODS: &[(&str, NativeFn)] = &[
    ("id", |rt, args| {
        let id = this_stream(rt, args)?.map_or(-1.0, |(_, id)| id as f64);
        Ok(Value::number(id))
    }),
    ("destroy", |rt, args| {
        let handle = stream::this(rt, args)?;
        destroy_stream(rt, handle);
        Ok(Value::UNDEFINED)
    }),
    // Priorities are no longer part of the protocol (RFC 9113, 5.3).
    ("priority", |_, _| Ok(Value::UNDEFINED)),
    ("respond", |rt, args| {
        let fields = fields_arg(rt, args, 0)?;
        let options = int_arg(args, 1);
        submit(rt, args, |session, id| {
            session.respond(
                id,
                &fields,
                options & EMPTY_PAYLOAD != 0,
                options & GET_TRAILERS != 0,
            )
        })
    }),
    ("info", |rt, args| {
        let fields = fields_arg(rt, args, 0)?;
        submit(rt, args, |session, id| {
            session.submit_headers(id, &fields, false)
        })
    }),
    ("trailers", |rt, args| {
        let fields = fields_arg(rt, args, 0)?;
        submit(rt, args, |session, id| {
            session.submit_headers(id, &fields, true)
        })
    }),
    ("pushPromise", |rt, args| {
        let fields = fields_arg(rt, args, 0)?;
        let Some((session, id)) = this_stream(rt, args)? else {
            return Ok(lib_error::STREAM_CLOSED.into());
        };
        match state(session).session.push_promise(id, &fields) {
            Ok(promised) => {
                schedule(rt, session);
                Ok(new_stream(rt, session, promised).into())
            }
            Err(error) => Ok(error.into()),
        }
    }),
    ("rstStream", |rt, args| {
        let code = number_arg(args, 0) as u32;
        if let Some((session, id)) = this_stream(rt, args)? {
            // What was written before goes out before, if it can.
            if !state(session).is_working {
                send(rt, session);
            }
            state(session).session.reset(id, code);
            schedule(rt, session);
        }
        Ok(Value::UNDEFINED)
    }),
    ("refreshState", |rt, args| {
        let shares = shares(rt);
        if let Some((session, id)) = this_stream(rt, args)? {
            let values = state(session).session.stream_state(id);
            values
                .iter()
                .enumerate()
                .for_each(|(i, &n)| shares.stream_state.set(i, n));
        }
        Ok(Value::UNDEFINED)
    }),
];

fn submit(rt: &mut Runtime, args: &Args, f: impl FnOnce(&mut Session, u32) -> i32) -> Result {
    let Some((session, id)) = this_stream(rt, args)? else {
        return Ok(lib_error::STREAM_CLOSED.into());
    };
    let error = f(&mut state(session).session, id);
    schedule(rt, session);
    Ok(error.into())
}
