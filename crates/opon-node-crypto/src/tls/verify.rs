//! Whether to trust a chain of certificates, by OpenSSL's rules and with its
//! codes, which Node programs look at.
//!
//! These rules are written here, as no crate has them: `webpki` refuses much
//! that OpenSSL and Node's users take for granted (certificates without
//! alternative names, a certificate that is its own authority, version 1) and
//! has other errors. For the public web, where it matters most, both must agree:
//! a chain that ends in one of Mozilla's roots is accepted only if `webpki`
//! accepts it as well.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use rustls::pki_types::{CertificateDer, UnixTime};

use super::provider::CERT_ALGORITHMS;
use crate::asn1::{Der, DerError, Reader, tag, trim};
use crate::hash::HashAlg;
use crate::keys::PublicKey;
use crate::x509::name::{self, kind};
use crate::x509::{Certificate, oid, time, verify_signature};

/// Why a chain is not trusted: OpenSSL's number, Node's code and the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifyError {
    pub number: u32,
    pub code: &'static str,
    pub message: &'static str,
}

macro_rules! errors {
    ($($name:ident $number:literal $message:literal;)*) => {
        $(pub const $name: VerifyError =
            VerifyError { number: $number, code: stringify!($name), message: $message };)*
    };
}

errors! {
    UNABLE_TO_GET_ISSUER_CERT 2 "unable to get issuer certificate";
    UNABLE_TO_GET_CRL 3 "unable to get certificate CRL";
    CERT_SIGNATURE_FAILURE 7 "certificate signature failure";
    CRL_SIGNATURE_FAILURE 8 "CRL signature failure";
    CERT_NOT_YET_VALID 9 "certificate is not yet valid";
    CERT_HAS_EXPIRED 10 "certificate has expired";
    CRL_NOT_YET_VALID 11 "CRL is not yet valid";
    CRL_HAS_EXPIRED 12 "CRL has expired";
    ERROR_IN_CERT_NOT_BEFORE_FIELD 13 "format error in certificate's notBefore field";
    ERROR_IN_CERT_NOT_AFTER_FIELD 14 "format error in certificate's notAfter field";
    DEPTH_ZERO_SELF_SIGNED_CERT 18 "self-signed certificate";
    SELF_SIGNED_CERT_IN_CHAIN 19 "self-signed certificate in certificate chain";
    UNABLE_TO_GET_ISSUER_CERT_LOCALLY 20 "unable to get local issuer certificate";
    UNABLE_TO_VERIFY_LEAF_SIGNATURE 21 "unable to verify the first certificate";
    CERT_REVOKED 23 "certificate revoked";
    INVALID_CA 24 "invalid CA certificate";
    PATH_LENGTH_EXCEEDED 25 "path length constraint exceeded";
    INVALID_PURPOSE 26 "unsuitable certificate purpose";
    CERT_UNTRUSTED 27 "certificate not trusted";
    UNHANDLED_CRITICAL_EXTENSION 34 "unhandled critical extension";
    PERMITTED_VIOLATION 47 "permitted subtree violation";
    EXCLUDED_VIOLATION 48 "excluded subtree violation";
    UNSUPPORTED_CONSTRAINT_TYPE 51 "unsupported name constraint type";
    EE_KEY_TOO_SMALL 66 "EE certificate key too weak";
    CA_KEY_TOO_SMALL 67 "CA certificate key too weak";
    CA_MD_TOO_WEAK 68 "CA signature digest algorithm too weak";
}

type Verdict = Result<(), VerifyError>;

/// What the certificate at the bottom is to be used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Server,
    Client,
}

type NameKey = Vec<(String, String, bool)>;

/// Certificates that are trusted, by their subjects.
#[derive(Clone, Debug, Default)]
pub struct TrustStore {
    by_subject: HashMap<NameKey, Vec<Arc<Certificate>>>,
    crls: Vec<Arc<Crl>>,
    /// Mozilla's roots as well.
    bundled: bool,
}

/// Mozilla's roots, read when they are first needed.
pub fn bundled_roots() -> &'static [Arc<Certificate>] {
    static ROOTS: OnceLock<Vec<Arc<Certificate>>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let all = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter();
        all.filter_map(|der| Certificate::from_der(der).ok().map(Arc::new))
            .collect()
    })
}

fn bundled_store() -> &'static TrustStore {
    static STORE: OnceLock<TrustStore> = OnceLock::new();
    STORE.get_or_init(|| {
        let mut store = TrustStore::default();
        for root in bundled_roots() {
            store.add(root.clone());
        }
        store
    })
}

/// The certificates the system trusts, for `--use-system-ca`.
pub fn system_roots() -> &'static [Arc<Certificate>] {
    static ROOTS: OnceLock<Vec<Arc<Certificate>>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let found = rustls_native_certs::load_native_certs().certs;
        found
            .iter()
            .filter_map(|der| Certificate::from_der(der).ok().map(Arc::new))
            .collect()
    })
}

impl TrustStore {
    pub fn add(&mut self, certificate: Arc<Certificate>) {
        let same = self
            .by_subject
            .entry(certificate.subject_key())
            .or_default();
        if !same.contains(&certificate) {
            same.push(certificate);
        }
    }

    pub fn add_bundled(&mut self) {
        self.bundled = true;
    }

    /// From now on every certificate needs a list of the revoked ones.
    pub fn add_crl(&mut self, crl: Crl) {
        self.crls.push(Arc::new(crl));
    }

    pub fn is_empty(&self) -> bool {
        self.by_subject.is_empty() && !self.bundled
    }

    /// The subjects of all, but for the bundled ones, as a hint for clients.
    pub fn subjects(&self) -> impl Iterator<Item = &[u8]> {
        self.by_subject.values().flatten().map(|c| c.subject_der())
    }

    fn named(&self, subject: &NameKey) -> impl Iterator<Item = &Arc<Certificate>> {
        let own = self.by_subject.get(subject);
        let bundled = self
            .bundled
            .then(|| bundled_store().by_subject.get(subject))
            .flatten();
        own.into_iter().chain(bundled).flatten()
    }

    fn contains(&self, certificate: &Certificate) -> bool {
        self.named(&certificate.subject_key())
            .any(|c| **c == *certificate)
    }

    /// A certificate that issued `child`, one that is valid now if there is.
    pub fn issuer_of(&self, child: &Certificate, now: time::Unix) -> Option<Arc<Certificate>> {
        let wanted = child.issuer_key();
        let mut fits: Vec<_> = self
            .named(&wanted)
            .filter(|c| child.check_issued(c))
            .collect();
        fits.sort_by_key(|c| !(is_current(c, now) && signed_by(child, c)));
        fits.first().map(|c| Arc::clone(c))
    }
}

fn is_current(c: &Certificate, now: time::Unix) -> bool {
    c.valid_from_unix().is_some_and(|t| t <= now) && c.valid_to_unix().is_some_and(|t| now <= t)
}

fn signed_by(child: &Certificate, issuer: &Certificate) -> bool {
    issuer.public_key().is_ok_and(|key| child.verify(&key))
}

#[derive(Clone, Debug)]
pub struct VerifyOptions {
    pub purpose: Purpose,
    /// `allowPartialTrustChain`: a trusted certificate need not be a root.
    pub partial_chain: bool,
    /// OpenSSL's security level.
    pub level: u32,
    pub now: time::Unix,
}

/// The longest chain looked at.
const MAX_DEPTH: usize = 32;

/// Builds the chain and checks it. The chain is returned as far as it goes; of
/// several errors the one that OpenSSL would report.
pub fn verify_chain(
    leaf: &Arc<Certificate>,
    others: &[Arc<Certificate>],
    store: &TrustStore,
    options: &VerifyOptions,
) -> (Vec<Arc<Certificate>>, Verdict) {
    let mut chain = vec![leaf.clone()];
    let mut trusted_from = usize::MAX;
    let mut verdict = Ok(());
    // Later errors replace earlier ones, as with a callback that lets
    // everything pass, which is Node's.
    let mut fail = |error| verdict = Err(error);
    loop {
        let current = chain[chain.len() - 1].clone();
        let trusted = store.contains(&current);
        if trusted {
            trusted_from = trusted_from.min(chain.len() - 1);
        }
        let self_signed = current.is_self_issued() && signed_by(&current, &current);
        if trusted && (self_signed || options.partial_chain) {
            break;
        }
        if self_signed {
            fail(if chain.len() == 1 {
                DEPTH_ZERO_SELF_SIGNED_CERT
            } else {
                SELF_SIGNED_CERT_IN_CHAIN
            });
            break;
        }
        // The store comes first; what the peer sent only helps along.
        let next = store.issuer_of(&current, options.now).or_else(|| {
            others
                .iter()
                .find(|c| current.check_issued(c) && !chain.contains(c))
                .cloned()
        });
        match next.filter(|_| chain.len() < MAX_DEPTH) {
            Some(next) => chain.push(next),
            None => {
                fail(if trusted_from == usize::MAX {
                    UNABLE_TO_GET_ISSUER_CERT_LOCALLY
                } else {
                    UNABLE_TO_GET_ISSUER_CERT
                });
                if chain.len() == 1 {
                    fail(UNABLE_TO_VERIFY_LEAF_SIGNATURE);
                }
                break;
            }
        }
    }
    for check in [check_extensions, check_strength] {
        if let Err(error) = check(&chain, options) {
            fail(error);
        }
    }
    if !store.crls.is_empty()
        && let Err(error) = check_revocation(&chain, store, options.now)
    {
        fail(error);
    }
    for (i, c) in chain.iter().enumerate().rev() {
        let issuer = chain.get(i + 1).unwrap_or(c);
        let last = i + 1 == chain.len();
        // The signature of a root says nothing; that of a partial chain's end
        // cannot be checked.
        if !last && !signed_by(c, issuer) {
            fail(CERT_SIGNATURE_FAILURE);
        }
        match (c.valid_from_unix(), c.valid_to_unix()) {
            (None, _) => fail(ERROR_IN_CERT_NOT_BEFORE_FIELD),
            (_, None) => fail(ERROR_IN_CERT_NOT_AFTER_FIELD),
            (Some(from), _) if from > options.now => fail(CERT_NOT_YET_VALID),
            (_, Some(to)) if to < options.now => fail(CERT_HAS_EXPIRED),
            _ => {}
        }
    }
    if let Err(error) = check_name_constraints(&chain) {
        fail(error);
    }
    if verdict.is_ok()
        && store.bundled
        && let Some(root) = chain.last()
        && bundled_store().contains(root)
        && !webpki_agrees(&chain, root, options)
    {
        verdict = Err(CERT_UNTRUSTED);
    }
    (chain, verdict)
}

/// The second opinion.
fn webpki_agrees(chain: &[Arc<Certificate>], root: &Certificate, options: &VerifyOptions) -> bool {
    let check = || {
        let root = CertificateDer::from(root.raw());
        let anchor = webpki::anchor_from_trusted_cert(&root).ok()?;
        let leaf = CertificateDer::from(chain[0].raw());
        let leaf = webpki::EndEntityCert::try_from(&leaf).ok()?;
        let between: Vec<_> = chain[1..]
            .iter()
            .map(|c| CertificateDer::from(c.raw()))
            .collect();
        let now = u64::try_from(options.now).ok()?;
        let usage = match options.purpose {
            Purpose::Server => webpki::KeyUsage::server_auth(),
            Purpose::Client => webpki::KeyUsage::client_auth(),
        };
        leaf.verify_for_usage(
            CERT_ALGORITHMS,
            &[anchor],
            &between,
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(now)),
            usage,
            None,
            None,
        )
        .ok()
        .map(|_| ())
    };
    check().is_some()
}

/// Extensions that are looked at somewhere; any other critical one means that
/// the certificate is not understood.
const KNOWN: [&str; 8] = [
    oid::SUBJECT_KEY_ID,
    oid::KEY_USAGE,
    oid::SUBJECT_ALT_NAME,
    oid::BASIC_CONSTRAINTS,
    oid::NAME_CONSTRAINTS,
    oid::AUTHORITY_KEY_ID,
    oid::EXTENDED_KEY_USAGE,
    // Policies, about which nothing is asked.
    "2.5.29.32",
];

fn check_extensions(chain: &[Arc<Certificate>], options: &VerifyOptions) -> Verdict {
    let mut verdict = Ok(());
    // Authorities below the one looked at that did not issue themselves.
    let mut below = 0;
    for (i, c) in chain.iter().enumerate() {
        if c.extensions
            .iter()
            .any(|e| e.critical && !KNOWN.contains(&&*e.oid))
        {
            verdict = Err(UNHANDLED_CRITICAL_EXTENSION);
        }
        if i > 0 && !c.may_sign_certificates() {
            verdict = Err(INVALID_CA);
        }
        let wanted = match options.purpose {
            Purpose::Server => "1.3.6.1.5.5.7.3.1",
            Purpose::Client => "1.3.6.1.5.5.7.3.2",
        };
        let limited = c.extension(oid::EXTENDED_KEY_USAGE).is_some();
        let usages = c.extended_key_usage().unwrap_or_default();
        if limited && !usages.iter().any(|u| u == wanted || u == "2.5.29.37.0") {
            verdict = Err(INVALID_PURPOSE);
        }
        if i > 0 {
            let limit = c.basic_constraints().and_then(|(_, limit)| limit);
            if limit.is_some_and(|limit| below > limit) {
                verdict = Err(PATH_LENGTH_EXCEEDED);
            }
            if !c.is_self_issued() {
                below += 1;
            }
        }
    }
    verdict
}

/// Bits of security that a level asks for.
pub fn level_bits(level: u32) -> u32 {
    match level {
        0 => 0,
        1 => 80,
        2 => 112,
        3 => 128,
        4 => 192,
        _ => 256,
    }
}

/// About how many bits of work a key stands for.
pub fn key_strength(key: &PublicKey) -> u32 {
    match key {
        PublicKey::Rsa(k, _) => match k.bits() {
            0..1024 => 0,
            1024..2048 => 80,
            2048..3072 => 112,
            3072..7680 => 128,
            7680..15360 => 192,
            _ => 256,
        },
        PublicKey::Ec { point, .. } => (point.curve.bits() / 2) as u32,
        PublicKey::Cfrg(crate::keys::cfrg::Kind::Ed25519, _) => 128,
        PublicKey::Cfrg(..) => 224,
        PublicKey::Dsa(group, _) if group.p.len() < 256 => 80,
        _ => 128,
    }
}

fn check_strength(chain: &[Arc<Certificate>], options: &VerifyOptions) -> Verdict {
    let wanted = level_bits(options.level);
    let mut verdict = Ok(());
    for (i, c) in chain.iter().enumerate() {
        if c.public_key().is_ok_and(|key| key_strength(&key) < wanted) {
            verdict = Err(if i == 0 {
                EE_KEY_TOO_SMALL
            } else {
                CA_KEY_TOO_SMALL
            });
        }
        // Of a root only the key counts.
        let digest = c.signature_digest().map_or(256, |alg| match alg {
            HashAlg::Md5 => 39,
            HashAlg::Sha1 => 63,
            alg => alg.size() as u32 * 4,
        });
        if i + 1 < chain.len() && digest < wanted {
            verdict = Err(CA_MD_TOO_WEAK);
        }
    }
    verdict
}

// ---------------------------------------------------------------------------
// Name constraints
// ---------------------------------------------------------------------------

fn check_name_constraints(chain: &[Arc<Certificate>]) -> Verdict {
    for (i, authority) in chain.iter().enumerate().skip(1) {
        let Some(value) = authority.extension(oid::NAME_CONSTRAINTS) else {
            continue;
        };
        let Ok((permitted, excluded)) = read_constraints(value) else {
            return Err(UNSUPPORTED_CONSTRAINT_TYPE);
        };
        for (j, c) in chain[..i].iter().enumerate() {
            if j != 0 && c.is_self_issued() {
                continue;
            }
            for (t, body) in constrained_names(c, j == 0) {
                let same: Vec<_> = permitted.iter().filter(|(k, _)| *k == t).collect();
                let mut covered = same.is_empty();
                for (_, base) in same {
                    covered |= is_within(t, base, &body)?;
                }
                if !covered {
                    return Err(PERMITTED_VIOLATION);
                }
                for (_, base) in excluded.iter().filter(|(k, _)| *k == t) {
                    if is_within(t, base, &body)? {
                        return Err(EXCLUDED_VIOLATION);
                    }
                }
            }
        }
    }
    Ok(())
}

type Names = Vec<(u8, Vec<u8>)>;

fn read_constraints(value: &[u8]) -> Der<(Names, Names)> {
    let mut r = Reader::new(value).sequence()?;
    let mut list = |t| -> Der<Names> {
        let mut out = Names::new();
        let Some(trees) = r.optional(t)? else {
            return Ok(out);
        };
        let mut trees = trees.reader();
        while !trees.is_empty() {
            let mut tree = trees.sequence()?;
            let base = tree.any()?;
            // Minimum and maximum are never used.
            if !tree.is_empty() {
                return Err(DerError::Illegal);
            }
            out.push((base.tag, base.body.to_vec()));
        }
        Ok(out)
    };
    Ok((list(0xa0)?, list(0xa1)?))
}

/// All names of a certificate that constraints are about. A host name in the
/// subject counts if there are no others.
fn constrained_names(c: &Certificate, leaf: bool) -> Names {
    let mut names = c.alt_names();
    let subject = c.subject_attributes();
    if !subject.is_empty() {
        names.push((kind::DIRECTORY, c.subject_der().to_vec()));
    }
    for a in &subject {
        if a.oid == "1.2.840.113549.1.9.1" {
            names.push((kind::EMAIL, a.value.clone().into_bytes()));
        }
    }
    if leaf && !names.iter().any(|(t, _)| *t == kind::DNS) {
        let hosts = subject
            .iter()
            .filter(|a| a.oid == "2.5.4.3")
            .map(|a| a.value.clone());
        let like_host = |s: &String| {
            s.contains('.')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._*".contains(&b))
        };
        names.extend(hosts.filter(like_host).map(|h| (kind::DNS, h.into_bytes())));
    }
    names
}

fn is_within(t: u8, base: &[u8], name: &[u8]) -> Result<bool, VerifyError> {
    let below = |host: &[u8], domain: &[u8]| {
        let split = host.len().checked_sub(domain.len());
        split.is_some_and(|n| host[n..].eq_ignore_ascii_case(domain))
    };
    Ok(match t {
        kind::DNS => {
            base.is_empty()
                || below(name, base)
                    && (name.len() == base.len()
                        || base[0] == b'.'
                        || name[name.len() - base.len() - 1] == b'.')
        }
        kind::EMAIL => {
            let at = name
                .iter()
                .rposition(|&b| b == b'@')
                .ok_or(UNSUPPORTED_CONSTRAINT_TYPE)?;
            let host = &name[at + 1..];
            match base {
                [b'.', ..] => host.len() > base.len() && below(host, base),
                _ if base.contains(&b'@') => {
                    let split = base.iter().rposition(|&b| b == b'@').unwrap_or(0);
                    base[..split] == name[..at] && base[split + 1..].eq_ignore_ascii_case(host)
                }
                _ => host.eq_ignore_ascii_case(base),
            }
        }
        kind::URI => {
            let text = std::str::from_utf8(name).map_err(|_| UNSUPPORTED_CONSTRAINT_TYPE)?;
            let (_, rest) = text.split_once("://").ok_or(UNSUPPORTED_CONSTRAINT_TYPE)?;
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            let host = host.rsplit('@').next().unwrap_or_default();
            let host = host.split(':').next().unwrap_or_default().as_bytes();
            match base {
                [b'.', ..] => host.len() > base.len() && below(host, base),
                _ => host.eq_ignore_ascii_case(base),
            }
        }
        kind::IP => {
            let (net, mask) = base.split_at(base.len() / 2);
            net.len() == name.len()
                && net
                    .iter()
                    .zip(mask)
                    .zip(name)
                    .all(|((n, m), a)| n & m == a & m)
        }
        kind::DIRECTORY => {
            let (base, name) = (name::canonical(base), name::canonical(name));
            name.starts_with(&base)
        }
        _ => return Err(UNSUPPORTED_CONSTRAINT_TYPE),
    })
}

// ---------------------------------------------------------------------------
// Revocation lists
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Crl {
    issuer: Vec<u8>,
    signed: Vec<u8>,
    algorithm: Vec<u8>,
    signature: Vec<u8>,
    from: Option<time::Unix>,
    /// `None` if it holds for ever.
    until: Option<Option<time::Unix>>,
    revoked: Vec<Vec<u8>>,
    understood: bool,
}

impl Crl {
    pub fn from_der(data: &[u8]) -> Der<Self> {
        let mut outer = Reader::new(data).sequence()?;
        let signed = outer.expect(tag::SEQUENCE)?;
        let algorithm = outer.expect(tag::SEQUENCE)?.raw.to_vec();
        let signature = outer.expect(tag::BIT_STRING)?.bits()?.to_vec();
        let mut r = signed.reader();
        r.optional(tag::INTEGER)?;
        r.expect(tag::SEQUENCE)?;
        let issuer = r.expect(tag::SEQUENCE)?.raw.to_vec();
        let from = time::unix(r.any()?);
        let is_time = |t| matches!(t, Some(tag::UTC_TIME | tag::GENERALIZED_TIME));
        let until = if is_time(r.peek()) {
            Some(time::unix(r.any()?))
        } else {
            None
        };
        let mut revoked = Vec::new();
        let mut understood = true;
        let mut critical = |mut list: Reader<'_>| -> Der<()> {
            while !list.is_empty() {
                let mut e = list.sequence()?;
                e.oid()?;
                if e.optional(tag::BOOLEAN)?.is_some_and(|b| b.body != [0]) {
                    understood = false;
                }
            }
            Ok(())
        };
        if let Some(list) = r.optional(tag::SEQUENCE)? {
            let mut list = list.reader();
            while !list.is_empty() {
                let mut entry = list.sequence()?;
                revoked.push(trim(entry.expect(tag::INTEGER)?.body).to_vec());
                entry.any()?;
                if let Some(e) = entry.optional(tag::SEQUENCE)? {
                    critical(e.reader())?;
                }
            }
        }
        if let Some(e) = r.optional(0xa0)? {
            critical(e.reader().sequence()?)?;
        }
        let signed = signed.raw.to_vec();
        Ok(Crl {
            issuer,
            signed,
            algorithm,
            signature,
            from,
            until,
            revoked,
            understood,
        })
    }
}

fn check_revocation(chain: &[Arc<Certificate>], store: &TrustStore, now: time::Unix) -> Verdict {
    let mut verdict = Ok(());
    for (i, c) in chain.iter().enumerate() {
        let issuer = chain.get(i + 1).unwrap_or(c);
        let wanted = c.issuer_key();
        let mut lists = store
            .crls
            .iter()
            .filter(|l| name::canonical(&l.issuer) == wanted);
        let Some(list) = lists.next() else {
            verdict = Err(UNABLE_TO_GET_CRL);
            continue;
        };
        let genuine = issuer
            .public_key()
            .is_ok_and(|k| verify_signature(&list.algorithm, &k, &list.signed, &list.signature));
        if !genuine {
            verdict = Err(CRL_SIGNATURE_FAILURE);
        } else if list.from.is_none_or(|t| t > now) {
            verdict = Err(CRL_NOT_YET_VALID);
        } else if list.until.is_some_and(|t| t.is_none_or(|t| t < now)) {
            verdict = Err(CRL_HAS_EXPIRED);
        } else if !list.understood {
            verdict = Err(UNHANDLED_CRITICAL_EXTENSION);
        }
        if list.revoked.iter().any(|serial| serial == trim(c.serial())) {
            return Err(CERT_REVOKED);
        }
    }
    verdict
}
