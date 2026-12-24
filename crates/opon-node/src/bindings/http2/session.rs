//! One connection of HTTP/2 (RFC 9113), without input and output or
//! JavaScript: bytes go in, events and bytes come out. It takes the place of
//! nghttp2 and behaves like it where a program can tell.
//!
//! The peer is not trusted. Whatever it can make us keep or do has a limit:
//! streams, header fields, queued answers, resets, invalid frames.

use super::hpack::{Decoder, Encoder, Field};
use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

pub const MAGIC: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

mod frame {
    pub const DATA: u8 = 0;
    pub const HEADERS: u8 = 1;
    pub const PRIORITY: u8 = 2;
    pub const RST_STREAM: u8 = 3;
    pub const SETTINGS: u8 = 4;
    pub const PUSH_PROMISE: u8 = 5;
    pub const PING: u8 = 6;
    pub const GOAWAY: u8 = 7;
    pub const WINDOW_UPDATE: u8 = 8;
    pub const CONTINUATION: u8 = 9;
    pub const ALTSVC: u8 = 10;
    pub const ORIGIN: u8 = 12;
}
pub mod flag {
    pub const END_STREAM: u8 = 1;
    pub const ACK: u8 = 1;
    pub const END_HEADERS: u8 = 4;
    pub const PADDED: u8 = 8;
    pub const PRIORITY: u8 = 32;
}
/// Codes that go over the wire.
pub mod code {
    pub const NO_ERROR: u32 = 0;
    pub const PROTOCOL_ERROR: u32 = 1;
    pub const INTERNAL_ERROR: u32 = 2;
    pub const FLOW_CONTROL_ERROR: u32 = 3;
    pub const STREAM_CLOSED: u32 = 5;
    pub const FRAME_SIZE_ERROR: u32 = 6;
    pub const REFUSED_STREAM: u32 = 7;
    pub const CANCEL: u32 = 8;
    pub const COMPRESSION_ERROR: u32 = 9;
    pub const ENHANCE_YOUR_CALM: u32 = 11;
}
/// nghttp2's own numbers for errors, which programs see.
pub mod lib_error {
    pub const INVALID_ARGUMENT: i32 = -501;
    pub const PROTO: i32 = -505;
    pub const STREAM_ID_NOT_AVAILABLE: i32 = -509;
    pub const STREAM_CLOSED: i32 = -510;
    pub const INVALID_STREAM_STATE: i32 = -514;
    pub const FRAME_SIZE_ERROR: i32 = -522;
    pub const HEADER_COMP: i32 = -523;
    pub const FLOW_CONTROL: i32 = -524;
    pub const CALLBACK_FAILURE: i32 = -902;
    pub const BAD_CLIENT_MAGIC: i32 = -903;
    pub const FLOODED: i32 = -904;
}

/// What a block of header fields is.
pub mod category {
    pub const REQUEST: i32 = 0;
    pub const RESPONSE: i32 = 1;
    pub const PUSH_RESPONSE: i32 = 2;
    pub const HEADERS: i32 = 3;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Settings {
    pub header_table_size: u32,
    pub enable_push: u32,
    pub max_concurrent_streams: u32,
    pub initial_window_size: u32,
    pub max_frame_size: u32,
    pub max_header_list_size: u32,
    pub enable_connect_protocol: u32,
}
impl Settings {
    /// What holds until somebody says otherwise (6.5.2).
    pub const INITIAL: Settings = Settings {
        header_table_size: 4096,
        enable_push: 1,
        max_concurrent_streams: u32::MAX,
        initial_window_size: 65535,
        max_frame_size: 16384,
        max_header_list_size: u32::MAX,
        enable_connect_protocol: 0,
    };
    fn set(&mut self, id: u16, value: u32) {
        match id {
            1 => self.header_table_size = value,
            2 => self.enable_push = value,
            3 => self.max_concurrent_streams = value,
            4 => self.initial_window_size = value,
            5 => self.max_frame_size = value,
            6 => self.max_header_list_size = value,
            8 => self.enable_connect_protocol = value,
            _ => {}
        }
    }
}

pub struct Limits {
    pub header_table: usize,
    pub header_pairs: usize,
    pub reserved_streams: usize,
    pub send_header_block: usize,
    /// How many of our streams there may be until the peer has said it.
    pub peer_streams: u32,
    pub settings: usize,
    /// Bytes that all of it may take.
    pub memory: usize,
    /// Resets per second in the long run, and at once.
    pub reset_rate: f64,
    pub reset_burst: f64,
    /// Whether values may begin or end with spaces.
    pub allow_padding_of_values: bool,
}
impl Default for Limits {
    fn default() -> Limits {
        Limits {
            header_table: 4096,
            header_pairs: 128,
            reserved_streams: 200,
            send_header_block: 65536,
            peer_streams: 100,
            settings: 32,
            memory: 10_000_000,
            reset_rate: 33.0,
            reset_burst: 1000.0,
            allow_padding_of_values: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Padding {
    None,
    Aligned,
    Most,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Headers {
        id: u32,
        category: i32,
        flags: u8,
        fields: Vec<Field>,
    },
    Data {
        id: u32,
        bytes: Vec<u8>,
    },
    /// A frame that does nothing but cost time.
    EmptyData {
        id: u32,
    },
    /// The peer is done with the stream.
    End {
        id: u32,
    },
    Priority {
        id: u32,
        parent: u32,
        weight: i32,
        exclusive: bool,
    },
    Settings,
    SettingsAcknowledged,
    Ping([u8; 8]),
    PingAcknowledged([u8; 8]),
    GoAway {
        code: u32,
        last: u32,
        data: Vec<u8>,
    },
    AltSvc {
        id: u32,
        origin: Vec<u8>,
        value: Vec<u8>,
    },
    Origins(Vec<Vec<u8>>),
    /// All data is sent; the trailing fields may follow.
    WantTrailers {
        id: u32,
    },
    Closed {
        id: u32,
        code: u32,
        by_peer: bool,
    },
    /// A frame of ours could not be sent.
    NotSent {
        id: u32,
        kind: u8,
        code: u32,
    },
    /// A frame that made no sense; the stream it was for is reset.
    Invalid,
    /// A stream was turned away because there is too much already.
    Rejected,
    /// The connection cannot go on, for a reason of nghttp2's.
    Broken(i32),
}

struct Chunk {
    data: Vec<u8>,
    at: usize,
    token: u64,
}

/// What is known about a message, to check it (8.1.1).
#[derive(Default)]
struct Message {
    has_begun: bool,
    /// Its final header fields were there, so others are trailers.
    is_final: bool,
    content_length: Option<u64>,
    received: u64,
    /// The answer to it has no body, whatever `content-length` says.
    is_head: bool,
}

struct Stream {
    send_window: i64,
    receive_window: i64,
    consumed: i64,
    local_closed: bool,
    remote_closed: bool,
    is_reserved: bool,
    queue: VecDeque<Chunk>,
    /// Nothing will be added to the queue.
    is_ended: bool,
    wants_trailers: bool,
    asked_for_trailers: bool,
    /// The head is out, so data may follow.
    can_send: bool,
    message: Message,
    weight: i32,
    /// A request that waits until the peer takes more streams.
    waiting: Option<(Vec<Field>, bool)>,
}

struct Block {
    kind: u8,
    id: u32,
    flags: u8,
    promised: u32,
    bytes: Vec<u8>,
    continuations: u32,
}

pub struct Session {
    pub is_server: bool,
    pub limits: Limits,
    pub padding: Padding,
    input: Vec<u8>,
    at: usize,
    has_greeted: bool,
    has_settings: bool,
    /// What the peer has acknowledged, and what is on the way.
    pub local: Settings,
    pending: VecDeque<Vec<(u16, u32)>>,
    pub remote: Settings,
    has_remote_settings: bool,
    /// Settings we do not know but the program wants to.
    pub remote_custom: Vec<(u16, Option<u32>)>,
    pub local_custom: Vec<(u16, u32)>,
    streams: BTreeMap<u32, Stream>,
    pub last_received: u32,
    pub next_id: u32,
    window: i64,
    window_size: i64,
    consumed: i64,
    send_window: i64,
    encoder: Encoder,
    decoder: Decoder,
    block: Option<Block>,
    out: Vec<u8>,
    /// Answers in `out` that the peer made us give.
    answers: usize,
    events: VecDeque<Event>,
    /// Whose turn it is to send data.
    turn: u32,
    sent_go_away: Option<u32>,
    received_go_away: Option<u32>,
    /// Nothing is read any more.
    is_terminated: bool,
    resets_left: f64,
    resets_at: Option<Instant>,
    memory: usize,
}

const MOST_ANSWERS: usize = 1000;
const MOST_CONTINUATIONS: u32 = 8;
const LARGEST_WINDOW: i64 = i32::MAX as i64;
/// More does not go into one frame, even if the peer takes it.
const DATA_CHUNK: usize = 16384;

impl Session {
    pub fn new(is_server: bool, limits: Limits, padding: Padding) -> Session {
        Session {
            is_server,
            padding,
            input: Vec::new(),
            at: 0,
            has_greeted: !is_server,
            has_settings: false,
            local: Settings::INITIAL,
            pending: VecDeque::new(),
            remote: Settings::INITIAL,
            has_remote_settings: false,
            remote_custom: Vec::new(),
            local_custom: Vec::new(),
            streams: BTreeMap::new(),
            last_received: 0,
            next_id: if is_server { 2 } else { 1 },
            window: 65535,
            window_size: 65535,
            consumed: 0,
            send_window: 65535,
            encoder: Encoder::new(limits.header_table),
            decoder: Decoder::new(4096),
            block: None,
            out: if is_server {
                Vec::new()
            } else {
                MAGIC.to_vec()
            },
            answers: 0,
            events: VecDeque::new(),
            turn: 0,
            sent_go_away: None,
            received_go_away: None,
            is_terminated: false,
            resets_left: limits.reset_burst,
            resets_at: None,
            memory: 0,
            limits,
        }
    }

    // --- What the program asks for ------------------------------------------------

    fn is_ours(&self, id: u32) -> bool {
        id.is_multiple_of(2) == self.is_server
    }
    fn write_frame(&mut self, kind: u8, flags: u8, id: u32, parts: &[&[u8]]) {
        let length: usize = parts.iter().map(|p| p.len()).sum();
        self.out
            .extend_from_slice(&(length as u32).to_be_bytes()[1..]);
        self.out.extend_from_slice(&[kind, flags]);
        self.out.extend_from_slice(&id.to_be_bytes());
        parts.iter().for_each(|p| self.out.extend_from_slice(p));
    }

    pub fn submit_settings(&mut self, entries: Vec<(u16, u32)>) {
        self.write_frame(frame::SETTINGS, 0, 0, &[&pack_settings(&entries)]);
        self.pending.push_back(entries);
    }
    pub fn submit_ping(&mut self, payload: [u8; 8]) {
        self.write_frame(frame::PING, 0, 0, &[&payload]);
    }
    /// `last` 0 stands for the last stream that was dealt with.
    pub fn submit_go_away(&mut self, code: u32, last: u32, data: &[u8]) {
        let last = if last == 0 { self.last_received } else { last };
        // It must not go up again.
        let last = self.sent_go_away.map_or(last, |sent| sent.min(last));
        self.sent_go_away = Some(last);
        self.write_frame(
            frame::GOAWAY,
            0,
            0,
            &[&last.to_be_bytes(), &code.to_be_bytes(), data],
        );
    }
    /// The connection ends here, at once.
    pub fn terminate(&mut self, code: u32) {
        if !self.is_terminated {
            self.is_terminated = true;
            self.submit_go_away(code, 0, b"");
        }
    }
    pub fn submit_alt_svc(&mut self, id: u32, origin: &[u8], value: &[u8]) {
        let length = (origin.len() as u16).to_be_bytes();
        self.write_frame(frame::ALTSVC, 0, id, &[&length, origin, value]);
    }
    pub fn submit_origins(&mut self, origins: &[&[u8]]) {
        let mut payload = Vec::new();
        for origin in origins {
            payload.extend((origin.len() as u16).to_be_bytes());
            payload.extend_from_slice(origin);
        }
        self.write_frame(frame::ORIGIN, 0, 0, &[&payload]);
    }

    /// The size a block cannot be larger than. Known before it is written, as
    /// writing it changes the table.
    fn block_bound(fields: &[Field]) -> usize {
        fields
            .iter()
            .map(|f| f.name.len() + f.value.len() + 12)
            .sum::<usize>()
            + 12
    }
    fn write_headers(
        &mut self,
        kind: u8,
        id: u32,
        fields: &[Field],
        end: bool,
        before: &[u8],
    ) -> bool {
        if Self::block_bound(fields) > self.limits.send_header_block {
            self.events.push_back(Event::NotSent {
                id,
                kind,
                code: code::FRAME_SIZE_ERROR,
            });
            return false;
        }
        let mut block = before.to_vec();
        self.encoder.encode(fields, &mut block);
        let most = self.remote.max_frame_size as usize;
        let mut flags = if end { flag::END_STREAM } else { 0 };
        let first = block.len().min(most);
        let is_whole = first == block.len();
        if is_whole {
            flags |= flag::END_HEADERS;
            let padding = if kind == frame::HEADERS {
                self.padding_for(first, most)
            } else {
                0
            };
            if padding > 0 {
                let zeros = [0u8; 256];
                let length = [(padding - 1) as u8];
                self.write_frame(
                    kind,
                    flags | flag::PADDED,
                    id,
                    &[&length, &block, &zeros[1..padding]],
                );
            } else {
                self.write_frame(kind, flags, id, &[&block]);
            }
            return true;
        }
        self.write_frame(kind, flags, id, &[&block[..first]]);
        let mut rest = &block[first..];
        while !rest.is_empty() {
            let (part, after) = rest.split_at(rest.len().min(most));
            let flags = if after.is_empty() {
                flag::END_HEADERS
            } else {
                0
            };
            self.write_frame(frame::CONTINUATION, flags, id, &[part]);
            rest = after;
        }
        true
    }
    /// How many bytes to add to a payload, with the one that tells it.
    fn padding_for(&self, length: usize, most: usize) -> usize {
        let room = most.saturating_sub(length).min(256);
        match self.padding {
            Padding::None => 0,
            Padding::Aligned => ((8 - (length + 9) % 8) % 8).min(room),
            Padding::Most => room,
        }
    }

    fn new_stream(&mut self, id: u32) -> &mut Stream {
        // The peer counts with the size we have told it, once it knows.
        let stream = Stream {
            send_window: self.remote.initial_window_size as i64,
            receive_window: self.local.initial_window_size as i64,
            consumed: 0,
            local_closed: false,
            remote_closed: false,
            is_reserved: false,
            queue: VecDeque::new(),
            is_ended: false,
            wants_trailers: false,
            asked_for_trailers: false,
            can_send: false,
            message: Message::default(),
            weight: 16,
            waiting: None,
        };
        self.streams.entry(id).or_insert(stream)
    }
    fn take_id(&mut self) -> Result<u32, i32> {
        let id = self.next_id;
        if id > i32::MAX as u32 {
            return Err(lib_error::STREAM_ID_NOT_AVAILABLE);
        }
        self.next_id += 2;
        Ok(id)
    }

    /// A new request. `end`: it has no body.
    pub fn request(
        &mut self,
        fields: Vec<Field>,
        end: bool,
        trailers: bool,
        parent: u32,
    ) -> Result<u32, i32> {
        if self.is_server {
            return Err(lib_error::PROTO);
        }
        if parent == self.next_id {
            return Err(lib_error::INVALID_ARGUMENT);
        }
        let id = self.take_id()?;
        let is_head = fields
            .iter()
            .any(|f| f.name == b":method" && f.value == b"HEAD");
        let stream = self.new_stream(id);
        stream.message.is_head = is_head;
        stream.is_ended = end;
        stream.wants_trailers = trailers && !end;
        stream.waiting = Some((fields, end));
        self.start_waiting();
        Ok(id)
    }
    /// Sends requests that the peer has room for.
    fn start_waiting(&mut self) {
        let most = if self.has_remote_settings {
            self.remote.max_concurrent_streams
        } else {
            self.limits.peer_streams
        };
        let is_open =
            |(id, s): (&u32, &Stream)| s.waiting.is_none() && !s.is_reserved && *id % 2 == 1;
        let mut open = self.streams.iter().filter(|s| is_open(*s)).count();
        let waiting: Vec<u32> = self
            .streams
            .iter()
            .filter(|s| s.1.waiting.is_some())
            .map(|s| *s.0)
            .collect();
        for id in waiting {
            if self.received_go_away.is_some_and(|last| id > last) {
                self.close(id, code::REFUSED_STREAM, false);
                continue;
            }
            if open >= most as usize {
                return;
            }
            let Some(stream) = self.streams.get_mut(&id) else {
                continue;
            };
            // A window that has changed since does not matter yet.
            stream.send_window = self.remote.initial_window_size as i64;
            let Some((fields, end)) = stream.waiting.take() else {
                continue;
            };
            if self.write_headers(frame::HEADERS, id, &fields, end, b"") {
                open += 1;
                self.head_sent(id, end);
            } else {
                self.close(id, code::REFUSED_STREAM, false);
            }
        }
    }
    fn head_sent(&mut self, id: u32, end: bool) {
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.can_send = true;
            stream.is_reserved = false;
            if end {
                stream.is_ended = true;
                stream.local_closed = true;
            }
        }
        self.close_if_done(id);
    }

    /// The head of an answer.
    pub fn respond(&mut self, id: u32, fields: &[Field], end: bool, trailers: bool) -> i32 {
        let Some(stream) = self.streams.get_mut(&id) else {
            return lib_error::STREAM_CLOSED;
        };
        if stream.local_closed || stream.can_send {
            return lib_error::INVALID_STREAM_STATE;
        }
        stream.wants_trailers = trailers && !end;
        if self.write_headers(frame::HEADERS, id, fields, end, b"") {
            self.head_sent(id, end);
        }
        0
    }
    /// Fields before the answer (`end` false) or after its data.
    pub fn submit_headers(&mut self, id: u32, fields: &[Field], end: bool) -> i32 {
        let Some(stream) = self.streams.get_mut(&id) else {
            return lib_error::STREAM_CLOSED;
        };
        if stream.local_closed {
            return lib_error::INVALID_STREAM_STATE;
        }
        stream.wants_trailers &= !end;
        if end && fields.is_empty() {
            // Some browsers cannot stand empty trailers. This says the same.
            self.write_frame(frame::DATA, flag::END_STREAM, id, &[]);
        } else if !self.write_headers(frame::HEADERS, id, fields, end, b"") {
            return 0;
        }
        if end {
            self.streams.get_mut(&id).expect("seen above").local_closed = true;
            self.close_if_done(id);
        }
        0
    }
    pub fn push_promise(&mut self, id: u32, fields: &[Field]) -> Result<u32, i32> {
        match self.streams.get(&id) {
            Some(stream) if !stream.local_closed && self.is_server => {}
            Some(_) | None => return Err(lib_error::STREAM_CLOSED),
        }
        if self.remote.enable_push == 0 {
            return Err(lib_error::PROTO);
        }
        let promised = self.take_id()?;
        if !self.write_headers(
            frame::PUSH_PROMISE,
            id,
            fields,
            false,
            &promised.to_be_bytes(),
        ) {
            return Err(lib_error::FRAME_SIZE_ERROR);
        }
        let stream = self.new_stream(promised);
        stream.is_reserved = true;
        stream.remote_closed = true;
        Ok(promised)
    }

    /// Queues data. `token` comes back when it is on its way. False if the
    /// stream takes none.
    pub fn write(&mut self, id: u32, data: Vec<u8>, token: u64) -> bool {
        match self.streams.get_mut(&id) {
            Some(stream) if !stream.is_ended && !stream.local_closed => {
                self.memory += data.len();
                stream.queue.push_back(Chunk { data, at: 0, token });
                true
            }
            _ => false,
        }
    }
    pub fn end(&mut self, id: u32) {
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.is_ended = true;
        }
    }
    pub fn reset(&mut self, id: u32, code: u32) {
        let Some(stream) = self.streams.get(&id) else {
            return;
        };
        // The peer has not heard of one that waits.
        if stream.waiting.is_none() {
            self.write_frame(frame::RST_STREAM, 0, id, &[&code.to_be_bytes()]);
        }
        self.close(id, code, false);
    }

    fn close(&mut self, id: u32, code: u32, by_peer: bool) {
        if let Some(stream) = self.streams.remove(&id) {
            self.memory -= stream.queue.iter().map(|c| c.data.len()).sum::<usize>();
            self.events.push_back(Event::Closed { id, code, by_peer });
            if !self.is_server {
                self.start_waiting();
            }
        }
    }
    fn close_if_done(&mut self, id: u32) {
        if self
            .streams
            .get(&id)
            .is_some_and(|s| s.local_closed && s.remote_closed)
        {
            self.close(id, code::NO_ERROR, false);
        }
    }

    /// The program has taken `n` bytes of a stream, so more may come.
    pub fn consume(&mut self, id: u32, n: usize) {
        let size = self.local.initial_window_size as i64;
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        stream.consumed += n as i64;
        if stream.consumed * 2 >= size && stream.consumed > 0 && !stream.remote_closed {
            let step = std::mem::take(&mut stream.consumed);
            stream.receive_window += step;
            self.write_frame(frame::WINDOW_UPDATE, 0, id, &[&(step as u32).to_be_bytes()]);
        }
    }
    fn consume_connection(&mut self, n: usize) {
        self.consumed += n as i64;
        if self.consumed * 2 >= self.window_size && self.consumed > 0 {
            let step = std::mem::take(&mut self.consumed);
            self.window += step;
            self.write_frame(frame::WINDOW_UPDATE, 0, 0, &[&(step as u32).to_be_bytes()]);
        }
    }
    /// How much of all streams together may be on its way to us.
    pub fn set_local_window_size(&mut self, size: i32) {
        let size = size as i64;
        let step = size - self.window_size;
        self.window_size = size;
        if step > 0 {
            let step = step + std::mem::take(&mut self.consumed);
            self.window += step;
            self.write_frame(frame::WINDOW_UPDATE, 0, 0, &[&(step as u32).to_be_bytes()]);
        } else {
            // What is allowed already cannot be taken back, only not renewed.
            self.consumed += step;
        }
    }

    // --- What it can be asked ----------------------------------------------------------

    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }
    pub fn has_stream(&self, id: u32) -> bool {
        self.streams.contains_key(&id)
    }
    /// Whether the connection serves no purpose any more.
    pub fn is_finished(&self) -> bool {
        self.out.is_empty()
            && (self.is_terminated
                || self.streams.is_empty()
                    && (self.sent_go_away.is_some() || self.received_go_away.is_some()))
    }
    pub fn wants_write(&self) -> bool {
        !self.out.is_empty()
            || self.send_window > 0 && self.streams.values().any(Stream::has_output)
    }
    /// Values for `sessionState`.
    pub fn state(&self) -> [f64; 9] {
        [
            self.window_size as f64,
            (self.window_size - self.window) as f64,
            self.next_id as f64,
            self.window as f64,
            self.last_received as f64,
            self.send_window as f64,
            self.streams.values().map(|s| s.queue.len()).sum::<usize>() as f64,
            self.encoder.table_size() as f64,
            self.decoder.table_size() as f64,
        ]
    }
    /// Values for `streamState`: state, weight, sum of the weights of those
    /// that depend on it, whether it is closed on this side and on the other,
    /// window.
    pub fn stream_state(&self, id: u32) -> [f64; 6] {
        let Some(stream) = self.streams.get(&id) else {
            return [7.0, 0.0, 0.0, 1.0, 1.0, 0.0];
        };
        let state = match (
            stream.is_reserved,
            stream.local_closed,
            stream.remote_closed,
        ) {
            (true, ..) => {
                if self.is_ours(id) {
                    3
                } else {
                    4
                }
            }
            (_, true, true) => 7,
            (_, true, _) => 5,
            (_, _, true) => 6,
            _ if stream.waiting.is_some() => 1,
            _ => 2,
        };
        let flag = |on: bool| on as i32 as f64;
        let (local, remote) = (flag(stream.local_closed), flag(stream.remote_closed));
        [
            state as f64,
            stream.weight as f64,
            0.0,
            local,
            remote,
            stream.receive_window as f64,
        ]
    }

    // --- Output ---------------------------------------------------------------------------

    /// Fills `out` up to about `most` bytes. Returns the tokens of writes that
    /// are completely in it.
    pub fn collect(&mut self, out: &mut Vec<u8>, most: usize) -> Vec<u64> {
        let mut done = Vec::new();
        self.answers = 0;
        out.append(&mut self.out);
        while out.len() < most {
            // One frame of each stream in turn.
            let next = self
                .streams
                .range(self.turn + 1..)
                .find(|s| self.can_send(s.1))
                .map(|s| *s.0);
            let next = next.or_else(|| {
                self.streams
                    .iter()
                    .find(|s| self.can_send(s.1))
                    .map(|s| *s.0)
            });
            let Some(id) = next else { break };
            self.turn = id;
            self.send_data(id, &mut done);
            out.append(&mut self.out);
        }
        done
    }
    fn can_send(&self, stream: &Stream) -> bool {
        // An end, or an empty chunk, needs no window.
        stream.has_output()
            && (stream.queue.iter().all(|c| c.at == c.data.len())
                || self.send_window > 0 && stream.send_window > 0)
    }
    fn send_data(&mut self, id: u32, done: &mut Vec<u64>) {
        let most_frame = DATA_CHUNK.min(self.remote.max_frame_size as usize);
        let stream = self.streams.get_mut(&id).expect("just found");
        let window = self.send_window.min(stream.send_window).max(0) as usize;
        let mut room = most_frame.min(window);
        let mut payload = Vec::new();
        while let Some(chunk) = stream.queue.front_mut() {
            let n = room.min(chunk.data.len() - chunk.at);
            payload.extend_from_slice(&chunk.data[chunk.at..chunk.at + n]);
            chunk.at += n;
            room -= n;
            if chunk.at < chunk.data.len() {
                break;
            }
            let chunk = stream.queue.pop_front().expect("just seen");
            self.memory -= chunk.data.len();
            done.push(chunk.token);
        }
        let is_last = stream.queue.is_empty() && stream.is_ended;
        let end = is_last && !stream.wants_trailers;
        if is_last && stream.wants_trailers {
            stream.asked_for_trailers = true;
            self.events.push_back(Event::WantTrailers { id });
            if payload.is_empty() {
                return;
            }
        }
        stream.local_closed |= end;
        // Padding counts as data (6.1).
        let padding = self
            .padding_for(payload.len(), most_frame)
            .min(window - payload.len());
        let stream = self.streams.get_mut(&id).expect("just found");
        let total = (payload.len() + padding) as i64;
        stream.send_window -= total;
        self.send_window -= total;
        let flags = if end { flag::END_STREAM } else { 0 };
        if padding > 0 {
            let zeros = [0u8; 256];
            let length = [(padding - 1) as u8];
            self.write_frame(
                frame::DATA,
                flags | flag::PADDED,
                id,
                &[&length, &payload, &zeros[1..padding]],
            );
        } else if end || !payload.is_empty() {
            self.write_frame(frame::DATA, flags, id, &[&payload]);
        }
        self.close_if_done(id);
    }

    // --- Input ----------------------------------------------------------------------------

    pub fn receive(&mut self, data: &[u8]) {
        if self.is_terminated {
            return;
        }
        if self.at > 0 {
            self.input.drain(..self.at);
            self.at = 0;
        }
        self.input.extend_from_slice(data);
    }
    /// The next thing that has happened. Reads as much input as that takes.
    pub fn next_event(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Some(event);
            }
            if self.is_terminated {
                self.input.clear();
                self.at = 0;
                return None;
            }
            if !self.read_frame() {
                return None;
            }
        }
    }

    /// Ends the connection because of what the peer did.
    #[cold]
    fn fail(&mut self, code: u32, reason: i32) {
        self.terminate(code);
        self.events.push_back(Event::Broken(reason));
    }
    /// Resets a stream because of what the peer did.
    #[cold]
    fn refuse(&mut self, id: u32, code: u32) {
        self.events.push_back(Event::Invalid);
        self.reset(id, code);
    }
    fn answer(&mut self) {
        self.answers += 1;
        if self.answers > MOST_ANSWERS {
            // It asks and does not read what we say.
            self.fail(code::ENHANCE_YOUR_CALM, lib_error::FLOODED);
        }
    }

    /// Reads one frame, if it is all there.
    fn read_frame(&mut self) -> bool {
        let rest = &self.input[self.at..];
        if !self.has_greeted {
            let n = rest.len().min(MAGIC.len());
            if rest[..n] != MAGIC[..n] {
                self.fail(code::PROTOCOL_ERROR, lib_error::BAD_CLIENT_MAGIC);
                return true;
            }
            if n < MAGIC.len() {
                return false;
            }
            self.at += n;
            self.has_greeted = true;
            return true;
        }
        let Some(header) = rest.first_chunk::<9>() else {
            return false;
        };
        let length = u32::from_be_bytes([0, header[0], header[1], header[2]]) as usize;
        let (kind, flags) = (header[3], header[4]);
        let id = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) & 0x7fff_ffff;
        if !self.has_settings && (kind != frame::SETTINGS || flags & flag::ACK != 0) {
            // Whatever this is, it is not HTTP/2.
            self.fail(code::PROTOCOL_ERROR, lib_error::PROTO);
            return true;
        }
        // Larger ones are allowed as soon as we have offered them.
        let offered = self
            .pending
            .iter()
            .flatten()
            .filter(|e| e.0 == 5)
            .map(|e| e.1)
            .max()
            .unwrap_or(0);
        if length > self.local.max_frame_size.max(offered) as usize {
            self.fail(code::FRAME_SIZE_ERROR, lib_error::FRAME_SIZE_ERROR);
            return true;
        }
        let Some(payload) = rest.get(9..9 + length) else {
            return false;
        };
        let payload = payload.to_vec();
        self.at += 9 + length;
        self.has_settings = true;
        if self.block.is_some() != (kind == frame::CONTINUATION) {
            self.fail(code::PROTOCOL_ERROR, lib_error::PROTO);
            return true;
        }
        let result = match kind {
            frame::DATA => self.on_data(id, flags, payload),
            frame::HEADERS => self.on_headers(id, flags, &payload),
            frame::PRIORITY => self.on_priority(id, &payload),
            frame::RST_STREAM => self.on_reset(id, &payload),
            frame::SETTINGS => self.on_settings(id, flags, &payload),
            frame::PUSH_PROMISE => self.on_push_promise(id, flags, &payload),
            frame::PING => self.on_ping(id, flags, &payload),
            frame::GOAWAY => self.on_go_away(id, &payload),
            frame::WINDOW_UPDATE => self.on_window_update(id, &payload),
            frame::CONTINUATION => self.on_continuation(id, flags, &payload),
            frame::ALTSVC if !self.is_server => {
                self.on_alt_svc(id, &payload);
                Ok(())
            }
            frame::ORIGIN if !self.is_server && id == 0 => {
                self.on_origins(&payload);
                Ok(())
            }
            // Unknown ones must be ignored (4.1).
            _ => Ok(()),
        };
        if let Err(code) = result {
            let reason = match code {
                code::FRAME_SIZE_ERROR => lib_error::FRAME_SIZE_ERROR,
                code::FLOW_CONTROL_ERROR => lib_error::FLOW_CONTROL,
                code::STREAM_CLOSED => lib_error::STREAM_CLOSED,
                code::COMPRESSION_ERROR => lib_error::HEADER_COMP,
                _ => lib_error::PROTO,
            };
            self.fail(code, reason);
        }
        true
    }

    /// Whether nothing was ever said on a stream.
    fn is_idle(&self, id: u32) -> bool {
        if self.is_ours(id) {
            id >= self.next_id
        } else {
            id > self.last_received
        }
    }

    fn on_data(&mut self, id: u32, flags: u8, payload: Vec<u8>) -> Result<(), u32> {
        if id == 0 || self.is_idle(id) {
            return Err(code::PROTOCOL_ERROR);
        }
        let length = payload.len();
        self.window -= length as i64;
        if self.window < 0 {
            return Err(code::FLOW_CONTROL_ERROR);
        }
        let data = unpad(payload, flags)?;
        // The streams have windows of their own, so this need not wait for
        // the program.
        self.consume_connection(length);
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        if stream.remote_closed {
            return Err(code::STREAM_CLOSED);
        }
        stream.receive_window -= length as i64;
        if stream.receive_window < 0 {
            self.refuse(id, code::FLOW_CONTROL_ERROR);
            return Ok(());
        }
        let message = &mut stream.message;
        message.received += data.len() as u64;
        let end = flags & flag::END_STREAM != 0;
        let is_wrong = !message.is_final
            || message
                .content_length
                .is_some_and(|l| message.received > l || end && message.received != l);
        if is_wrong {
            self.refuse(id, code::PROTOCOL_ERROR);
            return Ok(());
        }
        let padding = length - data.len();
        if padding > 0 {
            self.consume(id, padding);
        }
        if length == 0 && !end {
            self.events.push_back(Event::EmptyData { id });
        } else if !data.is_empty() {
            self.events.push_back(Event::Data { id, bytes: data });
        }
        if end {
            self.remote_end(id);
        }
        Ok(())
    }
    fn remote_end(&mut self, id: u32) {
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.remote_closed = true;
            self.events.push_back(Event::End { id });
            self.close_if_done(id);
        }
    }

    fn on_headers(&mut self, id: u32, flags: u8, payload: &[u8]) -> Result<(), u32> {
        if id == 0 {
            return Err(code::PROTOCOL_ERROR);
        }
        let mut payload = unpad(payload.to_vec(), flags)?;
        if flags & flag::PRIORITY != 0 {
            let first = payload.first_chunk::<5>().ok_or(code::FRAME_SIZE_ERROR)?;
            if u32::from_be_bytes([first[0], first[1], first[2], first[3]]) & 0x7fff_ffff == id {
                return Err(code::PROTOCOL_ERROR);
            }
            let weight = first[4] as i32 + 1;
            if let Some(stream) = self.streams.get_mut(&id) {
                stream.weight = weight;
            }
            payload.drain(..5);
        }
        self.begin_block(Block {
            kind: frame::HEADERS,
            id,
            flags,
            promised: 0,
            bytes: payload,
            continuations: 0,
        })
    }
    fn on_push_promise(&mut self, id: u32, flags: u8, payload: &[u8]) -> Result<(), u32> {
        if self.is_server
            || self.local.enable_push == 0
            || id == 0
            || !self.is_ours(id)
            || self.is_idle(id)
        {
            return Err(code::PROTOCOL_ERROR);
        }
        let mut payload = unpad(payload.to_vec(), flags)?;
        let promised =
            u32::from_be_bytes(*payload.first_chunk().ok_or(code::FRAME_SIZE_ERROR)?) & 0x7fff_ffff;
        if promised == 0 || self.is_ours(promised) || promised <= self.last_received {
            return Err(code::PROTOCOL_ERROR);
        }
        payload.drain(..4);
        self.begin_block(Block {
            kind: frame::PUSH_PROMISE,
            id,
            flags,
            promised,
            bytes: payload,
            continuations: 0,
        })
    }
    fn begin_block(&mut self, block: Block) -> Result<(), u32> {
        if block.flags & flag::END_HEADERS != 0 {
            return self.on_block(block);
        }
        self.block = Some(block);
        Ok(())
    }
    fn on_continuation(&mut self, id: u32, flags: u8, payload: &[u8]) -> Result<(), u32> {
        let mut block = self.block.take().expect("checked before");
        if block.id != id {
            return Err(code::PROTOCOL_ERROR);
        }
        block.continuations += 1;
        if block.continuations > MOST_CONTINUATIONS {
            // They cost much more to read than to send.
            return Err(code::ENHANCE_YOUR_CALM);
        }
        block.bytes.extend_from_slice(payload);
        block.flags |= flags & flag::END_HEADERS;
        self.begin_block(block)
    }

    /// A block of fields is complete.
    fn on_block(&mut self, block: Block) -> Result<(), u32> {
        let is_push = block.kind == frame::PUSH_PROMISE;
        let id = if is_push { block.promised } else { block.id };
        // Read it in any case: the table must stay the same on both sides.
        let mut fields = Vec::new();
        let (mut count, mut size) = (0, 0);
        let (most, most_size) = (
            self.limits.header_pairs,
            self.local.max_header_list_size.min(0xff_ffff) as usize,
        );
        let decoded = self.decoder.decode(&block.bytes, |field| {
            count += 1;
            size += field.size();
            if count <= most && size <= most_size {
                fields.push(field);
            }
        });
        if decoded.is_err() {
            return Err(code::COMPRESSION_ERROR);
        }
        let too_much = count > most || size > most_size;
        let end = block.flags & flag::END_STREAM != 0;

        let category = if is_push {
            self.last_received = id;
            let reserved = self.streams.values().filter(|s| s.is_reserved).count();
            if self.sent_go_away.is_some() || reserved >= self.limits.reserved_streams {
                self.write_frame(frame::RST_STREAM, 0, id, &[&code::CANCEL.to_be_bytes()]);
                return Ok(());
            }
            let stream = self.new_stream(id);
            stream.is_reserved = true;
            stream.local_closed = true;
            category::REQUEST
        } else if let Some(stream) = self.streams.get(&id) {
            if stream.remote_closed {
                return Err(code::STREAM_CLOSED);
            }
            if stream.waiting.is_some() {
                // An answer to what was not asked yet.
                return Err(code::PROTOCOL_ERROR);
            }
            match (stream.is_reserved, stream.message.has_begun) {
                (true, _) => category::PUSH_RESPONSE,
                (_, false) => category::RESPONSE,
                _ => category::HEADERS,
            }
        } else if self.is_server && !self.is_ours(id) {
            if id <= self.last_received {
                // It was closed a moment ago; the peer may not have known.
                return Ok(());
            }
            self.last_received = id;
            if self.sent_go_away.is_some_and(|last| id > last) {
                return Ok(());
            }
            let open = self.streams.keys().filter(|id| *id % 2 == 1).count();
            if open >= self.local.max_concurrent_streams as usize {
                return Err(code::PROTOCOL_ERROR);
            }
            let offered = self
                .pending
                .iter()
                .flatten()
                .filter(|e| e.0 == 3)
                .map(|e| e.1)
                .next_back();
            let refusal = if offered.is_some_and(|most| open >= most as usize) {
                Some(code::REFUSED_STREAM)
            } else if self.memory + size > self.limits.memory {
                self.events.push_back(Event::Rejected);
                Some(code::ENHANCE_YOUR_CALM)
            } else {
                None
            };
            if let Some(code) = refusal {
                self.write_frame(frame::RST_STREAM, 0, id, &[&code.to_be_bytes()]);
                return Ok(());
            }
            self.new_stream(id);
            category::REQUEST
        } else if self.is_idle(id) || !self.is_ours(id) && self.is_server {
            return Err(code::PROTOCOL_ERROR);
        } else {
            return Ok(());
        };
        if too_much {
            self.reset(id, code::ENHANCE_YOUR_CALM);
            return Ok(());
        }
        let connect = self.local.enable_connect_protocol == 1;
        let strict = !self.limits.allow_padding_of_values;
        let stream = self.streams.get_mut(&id).expect("found or made above");
        let Ok(fields) = check_fields(&mut stream.message, fields, category, end, connect, strict)
        else {
            self.refuse(id, code::PROTOCOL_ERROR);
            return Ok(());
        };
        if category == category::PUSH_RESPONSE {
            stream.is_reserved = false;
        }
        if is_push {
            // What follows is the answer to it.
            let is_head = stream.message.is_head;
            stream.message = Message {
                is_head,
                ..Message::default()
            };
        }
        self.events.push_back(Event::Headers {
            id,
            category,
            flags: block.flags,
            fields,
        });
        if end {
            // The event has told it already.
            let stream = self.streams.get_mut(&id).expect("found or made above");
            stream.remote_closed = true;
            self.close_if_done(id);
        }
        Ok(())
    }

    fn on_priority(&mut self, id: u32, payload: &[u8]) -> Result<(), u32> {
        let &[a, b, c, d, weight] = payload else {
            return Err(code::FRAME_SIZE_ERROR);
        };
        let parent = u32::from_be_bytes([a, b, c, d]);
        let (exclusive, parent) = (parent >> 31 == 1, parent & 0x7fff_ffff);
        if id == 0 || parent == id {
            return Err(code::PROTOCOL_ERROR);
        }
        let weight = weight as i32 + 1;
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.weight = weight;
        }
        self.events.push_back(Event::Priority {
            id,
            parent,
            weight,
            exclusive,
        });
        Ok(())
    }

    fn on_reset(&mut self, id: u32, payload: &[u8]) -> Result<(), u32> {
        let code = u32::from_be_bytes(payload.try_into().map_err(|_| code::FRAME_SIZE_ERROR)?);
        if id == 0 || self.is_idle(id) {
            return Err(code::PROTOCOL_ERROR);
        }
        if self.is_server && self.has_stream(id) {
            // Opening streams and taking them back costs the peer nothing and
            // us a lot ("rapid reset", CVE-2023-44487).
            let now = Instant::now();
            if let Some(before) = self.resets_at.replace(now) {
                let more = now.duration_since(before).as_secs_f64() * self.limits.reset_rate;
                self.resets_left = (self.resets_left + more).min(self.limits.reset_burst);
            }
            self.resets_left -= 1.0;
            if self.resets_left < 0.0 {
                self.fail(code::INTERNAL_ERROR, lib_error::FLOODED);
                return Ok(());
            }
        }
        self.close(id, code, true);
        Ok(())
    }

    fn on_settings(&mut self, id: u32, flags: u8, payload: &[u8]) -> Result<(), u32> {
        if id != 0 {
            return Err(code::PROTOCOL_ERROR);
        }
        if flags & flag::ACK != 0 {
            if !payload.is_empty() {
                return Err(code::FRAME_SIZE_ERROR);
            }
            let entries = self.pending.pop_front().ok_or(code::PROTOCOL_ERROR)?;
            let window = self.local.initial_window_size as i64;
            entries.iter().for_each(|e| self.local.set(e.0, e.1));
            self.decoder.set_most(self.local.header_table_size as usize);
            let step = self.local.initial_window_size as i64 - window;
            self.streams
                .values_mut()
                .for_each(|s| s.receive_window += step);
            self.events.push_back(Event::SettingsAcknowledged);
            return Ok(());
        }
        if !payload.len().is_multiple_of(6) {
            return Err(code::FRAME_SIZE_ERROR);
        }
        if payload.len() / 6 > self.limits.settings {
            return Err(code::ENHANCE_YOUR_CALM);
        }
        for entry in payload.as_chunks::<6>().0 {
            let id = u16::from_be_bytes([entry[0], entry[1]]);
            let value = u32::from_be_bytes([entry[2], entry[3], entry[4], entry[5]]);
            let is_valid = match id {
                // A server does not take pushes, so it cannot allow them.
                2 => value == 0 || value == 1 && self.is_server,
                4 if value > i32::MAX as u32 => return Err(code::FLOW_CONTROL_ERROR),
                5 => (16384..1 << 24).contains(&value),
                8 => value == 1 || value == 0 && self.remote.enable_connect_protocol == 0,
                _ => true,
            };
            if !is_valid {
                return Err(code::PROTOCOL_ERROR);
            }
            if id == 4 {
                let step = value as i64 - self.remote.initial_window_size as i64;
                for stream in self.streams.values_mut() {
                    stream.send_window += step;
                    if stream.send_window > LARGEST_WINDOW {
                        return Err(code::FLOW_CONTROL_ERROR);
                    }
                }
            }
            self.remote.set(id, value);
            if id == 1 {
                self.encoder.set_limit(value as usize);
            }
            if let Some(custom) = self.remote_custom.iter_mut().find(|c| c.0 == id) {
                custom.1 = Some(value);
            }
        }
        self.has_remote_settings = true;
        self.write_frame(frame::SETTINGS, flag::ACK, 0, &[]);
        self.answer();
        self.events.push_back(Event::Settings);
        self.start_waiting();
        Ok(())
    }

    fn on_ping(&mut self, id: u32, flags: u8, payload: &[u8]) -> Result<(), u32> {
        let payload: [u8; 8] = payload.try_into().map_err(|_| code::FRAME_SIZE_ERROR)?;
        if id != 0 {
            return Err(code::PROTOCOL_ERROR);
        }
        if flags & flag::ACK != 0 {
            self.events.push_back(Event::PingAcknowledged(payload));
        } else {
            self.write_frame(frame::PING, flag::ACK, 0, &[&payload]);
            self.answer();
            self.events.push_back(Event::Ping(payload));
        }
        Ok(())
    }

    fn on_go_away(&mut self, id: u32, payload: &[u8]) -> Result<(), u32> {
        let (first, data) = payload
            .split_first_chunk::<8>()
            .ok_or(code::FRAME_SIZE_ERROR)?;
        let last = u32::from_be_bytes([first[0], first[1], first[2], first[3]]) & 0x7fff_ffff;
        let code = u32::from_be_bytes([first[4], first[5], first[6], first[7]]);
        let is_known = last == 0 || self.is_ours(last) || last == 0x7fff_ffff;
        if id != 0 || !is_known || self.received_go_away.is_some_and(|before| last > before) {
            return Err(code::PROTOCOL_ERROR);
        }
        self.received_go_away = Some(last);
        self.events.push_back(Event::GoAway {
            code,
            last,
            data: data.to_vec(),
        });
        // The peer has not looked at these, so they may be tried elsewhere.
        let lost: Vec<u32> = self
            .streams
            .range(last.saturating_add(1)..)
            .map(|s| *s.0)
            .collect();
        for id in lost {
            if self.is_ours(id) {
                self.close(id, code::REFUSED_STREAM, true);
            }
        }
        Ok(())
    }

    fn on_window_update(&mut self, id: u32, payload: &[u8]) -> Result<(), u32> {
        let step = u32::from_be_bytes(payload.try_into().map_err(|_| code::FRAME_SIZE_ERROR)?)
            & 0x7fff_ffff;
        if id == 0 {
            if step == 0 {
                return Err(code::PROTOCOL_ERROR);
            }
            self.send_window += step as i64;
            return if self.send_window > LARGEST_WINDOW {
                Err(code::FLOW_CONTROL_ERROR)
            } else {
                Ok(())
            };
        }
        if self.is_idle(id) {
            return Err(code::PROTOCOL_ERROR);
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        stream.send_window += step as i64;
        if step == 0 {
            self.refuse(id, code::PROTOCOL_ERROR);
        } else if stream.send_window > LARGEST_WINDOW {
            self.refuse(id, code::FLOW_CONTROL_ERROR);
        }
        Ok(())
    }

    fn on_alt_svc(&mut self, id: u32, payload: &[u8]) {
        let Some((length, rest)) = payload.split_first_chunk::<2>() else {
            return;
        };
        let length = u16::from_be_bytes(*length) as usize;
        // Either the stream says whose service it is, or the frame.
        if length > rest.len() || (id == 0) != (length > 0) || rest.len() == length {
            return;
        }
        let (origin, value) = rest.split_at(length);
        self.events.push_back(Event::AltSvc {
            id,
            origin: origin.to_vec(),
            value: value.to_vec(),
        });
    }
    fn on_origins(&mut self, mut payload: &[u8]) {
        let mut origins = Vec::new();
        while let Some((length, rest)) = payload.split_first_chunk::<2>() {
            let length = u16::from_be_bytes(*length) as usize;
            if length > rest.len() {
                return;
            }
            let (origin, after) = rest.split_at(length);
            if !origin.is_empty() {
                origins.push(origin.to_vec());
            }
            payload = after;
        }
        self.events.push_back(Event::Origins(origins));
    }
}

impl Stream {
    /// Whether it would send something if the windows allowed it.
    fn has_output(&self) -> bool {
        self.can_send
            && !self.local_closed
            && (!self.queue.is_empty() || self.is_ended && !self.asked_for_trailers)
    }
}

pub fn pack_settings(entries: &[(u16, u32)]) -> Vec<u8> {
    entries
        .iter()
        .flat_map(|(id, value)| id.to_be_bytes().into_iter().chain(value.to_be_bytes()))
        .collect()
}

/// Takes the padding away.
fn unpad(mut payload: Vec<u8>, flags: u8) -> Result<Vec<u8>, u32> {
    if flags & flag::PADDED != 0 {
        let padding = *payload.first().ok_or(code::FRAME_SIZE_ERROR)? as usize;
        if padding >= payload.len() {
            return Err(code::PROTOCOL_ERROR);
        }
        payload.truncate(payload.len() - padding);
        payload.remove(0);
    }
    Ok(payload)
}

// ---------------------------------------------------------------------------
// Checking messages (RFC 9113, 8.2 and 8.3)

fn is_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.iter().all(|&b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b"!#$%&'*+-.^_`|~".contains(&b)
        })
}
fn is_value(value: &[u8], strict: bool) -> bool {
    let is_space = |b: Option<&u8>| matches!(b, Some(b' ' | b'\t'));
    value.iter().all(|&b| b == b'\t' || b >= b' ' && b != 127)
        && !(strict && (is_space(value.first()) || is_space(value.last())))
}

/// Checks the fields of a message. Those that are no more than odd are left
/// out; what could be understood in two ways is an error.
fn check_fields(
    message: &mut Message,
    fields: Vec<Field>,
    category: i32,
    end: bool,
    connect_protocol: bool,
    strict: bool,
) -> Result<Vec<Field>, ()> {
    let is_request = category == category::REQUEST;
    let is_trailer = message.is_final;
    message.has_begun = true;
    if is_trailer && !end {
        return Err(());
    }
    let mut pseudo: [Option<Vec<u8>>; 6] = Default::default();
    const NAMES: [&[u8]; 6] = [
        b":method",
        b":scheme",
        b":path",
        b":authority",
        b":protocol",
        b":status",
    ];
    let mut has_regular = false;
    let mut has_host = false;
    let mut kept = Vec::with_capacity(fields.len());
    for field in fields {
        if field.name.first() == Some(&b':') {
            let i = NAMES.iter().position(|n| *n == field.name).ok_or(())?;
            let is_ours = (i < 5) == is_request && (i != 4 || connect_protocol);
            if is_trailer
                || has_regular
                || !is_ours
                || pseudo[i].is_some()
                || !is_value(&field.value, true)
            {
                return Err(());
            }
            pseudo[i] = Some(field.value.clone());
            kept.push(field);
            continue;
        }
        has_regular = true;
        if field.name.iter().any(u8::is_ascii_uppercase) {
            return Err(());
        }
        if !is_name(&field.name) || !is_value(&field.value, strict) {
            continue;
        }
        match &*field.name {
            b"connection" | b"keep-alive" | b"proxy-connection" | b"transfer-encoding"
            | b"upgrade" => {
                return Err(());
            }
            b"te" if !field.value.eq_ignore_ascii_case(b"trailers") => return Err(()),
            b"host" => has_host = true,
            b"content-length" if !is_trailer => {
                let text = std::str::from_utf8(&field.value).map_err(drop)?;
                let is_number = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
                if !is_number || message.content_length.is_some() {
                    return Err(());
                }
                message.content_length = Some(text.parse().map_err(drop)?);
            }
            _ => {}
        }
        kept.push(field);
    }
    if is_trailer {
        return if message
            .content_length
            .is_some_and(|l| l != message.received)
        {
            Err(())
        } else {
            Ok(kept)
        };
    }
    let [method, scheme, path, authority, protocol, status] = pseudo;
    if is_request {
        let method = method.ok_or(())?;
        if method == b"CONNECT" && protocol.is_none() {
            if scheme.is_some() || path.is_some() || authority.is_none() {
                return Err(());
            }
        } else {
            let (scheme, path) = (scheme.ok_or(())?, path.ok_or(())?);
            if protocol.is_some() && (method != b"CONNECT" || authority.is_none()) {
                return Err(());
            }
            if authority.is_none() && !has_host {
                return Err(());
            }
            let is_http =
                scheme.eq_ignore_ascii_case(b"http") || scheme.eq_ignore_ascii_case(b"https");
            if is_http && path.first() != Some(&b'/') && !(path == b"*" && method == b"OPTIONS") {
                return Err(());
            }
        }
        message.is_head = method == b"HEAD";
        message.is_final = true;
    } else {
        let status = status.ok_or(())?;
        let &[a @ b'1'..=b'9', b'0'..=b'9', b'0'..=b'9'] = &*status else {
            return Err(());
        };
        if a == b'1' {
            // HTTP/2 has no way to switch protocols. More will follow.
            if end || status == b"101" {
                return Err(());
            }
            message.content_length = None;
            return Ok(kept);
        }
        message.is_final = true;
        if message.is_head || matches!(&*status, b"204" | b"304") {
            message.content_length = message
                .content_length
                .map(|_| 0)
                .filter(|_| !message.is_head);
        }
    }
    if end && message.content_length.is_some_and(|l| l != 0) && !message.is_head {
        return Err(());
    }
    Ok(kept)
}

#[cfg(test)]
mod tests;
