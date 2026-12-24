//! `DataView`.

use super::array_buffer::{own_prototype, throw_detached, throw_immutable};
use crate::cell::Kind;
use crate::elem::{Elem, with_elem};
use crate::function::Args;
use crate::object::Object;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::typed_array::{
    Element, View, buffer_bytes, data_view, is_buffer, is_immutable, is_resizable, is_shared,
};
use crate::value::Value;

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::DataViewPrototype, Intrinsic::ObjectPrototype, 27);
    let which = Intrinsic::DataViewConstructor;
    rt.new_builtin_class(which, "DataView", 1, construct, proto, 0);
    rt.define_getter(proto, "buffer", buffer);
    rt.define_getter(proto, "byteLength", byte_length);
    rt.define_getter(proto, "byteOffset", byte_offset);
    for element in Element::ALL {
        if element == Element::Uint8Clamped {
            continue;
        }
        let name = element.name().strip_suffix("Array").expect("all end so");
        rt.define_method_fn(proto, &format!("get{name}"), 1, get, element as i32);
        rt.define_method_fn(proto, &format!("set{name}"), 2, set, element as i32);
    }
    rt.define_tag(proto, "DataView");
}

/// The accessors that the optimizer does in place.
pub(crate) fn identify(f: crate::function::NativeFn, magic: i32) -> Option<crate::native::Builtin> {
    use crate::native::Builtin;
    let is = |other: crate::function::NativeFn| std::ptr::fn_addr_eq(f, other);
    let accessor = match () {
        _ if is(get) => Builtin::ViewGet,
        _ if is(set) => Builtin::ViewSet,
        _ => return None,
    };
    let element = Element::ALL[magic as usize];
    let rare = [Element::BigInt64, Element::BigUint64, Element::Float16];
    (!rare.contains(&element)).then(|| accessor(element))
}

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 4] = {
    use crate::simple::Simple;
    [
        (get, Simple::PrimitiveArguments),
        (set, Simple::PrimitiveArguments),
        (byte_length, Simple::Any),
        (byte_offset, Simple::Any),
    ]
};

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_construct() {
        return rt.throw_type("Constructor DataView requires 'new'");
    }
    let Some(buffer) = args.get(0).as_object().filter(|&o| is_buffer(o)) else {
        return rt.throw_type("First argument to DataView constructor must be an ArrayBuffer");
    };
    let offset = rt.to_index(args.get(1))?;
    let (_, len, detached) = buffer_bytes(buffer);
    if detached {
        return throw_detached(rt, "DataView");
    }
    if offset > len as u64 {
        return rt.throw_range(&format!(
            "Start offset {offset} is outside the bounds of the buffer"
        ));
    }
    let requested = args.get(2);
    let length = if requested.is_undefined() {
        if is_resizable(buffer) {
            None
        } else {
            Some(len as u64 - offset)
        }
    } else {
        let length = rt.to_index(requested)?;
        if offset + length > len as u64 {
            return rt.throw_range(&format!("Invalid DataView length {length}"));
        }
        Some(length)
    };
    let proto = own_prototype(rt, args, Intrinsic::DataViewPrototype)?;
    // That may have changed the buffer.
    let (_, len, detached) = buffer_bytes(buffer);
    if detached {
        return throw_detached(rt, "DataView");
    }
    if offset > len as u64 || length.is_some_and(|n| offset + n > len as u64) {
        return rt.throw_range("Invalid DataView length");
    }
    Ok(rt
        .new_data_view(proto, buffer, offset as usize, length.map(|n| n as usize))
        .into())
}

/// The receiver, which is a `DataView`.
fn this_view(rt: &mut Runtime, args: &Args, method: &str) -> Result<Object> {
    match args.this.as_object() {
        Some(o) if o.kind() == Kind::DataView => Ok(o),
        _ => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!(
                "Method DataView.prototype.{method} called on incompatible receiver {what}"
            ))
        }
    }
}

fn view<'a>(o: Object) -> &'a mut View {
    data_view(o).expect("checked by `this_view`")
}

#[cold]
fn throw_out_of_bounds<T>(rt: &mut Runtime, buffer: Object, method: &str) -> Result<T> {
    if buffer_bytes(buffer).2 {
        return throw_detached(rt, &format!("DataView.prototype.{method}"));
    }
    rt.throw_type(&format!(
        "Invalid DataView accessor {method}: the view is out of bounds"
    ))
}

fn buffer(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_view(rt, args, "buffer")?;
    Ok(view(o).buffer.into())
}
fn byte_length(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_view(rt, args, "byteLength")?;
    Ok(view(o).current_length().unwrap_or(0).into())
}
fn byte_offset(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_view(rt, args, "byteOffset")?;
    let view = view(o);
    Ok(view.current_length().map_or(0, |_| view.offset).into())
}

/// The address of `size` bytes at `index`, as `GetViewValue` checks it.
#[inline]
fn locate(rt: &mut Runtime, o: Object, index: u64, size: usize) -> Result<*mut u8> {
    let view = view(o);
    let Some(length) = view.current_length() else {
        return throw_out_of_bounds(rt, view.buffer, "accessor");
    };
    if index.saturating_add(size as u64) > length as u64 {
        return rt.throw_range("Offset is outside the bounds of the DataView");
    }
    // SAFETY: inside the view.
    Ok(unsafe { view.ptr.add(index as usize) })
}

/// Copies up to 8 bytes that need not be aligned.
///
/// # Safety
/// Both ranges are valid. `shared` says whether other threads may access them.
#[inline(always)]
unsafe fn copy_element(from: *const u8, to: *mut u8, size: usize, shared: bool) {
    // SAFETY: by the contract.
    unsafe {
        if shared {
            for i in 0..size {
                u8::load(from.add(i)).store(to.add(i));
            }
        } else {
            from.copy_to_nonoverlapping(to, size);
        }
    }
}

/// Aligned for any element.
#[repr(align(8))]
struct Raw([u8; 8]);

fn get(rt: &mut Runtime, args: &Args) -> Result {
    let element = Element::ALL[args.magic() as usize];
    let o = this_view(rt, args, "get")?;
    let index = rt.to_index(args.get(0))?;
    let little = crate::convert::to_boolean(args.get(1));
    let size = element.size();
    let ptr = locate(rt, o, index, size)?;
    let is_shared = is_shared(view(o).buffer);
    let mut raw = Raw([0; 8]);
    // SAFETY: `locate` checked the range.
    unsafe {
        with_elem!(element, T => {
            copy_element(ptr, raw.0.as_mut_ptr(), size_of::<T>(), is_shared)
        });
        if little != cfg!(target_endian = "little") {
            raw.0[..size].reverse();
        }
        Ok(element.read(rt, raw.0.as_ptr()))
    }
}

fn set(rt: &mut Runtime, args: &Args) -> Result {
    let element = Element::ALL[args.magic() as usize];
    let o = this_view(rt, args, "set")?;
    let buffer = view(o).buffer;
    if is_immutable(buffer) {
        return throw_immutable(rt, "DataView.prototype.set");
    }
    let index = rt.to_index(args.get(0))?;
    let value = rt.to_element(element, args.get(1))?;
    let little = crate::convert::to_boolean(args.get(2));
    let size = element.size();
    let ptr = locate(rt, o, index, size)?;
    let mut raw = Raw([0; 8]);
    // SAFETY: `locate` checked the range.
    unsafe {
        element.write(raw.0.as_mut_ptr(), value);
        if little != cfg!(target_endian = "little") {
            raw.0[..size].reverse();
        }
        with_elem!(element, T => {
            copy_element(raw.0.as_ptr(), ptr, size_of::<T>(), is_shared(buffer))
        });
    }
    Ok(Value::UNDEFINED)
}
