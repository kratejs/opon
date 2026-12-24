//! An incremental parser of HTTP/1 messages that behaves like llhttp: the same
//! strictness, lenient flags, errors and order of events. It knows nothing of
//! JavaScript: the caller asks for the [`next`](Machine::next) event and does
//! what it likes in between, even throwing the parser away.
//!
//! What it is strict about matters. Two programs that disagree on where a
//! message ends let an attacker hide a request in another one, so anything
//! that others might read differently is an error unless a flag allows it.

use std::ops::Range;

pub type Span = Range<usize>;

pub const METHODS: &[&str] = &[
    "DELETE",
    "GET",
    "HEAD",
    "POST",
    "PUT",
    "CONNECT",
    "OPTIONS",
    "TRACE",
    "COPY",
    "LOCK",
    "MKCOL",
    "MOVE",
    "PROPFIND",
    "PROPPATCH",
    "SEARCH",
    "UNLOCK",
    "BIND",
    "REBIND",
    "UNBIND",
    "ACL",
    "REPORT",
    "MKACTIVITY",
    "CHECKOUT",
    "MERGE",
    "M-SEARCH",
    "NOTIFY",
    "SUBSCRIBE",
    "UNSUBSCRIBE",
    "PATCH",
    "PURGE",
    "MKCALENDAR",
    "LINK",
    "UNLINK",
    "SOURCE",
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
    "QUERY",
];
const GET: u8 = 1;
const POST: u8 = 3;
const CONNECT: u8 = 5;
const OPTIONS: u8 = 6;
const SOURCE: u8 = 33;
const PRI: u8 = 34;
const DESCRIBE: u8 = 35;
const FLUSH: u8 = 45;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Request,
    Response,
}

pub mod lenient {
    pub const HEADERS: u32 = 1 << 0;
    pub const CHUNKED_LENGTH: u32 = 1 << 1;
    pub const KEEP_ALIVE: u32 = 1 << 2;
    pub const TRANSFER_ENCODING: u32 = 1 << 3;
    pub const VERSION: u32 = 1 << 4;
    pub const DATA_AFTER_CLOSE: u32 = 1 << 5;
    pub const OPTIONAL_LF_AFTER_CR: u32 = 1 << 6;
    pub const OPTIONAL_CRLF_AFTER_CHUNK: u32 = 1 << 7;
    pub const OPTIONAL_CR_BEFORE_LF: u32 = 1 << 8;
    pub const SPACES_AFTER_CHUNK_SIZE: u32 = 1 << 9;
    pub const HEADER_VALUE_RELAXED: u32 = 1 << 10;
    pub const ALL: u32 = (1 << 11) - 1;
}

mod flag {
    pub const KEEP_ALIVE: u16 = 1 << 0;
    pub const CLOSE: u16 = 1 << 1;
    pub const CONNECTION_UPGRADE: u16 = 1 << 2;
    pub const CHUNKED: u16 = 1 << 3;
    pub const UPGRADE: u16 = 1 << 4;
    pub const CONTENT_LENGTH: u16 = 1 << 5;
    pub const SKIP_BODY: u16 = 1 << 6;
    pub const TRAILING: u16 = 1 << 7;
    pub const TRANSFER_ENCODING: u16 = 1 << 9;
}

/// A code without its `HPE_`, and llhttp's explanation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Error {
    pub code: &'static str,
    pub reason: &'static str,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Event {
    /// Everything is read; more may come.
    End,
    MessageBegin,
    /// The next four may come in pieces.
    Url(Span),
    Status(Span),
    Field(Span),
    /// Comes at least once for each field, maybe empty.
    Value(Span),
    /// Before going on, the caller may call [`Machine::skip_body`] or
    /// [`Machine::expect_upgrade`].
    HeadersComplete,
    Body(Span),
    ChunkHeader,
    /// A part of a name or value after a chunk's size.
    ChunkExtension(Span),
    ChunkComplete,
    MessageComplete,
    /// What follows is another protocol.
    Upgrade,
    /// See [`Machine::error`]. Nothing more can be read.
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Url {
    Start,
    Schema,
    /// After the colon: how many slashes were there.
    Slashes(u8),
    ServerStart,
    Server,
    ServerWithAt,
    Path,
    Query,
    Fragment,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Between messages: empty lines are skipped.
    Start,
    Method,
    SpacesBeforeUrl,
    Url(Url),
    /// A request without a version ends here.
    UrlLf,
    Protocol,
    Major,
    Dot,
    Minor,
    RequestLineEnd,
    RequestLineLf,
    /// After the version of HTTP/2's first request.
    Preface(u8),
    SpaceAfterVersion,
    StatusCode(u8),
    AfterStatusCode,
    StatusText,
    StatusLf,
    HeadersBegin,
    FieldStart,
    Field,
    ValueStart,
    ValueStartLf,
    ValueStartNext,
    Value,
    ValueLf,
    /// After a line, which the next may continue.
    ValueNext,
    HeadersLf,
    /// The caller has heard of `HeadersComplete`.
    AfterHeaders,
    Body,
    BodyUntilEnd,
    ChunkSizeStart,
    ChunkSize,
    ChunkSizeSpaces,
    ChunkSizeLf,
    ChunkExtensionStart,
    ChunkExtensionName,
    ChunkExtensionValueStart,
    ChunkExtensionValue,
    ChunkExtensionQuoted,
    ChunkExtensionEscape,
    ChunkExtensionAfterQuoted,
    ChunkBegin,
    ChunkData,
    ChunkDataEnd,
    ChunkDataLf,
    /// Tells about the end of the message.
    MessageEnd,
    AfterMessage,
    /// The connection was to be closed after the message.
    Closed,
    Failed,
}

/// Fields whose values matter to the parser.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Special {
    None,
    Connection,
    ContentLength,
    TransferEncoding,
    Upgrade,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Finish {
    /// The connection may end here.
    Safe,
    /// It may, and that ends the message.
    CompletesMessage,
    Unsafe,
}

/// Reads `Content-Length`, `Transfer-Encoding` and `Connection`, which may
/// come in pieces.
#[derive(Clone, Copy)]
struct Word {
    bytes: [u8; 18],
    /// `TOO_LONG` if it cannot be any that we look for.
    length: u8,
    /// Spaces came after it.
    has_ended: bool,
}
const TOO_LONG: u8 = u8::MAX;
impl Word {
    const EMPTY: Word = Word {
        bytes: [0; 18],
        length: 0,
        has_ended: false,
    };
    #[inline(always)]
    fn push(&mut self, byte: u8) {
        if (self.length as usize) < self.bytes.len() {
            self.bytes[self.length as usize] = byte.to_ascii_lowercase();
            self.length += 1;
        } else {
            self.length = TOO_LONG;
        }
    }
    fn is(&self, text: &str) -> bool {
        self.length as usize == text.len() && self.bytes[..text.len()] == *text.as_bytes()
    }
}

pub struct Machine {
    pub kind: Kind,
    pub lenient: u32,
    state: State,
    flags: u16,
    /// An index of [`METHODS`].
    pub method: u8,
    pub major: u8,
    pub minor: u8,
    pub status: u16,
    /// Whether what follows the message is another protocol.
    pub upgrade: bool,
    /// What remains of the body or chunk.
    length: u64,
    special: Special,
    word: Word,
    finish: Finish,
    protocol: [u8; 5],
    protocol_length: u8,
    error: Option<Error>,
}

// ---------------------------------------------------------------------------
// Classes of characters

const TOKEN: u8 = 1;
const URL: u8 = 2;
const VALUE: u8 = 4;
const USERINFO: u8 = 8;
/// Everything but a zero and the ends of lines.
const RELAXED: u8 = 16;

static CLASSES: [u8; 256] = {
    let mut classes = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let c = i as u8;
        let mut class = 0;
        if c.is_ascii_alphanumeric() {
            class |= TOKEN | URL | USERINFO;
        }
        if matches!(
            c,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        ) {
            class |= TOKEN;
        }
        // Without `?` and `#`, which have a meaning.
        if c > b' ' && c < 127 && c != b'#' && c != b'?' {
            class |= URL;
        }
        if matches!(
            c,
            b'-' | b'_'
                | b'.'
                | b'!'
                | b'~'
                | b'*'
                | b'\''
                | b'('
                | b')'
                | b'%'
                | b';'
                | b':'
                | b'&'
                | b'='
                | b'+'
                | b'$'
                | b','
        ) {
            class |= USERINFO;
        }
        if c == b'\t' || c >= b' ' && c != 127 {
            class |= VALUE;
        }
        if c != 0 && c != b'\r' && c != b'\n' {
            class |= RELAXED;
        }
        classes[i] = class;
        i += 1;
    }
    classes
};

#[inline(always)]
fn is(byte: u8, class: u8) -> bool {
    CLASSES[byte as usize] & class != 0
}
/// Where the first byte that is not of a class is, or the end.
#[inline(always)]
fn skip(data: &[u8], mut at: usize, class: u8) -> usize {
    while at < data.len() && is(data[at], class) {
        at += 1;
    }
    at
}
fn hex(byte: u8) -> Option<u64> {
    (byte as char).to_digit(16).map(u64::from)
}

// ---------------------------------------------------------------------------

impl Machine {
    pub fn new(kind: Kind, lenient: u32) -> Machine {
        Machine {
            kind,
            lenient,
            state: State::Start,
            flags: 0,
            method: 0,
            major: 0,
            minor: 0,
            status: 0,
            upgrade: false,
            length: 0,
            special: Special::None,
            word: Word::EMPTY,
            finish: Finish::Safe,
            protocol: [0; 5],
            protocol_length: 0,
            error: None,
        }
    }

    pub fn error(&self) -> Option<Error> {
        self.error
    }
    fn allows(&self, flag: u32) -> bool {
        self.lenient & flag != 0
    }
    fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }
    #[cold]
    fn fail(&mut self, code: &'static str, reason: &'static str) -> Event {
        self.error = Some(Error { code, reason });
        self.state = State::Failed;
        Event::Failed
    }

    /// The message has no body, whatever its head says: it answers `HEAD`.
    pub fn skip_body(&mut self) {
        self.flags |= flag::SKIP_BODY;
    }
    /// The same, and another protocol follows: it answers `CONNECT`.
    pub fn expect_upgrade(&mut self) {
        self.flags |= flag::SKIP_BODY;
        self.upgrade = true;
    }

    /// Whether the message ends with the connection, as nothing else says
    /// where.
    fn needs_end(&self) -> bool {
        if self.kind == Kind::Request
            || self.status / 100 == 1
            || matches!(self.status, 204 | 304)
            || self.has(flag::SKIP_BODY)
        {
            return false;
        }
        if self.has(flag::TRANSFER_ENCODING) && !self.has(flag::CHUNKED) {
            return true;
        }
        !self.has(flag::CHUNKED | flag::CONTENT_LENGTH)
    }
    /// Whether another message may follow on the connection.
    pub fn should_keep_alive(&self) -> bool {
        let wanted = if self.major > 0 && self.minor > 0 {
            !self.has(flag::CLOSE)
        } else {
            self.has(flag::KEEP_ALIVE)
        };
        wanted && !self.needs_end()
    }

    /// The connection has ended. Says whether that ends a message, or is an
    /// error.
    pub fn finish(&mut self) -> Result<bool, Error> {
        if let Some(error) = self.error {
            return Err(error);
        }
        match self.finish {
            Finish::Safe => Ok(false),
            Finish::CompletesMessage => {
                self.finish = Finish::Safe;
                self.state = State::Closed;
                Ok(true)
            }
            Finish::Unsafe => {
                self.fail("INVALID_EOF_STATE", "Invalid EOF state");
                Err(self.error.expect("just set"))
            }
        }
    }

    /// Reads on from `at` to the next event. The spans of events are of
    /// `data`.
    pub fn next(&mut self, data: &[u8], at: &mut usize) -> Event {
        loop {
            // These wait for no more input.
            match self.state {
                State::AfterHeaders => match self.after_headers() {
                    Some(event) => return event,
                    None => continue,
                },
                State::ChunkBegin => {
                    if self.length == 0 {
                        self.flags |= flag::TRAILING;
                        self.state = State::FieldStart;
                    } else {
                        self.state = State::ChunkData;
                    }
                    return Event::ChunkHeader;
                }
                State::MessageEnd => {
                    self.finish = Finish::Safe;
                    self.state = State::AfterMessage;
                    return Event::MessageComplete;
                }
                State::AfterMessage => {
                    if self.upgrade {
                        self.state = State::Start;
                        return Event::Upgrade;
                    }
                    let goes_on = self.should_keep_alive() || self.allows(lenient::KEEP_ALIVE);
                    self.state = if goes_on { State::Start } else { State::Closed };
                    continue;
                }
                State::Failed => return Event::Failed,
                _ => {}
            }
            let Some(&byte) = data.get(*at) else {
                return Event::End;
            };
            let event = self.step(data, at, byte);
            if let Some(event) = event {
                return event;
            }
        }
    }

    /// Reads at least one byte, or goes to another state.
    #[inline(always)]
    fn step(&mut self, data: &[u8], at: &mut usize, byte: u8) -> Option<Event> {
        match self.state {
            State::Start => {
                if byte == b'\r' || byte == b'\n' {
                    *at += 1;
                    return None;
                }
                self.flags = 0;
                self.length = 0;
                self.upgrade = false;
                self.status = 0;
                self.word = Word::EMPTY;
                self.protocol_length = 0;
                self.finish = Finish::Unsafe;
                self.state = if self.kind == Kind::Request {
                    State::Method
                } else {
                    State::Protocol
                };
                return Some(Event::MessageBegin);
            }
            State::Closed => {
                if byte != b'\r' && byte != b'\n' && !self.allows(lenient::DATA_AFTER_CLOSE) {
                    return Some(self.fail("CLOSED_CONNECTION", "Data after `Connection: close`"));
                }
                *at += 1;
            }

            // --- The first line of a request ---------------------------------
            State::Method => {
                let known = |m: &&str| m.len() == self.word.length as usize;
                let so_far = &self.word.bytes[..self.word.length as usize];
                if byte == b' ' {
                    let method = METHODS
                        .iter()
                        .position(|m| known(m) && m.as_bytes() == so_far);
                    let Some(method) = method else {
                        return Some(self.fail("INVALID_METHOD", "Invalid method encountered"));
                    };
                    self.method = method as u8;
                    self.state = State::SpacesBeforeUrl;
                    *at += 1;
                    return None;
                }
                let i = so_far.len();
                let goes_on = METHODS.iter().any(|m| {
                    m.len() > i && &m.as_bytes()[..i] == so_far && m.as_bytes()[i] == byte
                });
                if !goes_on {
                    let is_method = METHODS.iter().any(|m| m.as_bytes() == so_far);
                    let reason = if is_method {
                        "Expected space after method"
                    } else {
                        "Invalid method encountered"
                    };
                    return Some(self.fail("INVALID_METHOD", reason));
                }
                // Not `push`, which changes the case.
                self.word.bytes[i] = byte;
                self.word.length += 1;
                *at += 1;
            }
            State::SpacesBeforeUrl => {
                if byte == b' ' {
                    *at += 1;
                } else {
                    self.state = State::Url(if self.method == CONNECT {
                        Url::ServerStart
                    } else {
                        Url::Start
                    });
                }
            }
            State::Url(part) => return self.url(data, at, part),
            State::UrlLf => {
                if byte != b'\n' {
                    return Some(self.fail("CR_EXPECTED", "Expected CRLF"));
                }
                *at += 1;
                (self.major, self.minor) = (0, 9);
                self.state = State::HeadersBegin;
            }
            State::Protocol => {
                if byte == b' ' && self.protocol_length == 0 && self.kind == Kind::Request {
                    *at += 1;
                    return None;
                }
                let i = self.protocol_length as usize;
                self.protocol[i] = byte;
                let so_far = &self.protocol[..=i];
                let Some(protocol) = ["HTTP/", "RTSP/", "ICE/"]
                    .iter()
                    .find(|p| p.as_bytes().starts_with(so_far))
                else {
                    return Some(self.fail("INVALID_CONSTANT", "Expected HTTP/, RTSP/ or ICE/"));
                };
                *at += 1;
                self.protocol_length += 1;
                if so_far.len() == protocol.len() {
                    if self.kind == Kind::Request
                        && let Some(reason) = self.wrong_method(protocol)
                    {
                        return Some(self.fail("INVALID_CONSTANT", reason));
                    }
                    self.state = State::Major;
                }
            }
            State::Major => {
                if !byte.is_ascii_digit() {
                    return Some(self.fail("INVALID_VERSION", "Invalid major version"));
                }
                self.major = byte - b'0';
                *at += 1;
                self.state = State::Dot;
            }
            State::Dot => {
                if byte != b'.' {
                    return Some(self.fail("INVALID_VERSION", "Expected dot"));
                }
                *at += 1;
                self.state = State::Minor;
            }
            State::Minor => {
                if !byte.is_ascii_digit() {
                    return Some(self.fail("INVALID_VERSION", "Invalid minor version"));
                }
                self.minor = byte - b'0';
                let version = (self.major, self.minor);
                if !matches!(version, (0, 9) | (1, 0) | (1, 1) | (2, 0))
                    && !self.allows(lenient::VERSION)
                {
                    return Some(self.fail("INVALID_VERSION", "Invalid HTTP version"));
                }
                *at += 1;
                self.state = match self.kind {
                    Kind::Request if self.method == PRI => State::Preface(0),
                    Kind::Request => State::RequestLineEnd,
                    Kind::Response => State::SpaceAfterVersion,
                };
            }
            State::Preface(i) => {
                const REST: &[u8] = b"\r\n\r\nSM\r\n\r\n";
                if byte != REST[i as usize] || (self.major, self.minor) != (2, 0) {
                    return Some(
                        self.fail("INVALID_VERSION", "Expected HTTP/2 Connection Preface"),
                    );
                }
                *at += 1;
                if i as usize + 1 == REST.len() {
                    return Some(self.fail("PAUSED_H2_UPGRADE", "Pause on PRI/Upgrade"));
                }
                self.state = State::Preface(i + 1);
            }
            State::RequestLineEnd => {
                match byte {
                    b'\r' => self.state = State::RequestLineLf,
                    b'\n' if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) => {
                        self.state = State::HeadersBegin
                    }
                    _ => return Some(self.fail("INVALID_VERSION", "Expected CRLF after version")),
                }
                *at += 1;
            }
            State::RequestLineLf => {
                return self.line_feed(
                    at,
                    byte,
                    State::HeadersBegin,
                    "Expected CRLF after version",
                );
            }

            // --- The first line of a response --------------------------------
            State::SpaceAfterVersion => {
                if byte != b' ' {
                    return Some(self.fail("INVALID_VERSION", "Expected space after version"));
                }
                *at += 1;
                self.state = State::StatusCode(0);
            }
            State::StatusCode(digits) => {
                if !byte.is_ascii_digit() {
                    return Some(self.fail("INVALID_STATUS", "Invalid status code"));
                }
                self.status = self.status * 10 + (byte - b'0') as u16;
                *at += 1;
                self.state = if digits == 2 {
                    State::AfterStatusCode
                } else {
                    State::StatusCode(digits + 1)
                };
            }
            State::AfterStatusCode => match byte {
                b' ' => {
                    *at += 1;
                    self.state = State::StatusText;
                }
                b'\r' | b'\n' => self.state = State::StatusText,
                _ => return Some(self.fail("INVALID_STATUS", "Invalid response status")),
            },
            State::StatusText => {
                let start = *at;
                while *at < data.len() && data[*at] != b'\r' && data[*at] != b'\n' {
                    *at += 1;
                }
                if *at > start {
                    return Some(Event::Status(start..*at));
                }
                if byte == b'\r' {
                    self.state = State::StatusLf;
                } else if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) {
                    self.state = State::HeadersBegin;
                } else {
                    return Some(
                        self.fail("CR_EXPECTED", "Missing expected CR after response line"),
                    );
                }
                *at += 1;
            }
            State::StatusLf => {
                return self.line_feed(at, byte, State::HeadersBegin, "Expected LF after CR");
            }

            // --- Header fields -------------------------------------------------
            State::HeadersBegin => {
                if byte == b' ' && !self.allows(lenient::HEADERS) {
                    return Some(
                        self.fail("UNEXPECTED_SPACE", "Unexpected space after start line"),
                    );
                }
                self.state = State::FieldStart;
            }
            State::FieldStart => match byte {
                b'\r' => {
                    *at += 1;
                    self.state = State::HeadersLf;
                }
                b'\n' if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) => {
                    *at += 1;
                    return self.headers_done();
                }
                _ if is(byte, TOKEN) => {
                    self.word = Word::EMPTY;
                    self.state = State::Field;
                }
                _ => return Some(self.fail("INVALID_HEADER_TOKEN", "Invalid header token")),
            },
            State::Field => {
                let start = *at;
                *at = skip(data, start, TOKEN);
                if *at > start {
                    let name = &data[start..*at];
                    if name.len() + self.word.length as usize > self.word.bytes.len() {
                        self.word.length = TOO_LONG;
                    } else {
                        name.iter().for_each(|&byte| self.word.push(byte));
                    }
                    return Some(Event::Field(start..*at));
                }
                match byte {
                    b':' => {
                        *at += 1;
                        return self.begin_value();
                    }
                    // Others may drop a space here, or the whole line.
                    b' ' if self.allows(lenient::HEADERS) => *at += 1,
                    _ => return Some(self.fail("INVALID_HEADER_TOKEN", "Invalid header token")),
                }
            }
            State::ValueStart => match byte {
                b' ' | b'\t' => *at += 1,
                b'\r' => {
                    *at += 1;
                    self.state = State::ValueStartLf;
                }
                b'\n' if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) => {
                    *at += 1;
                    self.state = State::ValueStartNext;
                }
                b'\n' => {
                    return Some(self.fail("INVALID_HEADER_TOKEN", "Invalid header value char"));
                }
                _ => self.state = State::Value,
            },
            State::ValueStartLf => {
                return self.line_feed(
                    at,
                    byte,
                    State::ValueStartNext,
                    "Missing expected LF after header value",
                );
            }
            State::ValueStartNext => {
                if byte == b' ' || byte == b'\t' {
                    if !self.allows(lenient::HEADERS) {
                        return Some(
                            self.fail("INVALID_HEADER_TOKEN", "Invalid header value char"),
                        );
                    }
                    self.state = State::ValueStart;
                    return None;
                }
                if self.special == Special::ContentLength {
                    return Some(self.fail("INVALID_CONTENT_LENGTH", "Empty Content-Length"));
                }
                self.end_value();
                self.state = State::FieldStart;
                return Some(Event::Value(*at..*at));
            }
            State::Value => return self.value(data, at),
            State::ValueLf => {
                return self.line_feed(
                    at,
                    byte,
                    State::ValueNext,
                    "Missing expected LF after header value",
                );
            }
            State::ValueNext => {
                if byte == b' ' || byte == b'\t' {
                    if !self.allows(lenient::HEADERS) {
                        return Some(self.fail(
                            "INVALID_HEADER_TOKEN",
                            "Unexpected whitespace after header value",
                        ));
                    }
                    self.state = State::Value;
                    return None;
                }
                self.end_value();
                self.state = State::FieldStart;
            }
            State::HeadersLf => {
                if byte == b'\n' {
                    *at += 1;
                } else if !self.allows(lenient::OPTIONAL_LF_AFTER_CR) {
                    return Some(self.fail("STRICT", "Expected LF after headers"));
                }
                return self.headers_done();
            }

            // --- Bodies ----------------------------------------------------------
            State::Body | State::ChunkData => {
                let start = *at;
                let n = ((data.len() - start) as u64).min(self.length);
                self.length -= n;
                *at += n as usize;
                if self.length == 0 {
                    self.state = if self.state == State::Body {
                        State::MessageEnd
                    } else {
                        State::ChunkDataEnd
                    };
                }
                return Some(Event::Body(start..*at));
            }
            State::BodyUntilEnd => {
                let start = std::mem::replace(at, data.len());
                return Some(Event::Body(start..data.len()));
            }
            State::ChunkSizeStart => {
                if hex(byte).is_none() {
                    return Some(
                        self.fail("INVALID_CHUNK_SIZE", "Invalid character in chunk size"),
                    );
                }
                self.length = 0;
                self.state = State::ChunkSize;
            }
            State::ChunkSize => {
                if let Some(digit) = hex(byte) {
                    if self.length >> 60 != 0 {
                        return Some(self.fail("INVALID_CHUNK_SIZE", "Chunk size overflow"));
                    }
                    self.length = self.length << 4 | digit;
                    *at += 1;
                    return None;
                }
                return self.after_chunk_size(at, byte);
            }
            State::ChunkSizeSpaces => {
                if byte == b' ' {
                    *at += 1;
                    return None;
                }
                return self.after_chunk_size(at, byte);
            }
            State::ChunkSizeLf => {
                return self.line_feed(at, byte, State::ChunkBegin, "Expected LF after chunk size");
            }
            State::ChunkExtensionStart => {
                if !is(byte, TOKEN) {
                    return Some(self.fail("STRICT", "Invalid character in chunk extensions"));
                }
                self.state = State::ChunkExtensionName;
            }
            State::ChunkExtensionName | State::ChunkExtensionValue => {
                let is_name = self.state == State::ChunkExtensionName;
                let start = *at;
                *at = skip(data, start, TOKEN);
                if *at > start {
                    return Some(Event::ChunkExtension(start..*at));
                }
                let reason = if is_name {
                    "Invalid character in chunk extensions name"
                } else {
                    "Invalid character in chunk extensions value"
                };
                if is_name && byte == b'=' {
                    *at += 1;
                    self.state = State::ChunkExtensionValueStart;
                    return None;
                }
                return self.after_chunk_extension(at, byte, reason);
            }
            State::ChunkExtensionValueStart => {
                if byte == b'"' {
                    *at += 1;
                    self.state = State::ChunkExtensionQuoted;
                } else if is(byte, TOKEN) {
                    self.state = State::ChunkExtensionValue;
                } else {
                    return Some(
                        self.fail("STRICT", "Invalid character in chunk extensions value"),
                    );
                }
            }
            State::ChunkExtensionQuoted => {
                let start = *at;
                while *at < data.len() && is(data[*at], VALUE) && !matches!(data[*at], b'"' | b'\\')
                {
                    *at += 1;
                }
                if *at > start {
                    return Some(Event::ChunkExtension(start..*at));
                }
                self.state = match byte {
                    b'"' => State::ChunkExtensionAfterQuoted,
                    b'\\' => State::ChunkExtensionEscape,
                    _ => {
                        return Some(self.fail(
                            "STRICT",
                            "Invalid character in chunk extensions quoted value",
                        ));
                    }
                };
                *at += 1;
            }
            State::ChunkExtensionEscape => {
                if !is(byte, VALUE) {
                    return Some(self.fail(
                        "STRICT",
                        "Invalid quoted-pair in chunk extensions quoted value",
                    ));
                }
                *at += 1;
                self.state = State::ChunkExtensionQuoted;
                return Some(Event::ChunkExtension(*at - 1..*at));
            }
            State::ChunkExtensionAfterQuoted => {
                return self.after_chunk_extension(
                    at,
                    byte,
                    "Invalid character in chunk extensions quote value",
                );
            }
            State::ChunkDataEnd => match byte {
                b'\r' => {
                    *at += 1;
                    self.state = State::ChunkDataLf;
                }
                b'\n' if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) => {
                    *at += 1;
                    self.state = State::ChunkSizeStart;
                    return Some(Event::ChunkComplete);
                }
                _ if self.allows(lenient::OPTIONAL_CRLF_AFTER_CHUNK) => {
                    self.state = State::ChunkSizeStart;
                    return Some(Event::ChunkComplete);
                }
                _ => return Some(self.fail("STRICT", "Expected LF after chunk data")),
            },
            State::ChunkDataLf => {
                if byte == b'\n' {
                    *at += 1;
                } else if !self.allows(lenient::OPTIONAL_LF_AFTER_CR) {
                    return Some(self.fail("STRICT", "Expected LF after chunk data"));
                }
                self.state = State::ChunkSizeStart;
                return Some(Event::ChunkComplete);
            }
            State::AfterHeaders
            | State::ChunkBegin
            | State::MessageEnd
            | State::AfterMessage
            | State::Failed => {
                unreachable!("dealt with before a byte is looked at")
            }
        }
        None
    }

    /// Reads the line feed that must follow a carriage return.
    fn line_feed(
        &mut self,
        at: &mut usize,
        byte: u8,
        then: State,
        reason: &'static str,
    ) -> Option<Event> {
        if byte == b'\n' {
            *at += 1;
        } else if !self.allows(lenient::OPTIONAL_LF_AFTER_CR) {
            return Some(self.fail("LF_EXPECTED", reason));
        }
        self.state = then;
        None
    }

    fn wrong_method(&self, protocol: &str) -> Option<&'static str> {
        let method = self.method;
        match protocol {
            "HTTP/" => (DESCRIBE..=FLUSH)
                .contains(&method)
                .then_some("Invalid method for HTTP/x.x request"),
            "RTSP/" => {
                let is_known =
                    matches!(method, GET | POST | OPTIONS) || (DESCRIBE..=FLUSH).contains(&method);
                (!is_known).then_some("Invalid method for RTSP/x.x request")
            }
            _ => (method != SOURCE).then_some("Expected SOURCE method for ICE/x.x request"),
        }
    }

    fn url(&mut self, data: &[u8], at: &mut usize, mut part: Url) -> Option<Event> {
        let start = *at;
        while let Some(&byte) = data.get(*at) {
            part = match (part, byte) {
                (
                    Url::Server | Url::ServerWithAt | Url::Path | Url::Query | Url::Fragment,
                    b' ' | b'\r' | b'\n',
                ) => {
                    // Its end. The span comes first.
                    if *at > start {
                        self.state = State::Url(part);
                        return Some(Event::Url(start..*at));
                    }
                    if byte == b'\n' && !self.allows(lenient::OPTIONAL_CR_BEFORE_LF) {
                        return Some(self.fail("CR_EXPECTED", "Expected CRLF"));
                    }
                    *at += 1;
                    self.state = match byte {
                        b' ' => State::Protocol,
                        b'\r' => State::UrlLf,
                        _ => {
                            (self.major, self.minor) = (0, 9);
                            State::HeadersBegin
                        }
                    };
                    return None;
                }
                (Url::Start, b'/' | b'*') => Url::Path,
                (Url::Start | Url::Schema, _) if byte.is_ascii_alphabetic() => Url::Schema,
                (Url::Start, _) => {
                    return Some(self.fail("INVALID_URL", "Unexpected start char in url"));
                }
                (Url::Schema, b':') => Url::Slashes(0),
                (Url::Slashes(0), b'/') => Url::Slashes(1),
                (Url::Slashes(1), b'/') => Url::ServerStart,
                (Url::Schema | Url::Slashes(_), _) => {
                    return Some(self.fail("INVALID_URL", "Unexpected char in url schema"));
                }
                (Url::Server | Url::ServerWithAt, b'/') => Url::Path,
                (Url::Server | Url::ServerWithAt, b'?') => Url::Query,
                (Url::ServerWithAt, b'@') => {
                    return Some(self.fail("INVALID_URL", "Double @ in url"));
                }
                (Url::ServerStart | Url::Server, b'@') => Url::ServerWithAt,
                (Url::ServerStart, _) if is(byte, USERINFO) || matches!(byte, b'[' | b']') => {
                    Url::Server
                }
                (Url::Server | Url::ServerWithAt, _)
                    if is(byte, USERINFO) || matches!(byte, b'[' | b']') =>
                {
                    part
                }
                (Url::ServerStart | Url::Server | Url::ServerWithAt, _) => {
                    return Some(self.fail("INVALID_URL", "Unexpected char in url server"));
                }
                (Url::Path, b'?') => Url::Query,
                (Url::Path | Url::Query, b'#') => Url::Fragment,
                (Url::Query, b'?') | (Url::Fragment, b'?' | b'#') => part,
                (Url::Path | Url::Query | Url::Fragment, _) if is(byte, URL) => {
                    *at = skip(data, *at, URL);
                    continue;
                }
                (Url::Path, _) => {
                    return Some(self.fail("INVALID_URL", "Unexpected char in url path"));
                }
                (Url::Query, _) => {
                    return Some(self.fail("INVALID_URL", "Unexpected char in url query"));
                }
                (Url::Fragment, _) => {
                    return Some(self.fail("INVALID_URL", "Unexpected char in url fragment"));
                }
            };
            *at += 1;
        }
        self.state = State::Url(part);
        Some(Event::Url(start..*at))
    }

    /// After the colon.
    fn begin_value(&mut self) -> Option<Event> {
        self.special = match self.word.length {
            10 if self.word.is("connection") => Special::Connection,
            16 if self.word.is("proxy-connection") => Special::Connection,
            14 if self.word.is("content-length") => Special::ContentLength,
            17 if self.word.is("transfer-encoding") => Special::TransferEncoding,
            7 if self.word.is("upgrade") => Special::Upgrade,
            _ => Special::None,
        };
        self.word = Word::EMPTY;
        self.state = State::ValueStart;
        match self.special {
            Special::ContentLength => {
                if self.has(flag::CONTENT_LENGTH) {
                    return Some(self.fail(
                        "UNEXPECTED_CONTENT_LENGTH",
                        "Content-Length already present",
                    ));
                }
                if self.has(flag::TRANSFER_ENCODING) && !self.allows(lenient::CHUNKED_LENGTH) {
                    return Some(self.fail(
                        "UNEXPECTED_CONTENT_LENGTH",
                        "Content-Length can't be present with Transfer-Encoding",
                    ));
                }
                self.length = 0;
            }
            Special::TransferEncoding => {
                if self.has(flag::CONTENT_LENGTH) && !self.allows(lenient::CHUNKED_LENGTH) {
                    return Some(self.fail(
                        "INVALID_TRANSFER_ENCODING",
                        "Transfer-Encoding can't be present with Content-Length",
                    ));
                }
                // Of several, the last coding counts.
                self.flags = (self.flags | flag::TRANSFER_ENCODING) & !flag::CHUNKED;
            }
            Special::Upgrade => self.flags |= flag::UPGRADE,
            _ => {}
        }
        None
    }

    fn value(&mut self, data: &[u8], at: &mut usize) -> Option<Event> {
        let start = *at;
        let class = if self.lenient & (lenient::HEADERS | lenient::HEADER_VALUE_RELAXED) != 0 {
            RELAXED
        } else {
            VALUE
        };
        *at = skip(data, start, class);
        // Everything at all, but for the ends of lines.
        if self.allows(lenient::HEADERS) {
            while data.get(*at) == Some(&0) {
                *at = skip(data, *at + 1, class);
            }
        }
        if *at > start {
            if self.special != Special::None
                && let Err((i, code, reason)) = self.read_special(&data[start..*at])
            {
                *at = start + i;
                return Some(self.fail(code, reason));
            }
            return Some(Event::Value(start..*at));
        }
        match data[*at] {
            b'\r' => self.state = State::ValueLf,
            b'\n' if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) => self.state = State::ValueNext,
            b'\n' => {
                return Some(self.fail("CR_EXPECTED", "Missing expected CR after header value"));
            }
            _ => return Some(self.fail("INVALID_HEADER_TOKEN", "Invalid header value char")),
        }
        *at += 1;
        None
    }

    /// Reads a piece of a value that matters. An error says where it is.
    fn read_special(&mut self, bytes: &[u8]) -> Result<(), (usize, &'static str, &'static str)> {
        for (i, &byte) in bytes.iter().enumerate() {
            let is_space = byte == b' ' || byte == b'\t';
            match self.special {
                Special::ContentLength => {
                    if is_space {
                        self.word.has_ended = true;
                    } else if byte.is_ascii_digit() && !self.word.has_ended {
                        let digit = (byte - b'0') as u64;
                        match self
                            .length
                            .checked_mul(10)
                            .and_then(|l| l.checked_add(digit))
                        {
                            Some(length) => self.length = length,
                            None => {
                                return Err((
                                    i,
                                    "INVALID_CONTENT_LENGTH",
                                    "Content-Length overflow",
                                ));
                            }
                        }
                    } else {
                        return Err((
                            i,
                            "INVALID_CONTENT_LENGTH",
                            "Invalid character in Content-Length",
                        ));
                    }
                }
                Special::TransferEncoding | Special::Connection if byte == b',' => {
                    if self.special == Special::Connection {
                        self.end_option();
                    } else if self.word.is("chunked")
                        && self.kind == Kind::Request
                        && !self.allows(lenient::TRANSFER_ENCODING)
                    {
                        // Chunked has to be the last. Who takes the first one
                        // for true sees another end than we do.
                        return Err((
                            i,
                            "INVALID_TRANSFER_ENCODING",
                            "Invalid `Transfer-Encoding` header value",
                        ));
                    }
                    self.word = Word::EMPTY;
                }
                Special::TransferEncoding if byte == b'\t' && self.word.length > 0 => {
                    self.word.length = TOO_LONG
                }
                Special::TransferEncoding | Special::Connection => {
                    if is_space {
                        self.word.has_ended = self.word.length > 0;
                    } else if self.word.has_ended {
                        self.word.length = TOO_LONG;
                    } else {
                        self.word.push(byte);
                    }
                }
                Special::None | Special::Upgrade => return Ok(()),
            }
        }
        Ok(())
    }
    /// A member of the list in `Connection` has ended.
    fn end_option(&mut self) {
        for (name, flag) in [
            ("keep-alive", flag::KEEP_ALIVE),
            ("close", flag::CLOSE),
            ("upgrade", flag::CONNECTION_UPGRADE),
        ] {
            if self.word.is(name) {
                self.flags |= flag;
            }
        }
    }
    fn end_value(&mut self) {
        match self.special {
            Special::ContentLength => self.flags |= flag::CONTENT_LENGTH,
            Special::TransferEncoding if self.word.is("chunked") => self.flags |= flag::CHUNKED,
            Special::Connection => self.end_option(),
            _ => {}
        }
        self.special = Special::None;
    }

    /// After the empty line.
    fn headers_done(&mut self) -> Option<Event> {
        if self.has(flag::TRAILING) {
            self.state = State::MessageEnd;
            return Some(Event::ChunkComplete);
        }
        let is_request = self.kind == Kind::Request;
        self.upgrade = if self.has(flag::UPGRADE) && self.has(flag::CONNECTION_UPGRADE) {
            is_request || self.status == 101
        } else {
            is_request && self.method == CONNECT
        };
        self.state = State::AfterHeaders;
        Some(Event::HeadersComplete)
    }

    /// Decides how the body is delimited (RFC 9112, 6.3).
    fn after_headers(&mut self) -> Option<Event> {
        let is_request = self.kind == Kind::Request;
        let has_body = self.has(flag::CHUNKED) || self.has(flag::CONTENT_LENGTH) && self.length > 0;
        self.state = if self.upgrade
            && (is_request && self.method == CONNECT || self.has(flag::SKIP_BODY) || !has_body)
            || !is_request && self.status == 101
        {
            self.upgrade = true;
            State::MessageEnd
        } else if self.has(flag::SKIP_BODY)
            || !is_request && (self.status / 100 == 1 || matches!(self.status, 204 | 304))
        {
            State::MessageEnd
        } else if self.has(flag::CHUNKED) {
            State::ChunkSizeStart
        } else if self.has(flag::TRANSFER_ENCODING) {
            if is_request
                && self.lenient & (lenient::CHUNKED_LENGTH | lenient::TRANSFER_ENCODING) == 0
            {
                return Some(self.fail(
                    "INVALID_TRANSFER_ENCODING",
                    "Request has invalid `Transfer-Encoding`",
                ));
            }
            self.finish = Finish::CompletesMessage;
            State::BodyUntilEnd
        } else if self.has(flag::CONTENT_LENGTH) {
            if self.length == 0 {
                State::MessageEnd
            } else {
                State::Body
            }
        } else if self.needs_end() {
            self.finish = Finish::CompletesMessage;
            State::BodyUntilEnd
        } else {
            State::MessageEnd
        };
        None
    }

    /// What follows the digits of a chunk's size.
    fn after_chunk_size(&mut self, at: &mut usize, byte: u8) -> Option<Event> {
        self.state = match byte {
            b'\r' => State::ChunkSizeLf,
            b'\n' if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) => State::ChunkBegin,
            b'\n' => return Some(self.fail("CR_EXPECTED", "Missing expected CR after chunk size")),
            b';' => State::ChunkExtensionStart,
            b' ' if self.allows(lenient::SPACES_AFTER_CHUNK_SIZE) => State::ChunkSizeSpaces,
            _ => return Some(self.fail("INVALID_CHUNK_SIZE", "Invalid character in chunk size")),
        };
        *at += 1;
        None
    }
    fn after_chunk_extension(
        &mut self,
        at: &mut usize,
        byte: u8,
        reason: &'static str,
    ) -> Option<Event> {
        self.state = match byte {
            b';' => State::ChunkExtensionStart,
            b'\r' => State::ChunkSizeLf,
            b'\n' if self.allows(lenient::OPTIONAL_CR_BEFORE_LF) => State::ChunkBegin,
            b'\n' => {
                return Some(self.fail("CR_EXPECTED", "Missing expected CR after chunk extension"));
            }
            _ => return Some(self.fail("STRICT", reason)),
        };
        *at += 1;
        None
    }
}

#[cfg(test)]
mod tests;
