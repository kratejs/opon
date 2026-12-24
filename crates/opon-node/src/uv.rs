//! Error numbers as libuv has them: negated system errors, and a few of its
//! own.

use crate::support::{Binding, methods, set, set_number, throw_code};
use crate::tables::UV_ERRORS;
use opon_vm::error::ErrorKind;
use opon_vm::{Args, Object, Result, Runtime, Value};

pub const EOF: i32 = -4095;
pub const ECANCELED: i32 = -libc::ECANCELED;
pub const EINVAL: i32 = -libc::EINVAL;
pub const EBADF: i32 = -libc::EBADF;

/// Name and message of an error.
pub fn describe(errno: i32) -> (&'static str, &'static str) {
    match UV_ERRORS.iter().find(|e| e.0 == errno) {
        Some(&(_, name, message)) => (name, message),
        None => ("UNKNOWN", "unknown error"),
    }
}

/// The last failed system call's error.
pub fn last_error() -> i32 {
    from_io(&std::io::Error::last_os_error())
}
pub fn from_io(error: &std::io::Error) -> i32 {
    error.raw_os_error().map_or(-4094, |n| -n)
}

pub static BINDING: Binding = Binding { name: "uv", init };

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("errname", errname),
            ("getErrorMap", |rt, _| {
                let map = crate::support::construct_global(rt, "Map", &[])?;
                for &(number, name, message) in UV_ERRORS {
                    let name = rt.string_value(name);
                    let message = rt.string_value(message);
                    let pair = rt.new_array_from(&[name, message]);
                    crate::support::call_method(
                        rt,
                        map,
                        "set",
                        &[Value::int(number), pair.into()],
                    )?;
                }
                Ok(map.into())
            }),
            ("getErrorMessage", |rt, args| {
                let message = describe(crate::support::int_arg(args, 0)).1;
                Ok(rt.string_value(message))
            }),
        ],
    );
    for &(number, name, _) in UV_ERRORS {
        set_number(rt, target, &format!("UV_{name}"), number as f64);
    }
    Ok(())
}

fn errname(rt: &mut Runtime, args: &Args) -> Result {
    let errno = crate::support::int_arg(args, 0);
    if errno >= 0 {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_INVALID_ARG_VALUE",
            "err must be a negative integer",
        );
    }
    match UV_ERRORS.iter().find(|e| e.0 == errno) {
        Some(&(_, name, _)) => Ok(rt.string_value(name)),
        None => Ok(rt.string_value(&format!("Unknown system error {errno}"))),
    }
}

/// Puts what a failed call reports into the `ctx` objects some functions take.
pub fn fill_context(rt: &mut Runtime, ctx: Object, errno: i32, syscall: &str) {
    let (code, message) = describe(errno);
    set(rt, ctx, "errno", Value::int(errno));
    for (name, value) in [("code", code), ("message", message), ("syscall", syscall)] {
        crate::support::set_string(rt, ctx, name, value);
    }
}
