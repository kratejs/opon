use super::*;

fn request() -> Vec<Field> {
    [
        (":method", "POST"),
        (":scheme", "http"),
        (":authority", "a"),
        (":path", "/"),
    ]
    .map(|(n, v)| Field::new(n, v))
    .into()
}
/// Two ends of a connection that have exchanged settings.
fn pair() -> (Session, Session) {
    let mut client = Session::new(false, Limits::default(), Padding::Aligned);
    let mut server = Session::new(true, Limits::default(), Padding::None);
    client.submit_settings(vec![]);
    server.submit_settings(vec![(3, 100)]);
    exchange(&mut client, &mut server);
    (client, server)
}
/// Carries bytes both ways until there are none. Returns what each has seen.
fn exchange(client: &mut Session, server: &mut Session) -> (Vec<Event>, Vec<Event>) {
    let (mut at_client, mut at_server) = (Vec::new(), Vec::new());
    loop {
        let (mut up, mut down) = (Vec::new(), Vec::new());
        client.collect(&mut up, 1 << 16);
        server.collect(&mut down, 1 << 16);
        server.receive(&up);
        client.receive(&down);
        at_server.extend(std::iter::from_fn(|| server.next_event()));
        at_client.extend(std::iter::from_fn(|| client.next_event()));
        if up.is_empty() && down.is_empty() {
            return (at_client, at_server);
        }
    }
}
fn frame(kind: u8, flags: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    out.extend([kind, flags]);
    out.extend(id.to_be_bytes());
    out.extend(payload);
    out
}
/// A server that has heard these frames after the greeting.
fn server_after(frames: &[Vec<u8>]) -> (Session, Vec<Event>) {
    let mut server = Session::new(true, Limits::default(), Padding::None);
    server.receive(MAGIC);
    server.receive(&frame(4, 0, 0, b""));
    frames.iter().for_each(|f| server.receive(f));
    let events = std::iter::from_fn(|| server.next_event()).collect();
    (server, events)
}
fn block(fields: &[Field]) -> Vec<u8> {
    let mut out = Vec::new();
    Encoder::new(0).encode(fields, &mut out);
    out
}
fn broken(events: &[Event]) -> Option<i32> {
    events.iter().find_map(|e| {
        if let Event::Broken(reason) = e {
            Some(*reason)
        } else {
            None
        }
    })
}

#[test]
fn a_request_and_its_answer() {
    let (mut client, mut server) = pair();
    let id = client.request(request(), false, false, 0).unwrap();
    assert_eq!(id, 1);
    // More than the windows hold, so that they have to be opened again.
    let body = vec![7u8; 200_000];
    assert!(client.write(id, body.clone(), 42));
    client.end(id);
    let mut got = Vec::new();
    let mut closed = false;
    for _ in 0..50 {
        let (_, events) = exchange(&mut client, &mut server);
        for event in events {
            match event {
                Event::Data { id, bytes } => {
                    server.consume(id, bytes.len());
                    got.extend(bytes);
                }
                Event::End { id } => {
                    assert_eq!(
                        server.respond(id, &[Field::new(":status", "200")], false, true),
                        0
                    );
                    server.write(id, b"done".to_vec(), 1);
                    server.end(id);
                }
                Event::WantTrailers { id } => {
                    assert_eq!(server.submit_headers(id, &[Field::new("t", "1")], true), 0);
                }
                Event::Closed { code, .. } => closed = code == 0,
                _ => {}
            }
        }
    }
    assert!(got == body);
    assert!(closed || !server.has_stream(id));
    assert!(!client.has_stream(id));
}

#[test]
fn requests_wait_for_room() {
    let (mut client, mut server) = pair();
    server.submit_settings(vec![(3, 1)]);
    exchange(&mut client, &mut server);
    let ids: Vec<u32> = (0..3)
        .map(|_| client.request(request(), true, false, 0).unwrap())
        .collect();
    let (_, events) = exchange(&mut client, &mut server);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Headers { .. }))
            .count(),
        1
    );
    server.respond(ids[0], &[Field::new(":status", "204")], true, false);
    let (_, events) = exchange(&mut client, &mut server);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Headers { id, .. } if *id == ids[1]))
    );
}

#[test]
fn hostile_frames() {
    let headers = block(&request());
    for (frames, reason) in [
        (vec![frame(0, 0, 1, b"x")], lib_error::PROTO),
        (vec![frame(1, 4, 2, &headers)], lib_error::PROTO),
        (
            vec![frame(1, 4, 1, b"\xff\xff\xff\xff\xff\xff")],
            lib_error::HEADER_COMP,
        ),
        (
            vec![frame(1, 0, 1, &headers), frame(6, 0, 0, &[0; 8])],
            lib_error::PROTO,
        ),
        (vec![frame(4, 0, 0, b"12345")], lib_error::FRAME_SIZE_ERROR),
        (vec![frame(4, 1, 0, b"")], lib_error::PROTO),
        (
            vec![frame(4, 0, 0, b"\0\x04\x80\0\0\0")],
            lib_error::FLOW_CONTROL,
        ),
        (
            vec![frame(8, 0, 0, b"\x7f\xff\xff\xff")],
            lib_error::FLOW_CONTROL,
        ),
        (vec![frame(5, 4, 1, b"\0\0\0\x02")], lib_error::PROTO),
        (
            vec![frame(6, 0, 0, &vec![0; 16385])],
            lib_error::FRAME_SIZE_ERROR,
        ),
        (
            std::iter::once(frame(1, 0, 1, b""))
                .chain((0..9).map(|_| frame(9, 0, 1, b"")))
                .collect(),
            lib_error::PROTO,
        ),
        (
            (0..1001).map(|_| frame(6, 0, 0, &[0; 8])).collect(),
            lib_error::FLOODED,
        ),
        (
            (0..1100u32)
                .flat_map(|i| {
                    [
                        frame(1, 4, 2 * i + 1, &headers),
                        frame(3, 0, 2 * i + 1, &[0; 4]),
                    ]
                })
                .collect(),
            lib_error::FLOODED,
        ),
    ] {
        let (_, events) = server_after(&frames);
        assert_eq!(broken(&events), Some(reason), "{:x?}", frames[0]);
    }
    let mut server = Session::new(true, Limits::default(), Padding::None);
    server.receive(b"GET / HTTP/1.1\r\n");
    assert_eq!(
        server.next_event(),
        Some(Event::Broken(lib_error::BAD_CLIENT_MAGIC))
    );
}

#[test]
fn malformed_messages() {
    let with = |name: &str, value: &str| {
        let mut fields = request();
        fields.push(Field::new(name, value));
        fields
    };
    let mut late = request();
    late.insert(1, Field::new("a", "b"));
    for fields in [
        with("connection", "close"),
        with("transfer-encoding", "chunked"),
        with("te", "gzip"),
        with(":path", "/"),
        with(":status", "200"),
        with("Upper", "x"),
        with("content-length", "+1"),
        with("content-length", "5"),
        late,
        request()[..3].to_vec(),
    ] {
        // It ends here, so a length of 5 is wrong as well.
        let (mut server, events) = server_after(&[frame(1, 5, 1, &block(&fields))]);
        assert!(
            !events.iter().any(|e| matches!(e, Event::Headers { .. })),
            "{fields:?}"
        );
        assert_eq!(broken(&events), None);
        let mut out = Vec::new();
        server.collect(&mut out, 1 << 16);
        assert!(out.ends_with(&frame(3, 0, 1, &[0, 0, 0, 1])), "{fields:?}");
    }
}
