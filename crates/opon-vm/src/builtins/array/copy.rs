//! Methods that make a changed copy: `concat`, `slice`, `with`, `toReversed`
//! and `toSpliced`.

use super::{
    MAX_LENGTH, array_create, create, get, get_present, has_default_species, is_dense, number,
    set_length, skip_holes, species_create, this_object,
};
use crate::convert::to_boolean;
use crate::function::Args;
use crate::object::{MAX_ELEMENTS, Object};
use crate::runtime::{Result, Runtime};
use crate::symbol::PropertyKey;
use crate::value::Value;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 2] = {
    use crate::simple::Simple;
    [
        (slice, Simple::PlainArray),
        (to_reversed, Simple::PlainArray),
    ]
};

pub(super) fn init(rt: &mut Runtime, proto: Object) {
    rt.define_methods(
        proto,
        &[
            ("concat", 1, concat),
            ("slice", 2, slice),
            ("toReversed", 0, to_reversed),
            ("toSpliced", 2, to_spliced),
            ("with", 2, with),
        ],
    );
}

/// `IsConcatSpreadable`
fn is_spreadable(rt: &mut Runtime, value: Value) -> Result<Option<Object>> {
    let Some(o) = value.as_object() else {
        return Ok(None);
    };
    let spreadable = rt.get(o, PropertyKey::symbol(rt.symbols.is_concat_spreadable))?;
    let spread = if spreadable.is_undefined() {
        rt.is_array(value)?
    } else {
        to_boolean(spreadable)
    };
    Ok(spread.then_some(o))
}

fn concat(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "concat")?;
    let out = species_create(rt, o, 0)?;
    let mut n = 0;
    for value in std::iter::once(o.into()).chain(args.list.iter().copied()) {
        let Some(item) = is_spreadable(rt, value)? else {
            if n >= MAX_LENGTH {
                return rt.throw_type("Concatenating elements past 2^53-1 is not allowed");
            }
            create(rt, out, n, value)?;
            n += 1;
            continue;
        };
        let length = rt.length_of(item)?;
        rt.work(length as usize)?;
        if n + length > MAX_LENGTH {
            return rt.throw_type("Concatenating elements past 2^53-1 is not allowed");
        }
        // Holes stay holes, so the elements can go over as they are.
        if is_dense(rt, item)
            && super::is_plain_mutable(rt, out)
            && item != out
            && out.elements().len() as u64 == n
            && n + length <= MAX_ELEMENTS as u64
        {
            rt.extend_elements(out, item.elements());
            rt.check_memory()?;
        } else {
            let mut k = 0;
            while k < length {
                match get_present(rt, item, k)? {
                    Some(value) => {
                        create(rt, out, n + k, value)?;
                        k += 1;
                    }
                    None => k = skip_holes(rt, item, k + 1, length),
                }
            }
        }
        n += length;
    }
    set_length(rt, out, n)?;
    Ok(out.into())
}

fn slice(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "slice")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    let mut k = rt.relative_index(args.get(0), length, 0)?;
    let end = rt.relative_index(args.get(1), length, length)?;
    let count = end.saturating_sub(k);
    if is_dense(rt, o) && has_default_species(rt, o) {
        // The conversions may have shortened the array: what is gone is holes.
        let elements = o.elements();
        let until = elements.len().min(end as usize);
        let out = rt.new_array_from(elements.get(k as usize..until).unwrap_or(&[]));
        out.set_array_length(count as u32);
        return Ok(out.into());
    }
    let out = species_create(rt, o, count)?;
    let start = k;
    while k < end {
        match get_present(rt, o, k)? {
            Some(value) => {
                create(rt, out, k - start, value)?;
                k += 1;
            }
            None => k = skip_holes(rt, o, k + 1, end),
        }
    }
    set_length(rt, out, count)?;
    Ok(out.into())
}

/// A copy of elements `0..length` with holes filled in, or `None` if that
/// takes more than copying.
fn filled_copy(rt: &mut Runtime, o: Object, length: u64) -> Option<Object> {
    if !is_dense(rt, o) || o.elements().len() as u64 != length {
        return None;
    }
    let out = rt.new_array_from(o.elements());
    for value in out.elements_mut().iter_mut().filter(|v| v.is_empty()) {
        *value = Value::UNDEFINED;
    }
    Some(out)
}

fn to_reversed(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "toReversed")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    if let Some(out) = filled_copy(rt, o, length) {
        out.elements_mut().reverse();
        return Ok(out.into());
    }
    let out = array_create(rt, length, None)?;
    for k in 0..length {
        let value = get(rt, o, length - 1 - k)?;
        create(rt, out, k, value)?;
    }
    Ok(out.into())
}

fn with(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "with")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    let relative = rt.to_integer(args.get(0))?;
    let index = if relative >= 0.0 {
        relative
    } else {
        length as f64 + relative
    };
    if index < 0.0 || index >= length as f64 {
        return rt.throw_range("Invalid index");
    }
    let index = index as u64;
    if let Some(out) = filled_copy(rt, o, length) {
        out.elements_mut()[index as usize] = args.get(1);
        return Ok(out.into());
    }
    let out = array_create(rt, length, None)?;
    for k in 0..length {
        let value = if k == index {
            args.get(1)
        } else {
            get(rt, o, k)?
        };
        create(rt, out, k, value)?;
    }
    Ok(out.into())
}

fn to_spliced(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "toSpliced")?;
    let length = rt.length_of(o)?;
    rt.work(length as usize)?;
    let start = rt.relative_index(args.get(0), length, 0)?;
    let inserted = args.list.get(2..).unwrap_or(&[]);
    let skipped = match args.len() {
        0 => 0,
        1 => length - start,
        _ => rt
            .to_integer(args.get(1))?
            .clamp(0.0, (length - start) as f64) as u64,
    };
    let new_length = length + inserted.len() as u64 - skipped;
    if new_length > MAX_LENGTH {
        return rt.throw_type("Array length exceeds 2^53-1");
    }
    // The conversions may have changed the array.
    if is_dense(rt, o) && o.elements().len() as u64 == length && new_length <= MAX_ELEMENTS as u64 {
        let (start, rest) = (start as usize, (start + skipped) as usize);
        let out = rt.new_array_with_room(new_length as usize);
        rt.extend_elements(out, &o.elements()[..start]);
        rt.extend_elements(out, inserted);
        rt.extend_elements(out, &o.elements()[rest..]);
        for value in out.elements_mut().iter_mut().filter(|v| v.is_empty()) {
            *value = Value::UNDEFINED;
        }
        rt.check_memory()?;
        return Ok(out.into());
    }
    let out = array_create(rt, new_length, None)?;
    let mut to = 0;
    for k in 0..start {
        let value = get(rt, o, k)?;
        create(rt, out, to, value)?;
        to += 1;
    }
    for &value in inserted {
        create(rt, out, to, value)?;
        to += 1;
    }
    for k in start + skipped..length {
        let value = get(rt, o, k)?;
        create(rt, out, to, value)?;
        to += 1;
    }
    debug_assert_eq!(number(to), number(new_length));
    Ok(out.into())
}
