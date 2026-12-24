//! `FileHandle`: a descriptor of `fs/promises`, closed when nobody uses it any
//! more.

use super::request::{Failure, Outcome};
use crate::support::throw_code;
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};

struct Handle {
    /// -1 once it is closed or released.
    fd: i32,
    /// The promise of `close`, while there is one.
    closing: Value,
    /// What HTTP/2 is to send of the file: from where, and how much; -1 for
    /// where it stands and for all.
    range: (i64, i64),
}
impl WrapState for Handle {
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.closing);
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        if self.fd >= 0 {
            // SAFETY: the descriptor belongs to this object, which is garbage.
            unsafe { libc::close(self.fd) };
        }
    }
}

struct Class(Object);
impl NativeData for Class {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.into());
    }
}

/// Descriptor, offset and length of what is to be sent, if it is a file.
pub fn range_of(object: Object) -> Option<(i32, i64, i64)> {
    let handle = wrap::state_of::<Handle>(object)?;
    Some((handle.fd, handle.range.0, handle.range.1))
}

pub fn define(rt: &mut Runtime, target: Object) {
    let construct: NativeFn = |rt, args| {
        let fd = crate::support::int_arg(args, 0);
        let number = |i| match args.get(i) {
            value if value.is_number() => value.as_number() as i64,
            _ => -1,
        };
        let range = (number(1), number(2));
        wrap::construct_request(
            rt,
            args,
            "FILEHANDLE",
            Handle {
                fd,
                closing: Value::UNDEFINED,
                range,
            },
        )
    };
    let class = wrap::define_class(
        rt,
        target,
        "FileHandle",
        Parent::Async,
        construct,
        &[
            ("close", close),
            ("closeSync", |rt, args| {
                let handle = wrap::state::<Handle>(rt, args.this)?;
                let fd = std::mem::replace(&mut handle.fd, -1);
                // SAFETY: the descriptor was this object's.
                if fd >= 0 && unsafe { libc::close(fd) } != 0 {
                    let error = uv::last_error();
                    return crate::support::throw_uv(rt, error, "close");
                }
                Ok(Value::UNDEFINED)
            }),
            ("releaseFD", |rt, args| {
                let handle = wrap::state::<Handle>(rt, args.this)?;
                Ok(std::mem::replace(&mut handle.fd, -1).into())
            }),
        ],
    );
    let proto = crate::support::prototype_of(rt, class);
    let key = rt.key("fd");
    let fd: NativeFn = |_, args| {
        let handle = args.this.as_object().and_then(wrap::state_of::<Handle>);
        Ok(handle.map_or(-1, |h| h.fd).into())
    };
    rt.define_accessor(proto, key, Some(fd), None, 0);
    rt.set_extension(Class(class));
}

pub fn new(rt: &mut Runtime, fd: i32) -> Result<Object> {
    let class = rt.extension::<Class>().expect("the binding is loaded").0;
    Ok(wrap::new_request(
        rt,
        class,
        "FILEHANDLE",
        Handle {
            fd,
            closing: Value::UNDEFINED,
            range: (-1, -1),
        },
    ))
}

/// Returns a promise.
fn close(rt: &mut Runtime, args: &Args) -> Result {
    let handle = wrap::state::<Handle>(rt, args.this)?;
    if handle.closing.is_object() {
        return Ok(handle.closing);
    }
    let fd = std::mem::replace(&mut handle.fd, -1);
    if fd < 0 {
        return throw_code(
            rt,
            ErrorKind::Error,
            "ERR_INVALID_STATE",
            "The FileHandle is closed",
        );
    }
    let promises = crate::env::env(rt).symbol("fs_use_promises_symbol").into();
    let promise = super::request::simple(rt, promises, move || {
        // SAFETY: the descriptor was this object's.
        match unsafe { libc::close(fd) } {
            0 => Ok(Outcome::Nothing),
            _ => Err(Failure::new(uv::last_error(), "close")),
        }
    })?;
    handle.closing = promise;
    Ok(promise)
}
