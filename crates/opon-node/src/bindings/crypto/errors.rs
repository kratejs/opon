//! Errors of `opon-node-crypto` as JavaScript sees them.

use crate::support::{error_with_code, push, set, set_string, throw_code};
use opon_node_crypto::error::{CryptoError, ErrorClass, Ossl};
use opon_vm::error::ErrorKind;
use opon_vm::{Result, Runtime, Value};

/// The error object. What came from OpenSSL in Node has `library`, `reason`
/// and, if there was more than one, `opensslErrorStack`.
pub fn to_value(rt: &mut Runtime, error: &CryptoError) -> Value {
    let kind = match error.class {
        ErrorClass::Error => ErrorKind::Error,
        ErrorClass::TypeError => ErrorKind::Type,
        ErrorClass::RangeError => ErrorKind::Range,
    };
    let object = rt.new_error(kind, &error.message);
    if !error.stack.is_empty() {
        let list = rt.new_array();
        set(rt, object, "opensslErrorStack", list.into());
        for entry in &error.stack {
            let text = rt.string_value(&entry.message());
            push(rt, list, text);
        }
    }
    if let Some(Ossl { lib, text, .. }) = error.openssl {
        set_string(rt, object, "library", lib.name());
        set_string(rt, object, "reason", text);
    }
    if let Some(code) = &error.code {
        set_string(rt, object, "code", code);
    }
    object.into()
}

#[cold]
pub fn throw<T>(rt: &mut Runtime, error: &CryptoError) -> Result<T> {
    let error = to_value(rt, error);
    rt.throw(error)
}
/// Turns a result of the crate into one of the engine.
pub trait OrThrow<T> {
    fn or_throw(self, rt: &mut Runtime) -> Result<T>;
}
impl<T> OrThrow<T> for std::result::Result<T, CryptoError> {
    #[inline]
    fn or_throw(self, rt: &mut Runtime) -> Result<T> {
        match self {
            Ok(value) => Ok(value),
            Err(error) => throw(rt, &error),
        }
    }
}

#[cold]
pub fn invalid_arg_type<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_TYPE", message)
}
#[cold]
pub fn invalid_arg_value<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_VALUE", message)
}
#[cold]
pub fn invalid_jwk<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(rt, ErrorKind::Type, "ERR_CRYPTO_INVALID_JWK", message)
}
#[cold]
pub fn out_of_range<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(rt, ErrorKind::Range, "ERR_OUT_OF_RANGE", message)
}
#[cold]
pub fn failed<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(rt, ErrorKind::Error, "ERR_CRYPTO_OPERATION_FAILED", message)
}
/// For what exists in Node, but cannot be done here.
#[cold]
pub fn unsupported<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(
        rt,
        ErrorKind::Error,
        "ERR_CRYPTO_UNSUPPORTED_OPERATION",
        message,
    )
}

/// What WebCrypto rejects with when something went wrong while computing.
pub fn operation_error(rt: &mut Runtime, cause: Value) -> Value {
    let message = "The operation failed for an operation-specific reason";
    let error = crate::bindings::messaging::dom_exception(rt, message, "OperationError");
    if let Some(object) = error.as_object() {
        let key = rt.key("cause");
        rt.put_own(object, key, cause, opon_vm::shape::attr::HIDDEN);
    }
    error
}
pub fn with_code(rt: &mut Runtime, code: &str, message: &str) -> Value {
    error_with_code(rt, ErrorKind::Error, code, message)
}
