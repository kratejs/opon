//! One TLS connection, client or server, over any stream of bytes.
//!
//! The caller moves bytes: what arrives goes into [`Session::receive`], what is
//! to be sent comes from [`Session::take_output`]. Everything else that happens
//! is an [`Event`]. Where Node calls into JavaScript in the middle of a
//! handshake, the session waits: after [`Event::ClientHello`] and
//! [`Event::Certificate`] until [`Session::resume`].
//!
//! As in Node, a certificate that is not trusted does not end the handshake: the
//! verdict is in [`Session::verify_error`], and `lib/` closes the connection
//! unless `rejectUnauthorized` is off. Signatures of the handshake itself, which
//! prove that the peer has the key, are always enforced here.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{
    ClientSessionStore, ResolvesClientCert, Resumption, Tls12ClientSessionValue,
    Tls13ClientSessionValue,
};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{
    Accepted, Acceptor, ClientHello, ProducesTickets, ResolvesServerCert, StoresServerSessions,
};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, Connection, DigitallySignedStruct,
    DistinguishedName, Error, HandshakeKind, KeyLog, NamedGroup, ProtocolVersion, ServerConfig,
    SignatureScheme, SupportedProtocolVersion,
};

use super::context::{SecureContext, TLS1_2, TLS1_3, Tickets, choose, scheme_name, ticket_secret};
use super::errors::{
    HTTP_REQUEST, LENGTH_TOO_SHORT, NO_APPLICATION_PROTOCOL, NO_CIPHERS_AVAILABLE,
    NO_PROTOCOLS_AVAILABLE, NO_SHARED_CIPHER, NO_SUITABLE_SIGNATURE_ALGORITHM,
    UNSUPPORTED_PROTOCOL, WRONG_VERSION_NUMBER, translate,
};
use super::provider::{Group, SCHEMES, SUITES, SuiteName, provider, verify_scheme};
use super::verify::{Purpose, VerifyError, VerifyOptions, verify_chain};
use crate::cipher::{open, seal};
use crate::error::{CryptoError, Result};
use crate::random;
use crate::x509::{Certificate, time};

/// What a client says first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hello {
    pub session_id: Vec<u8>,
    pub server_name: Option<String>,
    pub has_ticket: bool,
    pub wants_ocsp: bool,
    pub alpn: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    HandshakeStart,
    /// `onclienthello`: a stored session may be given before going on.
    ClientHello(Hello),
    /// `oncertcb`: another context or an OCSP response may be set before going
    /// on, and the protocol chosen.
    Certificate(Hello),
    HandshakeDone,
    /// `onnewsession`: an identifier and what to store. For clients it is what
    /// `setSession()` takes.
    NewSession {
        id: Vec<u8>,
        data: Vec<u8>,
    },
    KeyLog(String),
    /// `onocspresponse`; `None` if the server sent none.
    Ocsp(Option<Vec<u8>>),
    /// Data for the application is there; see [`Session::read`].
    Readable,
    /// The peer will send no more.
    End,
}

#[derive(Clone, Debug, Default)]
pub struct SessionOptions {
    /// The protocols of ALPN in order of preference.
    pub alpn: Vec<Vec<u8>>,
    /// Clients: SNI.
    pub server_name: Option<String>,
    /// Clients: what [`Event::NewSession`] gave.
    pub session: Option<Vec<u8>>,
    /// Clients: ask for an OCSP response.
    pub request_ocsp: bool,
    /// Servers: ask for a certificate.
    pub request_cert: bool,
    /// Servers: end the handshake if there is none.
    pub reject_unauthorized: bool,
    /// Servers: whether to stop for the two events that wait.
    pub hello_events: bool,
    pub certificate_events: bool,
    /// Whether anybody wants [`Event::KeyLog`].
    pub key_log: bool,
}

type Events = Arc<Mutex<VecDeque<Event>>>;

fn push(events: &Events, event: Event) {
    if let Ok(mut events) = events.lock() {
        events.push_back(event);
    }
}

// ---------------------------------------------------------------------------
// Parts given to rustls
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Logger(Events);

impl KeyLog for Logger {
    fn log(&self, label: &str, random: &[u8], secret: &[u8]) {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        push(
            &self.0,
            Event::KeyLog(format!("{label} {} {}\n", hex(random), hex(secret))),
        );
    }
}

/// What the peer's certificate turned out to be.
#[derive(Debug, Default)]
struct Verified {
    chain: Vec<Arc<Certificate>>,
    error: Option<VerifyError>,
    ocsp: Option<Vec<u8>>,
}

/// Looks at certificates without ending the handshake for them.
#[derive(Debug)]
struct Verifier {
    context: Arc<SecureContext>,
    purpose: Purpose,
    mandatory: bool,
    hints: Vec<DistinguishedName>,
    result: Arc<Mutex<Verified>>,
}

fn read_certificates(all: &[CertificateDer<'_>]) -> Option<Vec<Arc<Certificate>>> {
    all.iter()
        .map(|der| Certificate::from_der(der).ok().map(Arc::new))
        .collect()
}

impl Verifier {
    fn check(&self, all: &[CertificateDer<'_>], ocsp: &[u8]) -> Result<(), Error> {
        let bad = || Error::InvalidCertificate(CertificateError::BadEncoding);
        let certificates = read_certificates(all).ok_or_else(bad)?;
        let (leaf, others) = certificates.split_first().ok_or_else(bad)?;
        let options = VerifyOptions {
            purpose: self.purpose,
            partial_chain: self.context.partial_chain,
            level: self.context.level,
            now: time::now(),
        };
        let (chain, verdict) = verify_chain(leaf, others, &self.context.store, &options);
        let ocsp = (!ocsp.is_empty()).then(|| ocsp.to_vec());
        let mut result = self.result.lock().map_err(|_| bad())?;
        *result = Verified {
            chain,
            error: verdict.err(),
            ocsp,
        };
        Ok(())
    }

    fn signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
        tls13: bool,
    ) -> Result<HandshakeSignatureValid, Error> {
        let key = Certificate::from_der(cert)
            .ok()
            .and_then(|c| c.public_key().ok());
        let wanted = self.schemes().contains(&dss.scheme);
        let good = key.is_some_and(|key| {
            wanted && verify_scheme(&key, dss.scheme, message, dss.signature(), tls13)
        });
        if good {
            Ok(HandshakeSignatureValid::assertion())
        } else {
            Err(Error::InvalidCertificate(CertificateError::BadSignature))
        }
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        let chosen = &self.context.sigalgs;
        if chosen.is_empty() {
            SCHEMES.to_vec()
        } else {
            chosen.clone()
        }
    }
}

macro_rules! signatures {
    () => {
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            self.signature(message, cert, dss, false)
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            self.signature(message, cert, dss, true)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.schemes()
        }
    };
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        ocsp: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let all: Vec<_> = std::iter::once(leaf).chain(others).cloned().collect();
        self.check(&all, ocsp)?;
        Ok(ServerCertVerified::assertion())
    }
    signatures!();
}

impl ClientCertVerifier for Verifier {
    fn client_auth_mandatory(&self) -> bool {
        self.mandatory
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &self.hints
    }
    fn verify_client_cert(
        &self,
        leaf: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let all: Vec<_> = std::iter::once(leaf).chain(others).cloned().collect();
        self.check(&all, &[])?;
        Ok(ClientCertVerified::assertion())
    }
    signatures!();
}

/// Offers the first identity that the peer can use.
#[derive(Debug)]
struct Identities {
    all: Vec<Arc<CertifiedKey>>,
    /// The one that was used.
    used: Arc<Mutex<Option<Arc<CertifiedKey>>>>,
    shared: Arc<Mutex<Vec<SignatureScheme>>>,
}

impl Identities {
    fn pick(&self, offered: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        let found = choose(&self.all, offered);
        if let (Ok(mut used), Ok(mut shared)) = (self.used.lock(), self.shared.lock()) {
            used.clone_from(&found);
            *shared = offered.to_vec();
        }
        found
    }
}

impl ResolvesServerCert for Identities {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.pick(hello.signature_schemes())
    }
}

thread_local! {
    /// Whose handshake the thread is at.
    static CURRENT: RefCell<Option<(Arc<Verifier>, Arc<Identities>)>> = const { RefCell::new(None) };
}

/// Verifier and identities of all clients. `rustls` goes on with a session only
/// if these are the same objects as before, so that a lax configuration cannot
/// let another one in. Here every connection judges the certificate for itself,
/// also after a resumption (`finish_handshake`), so one object may stand for
/// all; it hands over to those of the connection at work.
#[derive(Debug)]
struct Dispatch;

fn dispatch() -> &'static Arc<Dispatch> {
    static ONE: OnceLock<Arc<Dispatch>> = OnceLock::new();
    ONE.get_or_init(|| Arc::new(Dispatch))
}

/// Runs `work` with `roles` in charge.
fn in_charge<T>(roles: Option<&(Arc<Verifier>, Arc<Identities>)>, work: impl FnOnce() -> T) -> T {
    let before = CURRENT.replace(roles.cloned());
    let result = work();
    CURRENT.set(before);
    result
}

impl Dispatch {
    fn verifier<T>(f: impl FnOnce(&Verifier) -> Result<T, Error>) -> Result<T, Error> {
        let current = CURRENT.with_borrow(|c| c.as_ref().map(|c| c.0.clone()));
        // Never without a judge.
        f(&*current.ok_or_else(|| Error::General("no verifier".into()))?)
    }
}

impl ServerCertVerifier for Dispatch {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Self::verifier(|v| v.verify_server_cert(leaf, others, name, ocsp, now))
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Self::verifier(|v| v.signature(message, cert, dss, false))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Self::verifier(|v| v.signature(message, cert, dss, true))
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        Self::verifier(|v| Ok(v.schemes())).unwrap_or_default()
    }
}

impl ResolvesClientCert for Dispatch {
    fn resolve(&self, _: &[&[u8]], offered: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        CURRENT
            .with_borrow(|c| c.as_ref().map(|c| c.1.clone()))?
            .pick(offered)
    }
    fn has_certs(&self) -> bool {
        CURRENT.with_borrow(|c| c.as_ref().is_some_and(|c| !c.1.all.is_empty()))
    }
}

/// Session tickets under the keys of the context, which `setTicketKeys()` can
/// change at any time.
#[derive(Debug)]
struct Ticketer {
    tickets: Arc<Tickets>,
    enabled: bool,
}

const TICKET_NONCE: usize = 12;

impl ProducesTickets for Ticketer {
    fn enabled(&self) -> bool {
        self.enabled
    }
    fn lifetime(&self) -> u32 {
        self.tickets.lifetime.lock().map_or(300, |l| *l)
    }
    fn encrypt(&self, plain: &[u8]) -> Option<Vec<u8>> {
        let (key, name) = ticket_secret(&**self.tickets.keys.lock().ok()?);
        let nonce = random::bytes(TICKET_NONCE).ok()?;
        let sealed = seal("aes-256-gcm", &key, &nonce, &name, plain, 16).ok()?;
        Some([&name[..], &nonce, &sealed].concat())
    }
    fn decrypt(&self, ticket: &[u8]) -> Option<Vec<u8>> {
        let (key, name) = ticket_secret(&**self.tickets.keys.lock().ok()?);
        let rest = ticket.strip_prefix(&name)?;
        let (nonce, sealed) = rest.split_at_checked(TICKET_NONCE)?;
        open("aes-256-gcm", &key, nonce, &name, sealed, 16).ok()
    }
}

/// The server's sessions of TLS 1.2, which the application keeps.
#[derive(Debug)]
struct ServerSessions {
    events: Events,
    /// The one that the application found.
    given: Mutex<Option<(Vec<u8>, Vec<u8>)>>,
    enabled: bool,
}

impl StoresServerSessions for ServerSessions {
    fn put(&self, id: Vec<u8>, data: Vec<u8>) -> bool {
        push(&self.events, Event::NewSession { id, data });
        true
    }
    fn get(&self, id: &[u8]) -> Option<Vec<u8>> {
        let given = self.given.lock().ok()?;
        given
            .as_ref()
            .filter(|(known, _)| known == id)
            .map(|(_, data)| data.clone())
    }
    fn take(&self, id: &[u8]) -> Option<Vec<u8>> {
        self.get(id)
    }
    fn can_cache(&self) -> bool {
        self.enabled
    }
}

/// A session that a client can go on with. One of TLS 1.3 serves only once, as
/// it should, so that connections cannot be linked by it.
enum Saved {
    Tls12(Tls12ClientSessionValue),
    Tls13(Tls13ClientSessionValue),
}

/// `rustls` does not let sessions out as bytes. So `getSession()` gives a name
/// for one that is kept here, and only within the process.
#[derive(Default)]
struct SavedSessions {
    by_name: HashMap<Vec<u8>, Saved>,
    order: VecDeque<Vec<u8>>,
}

const SAVED_MAX: usize = 4096;
const SAVED_PREFIX: &[u8] = b"opon-tls-session:";

fn saved_sessions() -> &'static Mutex<SavedSessions> {
    static ALL: OnceLock<Mutex<SavedSessions>> = OnceLock::new();
    ALL.get_or_init(Mutex::default)
}

struct ClientSessions {
    events: Events,
    given: Mutex<Option<Saved>>,
    last: Mutex<Option<Vec<u8>>>,
}

impl std::fmt::Debug for ClientSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientSessions")
    }
}

impl ClientSessions {
    fn new(events: &Events, session: Option<&[u8]>) -> Self {
        let find = |name: &[u8]| {
            let mut all = saved_sessions().lock().ok()?;
            match all.by_name.get(name)? {
                Saved::Tls12(value) => Some(Saved::Tls12(value.clone())),
                Saved::Tls13(_) => all.by_name.remove(name),
            }
        };
        ClientSessions {
            events: events.clone(),
            given: Mutex::new(session.and_then(find)),
            last: Mutex::new(session.map(<[u8]>::to_vec)),
        }
    }

    fn save(&self, session: Saved) {
        let Ok(id) = random::bytes(32) else { return };
        let name = [SAVED_PREFIX, &id].concat();
        if let Ok(mut all) = saved_sessions().lock() {
            if all.order.len() >= SAVED_MAX
                && let Some(oldest) = all.order.pop_front()
            {
                all.by_name.remove(&oldest);
            }
            all.order.push_back(name.clone());
            all.by_name.insert(name.clone(), session);
        }
        if let Ok(mut last) = self.last.lock() {
            *last = Some(name.clone());
        }
        push(&self.events, Event::NewSession { id, data: name });
    }
}

impl ClientSessionStore for ClientSessions {
    fn set_kx_hint(&self, _: ServerName<'static>, _: NamedGroup) {}
    fn kx_hint(&self, _: &ServerName<'_>) -> Option<NamedGroup> {
        None
    }
    fn set_tls12_session(&self, _: ServerName<'static>, value: Tls12ClientSessionValue) {
        self.save(Saved::Tls12(value));
    }
    fn tls12_session(&self, _: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        match &*self.given.lock().ok()? {
            Some(Saved::Tls12(value)) => Some(value.clone()),
            _ => None,
        }
    }
    fn remove_tls12_session(&self, _: &ServerName<'static>) {
        if let Ok(mut given) = self.given.lock() {
            given.take_if(|s| matches!(s, Saved::Tls12(_)));
        }
    }
    fn insert_tls13_ticket(&self, _: ServerName<'static>, value: Tls13ClientSessionValue) {
        self.save(Saved::Tls13(value));
    }
    fn take_tls13_ticket(&self, _: &ServerName<'static>) -> Option<Tls13ClientSessionValue> {
        match self
            .given
            .lock()
            .ok()?
            .take_if(|s| matches!(s, Saved::Tls13(_)))?
        {
            Saved::Tls13(value) => Some(value),
            Saved::Tls12(_) => None,
        }
    }
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

enum State {
    /// A server waiting for all of the client's first message.
    Accepting(Box<Acceptor>),
    /// It is there, and the application is asked.
    Asking(Box<Accepted>, Hello, Asked),
    Connected(Box<Connection>),
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Session,
    Certificate,
}

pub struct Session {
    state: State,
    server: bool,
    context: Arc<SecureContext>,
    options: SessionOptions,
    events: Events,
    result: Arc<Mutex<Verified>>,
    used: Arc<Mutex<Option<Arc<CertifiedKey>>>>,
    shared: Arc<Mutex<Vec<SignatureScheme>>>,
    client_sessions: Option<Arc<ClientSessions>>,
    found_session: Option<Vec<u8>>,
    ocsp_response: Option<Vec<u8>>,
    /// What the client sent, until it is understood.
    first: Vec<u8>,
    /// Whether the first bytes looked like TLS.
    looked: bool,
    /// Of a client: who judges certificates, and who shows them.
    roles: Option<(Arc<Verifier>, Arc<Identities>)>,
    /// For the peer.
    output: Vec<u8>,
    /// For the application.
    input: Vec<u8>,
    /// Data of the application from before the handshake was done.
    early: Vec<u8>,
    name_asked: Option<String>,
    done: bool,
    ended: bool,
}

fn versions(context: &SecureContext) -> Result<Vec<&'static SupportedProtocolVersion>> {
    let mut all = Vec::new();
    let suites = |tls13: bool| {
        context
            .suites
            .iter()
            .any(|s| s.suite.tls13().is_some() == tls13)
    };
    if context.allows(TLS1_3) && suites(true) {
        all.push(&rustls::version::TLS13);
    }
    if context.allows(TLS1_2) && suites(false) {
        all.push(&rustls::version::TLS12);
    }
    if !all.is_empty() {
        return Ok(all);
    }
    let none = !context.allows(TLS1_3) && !context.allows(TLS1_2);
    Err(if none {
        NO_PROTOCOLS_AVAILABLE
    } else {
        NO_CIPHERS_AVAILABLE
    }
    .into())
}

impl Session {
    fn new(context: Arc<SecureContext>, options: SessionOptions, server: bool) -> Self {
        Session {
            state: State::Failed,
            server,
            context,
            options,
            events: Events::default(),
            result: Arc::default(),
            used: Arc::default(),
            shared: Arc::default(),
            client_sessions: None,
            found_session: None,
            ocsp_response: None,
            first: Vec::new(),
            looked: false,
            roles: None,
            output: Vec::new(),
            input: Vec::new(),
            early: Vec::new(),
            name_asked: None,
            done: false,
            ended: false,
        }
    }

    fn identities(&self, ocsp: Option<&[u8]>) -> Arc<Identities> {
        Arc::new(Identities {
            all: self.context.certified(ocsp),
            used: self.used.clone(),
            shared: self.shared.clone(),
        })
    }

    fn verifier(&self, purpose: Purpose) -> Arc<Verifier> {
        let hints = self
            .context
            .store
            .subjects()
            .map(|s| DistinguishedName::from(s.to_vec()));
        Arc::new(Verifier {
            purpose,
            mandatory: self.options.reject_unauthorized,
            hints: if purpose == Purpose::Client {
                hints.collect()
            } else {
                Vec::new()
            },
            result: self.result.clone(),
            context: self.context.clone(),
        })
    }

    /// Starts a connection as a client; its first message is ready at once.
    pub fn client(context: Arc<SecureContext>, options: SessionOptions) -> Result<Self> {
        let mut session = Self::new(context, options, false);
        let failed = |e: Error| translate(&e, false);
        let suites = session.context.suites.iter().map(|s| s.suite).collect();
        let provider = Arc::new(provider(suites, &session.context.groups));
        let sessions = Arc::new(ClientSessions::new(
            &session.events,
            session.options.session.as_deref(),
        ));
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&versions(&session.context)?)
            .map_err(failed)?
            .dangerous()
            // It checks everything, and leaves the verdict to be asked for.
            .with_custom_certificate_verifier(dispatch().clone())
            .with_client_cert_resolver(dispatch().clone());
        config.resumption = Resumption::store(sessions.clone());
        session.client_sessions = Some(sessions);
        config.alpn_protocols.clone_from(&session.options.alpn);
        if session.options.key_log {
            config.key_log = Arc::new(Logger(session.events.clone()));
        }
        // An address, which is not sent, stands for no name at all.
        let name = session
            .options
            .server_name
            .clone()
            .filter(|n| !n.is_empty());
        let name = name.and_then(|n| ServerName::try_from(n).ok());
        config.enable_sni = matches!(name, Some(ServerName::DnsName(_)));
        let name = name.unwrap_or(ServerName::IpAddress(
            std::net::Ipv4Addr::UNSPECIFIED.into(),
        ));
        session.roles = Some((session.verifier(Purpose::Server), session.identities(None)));
        let make = || ClientConnection::new(Arc::new(config), name);
        let connection = in_charge(session.roles.as_ref(), make).map_err(failed)?;
        session.state = State::Connected(Box::new(connection.into()));
        push(&session.events, Event::HandshakeStart);
        session.collect_output();
        Ok(session)
    }

    /// Waits for a client.
    pub fn server(context: Arc<SecureContext>, options: SessionOptions) -> Self {
        let mut session = Self::new(context, options, true);
        session.state = State::Accepting(Box::default());
        session
    }

    // --- Servers: answers to events ---

    /// `loadSession()`, before going on after [`Event::ClientHello`].
    pub fn load_session(&mut self, data: &[u8]) {
        self.found_session = Some(data.to_vec());
    }

    /// `setOCSPResponse()`
    pub fn set_ocsp_response(&mut self, response: &[u8]) {
        self.ocsp_response = Some(response.to_vec());
    }

    /// `setKeyCert()` or the context of `SNICallback`. What the first context
    /// says of versions, ciphers and tickets stays, as in OpenSSL.
    pub fn set_identities_from(&mut self, other: &SecureContext) {
        let mut context = (*self.context).clone();
        context.identities.clone_from(&other.identities);
        if !other.store.is_empty() {
            context.store = other.store.clone();
        }
        self.context = Arc::new(context);
    }

    /// The outcome of `ALPNCallback`: one protocol, or none, which refuses the
    /// client.
    pub fn select_alpn(&mut self, protocol: Option<Vec<u8>>) {
        self.options.alpn = protocol.into_iter().collect();
        if self.options.alpn.is_empty() {
            // A protocol that nobody offers.
            self.options.alpn.push(Vec::from(*b"\0"));
        }
    }

    /// Goes on after an event that waits.
    pub fn resume(&mut self) -> Result<()> {
        let State::Asking(accepted, hello, asked) =
            std::mem::replace(&mut self.state, State::Failed)
        else {
            return Err(CryptoError::failed("The handshake is not waiting"));
        };
        if asked == Asked::Session && self.options.certificate_events {
            push(&self.events, Event::Certificate(hello.clone()));
            self.state = State::Asking(accepted, hello, Asked::Certificate);
            return Ok(());
        }
        self.accept(*accepted, &hello)?;
        self.process()
    }

    fn accept(&mut self, accepted: Accepted, hello: &Hello) -> Result<()> {
        let failed = |e: Error| translate(&e, true);
        let usable = self.context.certified(self.ocsp_response.as_deref());
        if usable.is_empty() {
            return Err(self.refuse(40, NO_SUITABLE_SIGNATURE_ALGORITHM.into()));
        }
        let mut suites: Vec<_> = self.context.suites.iter().map(|s| s.suite).collect();
        if !self.context.server_preference {
            // OpenSSL then follows the client's order.
            let wanted = accepted.client_hello().cipher_suites().to_vec();
            suites.sort_by_key(|s| {
                wanted
                    .iter()
                    .position(|w| *w == s.suite())
                    .unwrap_or(usize::MAX)
            });
        }
        let provider = Arc::new(provider(suites, &self.context.groups));
        let builder = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&versions(&self.context)?)
            .map_err(failed)?;
        let builder = if self.options.request_cert {
            builder.with_client_cert_verifier(self.verifier(Purpose::Client))
        } else {
            builder.with_no_client_auth()
        };
        let mut config = builder.with_cert_resolver(self.identities(self.ocsp_response.as_deref()));
        config.alpn_protocols.clone_from(&self.options.alpn);
        config.ignore_client_order = true;
        config.ticketer = Arc::new(Ticketer {
            tickets: self.context.tickets.clone(),
            enabled: !self.context.no_tickets,
        });
        let given = self
            .found_session
            .take()
            .map(|data| (hello.session_id.clone(), data));
        config.session_storage = Arc::new(ServerSessions {
            events: self.events.clone(),
            given: Mutex::new(given),
            enabled: self.options.hello_events,
        });
        if self.options.key_log {
            config.key_log = Arc::new(Logger(self.events.clone()));
        }
        match accepted.into_connection(Arc::new(config)) {
            Ok(connection) => {
                self.state = State::Connected(Box::new(connection.into()));
                Ok(())
            }
            Err((error, mut alert)) => {
                let _ = alert.write_all(&mut self.output);
                Err(translate(&error, true))
            }
        }
    }

    /// Ends the handshake with an alert of our own.
    fn refuse(&mut self, alert: u8, error: CryptoError) -> CryptoError {
        self.output.extend_from_slice(&[21, 3, 3, 0, 2, 2, alert]);
        self.state = State::Failed;
        error
    }

    // --- Bytes ---

    /// Takes bytes from the peer.
    pub fn receive(&mut self, mut data: &[u8]) -> Result<()> {
        if let State::Failed = self.state {
            return Ok(());
        }
        if !self.done {
            self.check_first_bytes(data)?;
        }
        while !data.is_empty() {
            let taken = match &mut self.state {
                State::Accepting(acceptor) => {
                    self.first.extend_from_slice(data);
                    acceptor.read_tls(&mut data).unwrap_or(0)
                }
                State::Connected(connection) => connection.read_tls(&mut data).unwrap_or(0),
                // More than a client may send before it has an answer.
                State::Asking(..) | State::Failed => {
                    return Err(LENGTH_TOO_SHORT.into());
                }
            };
            self.process()?;
            if taken == 0 {
                break;
            }
        }
        Ok(())
    }

    /// Says what it is that does not speak TLS, better than `rustls` does.
    fn check_first_bytes(&mut self, data: &[u8]) -> Result<()> {
        if std::mem::replace(&mut self.looked, true) {
            return Ok(());
        }
        let first = data.first().copied().unwrap_or(22);
        if matches!(first, 20..=23) && data.get(1).is_none_or(|v| *v == 3) {
            return Ok(());
        }
        const METHODS: [&[u8]; 4] = [b"GET ", b"POST ", b"HEAD ", b"PUT "];
        let http = self.server && METHODS.iter().any(|m| data.starts_with(m));
        self.state = State::Failed;
        Err(if http {
            HTTP_REQUEST
        } else {
            WRONG_VERSION_NUMBER
        }
        .into())
    }

    fn process(&mut self) -> Result<()> {
        if let State::Accepting(acceptor) = &mut self.state {
            let accepted = match acceptor.accept() {
                Ok(None) => return Ok(()),
                Ok(Some(accepted)) => accepted,
                Err((error, mut alert)) => {
                    let _ = alert.write_all(&mut self.output);
                    self.state = State::Failed;
                    return Err(translate(&error, true));
                }
            };
            let hello = read_hello(&std::mem::take(&mut self.first)).unwrap_or_default();
            self.name_asked.clone_from(&hello.server_name);
            push(&self.events, Event::HandshakeStart);
            self.check_offer(&accepted, &hello)?;
            let asked = if self.options.hello_events {
                push(&self.events, Event::ClientHello(hello.clone()));
                Asked::Session
            } else if self.options.certificate_events {
                push(&self.events, Event::Certificate(hello.clone()));
                Asked::Certificate
            } else {
                self.accept(accepted, &hello)?;
                return self.process();
            };
            self.state = State::Asking(Box::new(accepted), hello, asked);
            return Ok(());
        }
        let State::Connected(connection) = &mut self.state else {
            return Ok(());
        };
        let processed = in_charge(self.roles.as_ref(), || connection.process_new_packets());
        // rustls holds only so much, and takes no more before that is read.
        let mut buffer = [0; 16 * 1024];
        while let Ok(n @ 1..) = connection.reader().read(&mut buffer) {
            self.input.extend_from_slice(&buffer[..n]);
        }
        self.collect_output();
        let State::Connected(connection) = &mut self.state else {
            return Ok(());
        };
        let io = processed.map_err(|error| translate(&error, self.server))?;
        let handshaking = connection.is_handshaking();
        if !handshaking && !self.done {
            self.done = true;
            self.finish_handshake()?;
        }
        if !self.input.is_empty() {
            push(&self.events, Event::Readable);
        }
        if io.peer_has_closed() && !self.ended {
            self.ended = true;
            push(&self.events, Event::End);
        }
        Ok(())
    }

    /// Compares what the client offers with what there is, to end with the
    /// errors and alerts of OpenSSL.
    fn check_offer(&mut self, accepted: &Accepted, hello: &Hello) -> Result<()> {
        let offered = accepted.client_hello().cipher_suites().to_vec();
        let own = &self.context.suites;
        let common = |tls13: bool| {
            own.iter()
                .any(|s| s.suite.tls13().is_some() == tls13 && offered.contains(&s.suite.suite()))
        };
        let offers = |tls13: bool| {
            let known = SUITES.iter().filter(|s| s.suite.tls13().is_some() == tls13);
            known
                .into_iter()
                .any(|s| offered.contains(&s.suite.suite()))
        };
        let versions = [(TLS1_3, true), (TLS1_2, false)];
        let possible = versions
            .iter()
            .any(|&(v, tls13)| self.context.allows(v) && offers(tls13));
        if !possible {
            return Err(self.refuse(70, UNSUPPORTED_PROTOCOL.into()));
        }
        if !versions
            .iter()
            .any(|&(v, tls13)| self.context.allows(v) && common(tls13))
        {
            return Err(self.refuse(40, NO_SHARED_CIPHER.into()));
        }
        let wanted = &self.options.alpn;
        let refused = !wanted.is_empty()
            && !hello.alpn.is_empty()
            && !self.options.certificate_events
            && !hello.alpn.iter().any(|p| wanted.contains(p));
        if refused {
            return Err(self.refuse(120, NO_APPLICATION_PROTOCOL.into()));
        }
        Ok(())
    }

    fn finish_handshake(&mut self) -> Result<()> {
        let State::Connected(connection) = &mut self.state else {
            return Ok(());
        };
        // A resumed session brings the certificates of the first one, about
        // which something may have changed since.
        if connection.handshake_kind() == Some(HandshakeKind::Resumed) {
            let certificates = connection.peer_certificates().map(<[_]>::to_vec);
            if let Some(all) = certificates.filter(|all| !all.is_empty()) {
                let purpose = if self.server {
                    Purpose::Client
                } else {
                    Purpose::Server
                };
                self.verifier(purpose)
                    .check(&all, &[])
                    .map_err(|e| translate(&e, self.server))?;
            }
        }
        if !self.server && self.options.request_ocsp {
            let response = self.result.lock().ok().and_then(|r| r.ocsp.clone());
            push(&self.events, Event::Ocsp(response));
        }
        push(&self.events, Event::HandshakeDone);
        let early = std::mem::take(&mut self.early);
        if !early.is_empty() {
            self.write(&early)?;
        }
        Ok(())
    }

    fn collect_output(&mut self) {
        if let State::Connected(connection) = &mut self.state {
            while connection.wants_write() {
                if connection.write_tls(&mut self.output).is_err() {
                    break;
                }
            }
        }
    }

    /// Everything that is to be sent to the peer now.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    pub fn next_event(&mut self) -> Option<Event> {
        self.events.lock().ok()?.pop_front()
    }

    /// Appends the data that has arrived for the application.
    pub fn read(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.input);
    }

    /// Encrypts data of the application. Before the end of the handshake it is
    /// kept until then.
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        if !self.done {
            self.early.extend_from_slice(data);
            return Ok(());
        }
        // rustls limits what it holds, so hand it on in between.
        for piece in data.chunks(16 * 1024) {
            let State::Connected(connection) = &mut self.state else {
                return Err(CryptoError::failed("The connection is closed"));
            };
            connection
                .writer()
                .write_all(piece)
                .map_err(|_| CryptoError::failed("Unable to encrypt data"))?;
            self.collect_output();
        }
        Ok(())
    }

    /// Tells the peer that no more data follows.
    pub fn end(&mut self) {
        if let State::Connected(connection) = &mut self.state {
            connection.send_close_notify();
        }
        self.collect_output();
    }

    // --- Questions ---

    fn connection(&self) -> Option<&Connection> {
        if let State::Connected(connection) = &self.state {
            Some(connection)
        } else {
            None
        }
    }

    pub fn is_server(&self) -> bool {
        self.server
    }

    pub fn is_established(&self) -> bool {
        self.done
    }

    /// `TLSv1.3` and so on.
    pub fn protocol(&self) -> Option<&'static str> {
        match self.connection()?.protocol_version()? {
            ProtocolVersion::TLSv1_3 => Some("TLSv1.3"),
            ProtocolVersion::TLSv1_2 => Some("TLSv1.2"),
            _ => None,
        }
    }

    pub fn cipher(&self) -> Option<&'static SuiteName> {
        let suite = self.connection()?.negotiated_cipher_suite()?.suite();
        SUITES.iter().find(|s| s.suite.suite() == suite)
    }

    /// Type, name and bits of the group of the key exchange, for clients.
    pub fn ephemeral_key(&self) -> Option<(&'static str, &'static str, u32)> {
        let group = self.connection()?.negotiated_key_exchange_group()?;
        Group::of(group.name()).map(Group::info)
    }

    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.connection()?.alpn_protocol()
    }

    /// The name the client asked for.
    pub fn server_name(&self) -> Option<&str> {
        if self.server {
            self.name_asked.as_deref()
        } else {
            self.options.server_name.as_deref()
        }
    }

    pub fn is_resumed(&self) -> bool {
        self.connection().and_then(|c| c.handshake_kind()) == Some(HandshakeKind::Resumed)
    }

    /// What is wrong with the peer's certificate. Without one, that there is
    /// none is for the caller to see.
    pub fn verify_error(&self) -> Option<VerifyError> {
        self.result.lock().ok()?.error
    }

    /// The peer's certificate and those above it, as far as they are known.
    pub fn peer_chain(&self) -> Vec<Arc<Certificate>> {
        self.result
            .lock()
            .map(|r| r.chain.clone())
            .unwrap_or_default()
    }

    /// What the peer itself sent.
    pub fn peer_certificates(&self) -> Vec<Arc<Certificate>> {
        let all = self.connection().and_then(|c| c.peer_certificates());
        all.and_then(read_certificates).unwrap_or_default()
    }

    /// The certificate shown to the peer.
    pub fn own_certificate(&self) -> Option<Certificate> {
        let used = self.used.lock().ok()?.clone()?;
        Certificate::from_der(used.cert.first()?).ok()
    }

    /// `getSharedSigalgs()`
    pub fn shared_sigalgs(&self) -> Vec<&'static str> {
        let own = &self.context.sigalgs;
        let allowed = |s: &SignatureScheme| {
            if own.is_empty() {
                SCHEMES.contains(s)
            } else {
                own.contains(s)
            }
        };
        let all = self.shared.lock().map(|s| s.clone()).unwrap_or_default();
        all.into_iter().filter(allowed).map(scheme_name).collect()
    }

    /// `getSession()` of a client: a name for the last one the server gave.
    pub fn session(&self) -> Option<Vec<u8>> {
        self.client_sessions.as_ref()?.last.lock().ok()?.clone()
    }

    pub fn export_keying_material(
        &self,
        length: usize,
        label: &[u8],
        context: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        let failed = || CryptoError::failed("Unable to export keying material");
        let connection = self.connection().filter(|_| self.done).ok_or_else(failed)?;
        connection
            .export_keying_material(vec![0; length], label, context)
            .map_err(|_| failed())
    }
}

/// Reads the client's first message again for what `rustls` does not tell.
fn read_hello(data: &[u8]) -> Option<Hello> {
    // Put together the handshake message from its records.
    let mut message = Vec::new();
    let mut rest = data;
    while let [22, _, _, a, b, more @ ..] = rest {
        let (body, next) = more.split_at_checked(usize::from(u16::from_be_bytes([*a, *b])))?;
        message.extend_from_slice(body);
        rest = next;
    }
    let mut r = Bytes(&message);
    if r.number(1)? != 1 {
        return None;
    }
    let length = r.number(3)?;
    let mut r = Bytes(r.take(length)?);
    r.take(2 + 32)?;
    let mut hello = Hello {
        session_id: r.vector(1)?.to_vec(),
        ..Hello::default()
    };
    r.vector(2)?;
    r.vector(1)?;
    if r.0.is_empty() {
        return Some(hello);
    }
    let mut extensions = Bytes(r.vector(2)?);
    while !extensions.0.is_empty() {
        let kind = extensions.number(2)?;
        let mut body = Bytes(extensions.vector(2)?);
        match kind {
            0 => {
                let mut names = Bytes(body.vector(2)?);
                if names.number(1)? == 0 {
                    hello.server_name = String::from_utf8(names.vector(2)?.to_vec()).ok();
                }
            }
            5 => hello.wants_ocsp = body.number(1)? == 1,
            16 => {
                let mut protocols = Bytes(body.vector(2)?);
                while !protocols.0.is_empty() {
                    hello.alpn.push(protocols.vector(1)?.to_vec());
                }
            }
            35 => hello.has_ticket = !body.0.is_empty(),
            _ => {}
        }
    }
    Some(hello)
}

/// A reader of TLS structures.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (now, later) = self.0.split_at_checked(n)?;
        self.0 = later;
        Some(now)
    }
    fn number(&mut self, size: usize) -> Option<usize> {
        Some(
            self.take(size)?
                .iter()
                .fold(0, |n, &b| n << 8 | usize::from(b)),
        )
    }
    /// Data after its length, which has `size` bytes.
    fn vector(&mut self, size: usize) -> Option<&'a [u8]> {
        let n = self.number(size)?;
        self.take(n)
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let side = if self.server { "server" } else { "client" };
        write!(f, "Session({side}, established: {})", self.done)
    }
}
