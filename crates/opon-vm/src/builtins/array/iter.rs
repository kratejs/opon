//! `keys`, `values`, `entries` and `%ArrayIteratorPrototype%`.

use super::{get, number, this_object};
use crate::cell::Kind;
use crate::function::Args;
use crate::heap::Marker;
use crate::object::{Data, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::typed_array;
use crate::value::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrayIterKind {
    Keys,
    Values,
    Entries,
}

pub(crate) struct ArrayIterator {
    /// Undefined once the iterator is done.
    target: Value,
    next: u64,
    kind: ArrayIterKind,
}
impl NativeData for ArrayIterator {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.target);
    }
}

pub(super) fn init(rt: &mut Runtime, proto: Object) {
    rt.define_methods(proto, &[("entries", 0, entries), ("keys", 0, keys)]);
    let values = rt.define_method_fn(proto, "values", 0, values, 0);
    rt.realm.set(Intrinsic::ArrayValues, values);
    let key = PropertyKey::symbol(rt.symbols.iterator);
    rt.put_own(proto, key, values.into(), attr::HIDDEN);
}

pub(crate) fn init_iterator(rt: &mut Runtime) {
    let which = Intrinsic::ArrayIteratorPrototype;
    let iterator = rt.new_prototype(which, Intrinsic::IteratorPrototype, 2);
    let next = rt.define_method_fn(iterator, "next", 0, next, 0);
    rt.realm.set(Intrinsic::ArrayIteratorNext, next);
    rt.define_tag(iterator, "Array Iterator");
}

impl Runtime {
    /// `CreateArrayIterator`
    pub(crate) fn new_array_iterator(&mut self, target: Object, kind: ArrayIterKind) -> Object {
        let proto = self.intrinsic(Intrinsic::ArrayIteratorPrototype);
        self.new_native(
            Some(proto),
            ArrayIterator {
                target: target.into(),
                next: 0,
                kind,
            },
        )
    }
}

fn keys(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "keys")?;
    Ok(rt.new_array_iterator(o, ArrayIterKind::Keys).into())
}
fn values(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "values")?;
    Ok(rt.new_array_iterator(o, ArrayIterKind::Values).into())
}
fn entries(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "entries")?;
    Ok(rt.new_array_iterator(o, ArrayIterKind::Entries).into())
}

/// Moves an array iterator on: `None` when it is done.
pub(crate) fn step(rt: &mut Runtime, iterator: Object) -> Option<Result<Option<Value>>> {
    iterator
        .data::<ArrayIterator>()
        .map(|data| step_data(rt, data))
}
fn step_data(rt: &mut Runtime, mut data: Data<ArrayIterator>) -> Result<Option<Value>> {
    let Some(target) = data.target.as_object() else {
        return Ok(None);
    };
    let (index, kind) = (data.next, data.kind);
    if kind == ArrayIterKind::Values
        && let Ok(i) = u32::try_from(index)
        && let Some(value) = typed_array::get_number(target, i)
    {
        data.next = index + 1;
        return Ok(Some(value));
    }
    let length = if target.kind() == Kind::TypedArray {
        match typed_array::length(target) {
            Some(length) => length as u64,
            None => {
                return rt.throw_type(
                    "Cannot perform %ArrayIteratorPrototype%.next on a detached ArrayBuffer",
                );
            }
        }
    } else {
        rt.length_of(target)?
    };
    if index >= length {
        data.target = Value::UNDEFINED;
        return Ok(None);
    }
    data.next = index + 1;
    Ok(Some(match kind {
        ArrayIterKind::Keys => number(index),
        ArrayIterKind::Values => get(rt, target, index)?,
        ArrayIterKind::Entries => {
            let value = get(rt, target, index)?;
            rt.new_array_from(&[number(index), value]).into()
        }
    }))
}

/// Moves an array iterator on that gives entries or, without `pairs`, single
/// values, which then are in the first place. The outer `None` means that it is
/// no such iterator, or not one of a plain array, and nothing was done.
#[inline]
pub(crate) fn step_parts(
    rt: &Runtime,
    iterator: Object,
    pairs: bool,
) -> Option<Option<[Value; 2]>> {
    let mut data = iterator.data::<ArrayIterator>()?;
    if (data.kind == ArrayIterKind::Entries) != pairs {
        return None;
    }
    let Some(array) = data.target.as_object() else {
        return Some(None);
    };
    let at = data.next;
    if !super::is_dense(rt, array) {
        return None;
    }
    if at >= array.array_length() as u64 {
        data.target = Value::UNDEFINED;
        return Some(None);
    }
    let value = array.elements().get(at as usize).copied();
    let value = value.filter(|v| !v.is_empty()).unwrap_or(Value::UNDEFINED);
    data.next = at + 1;
    Some(Some(match data.kind {
        ArrayIterKind::Values => [value, value],
        _ => [number(at), value],
    }))
}

fn next(rt: &mut Runtime, args: &Args) -> Result {
    let Some(data) = args
        .this
        .as_object()
        .and_then(Object::data::<ArrayIterator>)
    else {
        let what = rt.describe(args.this);
        return rt.throw_type(&format!(
            "Method Array Iterator.prototype.next called on incompatible receiver {what}"
        ));
    };
    let value = step_data(rt, data)?;
    Ok(rt
        .iter_result(value.unwrap_or(Value::UNDEFINED), value.is_none())
        .into())
}
