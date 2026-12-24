//! Methods that change the array they are called on, except `sort`.

use super::{
    MAX_LENGTH, create, dense_get, get, get_present, has_default_species, is_packed_mutable,
    is_plain_mutable, number, set_length, species_create, this_object,
};
use crate::function::Args;
use crate::object::{MAX_ELEMENTS, Object};
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::value::Value;

/// Which function of these compiled code knows.
pub(crate) fn identify(f: crate::function::NativeFn) -> Option<crate::native::Builtin> {
    use crate::native::Builtin;
    let known: [(crate::function::NativeFn, Builtin); 3] = [
        (push, Builtin::Push),
        (pop, Builtin::Pop),
        (super::search::at, Builtin::ArrayAt),
    ];
    known
        .into_iter()
        .find(|k| std::ptr::fn_addr_eq(f, k.0))
        .map(|k| k.1)
}

pub(super) fn init(rt: &mut Runtime, proto: Object) {
    rt.define_methods(
        proto,
        &[
            ("copyWithin", 2, copy_within),
            ("fill", 1, fill),
            ("pop", 0, pop),
            ("push", 1, push),
            ("reverse", 0, reverse),
            ("shift", 0, shift),
            ("splice", 2, splice),
            ("unshift", 1, unshift),
        ],
    );
}

/// Past this many elements it pays not to move them all.
const LONG: usize = 32;

fn push(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(o) = args.this.as_object()
        && is_plain_mutable(rt, o)
        && o.array_length() as usize + args.len() <= MAX_ELEMENTS
    {
        let length = o.array_length();
        if o.elements().len() == length as usize {
            args.list
                .iter()
                .for_each(|&value| rt.push_element(o, value));
        } else {
            for (i, &value) in args.list.iter().enumerate() {
                rt.put_element(o, length + i as u32, value, attr::ALL);
            }
        }
        let length = length + args.len() as u32;
        o.set_array_length(length);
        return Ok(length.into());
    }
    let o = this_object(rt, args, "push")?;
    let length = rt.length_of(o)?;
    if length + args.len() as u64 > MAX_LENGTH {
        return rt.throw_type("Pushing elements past 2^53-1 is not allowed");
    }
    for (i, &value) in args.list.iter().enumerate() {
        rt.set_index(o, length + i as u64, value)?;
    }
    let length = length + args.len() as u64;
    set_length(rt, o, length)?;
    Ok(number(length))
}

fn pop(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(o) = args.this.as_object()
        && is_plain_mutable(rt, o)
    {
        let length = o.array_length() as usize;
        let Some(last) = length.checked_sub(1) else {
            return Ok(Value::UNDEFINED);
        };
        let value = o.dense(last as u32).unwrap_or(Value::UNDEFINED);
        o.truncate_dense(last);
        o.set_array_length(last as u32);
        return Ok(value);
    }
    let o = this_object(rt, args, "pop")?;
    let length = rt.length_of(o)?;
    if length == 0 {
        set_length(rt, o, 0)?;
        return Ok(Value::UNDEFINED);
    }
    let value = get(rt, o, length - 1)?;
    let key = rt.index_key(length - 1);
    rt.delete_or_throw(o, key)?;
    set_length(rt, o, length - 1)?;
    Ok(value)
}

/// Moves the element at `from`, or the hole there, to `to`.
fn move_element(rt: &mut Runtime, o: Object, from: u64, to: u64) -> Result<()> {
    match get_present(rt, o, from)? {
        Some(value) => rt.set_index(o, to, value),
        None => {
            let key = rt.index_key(to);
            rt.delete_or_throw(o, key)
        }
    }
}

fn shift(rt: &mut Runtime, args: &Args) -> Result {
    if let Some(o) = args.this.as_object()
        && is_plain_mutable(rt, o)
    {
        let length = o.array_length();
        if length == 0 {
            return Ok(Value::UNDEFINED);
        }
        let elements = o.elements_mut();
        let first = elements.first().copied().unwrap_or(Value::EMPTY);
        if elements.len() > LONG {
            // A queue: move the start instead of the elements.
            o.trim_front();
        } else if !elements.is_empty() {
            elements.copy_within(1.., 0);
            o.truncate_dense(elements.len() - 1);
        }
        o.set_array_length(length - 1);
        return Ok(if first.is_empty() {
            Value::UNDEFINED
        } else {
            first
        });
    }
    let o = this_object(rt, args, "shift")?;
    let length = rt.length_of(o)?;
    if length == 0 {
        set_length(rt, o, 0)?;
        return Ok(Value::UNDEFINED);
    }
    let first = get(rt, o, 0)?;
    for k in 1..length {
        move_element(rt, o, k, k - 1)?;
    }
    let key = rt.index_key(length - 1);
    rt.delete_or_throw(o, key)?;
    set_length(rt, o, length - 1)?;
    Ok(first)
}

fn unshift(rt: &mut Runtime, args: &Args) -> Result {
    let count = args.len();
    if let Some(o) = args.this.as_object()
        && is_packed_mutable(rt, o)
        && o.elements().len() + count <= MAX_ELEMENTS
    {
        rt.insert_front(o, args.list);
        let length = o.array_length() + count as u32;
        o.set_array_length(length);
        return Ok(length.into());
    }
    let o = this_object(rt, args, "unshift")?;
    let length = rt.length_of(o)?;
    let count = count as u64;
    if count > 0 {
        if length + count > MAX_LENGTH {
            return rt.throw_type("Unshifting elements past 2^53-1 is not allowed");
        }
        for k in (0..length).rev() {
            move_element(rt, o, k, k + count)?;
        }
        for (i, &value) in args.list.iter().enumerate() {
            rt.set_index(o, i as u64, value)?;
        }
    }
    set_length(rt, o, length + count)?;
    Ok(number(length + count))
}

fn splice(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "splice")?;
    let length = rt.length_of(o)?;
    let start = rt.relative_index(args.get(0), length, 0)?;
    let inserted = args.list.get(2..).unwrap_or(&[]);
    let deleted = match args.len() {
        0 => 0,
        1 => length - start,
        _ => rt
            .to_integer(args.get(1))?
            .clamp(0.0, (length - start) as f64) as u64,
    };
    let added = inserted.len() as u64;
    if length + added - deleted > MAX_LENGTH {
        return rt.throw_type("Splicing elements past 2^53-1 is not allowed");
    }
    // The conversions above may have changed the array.
    if is_packed_mutable(rt, o)
        && o.array_length() as u64 == length
        && has_default_species(rt, o)
        && (length + added) < MAX_ELEMENTS as u64
    {
        let (start, deleted) = (start as usize, deleted as usize);
        let removed = rt.new_array_from(&o.elements()[start..start + deleted]);
        if inserted.is_empty() && start == 0 && deleted == 0 {
            return Ok(removed.into());
        }
        let tail = start + deleted..length as usize;
        rt.work(tail.len() + deleted)?;
        let new_length = length as usize + inserted.len() - deleted;
        if inserted.len() > deleted {
            for _ in length as usize..new_length {
                rt.push_element(o, Value::UNDEFINED);
            }
        }
        let elements = o.elements_mut();
        elements.copy_within(tail, start + inserted.len());
        elements[start..start + inserted.len()].copy_from_slice(inserted);
        o.truncate_dense(new_length);
        o.set_array_length(new_length as u32);
        return Ok(removed.into());
    }
    let removed = species_create(rt, o, deleted)?;
    for k in 0..deleted {
        if let Some(value) = get_present(rt, o, start + k)? {
            create(rt, removed, k, value)?;
        }
    }
    set_length(rt, removed, deleted)?;
    if added < deleted {
        for k in start..length - deleted {
            move_element(rt, o, k + deleted, k + added)?;
        }
        for k in (length - deleted + added..length).rev() {
            let key = rt.index_key(k);
            rt.delete_or_throw(o, key)?;
        }
    } else if added > deleted {
        for k in (start..length - deleted).rev() {
            move_element(rt, o, k + deleted, k + added)?;
        }
    }
    for (i, &value) in inserted.iter().enumerate() {
        rt.set_index(o, start + i as u64, value)?;
    }
    set_length(rt, o, length - deleted + added)?;
    Ok(removed.into())
}

fn reverse(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "reverse")?;
    if is_packed_mutable(rt, o) {
        rt.work(o.elements().len())?;
        o.elements_mut().reverse();
        return Ok(o.into());
    }
    let length = rt.length_of(o)?;
    if o.is_array_kind()
        && !rt.indexed_prototypes
        && let Some(map) = o.sparse()
        && map.iter().all(|e| e.attrs == attr::ALL)
    {
        // Nothing but holes, mostly: no need to visit them.
        map.reverse_keys(|k| length as u32 - 1 - k);
        return Ok(o.into());
    }
    for lower in 0..length / 2 {
        let upper = length - 1 - lower;
        let low = get_present(rt, o, lower)?;
        let high = get_present(rt, o, upper)?;
        match (low, high) {
            (Some(low), Some(high)) => {
                rt.set_index(o, lower, high)?;
                rt.set_index(o, upper, low)?;
            }
            (None, Some(high)) => {
                rt.set_index(o, lower, high)?;
                let key = rt.index_key(upper);
                rt.delete_or_throw(o, key)?;
            }
            (Some(low), None) => {
                let key = rt.index_key(lower);
                rt.delete_or_throw(o, key)?;
                rt.set_index(o, upper, low)?;
            }
            (None, None) => {}
        }
    }
    Ok(o.into())
}

fn fill(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "fill")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    let value = args.get(0);
    let mut k = rt.relative_index(args.get(1), length, 0)?;
    let end = rt.relative_index(args.get(2), length, length)?;
    if k < end
        && is_plain_mutable(rt, o)
        && o.array_length() as u64 == length
        && end <= MAX_ELEMENTS as u64
        && k <= o.elements().len() as u64
    {
        let (start, end) = (k as usize, end as usize);
        rt.reserve_elements(o, end);
        rt.check_memory()?;
        let inside = end.min(o.elements().len());
        o.elements_mut()[start..inside].fill(value);
        rt.push_repeated(o, value, end - inside);
        return Ok(o.into());
    }
    while k < end {
        rt.tick()?;
        rt.set_index(o, k, value)?;
        k += 1;
    }
    Ok(o.into())
}

fn copy_within(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "copyWithin")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    let to = rt.relative_index(args.get(0), length, 0)?;
    let from = rt.relative_index(args.get(1), length, 0)?;
    let end = rt.relative_index(args.get(2), length, length)?;
    let count = end.saturating_sub(from).min(length - to);
    if is_packed_mutable(rt, o) && o.array_length() as u64 == length {
        let (from, count) = (from as usize, count as usize);
        o.elements_mut()
            .copy_within(from..from + count, to as usize);
        return Ok(o.into());
    }
    let down = from < to && to < from + count;
    for i in 0..count {
        let i = if down { count - 1 - i } else { i };
        // Spelled out for the common case of a plain element.
        match dense_get(o, from + i) {
            Some(value) => rt.set_index(o, to + i, value)?,
            None => move_element(rt, o, from + i, to + i)?,
        }
    }
    Ok(o.into())
}
