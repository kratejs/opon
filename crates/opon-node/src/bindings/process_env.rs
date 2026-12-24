//! `process.env`: the environment of the process as an object.

use crate::support::utf8_value;
use opon_vm::convert::Hint;
use opon_vm::error::ErrorKind;
use opon_vm::host::{ExoticOps, HostHeader, HostVTable};
use opon_vm::props::Descriptor;
use opon_vm::shape::attr;
use opon_vm::symbol::{Key, PropertyKey};
use opon_vm::{List, Object, Result, Runtime, Value};
use std::any::TypeId;
use std::ffi::{CStr, CString};
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The C library lets nobody read the environment while somebody changes it.
static LOCK: Mutex<()> = Mutex::new(());
fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

unsafe extern "C" {
    static environ: *const *const libc::c_char;
}

pub fn get(name: &str) -> Option<Vec<u8>> {
    let name = CString::new(name).ok()?;
    let _lock = lock();
    // SAFETY: a valid string; the answer is copied under the lock.
    unsafe {
        let value = libc::getenv(name.as_ptr());
        (!value.is_null()).then(|| CStr::from_ptr(value).to_bytes().to_vec())
    }
}
pub fn set(name: &str, value: &str) {
    // As in Node, text ends at a zero.
    let c = |s: &str| CString::new(s.split('\0').next().unwrap_or("")).expect("zeros were cut off");
    let _lock = lock();
    // SAFETY: valid strings, which the function copies.
    unsafe { libc::setenv(c(name).as_ptr(), c(value).as_ptr(), 1) };
}
fn remove(name: &str) {
    if let Ok(name) = CString::new(name) {
        let _lock = lock();
        // SAFETY: a valid string.
        unsafe { libc::unsetenv(name.as_ptr()) };
    }
}
/// Names in the order of the environment.
pub fn names() -> Vec<Vec<u8>> {
    let _lock = lock();
    let mut out = Vec::new();
    // SAFETY: a list of strings that ends with null, read under the lock.
    unsafe {
        let mut entry = environ;
        while !entry.is_null() && !(*entry).is_null() {
            let text = CStr::from_ptr(*entry).to_bytes();
            // A name may begin with `=`, on Windows at least.
            if let Some(end) = text.iter().skip(1).position(|b| *b == b'=') {
                out.push(text[..end + 1].to_vec());
            }
            entry = entry.add(1);
        }
    }
    out
}

/// A property's name, unless it is a symbol.
fn name_of(key: PropertyKey) -> Option<String> {
    match key.get() {
        Key::String(s) => Some(s.to_rust_string()),
        Key::Index(n) => Some(n.to_string()),
        Key::Symbol(_) => None,
    }
}

static OPS: ExoticOps = ExoticOps {
    get_own: |rt, _, key| {
        let Some(value) = name_of(key).and_then(|name| get(&name)) else {
            return Ok(None);
        };
        let value = utf8_value(rt, &value);
        Ok(Some(Descriptor::data(value, attr::ALL)))
    },
    has: |rt, o, key| {
        if name_of(key).is_some_and(|name| get(&name).is_some()) {
            return Ok(true);
        }
        in_prototype(rt, o, |rt, proto| rt.has_property(proto, key)).map(|r| r.unwrap_or(false))
    },
    get: |rt, o, key, receiver| {
        if let Some(value) = name_of(key).and_then(|name| get(&name)) {
            return Ok(utf8_value(rt, &value));
        }
        let found = in_prototype(rt, o, |rt, proto| {
            rt.get_with_receiver(proto, key, receiver)
        })?;
        Ok(found.unwrap_or(Value::UNDEFINED))
    },
    set: |rt, _, key, value, _| {
        put(rt, key, value)?;
        Ok(true)
    },
    delete: |rt, _, key| {
        if let Some(name) = name_of(key) {
            remove(&name);
            note_change(rt, &name);
        }
        Ok(true)
    },
    define: Some(|rt, _, key, desc| {
        let message = if desc.is_accessor() {
            "'process.env' does not accept an accessor(getter/setter) descriptor"
        } else if desc.value.is_none()
            || desc.configurable != Some(true)
            || desc.writable != Some(true)
            || desc.enumerable != Some(true)
        {
            "'process.env' only accepts a configurable, writable, and enumerable data descriptor"
        } else {
            put(rt, key, desc.value.expect("checked above"))?;
            return Ok(true);
        };
        crate::support::throw_code(
            rt,
            ErrorKind::Type,
            "ERR_INVALID_OBJECT_DEFINE_PROPERTY",
            message,
        )
    }),
    keys: |rt, _, out: &mut List, _| {
        for name in names() {
            let name = utf8_value(rt, &name);
            out.push(rt, name);
        }
        Ok(())
    },
};

fn in_prototype<T>(
    rt: &mut Runtime,
    o: Object,
    f: impl FnOnce(&mut Runtime, Object) -> Result<T>,
) -> Result<Option<T>> {
    match rt.get_prototype_of(o)? {
        Some(proto) => f(rt, proto).map(Some),
        None => Ok(None),
    }
}

fn put(rt: &mut Runtime, key: PropertyKey, value: Value) -> Result<()> {
    if key.is_symbol() {
        return rt.throw_type("Cannot convert a Symbol value to a string");
    }
    let name = name_of(key).expect("no symbol");
    if !(value.is_string() || value.is_number() || value.is_bool())
        && crate::env::env(rt).options.flag("--pending-deprecation")
    {
        warn_about_type(rt)?;
    }
    let value = if value.is_object() {
        rt.to_primitive(value, Hint::String)?
    } else {
        value
    };
    let value = rt.to_string(value)?.to_rust_string();
    set(&name, &value);
    note_change(rt, &name);
    Ok(())
}

/// DEP0104, once.
fn warn_about_type(rt: &mut Runtime) -> Result<()> {
    let mut env = crate::env::env(rt);
    if std::mem::replace(&mut env.warned_env_type, true) {
        return Ok(());
    }
    let message = "Assigning any value other than a string, number, or boolean to a process.env property is \
                   deprecated. Please make sure to convert the value to a string before setting process.env with it.";
    let args = [message, "DeprecationWarning", "DEP0104"].map(|text| rt.string_value(text));
    let process = env.process;
    crate::support::call_method(rt, process, "emitWarning", &args).map(drop)
}

/// A new time zone counts from now on.
fn note_change(rt: &mut Runtime, name: &str) {
    if name == "TZ" {
        rt.time_zones = Default::default();
    }
}

#[repr(C)]
struct EnvObject {
    header: HostHeader,
}
static VTABLE: HostVTable = HostVTable {
    type_id: TypeId::of::<EnvObject>,
    trace: None,
    // SAFETY: made by `Box::leak` below, and dropped once.
    drop: |host| drop(unsafe { Box::from_raw(host.cast::<EnvObject>().as_ptr()) }),
    in_use: |_| false,
    exotic: Some(&OPS),
    size: size_of::<EnvObject>(),
};

pub fn new(rt: &mut Runtime) -> Value {
    let proto = rt.intrinsic(opon_vm::realm::Intrinsic::ObjectPrototype);
    let host = Box::leak(Box::new(EnvObject {
        header: HostHeader::new(&VTABLE),
    }));
    // SAFETY: just made, starts with the header, and has a fitting table.
    unsafe { rt.new_host_object(Some(proto), NonNull::from(host).cast()) }.into()
}
