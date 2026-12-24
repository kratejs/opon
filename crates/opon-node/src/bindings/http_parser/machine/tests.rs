use super::*;

/// What a message amounts to, with the pieces of spans put together.
#[derive(Default, Debug, PartialEq)]
struct Seen {
    log: Vec<String>,
    error: Option<&'static str>,
    read: usize,
}

fn run(kind: Kind, flags: u32, input: &[u8], piece: usize) -> Seen {
    let mut machine = Machine::new(kind, flags);
    let mut seen = Seen::default();
    let add = |log: &mut Vec<String>, tag: &str, bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        match log.last_mut().filter(|last| last.starts_with(tag)) {
            Some(last) => last.push_str(&text),
            None => log.push(format!("{tag}{text}")),
        }
    };
    'all: for data in input.chunks(piece) {
        let mut at = 0;
        loop {
            match machine.next(data, &mut at) {
                Event::End => break,
                Event::Url(s) => add(&mut seen.log, "url=", &data[s]),
                Event::Status(s) => add(&mut seen.log, "status=", &data[s]),
                Event::Field(s) => add(&mut seen.log, "field=", &data[s]),
                Event::Value(s) => add(&mut seen.log, "value=", &data[s]),
                Event::Body(s) => add(&mut seen.log, "body=", &data[s]),
                Event::ChunkExtension(s) => add(&mut seen.log, "extension=", &data[s]),
                Event::Failed => {
                    seen.error = machine.error().map(|e| e.code);
                    seen.read += at;
                    break 'all;
                }
                Event::Upgrade => {
                    seen.log.push("upgrade".into());
                    seen.read += at;
                    break 'all;
                }
                Event::MessageBegin => {}
                event => seen.log.push(format!("{event:?}")),
            }
        }
        seen.read += at;
    }
    seen
}
/// Runs it whole and byte by byte, which must come to the same.
fn parse(kind: Kind, flags: u32, input: &str) -> Seen {
    let whole = run(kind, flags, input.as_bytes(), usize::MAX);
    for piece in [1, 2, 3, 7] {
        assert_eq!(
            whole,
            run(kind, flags, input.as_bytes(), piece),
            "in pieces of {piece}: {input:?}"
        );
    }
    whole
}
fn error(input: &str) -> Option<&'static str> {
    parse(Kind::Request, 0, input).error
}

#[test]
fn a_request() {
    let seen = parse(
        Kind::Request,
        0,
        "\r\nPOST /a?b#c HTTP/1.1\r\nHost: x \r\nEmpty:\r\nContent-Length: 3\r\n\r\nabcGET",
    );
    let expected = [
        "url=/a?b#c",
        "field=Host",
        "value=x ",
        "field=Empty",
        "value=",
        "field=Content-Length",
        "value=3",
        "HeadersComplete",
        "body=abc",
        "MessageComplete",
    ];
    assert_eq!(seen.log, expected);
    assert_eq!(seen.error, None);
}

#[test]
fn chunks() {
    let seen = parse(
        Kind::Request,
        0,
        "PUT / HTTP/1.1\r\nTransfer-Encoding: gzip, Chunked\r\n\r\n3;a=b;c=\"d\\\"\"\r\nabc\r\n0\r\nT: 1\r\n\r\n",
    );
    assert_eq!(seen.error, None);
    assert_eq!(
        seen.log[4..],
        [
            "extension=abcd\"",
            "ChunkHeader",
            "body=abc",
            "ChunkComplete",
            "ChunkHeader",
            "field=T",
            "value=1",
            "ChunkComplete",
            "MessageComplete",
        ]
    );
}

#[test]
fn ways_to_hide_a_request() {
    let head = "POST / HTTP/1.1\r\n";
    for (rest, code) in [
        (
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\n",
            "UNEXPECTED_CONTENT_LENGTH",
        ),
        (
            "Content-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "INVALID_TRANSFER_ENCODING",
        ),
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 1\r\n\r\n",
            "UNEXPECTED_CONTENT_LENGTH",
        ),
        (
            "Transfer-Encoding: chunked, gzip\r\n\r\n",
            "INVALID_TRANSFER_ENCODING",
        ),
        (
            "Transfer-Encoding: chunkedchunked\r\n\r\n",
            "INVALID_TRANSFER_ENCODING",
        ),
        (
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: x\r\n\r\n",
            "INVALID_TRANSFER_ENCODING",
        ),
        (
            "Transfer-Encoding: \x0bchunked\r\n\r\n",
            "INVALID_HEADER_TOKEN",
        ),
        ("Content-Length: +1\r\n\r\n", "INVALID_CONTENT_LENGTH"),
        ("Content-Length: 1 2\r\n\r\n", "INVALID_CONTENT_LENGTH"),
        ("Content-Length: 1,1\r\n\r\n", "INVALID_CONTENT_LENGTH"),
        ("Content-Length: \r\n\r\n", "INVALID_CONTENT_LENGTH"),
        (
            "Content-Length: 18446744073709551616\r\n\r\n",
            "INVALID_CONTENT_LENGTH",
        ),
        ("Content-Length : 1\r\n\r\n", "INVALID_HEADER_TOKEN"),
        (" Content-Length: 1\r\n\r\n", "UNEXPECTED_SPACE"),
        ("A: b\r\n c\r\n\r\n", "INVALID_HEADER_TOKEN"),
        ("A: b\nContent-Length: 1\r\n\r\n", "CR_EXPECTED"),
        ("A: b\rContent-Length: 1\r\n\r\n", "LF_EXPECTED"),
        ("A: b\r\n\rZ", "STRICT"),
        ("A: b\0\r\n\r\n", "INVALID_HEADER_TOKEN"),
        (
            "Transfer-Encoding: chunked\r\n\r\n+1\r\n",
            "INVALID_CHUNK_SIZE",
        ),
        (
            "Transfer-Encoding: chunked\r\n\r\n0x1\r\n",
            "INVALID_CHUNK_SIZE",
        ),
        (
            "Transfer-Encoding: chunked\r\n\r\n1 \r\n",
            "INVALID_CHUNK_SIZE",
        ),
        ("Transfer-Encoding: chunked\r\n\r\n1\na", "CR_EXPECTED"),
        ("Transfer-Encoding: chunked\r\n\r\n2;\nxx", "STRICT"),
        (
            "Transfer-Encoding: chunked\r\n\r\n10000000000000000\r\n",
            "INVALID_CHUNK_SIZE",
        ),
        ("Transfer-Encoding: chunked\r\n\r\n1\r\nab", "STRICT"),
        (
            "Connection: close\r\n\r\nGET / HTTP/1.1\r\n",
            "CLOSED_CONNECTION",
        ),
    ] {
        assert_eq!(error(&format!("{head}{rest}")), Some(code), "{rest:?}");
    }
}

#[test]
fn first_lines() {
    assert_eq!(error("GETX / HTTP/1.1\r\n"), Some("INVALID_METHOD"));
    assert_eq!(error("\x16\x03"), Some("INVALID_METHOD"));
    assert_eq!(error("GET / HTTP/1.2\r\n"), Some("INVALID_VERSION"));
    assert_eq!(error("GET / HTTP/1.1 \r\n"), Some("INVALID_VERSION"));
    assert_eq!(error("GET / FTP/1.1\r\n"), Some("INVALID_CONSTANT"));
    assert_eq!(error("PLAY / HTTP/1.1\r\n"), Some("INVALID_CONSTANT"));
    assert_eq!(error("GET \x7f HTTP/1.1\r\n"), Some("INVALID_URL"));
    assert_eq!(error("GET http://a@b@c/ HTTP/1.1\r\n"), Some("INVALID_URL"));
    assert_eq!(
        error("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"),
        Some("PAUSED_H2_UPGRADE")
    );
}

#[test]
fn upgrades() {
    let seen = parse(Kind::Request, 0, "CONNECT a:1 HTTP/1.1\r\n\r\nother");
    assert_eq!(
        seen.log,
        ["url=a:1", "HeadersComplete", "MessageComplete", "upgrade"]
    );
    assert_eq!(seen.read, "CONNECT a:1 HTTP/1.1\r\n\r\n".len());
    let seen = parse(
        Kind::Request,
        0,
        "GET / HTTP/1.1\r\nConnection: x, Upgrade\r\nUpgrade: y\r\n\r\nother",
    );
    assert_eq!(seen.log.last().unwrap(), "upgrade");
}

#[test]
fn responses() {
    let seen = parse(
        Kind::Response,
        0,
        "HTTP/1.1 200 All right\r\n\r\nto the end",
    );
    assert_eq!(
        seen.log,
        ["status=All right", "HeadersComplete", "body=to the end"]
    );
    let seen = parse(
        Kind::Response,
        0,
        "HTTP/1.1 304\r\nContent-Length: 5\r\n\r\nHTTP/1.1 204 \r\n\r\n",
    );
    assert_eq!(seen.error, None);
    assert_eq!(
        seen.log.iter().filter(|l| *l == "MessageComplete").count(),
        2
    );
    let mut machine = Machine::new(Kind::Response, 0);
    let data = b"HTTP/1.0 200 OK\r\n\r\n";
    let mut at = 0;
    while machine.next(data, &mut at) != Event::End {}
    assert_eq!(machine.finish(), Ok(true));
    let mut machine = Machine::new(Kind::Request, 0);
    at = 0;
    while machine.next(b"GET", &mut at) != Event::End {}
    assert_eq!(machine.finish().unwrap_err().code, "INVALID_EOF_STATE");
}

#[test]
fn leniency() {
    let input = "GET / HTTP/1.1\r\nA: b\x08\r\n c\r\nTransfer-Encoding: chunked\r\nContent-Length: 1\r\n\r\n1 \nab0\r\n\r\n";
    // The byte after a chunk of one is the next size.
    let seen = parse(Kind::Request, lenient::ALL, &input.replace("ab0", "a0"));
    assert_eq!(seen.error, None);
    assert_eq!(seen.log.last().unwrap(), "MessageComplete");
    assert_eq!(
        parse(
            Kind::Request,
            lenient::HEADER_VALUE_RELAXED,
            "GET / HTTP/1.1\r\nA: \x01\0"
        )
        .error,
        Some("INVALID_HEADER_TOKEN")
    );
}
