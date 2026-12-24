//! `%TypedArray%.prototype` methods that work on whole ranges of raw memory.
//!
//! Memory of an `ArrayBuffer` is this thread's alone, so while no user code
//! runs it can be borrowed as a slice. Shared memory can change at any time:
//! it is only touched through relaxed atomics, mostly by way of a copy.

use super::array::sort::{merge_sort, subtracts};
use super::typed_array::{
    element_of, get_at, set_at, species_create, throw_content_type, throw_out_of_bounds, validate,
};
use crate::caller::Caller;
use crate::elem::{Elem, convert, copy_shared, with_elem};
use crate::function::{Args, is_callable};
use crate::object::{List, Object};
use crate::runtime::{Result, Runtime};
use crate::string::{MAX_LENGTH, StringBuilder};
use crate::typed_array::{Element, View, is_shared, length, view};
use crate::value::Value;
use std::ops::Range;

// ---------------------------------------------------------------------------
// Raw memory

/// Elements as a slice.
///
/// # Safety
/// The range is inside the view, whose buffer is not shared and whose element
/// type is `T`. No user code runs and nothing else touches the elements while
/// the slice is in use.
#[inline(always)]
unsafe fn elements<'a, T: Elem>(view: &View, range: Range<usize>) -> &'a mut [T] {
    debug_assert!(range.end <= view.length && size_of::<T>() == view.element.size());
    if range.is_empty() {
        return &mut [];
    }
    // SAFETY: by the contract. Elements are always aligned.
    unsafe { std::slice::from_raw_parts_mut((view.ptr as *mut T).add(range.start), range.len()) }
}

/// Reads elements into a list of their own.
fn read<T: Elem>(view: &View, range: Range<usize>) -> Vec<T> {
    if !is_shared(view.buffer) {
        // SAFETY: the callers check the range.
        return unsafe { elements::<T>(view, range) }.to_vec();
    }
    debug_assert!(range.end <= view.length);
    // SAFETY: inside the view.
    range
        .map(|i| unsafe { T::load(view.ptr.add(i * size_of::<T>())) })
        .collect()
}

/// Writes elements from `start` on.
fn write<T: Elem>(view: &View, start: usize, values: &[T]) {
    let range = start..start + values.len();
    if !is_shared(view.buffer) {
        // SAFETY: the callers check the range.
        return unsafe { elements::<T>(view, range) }.copy_from_slice(values);
    }
    debug_assert!(range.end <= view.length);
    for (i, &value) in range.zip(values) {
        // SAFETY: inside the view.
        unsafe { value.store(view.ptr.add(i * size_of::<T>())) };
    }
}

/// Runs `f` on elements, or on a copy of them if they are shared.
#[inline(always)]
fn with_elements<T: Elem, R>(view: &View, range: Range<usize>, f: impl FnOnce(&[T]) -> R) -> R {
    if is_shared(view.buffer) {
        return f(&read::<T>(view, range));
    }
    // SAFETY: the callers check the range, and `f` runs no user code.
    f(unsafe { elements::<T>(view, range) })
}

/// Moves bytes, which may overlap, inside or between buffers.
///
/// # Safety
/// Both ranges are valid.
unsafe fn move_bytes(from: *const u8, to: *mut u8, count: usize, shared: bool) {
    if count == 0 {
        return;
    }
    // SAFETY: by the contract.
    unsafe {
        if !shared {
            from.copy_to(to, count);
        } else if (from as usize) < to as usize && (to as usize) < from as usize + count {
            for i in (0..count).rev() {
                u8::load(from.add(i)).store(to.add(i));
            }
        } else {
            copy_shared(from, to, count);
        }
    }
}

/// Copies elements between arrays of the same content type, converting them,
/// as if the source had been copied first. Both ranges must be there.
pub(super) fn copy_elements(from: Object, start: usize, to: Object, at: usize, count: usize) {
    let (from, to) = (
        view(from).expect("a typed array"),
        view(to).expect("a typed array"),
    );
    if count == 0 {
        return;
    }
    let shared = is_shared(from.buffer) || is_shared(to.buffer);
    let (size, to_size) = (from.element.size(), to.element.size());
    assert!(start + count <= from.length && at + count <= to.length);
    // SAFETY: checked just now.
    let (source, target) = unsafe { (from.ptr.add(start * size), to.ptr.add(at * to_size)) };
    if same_bytes(from.element, to.element) {
        // SAFETY: checked above.
        return unsafe { move_bytes(source, target, count * size, shared) };
    }
    let overlaps = (source as usize) < target as usize + count * to_size
        && (target as usize) < source as usize + count * size;
    with_elem!(from.element, S => with_elem!(to.element, D => {
        if S::IS_BIGINT != D::IS_BIGINT {
            unreachable!("the caller compares content types");
        }
        if shared || overlaps {
            let values: Vec<D> =
                read::<S>(from, start..start + count).into_iter().map(convert).collect();
            write::<D>(to, at, &values);
        } else {
            // SAFETY: checked above; the ranges do not overlap.
            let (source, target) = unsafe {
                (elements::<S>(from, start..start + count), elements::<D>(to, at..at + count))
            };
            for (to, &from) in target.iter_mut().zip(source.iter()) {
                *to = convert(from);
            }
        }
    }));
}

/// Whether converting between two types never changes a byte.
fn same_bytes(from: Element, to: Element) -> bool {
    use Element::*;
    from == to
        || matches!(
            (from, to),
            (Int8, Uint8)
                | (Uint8, Int8)
                | (Uint8Clamped, Int8 | Uint8)
                | (Uint8, Uint8Clamped)
                | (Int16, Uint16)
                | (Uint16, Int16)
                | (Int32, Uint32)
                | (Uint32, Int32)
                | (BigInt64, BigUint64)
                | (BigUint64, BigInt64)
        )
}

/// A new typed array from a plain array that holds nothing but numbers;
/// `None` for any other.
pub(super) fn from_numbers(
    rt: &mut Runtime,
    proto: Object,
    element: Element,
    array: Object,
) -> Result<Option<Object>> {
    let count = array.elements().len();
    if element.is_bigint()
        || count != array.array_length() as usize
        || !array.elements().iter().all(|v| v.is_number())
    {
        return Ok(None);
    }
    rt.work(count)?;
    let new = rt.new_zeroed_array_with_proto(proto, element, count)?;
    store_numbers(new, 0, array.elements());
    Ok(Some(new))
}

/// Stores numbers in an array that has room for them.
fn store_numbers(o: Object, at: usize, numbers: &[Value]) {
    let view = view(o).expect("a typed array");
    assert!(at + numbers.len() <= view.length);
    with_elem!(view.element, T => {
        for (i, &number) in numbers.iter().enumerate() {
            // SAFETY: checked above.
            unsafe { T::from_value(number).store(view.ptr.add((at + i) * size_of::<T>())) };
        }
    })
}

/// The array's view if it still has elements, for after user code ran.
fn still_valid<'a>(rt: &mut Runtime, o: Object, method: &str) -> Result<&'a mut View> {
    let view = view(o).expect("a typed array");
    match view.current_length() {
        Some(_) => Ok(view),
        None => throw_out_of_bounds(rt, o, method),
    }
}

// ---------------------------------------------------------------------------
// Filling and moving

pub(super) fn fill(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, true, "fill")?;
    rt.work(length)?;
    let value = rt.to_element(element_of(o), args.get(0))?;
    let start = rt.relative_index(args.get(1), length as u64, 0)? as usize;
    let end = rt.relative_index(args.get(2), length as u64, length as u64)? as usize;
    let view = still_valid(rt, o, "fill")?;
    let end = end.min(view.length);
    if start < end {
        with_elem!(view.element, T => {
            let value = T::from_value(value);
            if is_shared(view.buffer) {
                for i in start..end {
                    // SAFETY: inside the view.
                    unsafe { value.store(view.ptr.add(i * size_of::<T>())) };
                }
            } else {
                // SAFETY: inside the view.
                unsafe { elements::<T>(view, start..end) }.fill(value);
            }
        });
    }
    Ok(o.into())
}

pub(super) fn copy_within(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, true, "copyWithin")?;
    rt.work(length)?;
    let target = rt.relative_index(args.get(0), length as u64, 0)? as usize;
    let start = rt.relative_index(args.get(1), length as u64, 0)? as usize;
    let end = rt.relative_index(args.get(2), length as u64, length as u64)? as usize;
    let count = end.saturating_sub(start).min(length - target);
    if count > 0 {
        let view = still_valid(rt, o, "copyWithin")?;
        let count = count
            .min(view.length.saturating_sub(start))
            .min(view.length.saturating_sub(target));
        if count > 0 {
            let size = view.element.size();
            // SAFETY: both ranges are inside the view.
            unsafe {
                let (from, to) = (view.ptr.add(start * size), view.ptr.add(target * size));
                move_bytes(from, to, count * size, is_shared(view.buffer));
            }
        }
    }
    Ok(o.into())
}

pub(super) fn reverse(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, true, "reverse")?;
    rt.work(length)?;
    let view = view(o).expect("validated");
    with_elem!(view.element, T => {
        if is_shared(view.buffer) {
            let mut values = read::<T>(view, 0..length);
            values.reverse();
            write(view, 0, &values);
        } else {
            // SAFETY: inside the view.
            unsafe { elements::<T>(view, 0..length) }.reverse();
        }
    });
    Ok(o.into())
}

pub(super) fn to_reversed(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, false, "toReversed")?;
    rt.work(length)?;
    let new = rt.new_zeroed_array(element_of(o), length)?;
    let (from, to) = (view(o).expect("validated"), view(new).expect("just made"));
    with_elem!(from.element, T => with_elements::<T, _>(from, 0..length, |from| {
        // SAFETY: a new array of the same type and length.
        let to = unsafe { elements::<T>(to, 0..length) };
        for (to, from) in to.iter_mut().zip(from.iter().rev()) {
            *to = *from;
        }
    }));
    Ok(new.into())
}

pub(super) fn slice(rt: &mut Runtime, args: &Args) -> Result {
    let (o, length) = validate(rt, args.this, false, "slice")?;
    rt.work(length)?;
    let start = rt.relative_index(args.get(0), length as u64, 0)? as usize;
    let end = rt.relative_index(args.get(1), length as u64, length as u64)? as usize;
    let count = end.saturating_sub(start);
    let new = species_create(rt, o, count, "slice")?;
    if count == 0 {
        return Ok(new.into());
    }
    // The constructor may have shrunk either.
    let from = still_valid(rt, o, "slice")?;
    let to = view(new).expect("validated");
    let to_length = to.current_length().unwrap_or(0);
    let count = count.min(from.length.saturating_sub(start)).min(to_length);
    if count == 0 {
        return Ok(new.into());
    }
    let size = from.element.size();
    // SAFETY: inside the view.
    let source = unsafe { from.ptr.add(start * size) };
    let (a, b) = (source as usize, to.ptr as usize);
    if from.element == to.element && a < b && b < a + count * size {
        // The specification copies upwards byte by byte, which shows when the
        // new array lies over the end of the source.
        for i in 0..count * size {
            // SAFETY: both ranges are inside their views.
            unsafe { u8::load(source.add(i)).store(to.ptr.add(i)) };
        }
    } else if from.element != to.element
        && a < b + count * to.element.size()
        && b < a + count * size
    {
        // One element after the other, for the same reason.
        for i in 0..count {
            let value = get_at(rt, o, start + i);
            set_at(rt, new, i, value)?;
        }
    } else {
        copy_elements(o, start, new, 0, count);
    }
    Ok(new.into())
}

pub(super) fn set(rt: &mut Runtime, args: &Args) -> Result {
    let Some(target) = args.this.as_object().filter(|&o| view(o).is_some()) else {
        return rt.throw_type("this is not a typed array.");
    };
    if crate::typed_array::is_immutable(view(target).expect("checked").buffer) {
        return super::array_buffer::throw_immutable(rt, "%TypedArray%.prototype.set");
    }
    let offset = rt.to_integer(args.get(1))?;
    if offset < 0.0 {
        return rt.throw_range("offset is out of bounds");
    }
    let target_length = still_valid(rt, target, "set")?.length;
    let fits = |count: u64| offset + count as f64 <= target_length as f64;
    let source = args.get(0);
    if let Some(source) = source.as_object().filter(|&o| view(o).is_some()) {
        let count = still_valid(rt, source, "set")?.length;
        if element_of(source).is_bigint() != element_of(target).is_bigint() {
            return throw_content_type(rt);
        }
        if !fits(count as u64) {
            return rt.throw_range("offset is out of bounds");
        }
        rt.work(count)?;
        copy_elements(source, 0, target, offset as usize, count);
        return Ok(Value::UNDEFINED);
    }
    let source = rt.to_object(source)?;
    let count = rt.length_of(source)?;
    if !fits(count) {
        return rt.throw_range("offset is out of bounds");
    }
    rt.work(count as usize)?;
    let offset = offset as usize;
    // The length may have changed under `length_of`, so look again.
    if source.is_array_kind()
        && source.elements().len() as u64 == count
        && !element_of(target).is_bigint()
        && source.elements().iter().all(|v| v.is_number())
        && length(target).is_some_and(|n| offset + count as usize <= n)
    {
        store_numbers(target, offset, source.elements());
        return Ok(Value::UNDEFINED);
    }
    for i in 0..count {
        let value = rt.get_index(source, i)?;
        set_at(rt, target, offset + i as usize, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn with(rt: &mut Runtime, args: &Args) -> Result {
    let (o, count) = validate(rt, args.this, false, "with")?;
    rt.work(count)?;
    let i = rt.to_integer(args.get(0))?;
    let i = if i < 0.0 { count as f64 + i } else { i };
    let element = element_of(o);
    let value = rt.to_element(element, args.get(1))?;
    let now = length(o).unwrap_or(0);
    if !(i >= 0.0 && i < now as f64) {
        return rt.throw_range("Invalid typed array index");
    }
    let new = rt.new_zeroed_array(element, count)?;
    let kept = count.min(now);
    copy_elements(o, 0, new, 0, kept);
    // Elements that are gone read as undefined.
    for i in kept..count {
        set_at(rt, new, i, Value::UNDEFINED)?;
    }
    if (i as usize) < count {
        set_at(rt, new, i as usize, value)?;
    }
    Ok(new.into())
}

// ---------------------------------------------------------------------------
// Sorting

fn comparator(rt: &mut Runtime, args: &Args) -> Result<Option<Value>> {
    let f = args.get(0);
    if f.is_undefined() {
        return Ok(None);
    }
    if !is_callable(f) {
        return rt.throw_type("The comparison function must be either a function or undefined");
    }
    Ok(Some(f))
}

pub(super) fn sort(rt: &mut Runtime, args: &Args) -> Result {
    let comparator = comparator(rt, args)?;
    let (o, count) = validate(rt, args.this, true, "sort")?;
    rt.work(count * count.checked_ilog2().unwrap_or(0) as usize)?;
    let from = view(o).expect("validated");
    with_elem!(from.element, T => {
        match comparator {
            None if !is_shared(from.buffer) => {
                // SAFETY: inside the view.
                sort_raw::<T>(unsafe { elements::<T>(from, 0..count) });
            }
            None => {
                let mut values = read::<T>(from, 0..count);
                sort_raw(&mut values);
                write(from, 0, &values);
            }
            Some(f) => {
                let mut values = read::<T>(from, 0..count);
                sort_with(rt, &mut values, f)?;
                let left = length(o).unwrap_or(0).min(count);
                write(view(o).expect("validated"), 0, &values[..left]);
            }
        }
    });
    Ok(o.into())
}

pub(super) fn to_sorted(rt: &mut Runtime, args: &Args) -> Result {
    let comparator = comparator(rt, args)?;
    let (o, count) = validate(rt, args.this, false, "toSorted")?;
    rt.work(count * count.checked_ilog2().unwrap_or(0) as usize)?;
    let new = rt.new_zeroed_array(element_of(o), count)?;
    copy_elements(o, 0, new, 0, count);
    let to = view(new).expect("just made");
    with_elem!(to.element, T => match comparator {
        // SAFETY: a new array of this type and length.
        None => sort_raw::<T>(unsafe { elements::<T>(to, 0..count) }),
        Some(f) => {
            let mut values = read::<T>(to, 0..count);
            sort_with(rt, &mut values, f)?;
            write(view(new).expect("just made"), 0, &values);
        }
    });
    Ok(new.into())
}

/// Sorts numerically: -0 before 0, NaN last.
fn sort_raw<T: Elem>(values: &mut [T]) {
    // More elements than this, and counting beats comparing.
    const MANY: usize = 1 << 12;
    if size_of::<T>() == 1 && values.len() > 64 {
        return count_sort::<T, 256>(values);
    }
    if size_of::<T>() == 2 && values.len() > MANY {
        return count_sort::<T, 65536>(values);
    }
    values.sort_unstable_by(|a, b| a.order(*b));
}

/// Counts how often each bit pattern occurs, for types of one or two bytes.
fn count_sort<T: Elem, const PATTERNS: usize>(values: &mut [T]) {
    debug_assert!(1 << (size_of::<T>() * 8) == PATTERNS);
    let pattern = |v: T| {
        // SAFETY: elements are plain integers or floats of the size tested.
        unsafe {
            if size_of::<T>() == 1 {
                std::mem::transmute_copy::<T, u8>(&v) as usize
            } else {
                std::mem::transmute_copy::<T, u16>(&v) as usize
            }
        }
    };
    let mut counts = vec![0usize; PATTERNS];
    values.iter().for_each(|&v| counts[pattern(v)] += 1);
    let mut order: Vec<T> = (0..PATTERNS)
        .filter(|&p| counts[p] > 0)
        // SAFETY: as above; every pattern is a valid element.
        .map(|p| unsafe {
            if size_of::<T>() == 1 {
                std::mem::transmute_copy::<u8, T>(&(p as u8))
            } else {
                std::mem::transmute_copy::<u16, T>(&(p as u16))
            }
        })
        .collect();
    order.sort_unstable_by(|a, b| a.order(*b));
    let mut at = 0;
    for value in order {
        let count = counts[pattern(value)];
        values[at..at + count].fill(value);
        at += count;
    }
}

/// A stable sort with a comparison function, which may do anything.
fn sort_with<T: Elem>(rt: &mut Runtime, values: &mut [T], f: Value) -> Result<()> {
    if let Some(ascending) = subtracts(rt, f)
        && !T::IS_BIGINT
        && !(T::IS_FLOAT && values.iter().any(|v| v.to_f64().is_nan()))
    {
        // `(a, b) => a - b` need not be called. It takes 0 and -0 for equal,
        // so those must keep their order.
        if T::IS_FLOAT {
            let order = |a: &T, b: &T| a.to_f64().partial_cmp(&b.to_f64()).expect("no NaN");
            // Equal infinities differ by NaN, which counts as 0 as well.
            if ascending {
                values.sort_by(order)
            } else {
                values.sort_by(|a, b| order(b, a))
            }
        } else {
            sort_raw(values);
            if !ascending {
                values.reverse();
            }
        }
        return Ok(());
    }
    let mut list = List::with_capacity(rt, values.len());
    for &value in values.iter() {
        let value = value.to_value(rt);
        list.push(rt, value);
    }
    let compare = Caller::new(f);
    merge_sort(rt, &mut list, values.len(), |rt, a, b| {
        let order = compare.call(rt, Value::UNDEFINED, [a, b])?;
        if order.is_int() {
            Ok(order.as_int() < 0)
        } else {
            Ok(rt.to_number(order)? < 0.0)
        }
    })?;
    values
        .iter_mut()
        .zip(list.iter())
        .for_each(|(to, &value)| *to = T::from_value(value));
    Ok(())
}

// ---------------------------------------------------------------------------
// Searching

/// The element equal to `value`, if the type has one. NaN gives itself.
fn exact<T: Elem>(rt: &mut Runtime, value: Value) -> Option<T> {
    if value.is_number() == T::IS_BIGINT || !(value.is_number() || value.is_bigint()) {
        return None;
    }
    let element = T::from_value(value);
    let back = element.to_value(rt);
    crate::convert::same_value_zero(back, value)
        .then_some(element)
        .or_else(|| {
            let is_nan = value.is_number() && value.as_number().is_nan();
            (T::IS_FLOAT && is_nan).then_some(element)
        })
}

/// Elements compared at once. The compiler turns the inner loops into vector
/// compares.
const CHUNK: usize = 32;

#[inline(always)]
fn position<T: Copy>(values: &[T], is_it: impl Fn(T) -> bool) -> Option<usize> {
    let mut base = 0;
    for chunk in values.as_chunks::<CHUNK>().0 {
        if chunk.iter().fold(false, |found, &v| found | is_it(v)) {
            break;
        }
        base += CHUNK;
    }
    values[base..]
        .iter()
        .position(|&v| is_it(v))
        .map(|i| base + i)
}
#[inline(always)]
fn last_position<T: Copy>(values: &[T], is_it: impl Fn(T) -> bool) -> Option<usize> {
    let mut end = values.len();
    for chunk in values.as_rchunks::<CHUNK>().1.iter().rev() {
        if chunk.iter().fold(false, |found, &v| found | is_it(v)) {
            break;
        }
        end -= CHUNK;
    }
    values[..end].iter().rposition(|&v| is_it(v))
}

pub(super) fn includes(rt: &mut Runtime, args: &Args) -> Result {
    let (o, count) = validate(rt, args.this, false, "includes")?;
    rt.work(count)?;
    if count == 0 {
        return Ok(Value::FALSE);
    }
    let start = rt.relative_index(args.get(1), count as u64, 0)? as usize;
    let now = length(o).unwrap_or(0).min(count);
    let wanted = args.get(0);
    if wanted.is_undefined() {
        // Elements that are gone read as undefined.
        return Ok((start.max(now) < count).into());
    }
    if start >= now {
        return Ok(Value::FALSE);
    }
    let view = view(o).expect("validated");
    let found = with_elem!(view.element, T => match exact::<T>(rt, wanted) {
        None => false,
        Some(wanted) => with_elements::<T, _>(view, start..now, |values| {
            // Only NaN differs from itself.
            #[allow(clippy::eq_op)]
            if wanted != wanted {
                position(values, |v| v != v).is_some()
            } else {
                position(values, |v| v == wanted).is_some()
            }
        }),
    });
    Ok(found.into())
}

pub(super) fn index_of(rt: &mut Runtime, args: &Args) -> Result {
    let (o, count) = validate(rt, args.this, false, "indexOf")?;
    rt.work(count)?;
    if count == 0 {
        return Ok(Value::int(-1));
    }
    let start = rt.relative_index(args.get(1), count as u64, 0)? as usize;
    let now = length(o).unwrap_or(0).min(count);
    if start >= now {
        return Ok(Value::int(-1));
    }
    let view = view(o).expect("validated");
    let found = with_elem!(view.element, T => match exact::<T>(rt, args.get(0)) {
        None => None,
        Some(wanted) => {
            with_elements::<T, _>(view, start..now, |values| position(values, |v| v == wanted))
        }
    });
    Ok(found.map_or(Value::int(-1), |i| (start + i).into()))
}

pub(super) fn last_index_of(rt: &mut Runtime, args: &Args) -> Result {
    let (o, count) = validate(rt, args.this, false, "lastIndexOf")?;
    rt.work(count)?;
    if count == 0 {
        return Ok(Value::int(-1));
    }
    let from = if args.len() > 1 {
        rt.to_integer(args.get(1))?
    } else {
        count as f64 - 1.0
    };
    let from = if from < 0.0 {
        count as f64 + from
    } else {
        from.min(count as f64 - 1.0)
    };
    if from < 0.0 {
        return Ok(Value::int(-1));
    }
    let end = (from as usize + 1).min(length(o).unwrap_or(0));
    let view = view(o).expect("validated");
    let found = with_elem!(view.element, T => match exact::<T>(rt, args.get(0)) {
        None => None,
        Some(wanted) => {
            with_elements::<T, _>(view, 0..end, |values| last_position(values, |v| v == wanted))
        }
    });
    Ok(found.map_or(Value::int(-1), Value::from))
}

// ---------------------------------------------------------------------------
// Text

pub(super) fn check_string_length(rt: &mut Runtime, length: usize) -> Result<()> {
    if length > MAX_LENGTH {
        rt.throw_range("Invalid string length")
    } else {
        Ok(())
    }
}

pub(super) fn join(rt: &mut Runtime, args: &Args) -> Result {
    let (o, count) = validate(rt, args.this, false, "join")?;
    rt.work(count)?;
    let separator = match args.get(0) {
        Value::UNDEFINED => rt.new_string(","),
        value => rt.to_string(value)?,
    };
    // Elements that are gone since are undefined, so nothing.
    let now = length(o).unwrap_or(0).min(count);
    let view = view(o).expect("validated");
    let mut out = StringBuilder::new();
    let mut buffer = opon_num::format::NumberBuffer::new();
    let mut digits = Vec::new();
    with_elem!(view.element, T => for i in 0..now {
        if i > 0 {
            out.push_text(separator.text());
        }
        // SAFETY: inside the view.
        let value = unsafe { T::load(view.ptr.add(i * size_of::<T>())) };
        if T::IS_BIGINT {
            let value = value.to_value(rt);
            digits.clear();
            opon_num::bigint::write_text(crate::bigint::int(value), 10, &mut digits);
            out.push_text(crate::string::Text::Latin1(&digits));
        } else {
            out.push_str(buffer.format(value.to_f64()));
        }
        check_string_length(rt, out.len())?;
    });
    for _ in now.max(1)..count {
        out.push_text(separator.text());
        check_string_length(rt, out.len())?;
    }
    Ok(out.finish(rt).into())
}

/// How elements are ordered, for tests of the raw sort.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::elem::Clamped;
    use std::cmp::Ordering;

    #[test]
    fn sorts_floats_like_the_specification() {
        let mut v = [
            1.0,
            f64::NAN,
            -0.0,
            0.0,
            -1.0,
            -f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            -0.0,
        ];
        sort_raw(&mut v);
        let shown: Vec<String> = v.iter().map(|x| format!("{:?}", x)).collect();
        assert_eq!(
            shown[..7],
            ["-inf", "-1.0", "-0.0", "-0.0", "0.0", "1.0", "inf"]
        );
        assert!(v[7].is_nan() && v[8].is_nan());
    }

    #[test]
    fn counting_agrees_with_comparing() {
        let mut state = 1u32;
        let mut next = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            state >> 13
        };
        let mut a: Vec<i16> = (0..5000).map(|_| next() as i16).collect();
        let mut b = a.clone();
        b.sort_unstable();
        sort_raw(&mut a);
        assert!(a == b);
        let mut c: Vec<Clamped> = (0..100).map(|_| Clamped(next() as u8)).collect();
        sort_raw(&mut c);
        assert!(c.is_sorted_by(|a, b| a.order(*b) != Ordering::Greater));
    }

    #[test]
    fn finds_first_and_last() {
        let mut v = vec![0u8; 1000];
        (v[70], v[700]) = (1, 1);
        assert_eq!(position(&v, |x| x == 1), Some(70));
        assert_eq!(last_position(&v, |x| x == 1), Some(700));
        assert_eq!(position(&v, |x| x == 2), None);
        assert_eq!(last_position(&v, |x| x == 2), None);
    }
}
