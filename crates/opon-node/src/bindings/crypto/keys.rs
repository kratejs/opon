//! `KeyObjectHandle`, the native halves of `KeyObject` and `CryptoKey`, and
//! reading keys from the arguments of everything that uses them.

use super::errors::{
    OrThrow, failed, invalid_arg_type, invalid_arg_value, invalid_jwk, throw, unsupported,
};
use super::{class_extension, text_arg};
use crate::bindings::bytes;
use crate::bindings::messaging::Part;
use crate::env::env;
use crate::support::{
    class, methods, new_target_prototype, prototype_of, push, set, set_number, set_string,
};
use opon_node_crypto::error::CryptoError;
use opon_node_crypto::keys::format::{self, Encoding, Exported};
use opon_node_crypto::keys::{Key, PointFormat, PrivateKey, PublicKey, jwk};
use opon_vm::cell::Kind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::shape::attr;
use opon_vm::{Args, List, Object, Result, Runtime, Value};
use std::sync::Arc;
use zeroize::Zeroizing;

pub const SECRET: i32 = 0;
pub const PUBLIC: i32 = 1;
pub const PRIVATE: i32 = 2;

mod key_format {
    pub const DER: i32 = 0;
    pub const PEM: i32 = 1;
    pub const JWK: i32 = 2;
    pub const RAW_PUBLIC: i32 = 3;
    pub const RAW_PRIVATE: i32 = 4;
    pub const RAW_SEED: i32 = 5;
    pub const STORE: i32 = 6;
}

/// The data of a `KeyObjectHandle`; empty until `init`.
pub struct Handle(Option<Key>);
impl NativeData for Handle {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}

class_extension!(HandleClass);

pub fn init(rt: &mut Runtime, target: Object) {
    let ctor = class(
        rt,
        "KeyObjectHandle",
        None,
        |rt, args| {
            if !args.is_construct() {
                return crate::support::illegal(rt);
            }
            let proto = new_target_prototype(rt, args)?;
            Ok(rt.new_native(Some(proto), Handle(None)).into())
        },
        METHODS,
    );
    set(rt, target, "KeyObjectHandle", ctor.into());
    rt.set_extension(HandleClass(ctor));
    methods(
        rt,
        target,
        &[
            ("createNativeKeyObjectClass", create_key_object_class),
            ("createCryptoKeyClass", create_crypto_key_class),
            ("getKeyObjectSlots", |rt, args| {
                let Some(object) = args.get(0).as_object().and_then(|o| o.data::<NativeKey>())
                else {
                    return super::invalid_this(rt, "KeyObject");
                };
                let handle = object.0;
                let kind = key_type(&key_of(rt, handle)?);
                Ok(rt.new_array_from(&[Value::int(kind), handle]).into())
            }),
            ("isKeyObject", |_, args| {
                Ok(args
                    .get(0)
                    .as_object()
                    .is_some_and(|o| o.data::<NativeKey>().is_some())
                    .into())
            }),
            ("getCryptoKeySlots", |rt, args| {
                let Some(key) = args
                    .get(0)
                    .as_object()
                    .and_then(|o| o.data::<NativeCryptoKey>())
                else {
                    return super::invalid_this(rt, "CryptoKey");
                };
                let kind = key_type(&key_of(rt, key.handle)?);
                let slots = [
                    Value::int(kind),
                    key.extractable.into(),
                    key.algorithm,
                    Value::number(key.usages as f64),
                    key.handle,
                    key.secondary,
                    key.seed,
                ];
                Ok(rt.new_array_from(&slots).into())
            }),
            ("isCryptoKey", |_, args| {
                let is = args
                    .get(0)
                    .as_object()
                    .is_some_and(|o| o.data::<NativeCryptoKey>().is_some());
                Ok(is.into())
            }),
        ],
    );
}

/// A new `KeyObjectHandle`.
pub fn new_handle(rt: &mut Runtime, key: Key) -> Value {
    let class = rt.extension::<HandleClass>().expect("set by init").0;
    let proto = prototype_of(rt, class);
    rt.new_native(Some(proto), Handle(Some(key))).into()
}

fn key_type(key: &Key) -> i32 {
    match key {
        Key::Secret(_) => SECRET,
        Key::Public(_) => PUBLIC,
        Key::Private(_) => PRIVATE,
    }
}

/// The key of a `KeyObjectHandle`.
pub fn key_of(rt: &mut Runtime, value: Value) -> Result<Key> {
    match value.as_object().and_then(|o| o.data::<Handle>()) {
        Some(handle) => match &handle.0 {
            Some(key) => Ok(key.clone()),
            None => failed(rt, "The key is not initialized"),
        },
        None => rt.throw_type("Illegal invocation"),
    }
}
pub fn is_handle(value: Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.data::<Handle>().is_some())
}

/// The bytes of a secret key, given as a handle or as bytes.
pub fn secret_arg(rt: &mut Runtime, value: Value) -> Result<Zeroizing<Vec<u8>>> {
    if is_handle(value) {
        return match key_of(rt, value)? {
            Key::Secret(bytes) => Ok(Zeroizing::new(bytes.to_vec())),
            _ => invalid_arg_type(rt, "A secret key is needed"),
        };
    }
    match bytes::borrow_or_text(value) {
        Some(bytes) => Ok(Zeroizing::new(bytes.into_owned())),
        None => invalid_arg_type(rt, "The key must be a string or a buffer"),
    }
}
/// Bytes that may be left out.
pub fn optional_bytes(value: Value) -> Option<Zeroizing<Vec<u8>>> {
    bytes::borrow_or_text(value).map(|b| Zeroizing::new(b.into_owned()))
}

// ---------------------------------------------------------------------------
// Keys as arguments: data, format, type, passphrase, named curve

/// How many arguments a key takes up.
pub const KEY_ARGS: usize = 5;

/// A private key for something that uses one.
pub fn private_arg(rt: &mut Runtime, args: &Args, at: usize) -> Result<Arc<PrivateKey>> {
    let key = if is_handle(args.get(at)) {
        key_of(rt, args.get(at))?
    } else {
        parse_private(rt, args, at)?
    };
    match key {
        Key::Private(key) => Ok(key),
        _ => invalid_arg_type(rt, "A private key is needed"),
    }
}
/// A public key, or a private one of which the public part is used.
pub fn public_arg(rt: &mut Runtime, args: &Args, at: usize) -> Result<Key> {
    let key = if is_handle(args.get(at)) {
        key_of(rt, args.get(at))?
    } else {
        parse_public(rt, args, at)?
    };
    match key {
        Key::Secret(_) => invalid_arg_type(rt, "A public key is needed"),
        key => Ok(key),
    }
}

/// The format argument; left out, it is PEM.
fn format_arg(args: &Args, at: usize) -> i32 {
    let value = args.get(at);
    if value.is_number() {
        value.as_number() as i32
    } else {
        key_format::PEM
    }
}
fn encoding_arg(value: Value) -> Option<Encoding> {
    match value.is_number().then(|| value.as_number() as i32)? {
        0 => Some(Encoding::Pkcs1),
        1 => Some(Encoding::Pkcs8),
        2 => Some(Encoding::Spki),
        3 => Some(Encoding::Sec1),
        _ => None,
    }
}
fn key_bytes(rt: &mut Runtime, value: Value) -> Result<Zeroizing<Vec<u8>>> {
    match optional_bytes(value) {
        Some(bytes) => Ok(bytes),
        None => invalid_arg_type(rt, "The key data must be a string or a buffer"),
    }
}

fn parse_public(rt: &mut Runtime, args: &Args, at: usize) -> Result<Key> {
    let format = format_arg(args, at + 1);
    if format == key_format::JWK {
        return match import_jwk(rt, args.get(at))? {
            Key::Secret(_) => invalid_jwk(rt, "oct is not a supported JWK key type"),
            key => Ok(key),
        };
    }
    let data = key_bytes(rt, args.get(at))?;
    let passphrase = optional_bytes(args.get(at + 3));
    let passphrase = passphrase.as_ref().map(|p| &p[..]);
    let key = match format {
        key_format::PEM => format::public_from_pem(&data, passphrase).or_throw(rt)?,
        key_format::DER => match encoding_arg(args.get(at + 2)) {
            Some(encoding @ (Encoding::Pkcs8 | Encoding::Sec1)) => {
                let key =
                    format::private_from_der(&data, Some(encoding), passphrase).or_throw(rt)?;
                return Ok(Key::Private(Arc::new(key)));
            }
            Some(encoding) => format::public_from_der(&data, encoding).or_throw(rt)?,
            None => return invalid_arg_value(rt, "The type of the key is needed"),
        },
        key_format::RAW_PUBLIC => {
            let name = text_arg(rt, args.get(at + 2))?;
            let curve = args.get(at + 4).as_string().map(|s| s.to_rust_string());
            PublicKey::from_raw(&name, curve.as_deref(), &data).or_throw(rt)?
        }
        key_format::RAW_PRIVATE | key_format::RAW_SEED => return parse_private(rt, args, at),
        _ => return invalid_arg_value(rt, "Invalid key format"),
    };
    Ok(Key::Public(Arc::new(key)))
}

fn parse_private(rt: &mut Runtime, args: &Args, at: usize) -> Result<Key> {
    let format = format_arg(args, at + 1);
    let passphrase = optional_bytes(args.get(at + 3));
    let passphrase = passphrase.as_ref().map(|p| &p[..]);
    if format == key_format::JWK {
        return match import_jwk(rt, args.get(at))? {
            key @ Key::Private(_) => Ok(key),
            Key::Secret(_) => invalid_jwk(rt, "oct is not a supported JWK key type"),
            Key::Public(_) => invalid_jwk(rt, "JWK does not contain private key material"),
        };
    }
    if format == key_format::STORE {
        return load_stored(rt, args.get(at), passphrase);
    }
    let data = key_bytes(rt, args.get(at))?;
    let key = match format {
        key_format::PEM => format::private_from_pem(&data, passphrase),
        key_format::DER => {
            format::private_from_der(&data, encoding_arg(args.get(at + 2)), passphrase)
        }
        key_format::RAW_PRIVATE | key_format::RAW_SEED => {
            let name = text_arg(rt, args.get(at + 2))?;
            let curve = args.get(at + 4).as_string().map(|s| s.to_rust_string());
            PrivateKey::from_raw(
                &name,
                curve.as_deref(),
                &data,
                format == key_format::RAW_SEED,
            )
        }
        _ => return invalid_arg_value(rt, "Invalid key format"),
    };
    Ok(Key::Private(Arc::new(key.or_throw(rt)?)))
}

/// `createPrivateKey(new URL(...))`. OpenSSL asks its providers; files are what
/// there is without any.
fn load_stored(rt: &mut Runtime, data: Value, passphrase: Option<&[u8]>) -> Result<Key> {
    let Some(data) = data.as_object() else {
        return invalid_arg_type(rt, "The key data must be an object");
    };
    let uri = rt.get_str(data, "uri")?;
    let uri = text_arg(rt, uri)?;
    if !rt.get_str(data, "properties")?.is_null() || !uri.starts_with('/') {
        return unsupported(
            rt,
            "Only keys in files can be loaded: there are no OpenSSL providers",
        );
    }
    let bytes = match std::fs::read(&uri) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(error) => {
            let errno = -error.raw_os_error().unwrap_or(libc::EIO);
            let error = crate::support::uv_exception(rt, errno, "open", Some(uri.as_bytes()), None);
            return rt.throw(error);
        }
    };
    let key = if opon_node_crypto::pem::has_block(&bytes) {
        format::private_from_pem(&bytes, passphrase)
    } else {
        format::private_from_der(&bytes, None, passphrase).or_else(|e| {
            format::private_from_der(&bytes, Some(Encoding::Pkcs8), passphrase).map_err(|_| e)
        })
    };
    Ok(Key::Private(Arc::new(key.or_throw(rt)?)))
}

/// The members of a JWK that say what key it is.
const JWK_MEMBERS: &[&str] = &[
    "kty", "k", "crv", "x", "y", "d", "n", "e", "p", "q", "dp", "dq", "qi", "alg", "pub", "priv",
];

fn import_jwk(rt: &mut Runtime, value: Value) -> Result<Key> {
    let Some(object) = value.as_object() else {
        return invalid_jwk(rt, "Invalid JWK format");
    };
    fn member(rt: &mut Runtime, object: Object, name: &str) -> Result<Option<Zeroizing<String>>> {
        let value = rt.get_str(object, name)?;
        Ok(value
            .as_string()
            .map(|s| Zeroizing::new(s.to_rust_string())))
    }
    let mut members = Vec::with_capacity(JWK_MEMBERS.len());
    for &name in JWK_MEMBERS {
        if let Some(value) = member(rt, object, name)? {
            members.push((name, value));
        }
    }
    let mut others = Vec::new();
    let list = rt.get_str(object, "oth")?;
    if list.is_object() {
        for &other in rt.list_from_array_like(list)?.iter().take(16) {
            let Some(other) = other.as_object() else {
                return invalid_jwk(rt, "Invalid JWK RSA key");
            };
            let mut parts = [None, None, None];
            for (part, name) in parts.iter_mut().zip(["r", "d", "t"]) {
                *part = member(rt, other, name)?.map(|s| s.to_string());
            }
            others.push(parts);
        }
    }
    let get = |name: &str| {
        members
            .iter()
            .find(|m| m.0 == name)
            .map(|m| m.1.to_string())
    };
    jwk::import(&get, &others).or_throw(rt)
}

// ---------------------------------------------------------------------------
// Keys as results

/// How a key is to be handed out.
#[derive(Clone, Copy)]
pub enum Form {
    Handle,
    Der(Encoding),
    Pem(Encoding),
    Jwk,
    Raw(PointFormat),
    Seed,
}
impl Form {
    /// From a format and a type; without a format it is a handle.
    pub fn of(rt: &mut Runtime, format: Value, kind: Value) -> Result<Form> {
        if !format.is_number() {
            return Ok(Form::Handle);
        }
        let format = format.as_number() as i32;
        Ok(match format {
            key_format::DER | key_format::PEM => match encoding_arg(kind) {
                Some(encoding) if format == key_format::DER => Form::Der(encoding),
                Some(encoding) => Form::Pem(encoding),
                None => return invalid_arg_value(rt, "Invalid key encoding type"),
            },
            key_format::JWK => Form::Jwk,
            key_format::RAW_PUBLIC => Form::Raw(point_format(kind)),
            key_format::RAW_PRIVATE => Form::Raw(PointFormat::Uncompressed),
            key_format::RAW_SEED => Form::Seed,
            _ => return invalid_arg_value(rt, "Invalid key format"),
        })
    }
}
pub fn point_format(value: Value) -> PointFormat {
    let number = if value.is_number() {
        value.as_number() as u32
    } else {
        4
    };
    PointFormat::from_number(number).unwrap_or(PointFormat::Uncompressed)
}

/// Cipher and passphrase for a private key.
pub type Protection = Option<(String, Zeroizing<Vec<u8>>)>;
pub fn protection(rt: &mut Runtime, cipher: Value, passphrase: Value) -> Result<Protection> {
    match cipher.as_string() {
        None => Ok(None),
        Some(cipher) => match optional_bytes(passphrase) {
            Some(passphrase) => Ok(Some((cipher.to_rust_string(), passphrase))),
            None => invalid_arg_type(rt, "A passphrase is needed"),
        },
    }
}

/// A key written out, on whatever thread, but not yet a value.
pub enum Written {
    Handle(Key),
    Bytes(Zeroizing<Vec<u8>>),
    Text(Zeroizing<String>),
    Jwk(Key),
}
pub fn write(
    key: &Key,
    form: Form,
    protection: &Protection,
) -> std::result::Result<Written, CryptoError> {
    let bytes = |b: Vec<u8>| Written::Bytes(Zeroizing::new(b));
    Ok(match (form, key) {
        (Form::Handle, _) => Written::Handle(key.clone()),
        (Form::Jwk, _) => Written::Jwk(key.clone()),
        (_, Key::Secret(secret)) => bytes(secret.to_vec()),
        (Form::Der(encoding), Key::Public(key)) => bytes(format::export_public(key, encoding)?.0),
        (Form::Pem(encoding), Key::Public(key)) => {
            let (der, label) = format::export_public(key, encoding)?;
            Written::Text(Zeroizing::new(opon_node_crypto::pem::encode(label, &der)))
        }
        (Form::Der(encoding) | Form::Pem(encoding), Key::Private(key)) => {
            let protection = protection
                .as_ref()
                .map(|(cipher, p)| (cipher.as_str(), &p[..]));
            let as_pem = matches!(form, Form::Pem(_));
            match format::export_private(key, encoding, as_pem, protection)? {
                Exported::Der(der) => bytes(der),
                Exported::Pem(text) => Written::Text(Zeroizing::new(text)),
            }
        }
        (Form::Raw(format), Key::Public(key)) => bytes(key.raw(format)?),
        (Form::Raw(_), Key::Private(key)) => bytes(key.raw()?),
        (Form::Seed, Key::Private(key)) => bytes(key.raw_seed()?),
        (Form::Seed, Key::Public(_)) => return Err(opon_node_crypto::keys::incompatible_encoding()),
    })
}
impl Written {
    pub fn into_value(self, rt: &mut Runtime) -> Result {
        match self {
            Written::Handle(key) => Ok(new_handle(rt, key)),
            Written::Bytes(bytes) => bytes::buffer(rt, &bytes),
            Written::Text(text) => Ok(rt.string_value(&text)),
            Written::Jwk(key) => {
                let target = rt.new_object();
                export_jwk(rt, &key, target, false)
            }
        }
    }
}

fn export_jwk(rt: &mut Runtime, key: &Key, target: Object, pss: bool) -> Result {
    let exported = jwk::export(key, pss).or_throw(rt)?;
    for (name, value) in &exported.members {
        let (key, value) = (rt.key(name), rt.string_value(value));
        rt.set(target, key, value)?;
    }
    if !exported.others.is_empty() {
        let list = rt.new_array();
        for parts in &exported.others {
            let entry = rt.new_object();
            push(rt, list, entry.into());
            for (name, value) in ["r", "d", "t"].iter().zip(parts) {
                set_string(rt, entry, name, value);
            }
        }
        let key = rt.key("oth");
        rt.set(target, key, list.into())?;
    }
    Ok(target.into())
}

// ---------------------------------------------------------------------------
// KeyObjectHandle

fn this_key(rt: &mut Runtime, args: &Args) -> Result<Key> {
    key_of(rt, args.this)
}
/// `Err` for anything but an asymmetric key.
fn this_public(rt: &mut Runtime, args: &Args) -> Result<Key> {
    match this_key(rt, args)? {
        Key::Secret(_) => throw(rt, &opon_node_crypto::keys::incompatible_encoding()),
        key => Ok(key),
    }
}
fn this_private(rt: &mut Runtime, args: &Args) -> Result<Arc<PrivateKey>> {
    match this_key(rt, args)? {
        Key::Private(key) => Ok(key),
        _ => throw(rt, &opon_node_crypto::keys::incompatible_encoding()),
    }
}
fn secret_buffer(rt: &mut Runtime, bytes: std::result::Result<Vec<u8>, CryptoError>) -> Result {
    let bytes = Zeroizing::new(bytes.or_throw(rt)?);
    bytes::buffer(rt, &bytes)
}

const METHODS: &[(&str, NativeFn)] = &[
    // (type, data, format, type or algorithm, passphrase, named curve)
    ("init", |rt, args| {
        let Some(mut handle) = args.this.as_object().and_then(|o| o.data::<Handle>()) else {
            return rt.throw_type("Illegal invocation");
        };
        let data = args.get(1);
        let key = match crate::support::int_arg(args, 0) {
            SECRET if args.get(2) == Value::int(key_format::JWK) => match import_jwk(rt, data)? {
                key @ Key::Secret(_) => key,
                _ => return invalid_jwk(rt, "Invalid JWK secret key format"),
            },
            SECRET => Key::secret(&secret_arg(rt, data)?),
            PUBLIC => {
                let key = public_arg(rt, args, 1)?;
                match &key {
                    Key::Private(private) => Key::Public(Arc::new(private.public.clone())),
                    _ => key,
                }
            }
            PRIVATE => Key::Private(private_arg(rt, args, 1)?),
            _ => return invalid_arg_value(rt, "Invalid key type"),
        };
        handle.0 = Some(key);
        Ok(Value::UNDEFINED)
    }),
    ("getKeyType", |rt, args| {
        Ok(Value::int(key_type(&this_key(rt, args)?)))
    }),
    ("getSymmetricKeySize", |rt, args| {
        match this_key(rt, args)? {
            Key::Secret(bytes) => Ok(Value::from(bytes.len())),
            _ => Ok(Value::UNDEFINED),
        }
    }),
    ("getAsymmetricKeyType", |rt, args| {
        match this_key(rt, args)?.public() {
            Some(key) => Ok(rt.string_value(key.type_name())),
            None => Ok(Value::UNDEFINED),
        }
    }),
    ("equals", |rt, args| {
        let (a, b) = (this_key(rt, args)?, key_of(rt, args.get(0))?);
        Ok(a.equals(&b).into())
    }),
    ("checkEcKeyData", |rt, args| {
        // Points off their curve and numbers out of range are refused when a
        // key is read, so one that exists is sound.
        Ok(matches!(this_key(rt, args)?.public(), Some(PublicKey::Ec { .. })).into())
    }),
    ("keyDetail", |rt, args| {
        let key = this_key(rt, args)?;
        let Some(target) = args.get(0).as_object() else {
            return rt.throw_type("keyDetail needs an object");
        };
        let Some(key) = key.public() else {
            return Ok(target.into());
        };
        let details = key.details();
        if let Some(bits) = details.modulus_length {
            set_number(rt, target, "modulusLength", bits as f64);
        }
        if let Some(exponent) = details.public_exponent {
            let exponent = bytes::array_buffer(rt, &exponent)?;
            set(rt, target, "publicExponent", exponent);
        }
        for (name, value) in [
            ("hashAlgorithm", details.hash_algorithm),
            ("mgf1HashAlgorithm", details.mgf1_hash_algorithm),
        ] {
            if let Some(value) = value {
                set_string(rt, target, name, value);
            }
        }
        for (name, value) in [
            ("saltLength", details.salt_length),
            ("divisorLength", details.divisor_length),
        ] {
            if let Some(value) = value {
                set_number(rt, target, name, value as f64);
            }
        }
        if let Some(curve) = details.named_curve {
            set_string(rt, target, "namedCurve", curve);
        }
        Ok(target.into())
    }),
    // (format, type, cipher, passphrase)
    ("export", |rt, args| {
        let key = this_key(rt, args)?;
        if let Key::Secret(bytes) = &key {
            return bytes::buffer(rt, bytes);
        }
        let form = Form::of(rt, args.get(0), args.get(1))?;
        if matches!(form, Form::Handle) {
            return invalid_arg_value(rt, "Invalid key format");
        }
        let protection = protection(rt, args.get(2), args.get(3))?;
        write(&key, form, &protection).or_throw(rt)?.into_value(rt)
    }),
    ("exportJwk", |rt, args| {
        let key = this_key(rt, args)?;
        let Some(target) = args.get(0).as_object() else {
            return rt.throw_type("exportJwk needs an object");
        };
        export_jwk(rt, &key, target, args.get(1) == Value::TRUE)
    }),
    ("rawPublicKey", |rt, args| {
        let key = this_public(rt, args)?;
        let bytes = key
            .public()
            .expect("checked")
            .raw(PointFormat::Uncompressed)
            .or_throw(rt)?;
        bytes::buffer(rt, &bytes)
    }),
    ("exportECPublicRaw", |rt, args| {
        let key = this_public(rt, args)?;
        let bytes = key
            .public()
            .expect("checked")
            .raw(point_format(args.get(0)))
            .or_throw(rt)?;
        bytes::buffer(rt, &bytes)
    }),
    ("rawPrivateKey", |rt, args| {
        let key = this_private(rt, args)?;
        secret_buffer(rt, key.raw())
    }),
    ("exportECPrivateRaw", |rt, args| {
        let key = this_private(rt, args)?;
        secret_buffer(rt, key.raw())
    }),
    ("rawSeed", |rt, args| {
        let key = this_private(rt, args)?;
        secret_buffer(rt, key.raw_seed())
    }),
];

// ---------------------------------------------------------------------------
// The native halves of KeyObject and CryptoKey

/// What `KeyObject` inherits from: its handle.
struct NativeKey(Value);
impl NativeData for NativeKey {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0);
    }
}

/// What the internal class of `CryptoKey` inherits from.
struct NativeCryptoKey {
    handle: Value,
    algorithm: Value,
    usages: u32,
    extractable: bool,
    /// The classical half of a hybrid key.
    secondary: Value,
    seed: Value,
    /// `algorithm` for other threads.
    portable: Plain,
}
impl NativeData for NativeCryptoKey {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.handle, self.algorithm, self.secondary, self.seed]);
    }
}

/// The classes that the library made of them, for objects from other threads.
struct KeyClasses {
    /// By key type.
    objects: [Value; 3],
    crypto_key: Value,
}
impl NativeData for KeyClasses {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&self.objects);
        marker.value(self.crypto_key);
    }
}
fn classes(rt: &mut Runtime) -> Result<opon_vm::object::Internal<KeyClasses>> {
    if let Some(classes) = rt.extension::<KeyClasses>()
        && classes.crypto_key.is_object()
        && classes.objects[0].is_object()
    {
        return Ok(classes);
    }
    // Loading the module that makes them calls the functions below.
    super::require(rt, "internal/crypto/keys")?;
    match rt.extension::<KeyClasses>() {
        Some(classes) if classes.crypto_key.is_object() && classes.objects[0].is_object() => {
            Ok(classes)
        }
        _ => failed(rt, "The key classes are not there"),
    }
}
fn remember(rt: &mut Runtime, f: impl FnOnce(&mut KeyClasses)) {
    if rt.extension::<KeyClasses>().is_none() {
        rt.set_extension(KeyClasses {
            objects: [Value::UNDEFINED; 3],
            crypto_key: Value::UNDEFINED,
        });
    }
    let mut classes = rt.extension::<KeyClasses>().expect("just set");
    f(&mut classes);
}

/// Calls back with the native class; the library returns what it made of it.
fn create_key_object_class(rt: &mut Runtime, args: &Args) -> Result {
    let native = class(
        rt,
        "NativeKeyObject",
        None,
        |rt, args| {
            if !args.is_construct() || !is_handle(args.get(0)) {
                return crate::support::illegal(rt);
            }
            let proto = new_target_prototype(rt, args)?;
            Ok(rt.new_native(Some(proto), NativeKey(args.get(0))).into())
        },
        &[],
    );
    let made = rt.call(args.get(0), Value::UNDEFINED, &[native.into()])?;
    let list = rt.list_from_array_like(made)?;
    if let [_, secret, public, private] = list[..] {
        remember(rt, |classes| classes.objects = [secret, public, private]);
    }
    Ok(made)
}

/// The same for `CryptoKey`, whose constructor takes handle, algorithm, usages,
/// extractable, secondary handle and seed.
fn create_crypto_key_class(rt: &mut Runtime, args: &Args) -> Result {
    let native = class(
        rt,
        "NativeCryptoKey",
        None,
        |rt, args| {
            if !args.is_construct() || !is_handle(args.get(0)) {
                return crate::support::illegal(rt);
            }
            let portable = Plain::of(rt, args.get(1), 0);
            let usages = rt.to_uint32(args.get(2))?;
            let proto = new_target_prototype(rt, args)?;
            let key = NativeCryptoKey {
                handle: args.get(0),
                algorithm: args.get(1),
                usages,
                extractable: args.get(3) == Value::TRUE,
                secondary: args.get(4),
                seed: args.get(5),
                portable,
            };
            Ok(rt.new_native(Some(proto), key).into())
        },
        &[],
    );
    let made = rt.call(args.get(0), Value::UNDEFINED, &[native.into()])?;
    let list = rt.list_from_array_like(made)?;
    if let [_, internal] = list[..] {
        remember(rt, |classes| classes.crypto_key = internal);
    }
    Ok(made)
}

/// A new `CryptoKey`.
pub fn new_crypto_key(
    rt: &mut Runtime,
    key: Key,
    algorithm: Value,
    usages: u32,
    extractable: bool,
) -> Result {
    let class = classes(rt)?.crypto_key;
    let handle = new_handle(rt, key);
    rt.construct(
        class,
        &[
            handle,
            algorithm,
            Value::number(usages as f64),
            extractable.into(),
        ],
        class,
    )
}

/// A value of plain data, as the algorithms of keys are, away from any runtime.
#[derive(Clone)]
enum Plain {
    Undefined,
    Bool(bool),
    Number(f64),
    Text(String),
    Bytes(Vec<u8>),
    Object(Vec<(String, Plain)>),
}
impl Plain {
    /// Reads ordinary properties only, so no code of the program runs.
    fn of(rt: &mut Runtime, value: Value, depth: u32) -> Plain {
        if value.is_bool() {
            return Plain::Bool(value.as_bool());
        }
        if value.is_number() {
            return Plain::Number(value.as_number());
        }
        if let Some(text) = value.as_string() {
            return Plain::Text(text.to_rust_string());
        }
        if let Some(bytes) = bytes::copy(value) {
            return Plain::Bytes(bytes);
        }
        let Some(object) = value.as_object().filter(|_| depth < 4) else {
            return Plain::Undefined;
        };
        let mut members = Vec::new();
        for key in rt.ordinary_keys(object) {
            let Some(name) = key.to_value(rt).as_string().map(|s| s.to_rust_string()) else {
                continue;
            };
            if let Some(property) = rt.ordinary_property(object, key)
                && property.accessor().is_none()
            {
                members.push((name, Plain::of(rt, property.value, depth + 1)));
            }
        }
        Plain::Object(members)
    }
    fn to_value(&self, rt: &mut Runtime) -> Result {
        Ok(match self {
            Plain::Undefined => Value::UNDEFINED,
            Plain::Bool(b) => (*b).into(),
            Plain::Number(n) => Value::number(*n),
            Plain::Text(text) => rt.string_value(text),
            Plain::Bytes(bytes) => rt.new_uint8_array(bytes)?.into(),
            Plain::Object(members) => {
                let object = rt.new_object();
                for (name, value) in members {
                    let value = value.to_value(rt)?;
                    let key = rt.key(name);
                    rt.put_own(object, key, value, attr::ALL);
                }
                object.into()
            }
        })
    }
}

/// A `KeyObject` on its way to another thread or in `structuredClone`.
#[derive(Clone)]
struct KeyPart(Key);
impl Part for KeyPart {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        let class = classes(rt)?.objects[key_type(&self.0) as usize];
        let handle = new_handle(rt, self.0);
        Ok(rt
            .construct(class, &[handle], class)?
            .as_object()
            .expect("constructors return objects"))
    }
    fn copy(&self) -> Option<Box<dyn Part>> {
        Some(Box::new(self.clone()))
    }
}
#[derive(Clone)]
struct CryptoKeyPart {
    key: Key,
    secondary: Option<Key>,
    seed: Option<Zeroizing<Vec<u8>>>,
    algorithm: Plain,
    usages: u32,
    extractable: bool,
}
impl Part for CryptoKeyPart {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        let class = classes(rt)?.crypto_key;
        let mut args = List::new(rt);
        let handle = new_handle(rt, self.key);
        args.push(rt, handle);
        let algorithm = self.algorithm.to_value(rt)?;
        args.push(rt, algorithm);
        args.push(rt, Value::number(self.usages as f64));
        args.push(rt, self.extractable.into());
        let secondary = match self.secondary {
            Some(key) => new_handle(rt, key),
            None => Value::UNDEFINED,
        };
        args.push(rt, secondary);
        let seed = match self.seed {
            Some(seed) => bytes::buffer(rt, &seed)?,
            None => Value::UNDEFINED,
        };
        args.push(rt, seed);
        Ok(rt
            .construct(class, &args, class)?
            .as_object()
            .expect("constructors return objects"))
    }
    fn copy(&self) -> Option<Box<dyn Part>> {
        Some(Box::new(self.clone()))
    }
}
pub fn to_part(o: Object) -> Option<Box<dyn Part>> {
    let key = |value: Value| value.as_object()?.data::<Handle>()?.0.clone();
    if let Some(native) = o.data::<NativeKey>() {
        return Some(Box::new(KeyPart(key(native.0)?)));
    }
    let native = o.data::<NativeCryptoKey>()?;
    Some(Box::new(CryptoKeyPart {
        key: key(native.handle)?,
        secondary: key(native.secondary),
        seed: bytes::copy(native.seed).map(Zeroizing::new),
        algorithm: native.portable.clone(),
        usages: native.usages,
        extractable: native.extractable,
    }))
}

/// The library's `require`, for classes that nobody has asked for yet.
pub fn require(rt: &mut Runtime, id: &str) -> Result {
    let id = rt.string_value(id);
    let require = env(rt).require;
    rt.call(require, Value::UNDEFINED, &[id])
}
