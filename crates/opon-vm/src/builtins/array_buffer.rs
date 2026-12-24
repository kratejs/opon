//! `ArrayBuffer` and `SharedArrayBuffer`.

use crate::function::Args;
use crate::object::Object;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::typed_array::{BufferData, Bytes, SharedBufferData, Storage, buffer_bytes};
use crate::value::Value;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(
        Intrinsic::ArrayBufferPrototype,
        Intrinsic::ObjectPrototype,
        13,
    );
    let which = Intrinsic::ArrayBufferConstructor;
    let ctor = rt.new_builtin_class(which, "ArrayBuffer", 1, construct, proto, 2);
    rt.define_methods(ctor, &[("isView", 1, is_view)]);
    rt.define_species(ctor);
    for (name, get) in [
        ("byteLength", byte_length as crate::function::NativeFn),
        ("maxByteLength", max_byte_length),
        ("resizable", resizable),
        ("detached", detached),
        ("immutable", immutable),
    ] {
        rt.define_getter(proto, name, get);
    }
    rt.define_methods(
        proto,
        &[
            ("slice", 2, slice),
            ("resize", 1, resize),
            ("sliceToImmutable", 2, slice_to_immutable),
        ],
    );
    for (name, mode) in [
        ("transfer", Transfer::Same),
        ("transferToFixedLength", Transfer::Fixed),
        ("transferToImmutable", Transfer::Immutable),
    ] {
        rt.define_method_fn(proto, name, 0, transfer, mode as i32);
    }
    rt.define_tag(proto, "ArrayBuffer");
}

pub(crate) fn init_shared(rt: &mut Runtime) {
    let proto = rt.new_prototype(
        Intrinsic::SharedArrayBufferPrototype,
        Intrinsic::ObjectPrototype,
        7,
    );
    let which = Intrinsic::SharedArrayBufferConstructor;
    let ctor = rt.new_builtin_class(which, "SharedArrayBuffer", 1, construct_shared, proto, 1);
    rt.define_species(ctor);
    rt.define_getter(proto, "byteLength", shared_byte_length);
    rt.define_getter(proto, "maxByteLength", shared_max_byte_length);
    rt.define_getter(proto, "growable", growable);
    rt.define_methods(proto, &[("slice", 2, shared_slice), ("grow", 1, grow)]);
    rt.define_tag(proto, "SharedArrayBuffer");
}

impl Runtime {
    /// Adds the `Symbol.species` getter.
    pub(crate) fn define_species(&mut self, ctor: Object) {
        let key = crate::symbol::PropertyKey::symbol(self.symbols.species);
        self.define_accessor(ctor, key, Some(super::species_getter), None, 0);
    }
}

/// `GetPrototypeFromConstructor` for a built-in constructor. Its own
/// `prototype` cannot be changed, so without a subclass there is no need to
/// look.
#[inline]
pub(super) fn own_prototype(rt: &mut Runtime, args: &Args, which: Intrinsic) -> Result<Object> {
    if args.new_target == args.callee.into() {
        return Ok(rt.intrinsic(which));
    }
    rt.prototype_for(args.new_target, which)
}

/// `ToIndex` of a length, with an error that says what is wrong.
pub(super) fn to_length_index(rt: &mut Runtime, value: Value, what: &str) -> Result<u64> {
    let n = rt.to_integer(value)?;
    if !(0.0..=9007199254740991.0).contains(&n) {
        return rt.throw_range(&format!("Invalid {what} length: {n}"));
    }
    Ok(n as u64)
}

/// `GetArrayBufferMaxByteLengthOption`, and that `len` is not above it.
fn max_length_option(rt: &mut Runtime, options: Value, len: u64) -> Result<Option<u64>> {
    let Some(options) = options.as_object() else {
        return Ok(None);
    };
    let max = rt.get_str(options, "maxByteLength")?;
    if max.is_undefined() {
        return Ok(None);
    }
    let max = rt.to_index(max)?;
    if len > max {
        return rt.throw_range("Invalid array buffer max length");
    }
    Ok(Some(max))
}

fn allocate(rt: &mut Runtime, len: u64, max: Option<u64>) -> Result<Storage> {
    rt.new_storage(len as usize, max.unwrap_or(len) as usize)
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_construct() {
        return rt.throw_type("Constructor ArrayBuffer requires 'new'");
    }
    let len = to_length_index(rt, args.get(0), "array buffer")?;
    let max = max_length_option(rt, args.get(1), len)?;
    let proto = own_prototype(rt, args, Intrinsic::ArrayBufferPrototype)?;
    let storage = allocate(rt, len, max)?;
    let data = BufferData::new(Bytes::Owned(storage), max.map(|m| m as usize), false);
    Ok(rt.new_buffer_object(Some(proto), data).into())
}

fn is_view(_: &mut Runtime, args: &Args) -> Result {
    use crate::cell::Kind;
    let kind = args.get(0).kind();
    Ok(matches!(kind, Some(Kind::TypedArray | Kind::DataView)).into())
}

/// The receiver of a method of `ArrayBuffer.prototype`.
fn this_buffer(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    match args.this.as_object() {
        Some(o) if o.data::<BufferData>().is_some() => Ok(o),
        _ => incompatible(rt, args, "ArrayBuffer", method),
    }
}
#[cold]
fn incompatible<T>(rt: &mut Runtime, args: &Args, class: &str, method: &str) -> Result<T> {
    let what = rt.describe(args.this);
    rt.throw_type(&format!(
        "Method {class}.prototype.{method} called on incompatible receiver {what}"
    ))
}
fn data(buffer: Object) -> crate::object::Data<BufferData> {
    buffer.data::<BufferData>().expect("checked by the caller")
}
#[cold]
pub(crate) fn throw_detached<T>(rt: &mut Runtime, method: &str) -> Result<T> {
    rt.throw_type(&format!(
        "Cannot perform {method} on a detached ArrayBuffer"
    ))
}
#[cold]
pub(crate) fn throw_immutable<T>(rt: &mut Runtime, method: &str) -> Result<T> {
    rt.throw_type(&format!(
        "Cannot perform {method} on an immutable ArrayBuffer"
    ))
}

fn byte_length(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_buffer(rt, args, "byteLength")?;
    Ok(data(buffer).len().into())
}
fn max_byte_length(rt: &mut Runtime, args: &Args) -> Result {
    let data = data(this_buffer(rt, args, "maxByteLength")?);
    let max = data.max_len().filter(|_| !data.is_detached());
    Ok(max.unwrap_or(data.len()).into())
}
fn resizable(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_buffer(rt, args, "resizable")?;
    Ok(data(buffer).max_len().is_some().into())
}
fn detached(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_buffer(rt, args, "detached")?;
    Ok(data(buffer).is_detached().into())
}
fn immutable(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_buffer(rt, args, "immutable")?;
    Ok(data(buffer).is_immutable().into())
}

fn resize(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_buffer(rt, args, "resize")?;
    let Some(max) = data(buffer).max_len() else {
        return incompatible(rt, args, "ArrayBuffer", "resize");
    };
    let len = rt.to_index(args.get(0))?;
    let mut data = data(buffer);
    if data.is_detached() {
        return throw_detached(rt, "ArrayBuffer.prototype.resize");
    }
    if len > max as u64 {
        return rt.throw_range("ArrayBuffer.prototype.resize: Invalid length parameter");
    }
    rt.note_external((len as usize).saturating_sub(data.len()));
    data.resize(len as usize);
    Ok(Value::UNDEFINED)
}

/// Resolves the arguments of `slice`: start and length.
fn slice_range(rt: &mut Runtime, args: &Args, len: usize) -> Result<(usize, usize)> {
    let start = rt.relative_index(args.get(0), len as u64, 0)? as usize;
    let end = rt.relative_index(args.get(1), len as u64, len as u64)? as usize;
    Ok((start, end.saturating_sub(start)))
}

fn slice(rt: &mut Runtime, args: &Args) -> Result {
    const NAME: &str = "ArrayBuffer.prototype.slice";
    let buffer = this_buffer(rt, args, "slice")?;
    if data(buffer).is_detached() {
        return throw_detached(rt, NAME);
    }
    let (start, count) = slice_range(rt, args, data(buffer).len())?;
    let default = rt.intrinsic(Intrinsic::ArrayBufferConstructor);
    let new = match rt.species_constructor(buffer, default)? {
        ctor if ctor == default.into() => rt.new_zeroed_buffer(count)?,
        ctor => {
            let new = rt.construct(ctor, &[count.into()], ctor)?;
            let Some(new) = new.as_object().filter(|o| o.data::<BufferData>().is_some()) else {
                return rt.throw_type("Species constructor did not return an ArrayBuffer");
            };
            if data(new).is_detached() {
                return throw_detached(rt, NAME);
            }
            if data(new).is_immutable() {
                return throw_immutable(rt, NAME);
            }
            if new == buffer {
                return rt
                    .throw_type("ArrayBuffer subclass returned this from species constructor");
            }
            if data(new).len() < count {
                return rt.throw_type("Species constructor returned a too small ArrayBuffer");
            }
            new
        }
    };
    let (from, to) = (data(buffer), data(new));
    if from.is_detached() {
        return throw_detached(rt, NAME);
    }
    // The constructor may have shrunk the buffer.
    let count = count.min(from.len().saturating_sub(start));
    if count > 0 {
        // SAFETY: both ranges were checked, and the buffers are not the same.
        unsafe {
            from.ptr()
                .add(start)
                .copy_to_nonoverlapping(to.ptr(), count)
        };
    }
    Ok(new.into())
}

fn slice_to_immutable(rt: &mut Runtime, args: &Args) -> Result {
    const NAME: &str = "ArrayBuffer.prototype.sliceToImmutable";
    let buffer = this_buffer(rt, args, "sliceToImmutable")?;
    if data(buffer).is_detached() {
        return throw_detached(rt, NAME);
    }
    let (start, count) = slice_range(rt, args, data(buffer).len())?;
    if data(buffer).is_detached() {
        return throw_detached(rt, NAME);
    }
    if data(buffer).len() < start + count {
        return rt.throw_range("ArrayBuffer.prototype.sliceToImmutable: the buffer has shrunk");
    }
    let storage = rt.new_storage(count, count)?;
    // SAFETY: the range was checked, and the storage is new.
    unsafe {
        data(buffer)
            .ptr()
            .add(start)
            .copy_to_nonoverlapping(storage.ptr(), count)
    };
    let proto = rt.intrinsic(Intrinsic::ArrayBufferPrototype);
    let data = BufferData::new(Bytes::Owned(storage), None, true);
    Ok(rt.new_buffer_object(Some(proto), data).into())
}

#[derive(Clone, Copy, PartialEq)]
enum Transfer {
    Same,
    Fixed,
    Immutable,
}

/// `ArrayBufferCopyAndDetach`
fn transfer(rt: &mut Runtime, args: &Args) -> Result {
    let (mode, name) = match args.magic() {
        0 => (Transfer::Same, "transfer"),
        1 => (Transfer::Fixed, "transferToFixedLength"),
        _ => (Transfer::Immutable, "transferToImmutable"),
    };
    let buffer = this_buffer(rt, args, name)?;
    let new_len = match args.get(0) {
        Value::UNDEFINED => data(buffer).len() as u64,
        len => rt.to_index(len)?,
    };
    let mut old = data(buffer);
    if old.is_detached() {
        return throw_detached(rt, &format!("ArrayBuffer.prototype.{name}"));
    }
    if old.is_immutable() {
        return throw_immutable(rt, &format!("ArrayBuffer.prototype.{name}"));
    }
    let max = old.max_len().filter(|_| mode == Transfer::Same);
    if max.is_some_and(|max| new_len > max as u64) {
        return rt.throw_range("Invalid array buffer length");
    }
    let new_len = new_len as usize;
    let len = old.len();
    // The same memory will do if its size is right.
    let reusable = max == old.max_len() && (max.is_some() || new_len == len);
    let bytes = if reusable {
        if max.is_some() {
            old.resize(new_len);
        }
        old.detach()
    } else {
        let storage = rt.new_storage(new_len, max.unwrap_or(new_len))?;
        // SAFETY: both have at least this many bytes, and one is new.
        unsafe {
            old.ptr()
                .copy_to_nonoverlapping(storage.ptr(), len.min(new_len))
        };
        drop(old.detach());
        Bytes::Owned(storage)
    };
    rt.forget_external(len);
    let proto = rt.intrinsic(Intrinsic::ArrayBufferPrototype);
    let data = BufferData::new(bytes, max, mode == Transfer::Immutable);
    Ok(rt.new_buffer_object(Some(proto), data).into())
}

// ---------------------------------------------------------------------------
// SharedArrayBuffer

fn construct_shared(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_construct() {
        return rt.throw_type("Constructor SharedArrayBuffer requires 'new'");
    }
    let len = to_length_index(rt, args.get(0), "array buffer")?;
    let max = max_length_option(rt, args.get(1), len)?;
    let proto = own_prototype(rt, args, Intrinsic::SharedArrayBufferPrototype)?;
    let storage = Arc::new(allocate(rt, len, max)?);
    rt.note_external(storage.len());
    let data = SharedBufferData {
        storage,
        growable: max.is_some(),
    };
    Ok(rt.new_native(Some(proto), data).into())
}

fn this_shared(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    match args.this.as_object() {
        Some(o) if o.data::<SharedBufferData>().is_some() => Ok(o),
        _ => incompatible(rt, args, "SharedArrayBuffer", method),
    }
}
fn shared(buffer: Object) -> crate::object::Data<SharedBufferData> {
    buffer
        .data::<SharedBufferData>()
        .expect("checked by the caller")
}

fn shared_byte_length(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_shared(rt, args, "byteLength")?;
    Ok(shared(buffer).storage.len().into())
}
fn shared_max_byte_length(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_shared(rt, args, "maxByteLength")?;
    // The capacity is the maximum, or the length for good.
    Ok(shared(buffer).storage.capacity().into())
}
fn growable(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_shared(rt, args, "growable")?;
    Ok(shared(buffer).growable.into())
}

fn grow(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_shared(rt, args, "grow")?;
    if !shared(buffer).growable {
        return incompatible(rt, args, "SharedArrayBuffer", "grow");
    }
    let new = rt.to_index(args.get(0))?;
    let storage = shared(buffer).storage.clone();
    let fits = new <= storage.capacity() as u64;
    // Another thread may grow it at the same time; it must never shrink.
    let mut old = storage.len();
    loop {
        if !fits || (new as usize) < old {
            return rt.throw_range("SharedArrayBuffer.prototype.grow: Invalid length parameter");
        }
        let len = storage.len_atomic();
        match len.compare_exchange(old, new as usize, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(now) => old = now,
        }
    }
    rt.note_external(new as usize - old);
    Ok(Value::UNDEFINED)
}

fn shared_slice(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = this_shared(rt, args, "slice")?;
    let (start, count) = slice_range(rt, args, shared(buffer).storage.len())?;
    let default = rt.intrinsic(Intrinsic::SharedArrayBufferConstructor);
    let new = match rt.species_constructor(buffer, default)? {
        ctor if ctor == default.into() => {
            let storage = Arc::new(rt.new_storage(count, count)?);
            rt.new_shared_buffer(storage, false)
        }
        ctor => {
            let new = rt.construct(ctor, &[count.into()], ctor)?;
            let Some(new) = new
                .as_object()
                .filter(|o| o.data::<SharedBufferData>().is_some())
            else {
                return rt.throw_type("Species constructor did not return a SharedArrayBuffer");
            };
            if shared(new).storage.ptr() == shared(buffer).storage.ptr() {
                return rt.throw_type(
                    "SharedArrayBuffer subclass returned this from species constructor",
                );
            }
            if shared(new).storage.len() < count {
                return rt.throw_type("Species constructor returned a too small SharedArrayBuffer");
            }
            new
        }
    };
    let (from, to) = (buffer_bytes(buffer).0, buffer_bytes(new).0);
    // SAFETY: both ranges are inside their buffers, which never shrink.
    unsafe { crate::elem::copy_shared(from.add(start), to, count) };
    Ok(new.into())
}
