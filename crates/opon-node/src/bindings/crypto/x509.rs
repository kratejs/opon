//! The native half of `X509Certificate`, SPKAC and PKCS #12.

use super::errors::{OrThrow, failed, invalid_arg_type};
use super::keys::{key_of, new_handle, optional_bytes};
use super::{class_extension, data_arg, names, text_arg, this};
use crate::bindings::bytes;
use crate::bindings::messaging::Part;
use crate::support::{
    class, methods, new_target_prototype, prototype_of, push, set, set_number, set_string,
};
use opon_node_crypto::hash::HashAlg;
use opon_node_crypto::keys::Key;
use opon_node_crypto::x509::name::Attribute;
use opon_node_crypto::x509::{Certificate, LegacyKey, pkcs12, spkac};
use opon_vm::cell::Kind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::sync::Arc;

struct X509 {
    certificate: Arc<Certificate>,
    /// The object of the certificate that issued it, for those of a connection.
    issuer: Value,
}
impl NativeData for X509 {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.issuer);
    }
}
class_extension!(NativeClass);
// The class the library made of it.
class_extension!(LibraryClass);

pub fn init(rt: &mut Runtime, target: Object) {
    methods(
        rt,
        target,
        &[
            ("createX509CertificateClass", |rt, args| {
                let native = native_class(rt);
                let made = rt.call(args.get(0), Value::UNDEFINED, &[native.into()])?;
                let list = rt.list_from_array_like(made)?;
                if let Some(internal) = list.get(1).and_then(|c| c.as_object()) {
                    rt.set_extension(LibraryClass(internal));
                }
                Ok(made)
            }),
            ("isX509Certificate", |_, args| {
                Ok(args
                    .get(0)
                    .as_object()
                    .is_some_and(|o| o.data::<X509>().is_some())
                    .into())
            }),
            ("parseX509", |rt, args| {
                let certificate = parse(rt, args.get(0))?;
                Ok(new_certificate(rt, certificate, Value::UNDEFINED))
            }),
            ("parsePKCS12", parse_pkcs12),
            ("certVerifySpkac", |rt, args| {
                let data = data_arg(rt, args.get(0), Value::UNDEFINED)?;
                Ok(spkac::verify(&data).into())
            }),
            ("certExportPublicKey", |rt, args| {
                let data = data_arg(rt, args.get(0), Value::UNDEFINED)?;
                match spkac::export_public_key(&data) {
                    Some(pem) => bytes::buffer(rt, pem.as_bytes()),
                    None => Ok(rt.string_value("")),
                }
            }),
            ("certExportChallenge", |rt, args| {
                let data = data_arg(rt, args.get(0), Value::UNDEFINED)?;
                match spkac::export_challenge(&data) {
                    Some(challenge) => bytes::buffer(rt, &challenge),
                    None => Ok(rt.string_value("")),
                }
            }),
        ],
    );
}

fn parse(rt: &mut Runtime, value: Value) -> Result<Arc<Certificate>> {
    let Some(data) = bytes::borrow(value) else {
        return invalid_arg_type(rt, "The certificate must be a buffer");
    };
    Ok(Arc::new(Certificate::parse(&data).or_throw(rt)?))
}

fn native_class(rt: &mut Runtime) -> Object {
    if let Some(class) = rt.extension::<NativeClass>() {
        return class.0;
    }
    let ctor = class(
        rt,
        "X509Certificate",
        None,
        |rt, args| {
            if !args.is_construct() {
                return crate::support::illegal(rt);
            }
            // Another one, or DER or PEM.
            let data = match args.get(0).as_object().and_then(|o| o.data::<X509>()) {
                Some(other) => X509 {
                    certificate: other.certificate.clone(),
                    issuer: other.issuer,
                },
                None => X509 {
                    certificate: parse(rt, args.get(0))?,
                    issuer: Value::UNDEFINED,
                },
            };
            let proto = new_target_prototype(rt, args)?;
            Ok(rt.new_native(Some(proto), data).into())
        },
        METHODS,
    );
    rt.set_extension(NativeClass(ctor));
    ctor
}

/// An object of the native class.
pub fn new_certificate(rt: &mut Runtime, certificate: Arc<Certificate>, issuer: Value) -> Value {
    let class = native_class(rt);
    let proto = prototype_of(rt, class);
    rt.new_native(
        Some(proto),
        X509 {
            certificate,
            issuer,
        },
    )
    .into()
}
/// The first of a chain, each with the next one as its issuer.
pub fn new_chain(rt: &mut Runtime, chain: &[Arc<Certificate>]) -> Value {
    let mut object = Value::UNDEFINED;
    for certificate in chain.iter().rev() {
        object = new_certificate(rt, certificate.clone(), object);
    }
    object
}

fn this_certificate(rt: &mut Runtime, args: &Args) -> Result<Arc<Certificate>> {
    Ok(this::<X509>(rt, args)?.certificate.clone())
}
fn optional_string(rt: &mut Runtime, text: Option<String>) -> Value {
    text.map_or(Value::UNDEFINED, |text| rt.string_value(&text))
}
fn date(rt: &mut Runtime, seconds: Option<opon_node_crypto::x509::time::Unix>) -> Value {
    let time = seconds.map_or(f64::NAN, |s| s as f64 * 1000.0);
    rt.new_date(time).into()
}
fn key_usage(rt: &mut Runtime, certificate: &Certificate) -> Result {
    match certificate.extended_key_usage() {
        Some(list) => names(rt, list.iter().map(String::as_str)),
        None => Ok(Value::UNDEFINED),
    }
}
fn flags(args: &Args) -> u32 {
    let flags = args.get(1);
    if flags.is_number() {
        flags.as_number() as u32
    } else {
        0
    }
}

/// A method that returns a string.
macro_rules! text_method {
    ($f:expr) => {
        |rt, args| {
            let certificate = this_certificate(rt, args)?;
            let text: String = $f(&certificate);
            Ok(rt.string_value(&text))
        }
    };
}

const METHODS: &[(&str, NativeFn)] = &[
    ("subject", text_method!(|c: &Certificate| c.subject())),
    ("issuer", text_method!(|c: &Certificate| c.issuer())),
    ("validFrom", text_method!(|c: &Certificate| c.valid_from())),
    ("validTo", text_method!(|c: &Certificate| c.valid_to())),
    (
        "fingerprint",
        text_method!(|c: &Certificate| c.fingerprint(HashAlg::Sha1)),
    ),
    (
        "fingerprint256",
        text_method!(|c: &Certificate| c.fingerprint(HashAlg::Sha256)),
    ),
    (
        "fingerprint512",
        text_method!(|c: &Certificate| c.fingerprint(HashAlg::Sha512)),
    ),
    (
        "serialNumber",
        text_method!(|c: &Certificate| c.serial_number()),
    ),
    ("pem", text_method!(|c: &Certificate| c.pem())),
    ("subjectAltName", |rt, args| {
        let text = this_certificate(rt, args)?.subject_alt_name();
        Ok(optional_string(rt, text))
    }),
    ("infoAccess", |rt, args| {
        let text = this_certificate(rt, args)?.info_access();
        Ok(optional_string(rt, text))
    }),
    ("signatureAlgorithm", |rt, args| {
        let text = this_certificate(rt, args)?
            .signature_algorithm()
            .map(str::to_owned);
        Ok(optional_string(rt, text))
    }),
    ("signatureAlgorithmOid", |rt, args| {
        let text = this_certificate(rt, args)?.signature_algorithm_oid();
        Ok(optional_string(rt, text))
    }),
    ("validFromDate", |rt, args| {
        let time = this_certificate(rt, args)?.valid_from_unix();
        Ok(date(rt, time))
    }),
    ("validToDate", |rt, args| {
        let time = this_certificate(rt, args)?.valid_to_unix();
        Ok(date(rt, time))
    }),
    ("keyUsage", |rt, args| {
        let certificate = this_certificate(rt, args)?;
        key_usage(rt, &certificate)
    }),
    ("raw", |rt, args| {
        let certificate = this_certificate(rt, args)?;
        bytes::buffer(rt, certificate.raw())
    }),
    ("publicKey", |rt, args| {
        let key = this_certificate(rt, args)?.public_key().or_throw(rt)?;
        Ok(new_handle(rt, Key::Public(Arc::new(key))))
    }),
    ("getIssuerCert", |rt, args| {
        Ok(this::<X509>(rt, args)?.issuer)
    }),
    ("checkCA", |rt, args| {
        Ok(this_certificate(rt, args)?.is_ca().into())
    }),
    ("checkHost", |rt, args| {
        let name = text_arg(rt, args.get(0))?;
        let found = this_certificate(rt, args)?
            .check_host(&name, flags(args))
            .or_throw(rt)?;
        Ok(optional_string(rt, found))
    }),
    ("checkEmail", |rt, args| {
        let name = text_arg(rt, args.get(0))?;
        let found = this_certificate(rt, args)?
            .check_email(&name, flags(args))
            .or_throw(rt)?;
        Ok(optional_string(rt, found))
    }),
    ("checkIP", |rt, args| {
        let name = text_arg(rt, args.get(0))?;
        let found = this_certificate(rt, args)?.check_ip(&name).or_throw(rt)?;
        Ok(optional_string(rt, found))
    }),
    ("checkIssued", |rt, args| {
        let certificate = this_certificate(rt, args)?;
        let Some(other) = args.get(0).as_object().and_then(|o| o.data::<X509>()) else {
            return invalid_arg_type(rt, "The other certificate must be an X509Certificate");
        };
        Ok(certificate.check_issued(&other.certificate).into())
    }),
    ("checkPrivateKey", |rt, args| {
        let certificate = this_certificate(rt, args)?;
        let key = key_of(rt, args.get(0))?;
        Ok(key
            .private()
            .is_some_and(|key| certificate.check_private_key(key))
            .into())
    }),
    ("verify", |rt, args| {
        let certificate = this_certificate(rt, args)?;
        let key = key_of(rt, args.get(0))?;
        Ok(key
            .public()
            .is_some_and(|key| certificate.verify(key))
            .into())
    }),
    ("toLegacy", |rt, args| {
        let certificate = this_certificate(rt, args)?;
        legacy(rt, &certificate)
    }),
];

/// The name as an object. A name that comes more than once has an array.
fn name_object(rt: &mut Runtime, attributes: &[Attribute]) -> Value {
    let object = rt.new_object_with_proto(None);
    for attribute in attributes {
        let value = rt.string_value(&attribute.value);
        let key = rt.key(attribute.name());
        match rt.ordinary_property(object, key).map(|p| p.value) {
            None => rt.put_own(object, key, value, opon_vm::shape::attr::ALL),
            Some(first) => match first.as_object() {
                Some(list) => push(rt, list, value),
                None => {
                    let list = rt.new_array_from(&[first, value]);
                    rt.put_own(object, key, list.into(), opon_vm::shape::attr::ALL);
                }
            },
        }
    }
    object.into()
}

/// What `tls.getPeerCertificate()` returns, before the library works on it.
pub fn legacy(rt: &mut Runtime, c: &Certificate) -> Result {
    let object = rt.new_object();
    let name = name_object(rt, &c.subject_attributes());
    set(rt, object, "subject", name);
    let name = name_object(rt, &c.issuer_attributes());
    set(rt, object, "issuer", name);
    let text = optional_string(rt, c.subject_alt_name());
    set(rt, object, "subjectaltname", text);
    let text = optional_string(rt, c.info_access());
    set(rt, object, "infoAccess", text);
    set(rt, object, "ca", c.is_ca().into());
    // The order and the members that are undefined are Node's.
    for name in ["modulus", "exponent", "pubkey", "bits"] {
        set(rt, object, name, Value::UNDEFINED);
    }
    let mut curves = (None, None);
    match c.legacy_key() {
        LegacyKey::Rsa {
            modulus,
            bits,
            exponent,
            pubkey,
        } => {
            set_string(rt, object, "modulus", &modulus);
            set_string(rt, object, "exponent", &exponent);
            let pubkey = bytes::buffer(rt, &pubkey)?;
            set(rt, object, "pubkey", pubkey);
            set_number(rt, object, "bits", bits as f64);
        }
        LegacyKey::Ec {
            bits,
            pubkey,
            asn1_curve,
            nist_curve,
        } => {
            let pubkey = bytes::buffer(rt, &pubkey)?;
            set(rt, object, "pubkey", pubkey);
            set_number(rt, object, "bits", bits as f64);
            curves = (Some(asn1_curve.to_owned()), nist_curve.map(str::to_owned));
        }
        LegacyKey::Other => {}
    }
    set_string(rt, object, "valid_from", &c.valid_from());
    set_string(rt, object, "valid_to", &c.valid_to());
    set_string(rt, object, "fingerprint", &c.fingerprint(HashAlg::Sha1));
    set_string(
        rt,
        object,
        "fingerprint256",
        &c.fingerprint(HashAlg::Sha256),
    );
    set_string(
        rt,
        object,
        "fingerprint512",
        &c.fingerprint(HashAlg::Sha512),
    );
    let usage = key_usage(rt, c)?;
    set(rt, object, "ext_key_usage", usage);
    set_string(rt, object, "serialNumber", &c.serial_number());
    let raw = bytes::buffer(rt, c.raw())?;
    set(rt, object, "raw", raw);
    let curve = optional_string(rt, curves.0);
    set(rt, object, "asn1Curve", curve);
    let curve = optional_string(rt, curves.1);
    set(rt, object, "nistCurve", curve);
    Ok(object.into())
}

/// (data, passphrase): `[key, certificate, others]`
fn parse_pkcs12(rt: &mut Runtime, args: &Args) -> Result {
    let Some(data) = bytes::copy(args.get(0)) else {
        return invalid_arg_type(rt, "The bundle must be a buffer");
    };
    let passphrase = optional_bytes(args.get(1));
    let parsed = pkcs12::parse(&data, passphrase.as_ref().map(|p| &p[..])).or_throw(rt)?;
    let key = match parsed.key {
        Some(key) => new_handle(rt, Key::Private(Arc::new(key))),
        None => Value::NULL,
    };
    let certificate = match parsed.certificate {
        Some(certificate) => new_certificate(rt, Arc::new(certificate), Value::UNDEFINED),
        None => Value::NULL,
    };
    let others = rt.new_array();
    for certificate in parsed.others {
        let certificate = new_certificate(rt, Arc::new(certificate), Value::UNDEFINED);
        push(rt, others, certificate);
    }
    Ok(rt.new_array_from(&[key, certificate, others.into()]).into())
}

/// A certificate for another thread.
#[derive(Clone)]
struct CertificatePart(Arc<Certificate>);
impl Part for CertificatePart {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        if rt.extension::<LibraryClass>().is_none() {
            super::require(rt, "internal/crypto/x509")?;
        }
        let Some(class) = rt.extension::<LibraryClass>() else {
            return failed(rt, "The class of certificates is not there");
        };
        let class = class.0.into();
        let handle = new_certificate(rt, self.0, Value::UNDEFINED);
        Ok(rt
            .construct(class, &[handle], class)?
            .as_object()
            .expect("constructors return objects"))
    }
    fn copy(&self) -> Option<Box<dyn Part>> {
        Some(Box::new(self.clone()))
    }
}
pub fn to_part(o: Object) -> Option<Box<dyn Part>> {
    Some(Box::new(CertificatePart(
        o.data::<X509>()?.certificate.clone(),
    )))
}
