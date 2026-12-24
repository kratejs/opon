//! Bytes that come from JavaScript, for bindings that compute with them.
//!
//! A buffer can be detached, resized or written to by any JavaScript that
//! runs, and a shared one by other threads at any time. So what is used beyond
//! one call is copied, and lengths are never kept.

use crate::support::to_utf8;
use opon_vm::typed_array;
use opon_vm::{Object, Result, Runtime, Value};
use std::borrow::Cow;

/// Whether other threads can see the memory of a view or buffer.
pub fn is_shared(o: Object) -> bool {
    let buffer = match typed_array::view(o).or_else(|| typed_array::data_view(o)) {
        Some(view) => view.buffer,
        None => o,
    };
    typed_array::is_buffer(buffer) && typed_array::is_shared(buffer)
}

/// The bytes of a view or buffer, good until JavaScript runs or something is
/// written to the same buffer. `None` if the value is neither.
pub fn borrow<'a>(value: Value) -> Option<Cow<'a, [u8]>> {
    let object = value.as_object()?;
    let bytes: &'a [u8] = crate::support::slice_of(value)?;
    Some(if is_shared(object) {
        Cow::Owned(bytes.to_vec())
    } else {
        Cow::Borrowed(bytes)
    })
}
/// `borrow`, or the UTF-8 of a string.
pub fn borrow_or_text<'a>(value: Value) -> Option<Cow<'a, [u8]>> {
    match value.as_string() {
        Some(text) => Some(Cow::Owned(to_utf8(text))),
        None => borrow(value),
    }
}
/// A copy, for work on another thread and for what is kept.
pub fn copy(value: Value) -> Option<Vec<u8>> {
    borrow(value).map(Cow::into_owned)
}

/// Where to write: `None` for what is no buffer or cannot be written to.
pub fn writable<'a>(value: Value) -> Option<&'a mut [u8]> {
    let object = value.as_object()?;
    let buffer = match typed_array::view(object).or_else(|| typed_array::data_view(object)) {
        Some(view) => view.buffer,
        None => object,
    };
    if !typed_array::is_buffer(buffer) || typed_array::is_immutable(buffer) {
        return None;
    }
    crate::support::slice_of(value)
}

/// `offset..offset + len` of something that is `size` long.
pub fn range(offset: usize, len: usize, size: usize) -> Option<std::ops::Range<usize>> {
    let end = offset.checked_add(len)?;
    (end <= size).then_some(offset..end)
}

/// A new `ArrayBuffer`.
#[cfg(feature = "crypto")]
pub fn array_buffer(rt: &mut Runtime, bytes: &[u8]) -> Result {
    Ok(rt.new_array_buffer(bytes)?.into())
}
/// A new `Buffer`.
#[cfg(feature = "crypto")]
pub fn buffer(rt: &mut Runtime, bytes: &[u8]) -> Result {
    Ok(crate::support::new_buffer(rt, bytes)?.into())
}
