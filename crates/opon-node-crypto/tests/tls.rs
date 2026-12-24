//! TLS between sessions of this crate, and with the `node` on PATH as the
//! peer. `NODE_FIXTURES` names Node's `test/fixtures/keys`; without it the tests
//! make their own certificates impossible, and pass.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use opon_node_crypto::error::CryptoError;
use opon_node_crypto::tls::context::{SecureContext, TLS1_2, TLS1_3};
use opon_node_crypto::tls::session::{Event, Session, SessionOptions};

fn fixture(name: &str) -> Option<Vec<u8>> {
    let dir = std::env::var("NODE_FIXTURES").ok()?;
    Some(std::fs::read(format!("{dir}/{name}")).unwrap())
}

fn context(min: u16, max: u16) -> SecureContext {
    SecureContext::new(None, min, max).unwrap()
}

/// A context with one of Node's test identities.
fn identity(name: &str, min: u16, max: u16) -> Option<SecureContext> {
    let mut c = context(min, max);
    c.set_cert(&fixture(&format!("{name}-cert.pem"))?).unwrap();
    c.set_key(&fixture(&format!("{name}-key.pem"))?, None)
        .unwrap();
    Some(c)
}

fn events(s: &mut Session) -> Vec<Event> {
    std::iter::from_fn(|| s.next_event()).collect()
}

/// Moves bytes until nothing is left to move.
fn pump(a: &mut Session, b: &mut Session) -> Result<(), (bool, CryptoError)> {
    loop {
        let (x, y) = (a.take_output(), b.take_output());
        if x.is_empty() && y.is_empty() {
            return Ok(());
        }
        // In small pieces, as a network might.
        for piece in x.chunks(700) {
            b.receive(piece).map_err(|e| (b.is_server(), e))?;
        }
        for piece in y.chunks(700) {
            a.receive(piece).map_err(|e| (a.is_server(), e))?;
        }
    }
}

fn received(s: &mut Session) -> Vec<u8> {
    let mut out = Vec::new();
    s.read(&mut out);
    out
}

fn connect(
    server: SecureContext,
    client: SecureContext,
    so: SessionOptions,
    co: SessionOptions,
) -> Result<(Session, Session), String> {
    let mut c = Session::client(Arc::new(client), co).map_err(|e| e.message)?;
    let mut s = Session::server(Arc::new(server), so);
    let code = |(server, e): (bool, CryptoError)| {
        format!(
            "{} {}",
            if server { "server" } else { "client" },
            e.code.unwrap_or(e.message)
        )
    };
    let result = pump(&mut c, &mut s);
    if let Err(first) = result {
        // The other side then gets the alert.
        let alert = if first.0 {
            s.take_output()
        } else {
            c.take_output()
        };
        let other = if first.0 {
            c.receive(&alert)
        } else {
            s.receive(&alert)
        };
        let other = other.err().map(|e| code((!first.0, e))).unwrap_or_default();
        return Err(format!("{}, {other}", code(first)));
    }
    Ok((c, s))
}

fn plain() -> SessionOptions {
    SessionOptions::default()
}

#[test]
fn both_versions_carry_data() {
    for (max, version, cipher) in [
        (0, "TLSv1.3", "TLS_AES_256_GCM_SHA384"),
        (TLS1_2, "TLSv1.2", "ECDHE-RSA-AES256-GCM-SHA384"),
    ] {
        let Some(server) = identity("agent1", TLS1_2, max) else {
            return;
        };
        let mut client = context(TLS1_2, 0);
        client
            .add_ca_cert(&fixture("ca1-cert.pem").unwrap())
            .unwrap();
        let options = SessionOptions {
            server_name: Some("agent1".into()),
            key_log: true,
            alpn: vec![b"h2".to_vec(), b"http/1.1".to_vec()],
            ..plain()
        };
        let so = SessionOptions {
            alpn: vec![b"http/1.1".to_vec()],
            ..plain()
        };
        let (mut c, mut s) = connect(server, client, so, options).unwrap();
        assert_eq!((c.protocol(), s.protocol()), (Some(version), Some(version)));
        assert_eq!(c.cipher().unwrap().name, cipher);
        assert_eq!(c.verify_error(), None);
        assert_eq!(s.server_name(), Some("agent1"));
        assert_eq!(c.alpn_protocol(), Some(&b"http/1.1"[..]));
        assert!(
            events(&mut c)
                .iter()
                .any(|e| matches!(e, Event::KeyLog(l) if l.ends_with('\n')))
        );
        assert!(events(&mut s).contains(&Event::HandshakeDone));
        let data: Vec<u8> = (0..300_000u32).map(|i| ((i * i) >> 7) as u8).collect();
        c.write(&data).unwrap();
        s.write(b"hello").unwrap();
        pump(&mut c, &mut s).unwrap();
        assert!(received(&mut s) == data);
        assert_eq!(received(&mut c), b"hello");
        let export = |x: &Session| {
            x.export_keying_material(40, b"EXPERIMENTAL-x", Some(b"c"))
                .unwrap()
        };
        assert_eq!(export(&c), export(&s));
        c.end();
        pump(&mut c, &mut s).unwrap();
        assert!(events(&mut s).contains(&Event::End));
    }
}

#[test]
fn verdicts_on_certificates() {
    if fixture("ca1-cert.pem").is_none() {
        return;
    }
    let verdict = |name: &str, ca: &[&str]| {
        let mut client = context(TLS1_2, 0);
        for ca in ca {
            client.add_ca_cert(&fixture(ca).unwrap()).unwrap();
        }
        let server = identity(name, TLS1_2, 0).unwrap();
        let (c, _) = connect(server, client, plain(), plain()).unwrap();
        c.verify_error().map_or("ok", |e| e.code)
    };
    // The codes node 24 gives for the same.
    assert_eq!(verdict("agent1", &["ca1-cert.pem"]), "ok");
    assert_eq!(verdict("agent1", &[]), "UNABLE_TO_VERIFY_LEAF_SIGNATURE");
    assert_eq!(
        verdict("agent1", &["ca2-cert.pem"]),
        "UNABLE_TO_VERIFY_LEAF_SIGNATURE"
    );
    assert_eq!(verdict("agent2", &[]), "DEPTH_ZERO_SELF_SIGNED_CERT");
    assert_eq!(verdict("agent2", &["agent2-cert.pem"]), "ok");
    assert_eq!(verdict("agent6", &["ca1-cert.pem"]), "ok");
}

#[test]
fn handshakes_that_fail() {
    if fixture("ca1-cert.pem").is_none() {
        return;
    }
    let run = |s: &dyn Fn(&mut SecureContext, &mut SessionOptions),
               c: &dyn Fn(&mut SecureContext, &mut SessionOptions)| {
        let (mut server, mut client) = (identity("agent1", TLS1_2, 0).unwrap(), context(TLS1_2, 0));
        let (mut so, mut co) = (plain(), plain());
        s(&mut server, &mut so);
        c(&mut client, &mut co);
        connect(server, client, so, co).map(|_| ()).unwrap_err()
    };
    let nothing = |_: &mut SecureContext, _: &mut SessionOptions| {};
    // As recorded from node 24 on both sides.
    assert_eq!(
        run(&|s, _| s.set_min_proto(TLS1_3), &|c, _| c
            .set_max_proto(TLS1_2)),
        "server ERR_SSL_UNSUPPORTED_PROTOCOL, client ERR_SSL_TLSV1_ALERT_PROTOCOL_VERSION"
    );
    assert_eq!(
        run(
            &|s, _| {
                s.set_max_proto(TLS1_2);
                s.set_ciphers("ECDHE-RSA-AES128-GCM-SHA256").unwrap();
            },
            &|c, _| c.set_ciphers("ECDHE-RSA-AES256-GCM-SHA384").unwrap()
        ),
        "server ERR_SSL_NO_SHARED_CIPHER, client ERR_SSL_SSL/TLS_ALERT_HANDSHAKE_FAILURE"
    );
    assert_eq!(
        run(&|_, o| o.alpn = vec![b"a".to_vec()], &|_, o| o.alpn =
            vec![b"b".to_vec()]),
        "server ERR_SSL_NO_APPLICATION_PROTOCOL, client ERR_SSL_TLSV1_ALERT_NO_APPLICATION_PROTOCOL"
    );
    assert_eq!(
        run(&|s, _| s.set_ecdh_curve("P-256").unwrap(), &|c, _| c
            .set_ecdh_curve("P-384")
            .unwrap()),
        "server ERR_SSL_NO_SUITABLE_KEY_SHARE, client ERR_SSL_SSL/TLS_ALERT_HANDSHAKE_FAILURE"
    );
    let need = |_: &mut SecureContext, o: &mut SessionOptions| {
        o.request_cert = true;
        o.reject_unauthorized = true;
    };
    assert_eq!(
        run(&need, &nothing),
        "server ERR_SSL_PEER_DID_NOT_RETURN_A_CERTIFICATE, client ERR_SSL_TLSV13_ALERT_CERTIFICATE_REQUIRED"
    );
    assert_eq!(
        run(&|s, _| s.identities.clear(), &nothing),
        "server ERR_SSL_NO_SUITABLE_SIGNATURE_ALGORITHM, client ERR_SSL_SSL/TLS_ALERT_HANDSHAKE_FAILURE"
    );
}

#[test]
fn sessions_are_resumed() {
    for max in [0, TLS1_2] {
        let Some(server) = identity("agent1", TLS1_2, max) else {
            return;
        };
        let client = || {
            let mut c = context(TLS1_2, 0);
            c.add_ca_cert(&fixture("ca1-cert.pem").unwrap()).unwrap();
            c
        };
        let (mut c, mut s) = connect(server.clone(), client(), plain(), plain()).unwrap();
        s.write(b"x").unwrap();
        pump(&mut c, &mut s).unwrap();
        assert!(!c.is_resumed());
        let session = c.session().expect("a session");
        let again = SessionOptions {
            session: Some(session.clone()),
            ..plain()
        };
        let (c, s) = connect(server.clone(), client(), plain(), again.clone()).unwrap();
        assert!(c.is_resumed() && s.is_resumed());
        assert_eq!(c.verify_error(), None);
        // Whoever does not trust the certificate does not trust it now either.
        let (mut c, mut s) = connect(server.clone(), client(), plain(), plain()).unwrap();
        s.write(b"x").unwrap();
        pump(&mut c, &mut s).unwrap();
        let again = SessionOptions {
            session: c.session(),
            ..plain()
        };
        let (c, _) = connect(server, context(TLS1_2, 0), plain(), again).unwrap();
        assert!(c.is_resumed());
        assert_eq!(
            c.verify_error().unwrap().code,
            "UNABLE_TO_VERIFY_LEAF_SIGNATURE"
        );
    }
}

#[test]
fn clients_show_certificates_and_servers_wait() {
    let Some(mut server) = identity("agent1", TLS1_2, 0) else {
        return;
    };
    server
        .add_ca_cert(&fixture("ca2-cert.pem").unwrap())
        .unwrap();
    let client = identity("agent3", TLS1_2, 0).unwrap();
    let so = SessionOptions {
        request_cert: true,
        certificate_events: true,
        hello_events: true,
        ..plain()
    };
    let co = SessionOptions {
        server_name: Some("b.example.com".into()),
        request_ocsp: true,
        ..plain()
    };
    let mut c = Session::client(Arc::new(client), co).unwrap();
    let mut s = Session::server(Arc::new(server), so);
    pump(&mut c, &mut s).unwrap();
    let got = events(&mut s);
    assert!(
        matches!(&got[..], [Event::HandshakeStart, Event::ClientHello(h)] if h.server_name.as_deref() == Some("b.example.com") && h.wants_ocsp)
    );
    s.resume().unwrap();
    assert!(matches!(&events(&mut s)[..], [Event::Certificate(_)]));
    // As SNICallback would.
    s.set_identities_from(&identity("agent2", TLS1_2, 0).unwrap());
    s.set_ocsp_response(b"hello ocsp");
    s.resume().unwrap();
    pump(&mut c, &mut s).unwrap();
    assert!(c.peer_certificates()[0].subject().contains("CN=agent2"));
    assert!(events(&mut c).contains(&Event::Ocsp(Some(b"hello ocsp".to_vec()))));
    assert_eq!(
        s.peer_certificates()[0].subject_attributes()[5].value,
        "agent3"
    );
    assert_eq!(s.verify_error(), None);
    assert!(c.own_certificate().unwrap().subject().contains("CN=agent3"));
}

/// Damage on the way is noticed, and does not get through as data.
#[test]
fn tampered_records_are_refused() {
    let Some(server) = identity("agent1", TLS1_2, 0) else {
        return;
    };
    let (mut c, mut s) = connect(server, context(TLS1_2, 0), plain(), plain()).unwrap();
    c.write(b"attack at dawn").unwrap();
    let mut record = c.take_output();
    *record.last_mut().unwrap() ^= 1;
    let error = s.receive(&record).unwrap_err();
    assert_eq!(
        error.code.as_deref(),
        Some("ERR_SSL_DECRYPTION_FAILED_OR_BAD_RECORD_MAC")
    );
    assert!(received(&mut s).is_empty());
}

#[test]
fn what_is_not_tls() {
    let Some(server) = identity("agent1", TLS1_2, 0) else {
        return;
    };
    let code = |data: &[u8]| {
        let error = Session::server(Arc::new(server.clone()), plain())
            .receive(data)
            .unwrap_err();
        error.code.unwrap()
    };
    assert_eq!(code(b"GET / HTTP/1.1\r\n\r\n"), "ERR_SSL_HTTP_REQUEST");
    assert_eq!(code(&[7; 50]), "ERR_SSL_WRONG_VERSION_NUMBER");
    let mut client = Session::client(Arc::new(context(0, 0)), plain()).unwrap();
    let error = client.receive(b"HTTP/1.1 400 Bad\r\n\r\n").unwrap_err();
    assert_eq!(error.code.unwrap(), "ERR_SSL_WRONG_VERSION_NUMBER");
}

// ---------------------------------------------------------------------------
// With node
// ---------------------------------------------------------------------------

fn node(script: &str, args: &[&str]) -> Option<Child> {
    let command = Command::new("node")
        .args(["--no-warnings", "-e", script])
        .args(args)
        .stdout(Stdio::piped())
        .spawn();
    command.ok()
}

/// Runs a session over a socket until the peer has ended or `enough` says so.
fn drive(s: &mut Session, socket: &mut TcpStream, enough: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let mut data = Vec::new();
    let mut buffer = [0; 20_000];
    loop {
        socket.write_all(&s.take_output()).unwrap();
        if enough(&data) {
            return data;
        }
        let n = socket.read(&mut buffer).unwrap();
        if n == 0 {
            return data;
        }
        s.receive(&buffer[..n]).unwrap();
        s.read(&mut data);
    }
}

#[test]
fn node_is_the_server() {
    let Ok(dir) = std::env::var("NODE_FIXTURES") else {
        return;
    };
    let script = "const f=n=>require('fs').readFileSync(process.argv[1]+'/'+n);const s=require('tls').createServer({key:f('agent1-key.pem'),cert:f('agent1-cert.pem'),maxVersion:process.argv[2],ecdhCurve:process.argv[3]},c=>{c.on('data',d=>{c.write(d);c.write(JSON.stringify([c.getProtocol(),c.getCipher().name,c.servername]))})}).listen(0,()=>console.log(s.address().port));setTimeout(()=>process.exit(),20000)";
    for (version, curve) in [
        ("TLSv1.3", "auto"),
        ("TLSv1.3", "X25519"),
        ("TLSv1.3", "P-521"),
        ("TLSv1.2", "P-384"),
    ] {
        let Some(mut child) = node(script, &[&dir, version, curve]) else {
            return;
        };
        let mut out = child.stdout.take().unwrap();
        let mut port = [0; 6];
        let n = out.read(&mut port).unwrap();
        let port: u16 = std::str::from_utf8(&port[..n])
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut c = context(TLS1_2, 0);
        c.add_ca_cert(&fixture("ca1-cert.pem").unwrap()).unwrap();
        let options = SessionOptions {
            server_name: Some("agent1".into()),
            ..plain()
        };
        let mut s = Session::client(Arc::new(c), options).unwrap();
        s.write(b"ping").unwrap();
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let data = drive(&mut s, &mut socket, |d| d.ends_with(b"]"));
        let text = String::from_utf8(data).unwrap();
        println!("{version} {curve}: {text} {:?}", s.ephemeral_key());
        assert!(text.starts_with(&format!("ping[\"{version}\"")) && text.ends_with("\"agent1\"]"));
        assert_eq!(s.verify_error(), None);
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn node_is_the_client() {
    let Ok(dir) = std::env::var("NODE_FIXTURES") else {
        return;
    };
    let script = "const f=n=>require('fs').readFileSync(process.argv[1]+'/'+n);const c=require('tls').connect({port:+process.argv[2],host:'127.0.0.1',ca:f('ca1-cert.pem'),servername:'agent1',maxVersion:process.argv[3],key:f('agent3-key.pem'),cert:f('agent3-cert.pem')},()=>{console.log(c.authorized,c.getProtocol(),c.getCipher().name);c.write('x'.repeat(100000));c.end('done')});c.on('error',e=>console.log(e.code));c.resume();setTimeout(()=>process.exit(),15000).unref()";
    for version in ["TLSv1.3", "TLSv1.2"] {
        let mut c = identity("agent1", TLS1_2, 0).unwrap();
        c.add_ca_cert(&fixture("ca2-cert.pem").unwrap()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let Some(child) = node(script, &[&dir, &port, version]) else {
            return;
        };
        let (mut socket, _) = listener.accept().unwrap();
        let options = SessionOptions {
            request_cert: true,
            reject_unauthorized: true,
            ..plain()
        };
        let mut s = Session::server(Arc::new(c), options);
        let data = drive(&mut s, &mut socket, |d| d.ends_with(b"done"));
        assert_eq!(data.len(), 100_004);
        assert_eq!(s.verify_error(), None);
        s.end();
        socket.write_all(&s.take_output()).unwrap();
        drop(socket);
        let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
        println!("{out}");
        assert!(out.starts_with(&format!("true {version}")), "{out}");
    }
}
