//! `SecureContext`, and which certificates are trusted.

use super::errors::{OrThrow, invalid_arg_type, invalid_arg_value, unsupported};
use super::keys::optional_bytes;
use super::{class_extension, data_arg, define, names, optional_text, text_arg, this};
use crate::bindings::bytes;
use crate::env::env;
use crate::support::{methods, throw_code, throw_plain};
use opon_node_crypto::error::{CryptoError, Lib, Ossl};
use opon_node_crypto::tls::context::SecureContext;
use opon_node_crypto::tls::provider::SUITES;
use opon_node_crypto::tls::verify::{bundled_roots, system_roots};
use opon_node_crypto::x509::Certificate;
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::sync::{Arc, OnceLock};

/// Empty before `init` and after `close`. Connections share the context as it
/// was when they began; changing it afterwards makes a new one.
pub struct Context(Option<Arc<SecureContext>>);
super::plain_data!(Context);
class_extension!(ContextClass);

/// What `tls.setDefaultCACertificates()` has set.
struct UserRoots(Vec<Arc<Certificate>>);
impl NativeData for UserRoots {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, _: &mut Marker) {}
}

pub fn init(rt: &mut Runtime, target: Object) {
    define(
        rt,
        target,
        "SecureContext",
        |rt, args| super::construct(rt, args, Context(None)),
        METHODS,
    );
    let key = rt.key("SecureContext");
    if let Some(class) = rt
        .ordinary_property(target, key)
        .and_then(|p| p.value.as_object())
    {
        rt.set_extension(ContextClass(class));
    }
    methods(
        rt,
        target,
        &[
            ("getSSLCiphers", |rt, _| {
                let list: Vec<String> =
                    SUITES.iter().map(|s| s.name.to_ascii_lowercase()).collect();
                names(rt, list.iter().map(String::as_str))
            }),
            // None: a peer that offers it is answered with plain certificates.
            ("getCertificateCompressionAlgorithms", |rt, _| {
                Ok(rt.new_array().into())
            }),
            ("getBundledRootCertificates", |rt, _| {
                pems(rt, bundled_roots())
            }),
            ("getSystemCACertificates", |rt, _| pems(rt, system_roots())),
            ("getExtraCACertificates", |rt, _| {
                let extra = extra_roots(rt);
                pems(rt, extra)
            }),
            ("getUserRootCertificates", |rt, _| {
                let roots = rt
                    .extension::<UserRoots>()
                    .map_or(Vec::new(), |r| r.0.clone());
                pems(rt, &roots)
            }),
            ("resetRootCertStore", reset_roots),
            ("startLoadingCertificatesOffThread", |rt, _| {
                // Reading the system's certificates takes a while, so it begins
                // before the first connection needs them.
                if env(rt).options.flag("--use-system-ca") {
                    crate::pool::submit(Box::new(|| {
                        system_roots();
                    }));
                }
                Ok(Value::UNDEFINED)
            }),
        ],
    );
}

/// The context that an object of `SecureContext` stands for.
pub fn context_of(rt: &mut Runtime, value: Value) -> Result<Arc<SecureContext>> {
    match value.as_object().and_then(|o| o.data::<Context>()) {
        Some(context) => match &context.0 {
            Some(context) => Ok(context.clone()),
            None => throw_plain(rt, "The SecureContext is closed or not initialized"),
        },
        None => rt.throw_type("Must give a SecureContext as first argument"),
    }
}
pub fn is_context(value: Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.data::<Context>().is_some())
}

// ---------------------------------------------------------------------------
// Roots

fn pems(rt: &mut Runtime, list: &[Arc<Certificate>]) -> Result {
    let list: Vec<String> = list.iter().map(|c| c.pem()).collect();
    names(rt, list.iter().map(String::as_str))
}

/// The certificates of the file that `NODE_EXTRA_CA_CERTS` names, read once.
fn extra_roots(rt: &mut Runtime) -> &'static [Arc<Certificate>] {
    static EXTRA: OnceLock<Vec<Arc<Certificate>>> = OnceLock::new();
    let mut problem = None;
    let roots = EXTRA.get_or_init(|| {
        // SAFETY: these only read numbers of the process.
        let raised =
            unsafe { libc::getuid() != libc::geteuid() || libc::getgid() != libc::getegid() };
        let path = std::env::var_os("NODE_EXTRA_CA_CERTS").filter(|p| !raised && !p.is_empty());
        let Some(path) = path else { return Vec::new() };
        let read = std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| Certificate::parse_all(&text).map_err(|e| e.message));
        match read {
            Ok(list) => list.into_iter().map(Arc::new).collect(),
            Err(why) => {
                problem = Some(format!(
                    "Ignoring extra certs from `{}`, load failed: {why}",
                    path.to_string_lossy()
                ));
                Vec::new()
            }
        }
    });
    if let Some(problem) = problem {
        let process = env(rt).process;
        let message = rt.string_value(&problem);
        let warned = crate::support::call_method(rt, process, "emitWarning", &[message]);
        crate::errors::report_if_failed(rt, warned);
    }
    roots
}

/// Those that count when the program names none.
fn add_default_roots(rt: &mut Runtime, context: &mut SecureContext) {
    if let Some(roots) = rt.extension::<UserRoots>() {
        roots.0.iter().for_each(|c| context.store.add(c.clone()));
        return;
    }
    let options = &env(rt).options;
    // OpenSSL's own store is that of the system.
    let openssl = options.flag("--use-openssl-ca");
    let system = openssl || options.flag("--use-system-ca");
    if !openssl {
        context.store.add_bundled();
    }
    if system {
        system_roots()
            .iter()
            .for_each(|c| context.store.add(c.clone()));
    }
    extra_roots(rt)
        .iter()
        .for_each(|c| context.store.add(c.clone()));
}

/// (certificates)
fn reset_roots(rt: &mut Runtime, args: &Args) -> Result {
    let mut roots: Vec<Arc<Certificate>> = Vec::new();
    for &value in rt.list_from_array_like(args.get(0))?.iter() {
        let Some(text) = bytes::borrow_or_text(value) else {
            return invalid_arg_type(rt, "A certificate must be a string or a buffer");
        };
        for certificate in Certificate::parse_all(&text).or_throw(rt)? {
            if !roots.iter().any(|c| **c == certificate) {
                roots.push(Arc::new(certificate));
            }
        }
    }
    rt.set_extension(UserRoots(roots));
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// SecureContext

/// Changes the context.
fn change<T>(
    rt: &mut Runtime,
    args: &Args,
    f: impl FnOnce(&mut SecureContext) -> std::result::Result<T, CryptoError>,
) -> Result<T> {
    let mut data = this::<Context>(rt, args)?;
    match &mut data.0 {
        Some(context) => f(Arc::make_mut(context)).or_throw(rt),
        None => throw_plain(rt, "The SecureContext is closed or not initialized"),
    }
}
fn read(rt: &mut Runtime, args: &Args) -> Result<Arc<SecureContext>> {
    context_of(rt, args.this)
}
fn file_arg(rt: &mut Runtime, value: Value) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    match optional_bytes(value) {
        Some(bytes) => Ok(bytes),
        None => invalid_arg_type(rt, "A string or a buffer is needed"),
    }
}
fn no_engine(rt: &mut Runtime, _: &Args) -> Result {
    let message = "Custom engines not supported by this OpenSSL";
    throw_code(
        rt,
        ErrorKind::Error,
        "ERR_CRYPTO_CUSTOM_ENGINE_NOT_SUPPORTED",
        message,
    )
}
const ID_CONTEXT_TOO_LONG: Ossl = Ossl::new(Lib::Ssl, 273, "ssl session id context too long");

const METHODS: &[(&str, NativeFn)] = &[
    // (secureProtocol, minimum, maximum)
    ("init", |rt, args| {
        let method = optional_text(args.get(0));
        let version = |i: usize| {
            super::optional_int(args.get(i))
                .unwrap_or(0)
                .clamp(0, 0xffff) as u16
        };
        let context = SecureContext::new(method.as_deref(), version(1), version(2)).or_throw(rt)?;
        this::<Context>(rt, args)?.0 = Some(Arc::new(context));
        Ok(Value::UNDEFINED)
    }),
    ("close", |rt, args| {
        this::<Context>(rt, args)?.0 = None;
        Ok(Value::UNDEFINED)
    }),
    // (key, passphrase)
    ("setKey", |rt, args| {
        let key = file_arg(rt, args.get(0))?;
        let passphrase = optional_bytes(args.get(1));
        change(rt, args, |c| {
            c.set_key(&key, passphrase.as_ref().map(|p| &p[..]))
        })?;
        Ok(Value::UNDEFINED)
    }),
    ("setCert", |rt, args| {
        let certificate = file_arg(rt, args.get(0))?;
        change(rt, args, |c| c.set_cert(&certificate))?;
        Ok(Value::UNDEFINED)
    }),
    ("addCACert", |rt, args| {
        let certificate = file_arg(rt, args.get(0))?;
        change(rt, args, |c| c.add_ca_cert(&certificate))?;
        Ok(Value::UNDEFINED)
    }),
    ("addCRL", |rt, args| {
        let list = file_arg(rt, args.get(0))?;
        change(rt, args, |c| c.add_crl(&list))?;
        Ok(Value::UNDEFINED)
    }),
    ("addRootCerts", |rt, args| {
        let mut data = this::<Context>(rt, args)?;
        match &mut data.0 {
            Some(context) => add_default_roots(rt, Arc::make_mut(context)),
            None => return throw_plain(rt, "The SecureContext is closed or not initialized"),
        }
        Ok(Value::UNDEFINED)
    }),
    ("setAllowPartialTrustChain", |rt, args| {
        change(rt, args, |c| {
            c.partial_chain = true;
            Ok(())
        })?;
        Ok(Value::UNDEFINED)
    }),
    ("setCipherSuites", |rt, args| {
        let list = text_arg(rt, args.get(0))?;
        change(rt, args, |c| c.set_cipher_suites(&list))?;
        Ok(Value::UNDEFINED)
    }),
    ("setCiphers", |rt, args| {
        let list = text_arg(rt, args.get(0))?;
        change(rt, args, |c| c.set_ciphers(&list))?;
        Ok(Value::UNDEFINED)
    }),
    ("setSigalgs", |rt, args| {
        let list = text_arg(rt, args.get(0))?;
        change(rt, args, |c| c.set_sigalgs(&list))?;
        Ok(Value::UNDEFINED)
    }),
    ("setECDHCurve", |rt, args| {
        let list = text_arg(rt, args.get(0))?;
        // The default of the library.
        if list != "auto" {
            change(rt, args, |c| c.set_ecdh_curve(&list))?;
        }
        Ok(Value::UNDEFINED)
    }),
    // There are no suites with finite fields, for which this would be.
    ("setDHParam", |rt, args| {
        read(rt, args)?;
        Ok(Value::UNDEFINED)
    }),
    ("setMinProto", |rt, args| {
        let version = rt.to_uint32(args.get(0))? as u16;
        change(rt, args, |c| {
            c.set_min_proto(version);
            Ok(())
        })?;
        Ok(Value::UNDEFINED)
    }),
    ("setMaxProto", |rt, args| {
        let version = rt.to_uint32(args.get(0))? as u16;
        change(rt, args, |c| {
            c.set_max_proto(version);
            Ok(())
        })?;
        Ok(Value::UNDEFINED)
    }),
    ("getMinProto", |rt, args| {
        Ok(Value::int(read(rt, args)?.min_proto() as i32))
    }),
    ("getMaxProto", |rt, args| {
        Ok(Value::int(read(rt, args)?.max_proto() as i32))
    }),
    ("setOptions", |rt, args| {
        let options = crate::support::number_arg(args, 0).max(0.0) as u64;
        change(rt, args, |c| {
            c.set_options(options);
            Ok(())
        })?;
        Ok(Value::UNDEFINED)
    }),
    // Sessions of one context are never taken by another, so that the name does
    // not matter; its length is checked all the same.
    ("setSessionIdContext", |rt, args| {
        let name = text_arg(rt, args.get(0))?;
        read(rt, args)?;
        if name.len() > 32 {
            return rt.throw_type(&ID_CONTEXT_TOO_LONG.message());
        }
        Ok(Value::UNDEFINED)
    }),
    ("setSessionTimeout", |rt, args| {
        let seconds = rt.to_uint32(args.get(0))?;
        read(rt, args)?.set_session_timeout(seconds);
        Ok(Value::UNDEFINED)
    }),
    ("setCertificateCompression", |rt, _| {
        unsupported(rt, "Compression of certificates is not supported")
    }),
    ("loadPKCS12", |rt, args| {
        let data = file_arg(rt, args.get(0))?;
        let passphrase = optional_bytes(args.get(1));
        change(rt, args, |c| {
            c.load_pkcs12(&data, passphrase.as_ref().map(|p| &p[..]))
        })?;
        Ok(Value::UNDEFINED)
    }),
    ("setEngineKey", no_engine),
    ("setClientCertEngine", no_engine),
    ("getTicketKeys", |rt, args| {
        let keys = zeroize::Zeroizing::new(read(rt, args)?.ticket_keys());
        bytes::buffer(rt, &keys[..])
    }),
    ("setTicketKeys", |rt, args| {
        let keys =
            zeroize::Zeroizing::new(data_arg(rt, args.get(0), Value::UNDEFINED)?.into_owned());
        let Some(keys) = keys.first_chunk::<48>().filter(|_| keys.len() == 48) else {
            return invalid_arg_value(rt, "Ticket keys length must be 48 bytes");
        };
        read(rt, args)?.set_ticket_keys(keys);
        Ok(Value::UNDEFINED)
    }),
    ("enableTicketKeyCallback", |rt, _| {
        unsupported(rt, "A callback for the keys of tickets is not supported")
    }),
    ("getCertificate", |rt, args| {
        match read(rt, args)?.certificate() {
            Some(certificate) => bytes::buffer(rt, certificate.raw()),
            None => Ok(Value::NULL),
        }
    }),
    ("getIssuer", |rt, args| match read(rt, args)?.issuer() {
        Some(certificate) => bytes::buffer(rt, certificate.raw()),
        None => Ok(Value::NULL),
    }),
];
