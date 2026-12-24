//! `union`, `intersection` and the other methods that combine two sets.

use super::table::{Cursor, Table};
use super::{SetData, note, this_set};
use crate::convert::to_boolean;
use crate::function::{Args, is_callable};
use crate::iterate::IteratorRecord;
use crate::object::{Data, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::value::Value;

pub(super) fn init(rt: &mut Runtime, proto: Object) {
    rt.define_methods(
        proto,
        &[
            ("difference", 1, difference),
            ("intersection", 1, intersection),
            ("isDisjointFrom", 1, is_disjoint_from),
            ("isSubsetOf", 1, is_subset_of),
            ("isSupersetOf", 1, is_superset_of),
            ("symmetricDifference", 1, symmetric_difference),
            ("union", 1, union),
        ],
    );
}

/// `Set Record`: the other operand, which only has to look like a set.
struct Other {
    object: Object,
    size: f64,
    has: Value,
    keys: Value,
}

impl Other {
    /// `GetSetRecord`
    fn new(rt: &mut Runtime, value: Value) -> Result<Other> {
        let Some(object) = value.as_object() else {
            let what = rt.describe(value);
            return rt.throw_type(&format!("{what} is not an object"));
        };
        let size = rt.get(object, rt.names.size)?;
        let size = rt.to_number(size)?;
        if size.is_nan() {
            return rt.throw_type("The 'size' property must be a number");
        }
        let size = size.trunc();
        if size < 0.0 {
            return rt.throw_range(&format!("'{size}' is an invalid size"));
        }
        let has = rt.get(object, rt.names.has)?;
        if !is_callable(has) {
            return rt.throw_type("The 'has' property must be a function");
        }
        let keys = rt.get(object, rt.names.keys)?;
        if !is_callable(keys) {
            return rt.throw_type("The 'keys' property must be a function");
        }
        Ok(Other {
            object,
            size,
            has,
            keys,
        })
    }
    fn has(&self, rt: &mut Runtime, value: Value) -> Result<bool> {
        Ok(to_boolean(rt.call(
            self.has,
            self.object.into(),
            &[value],
        )?))
    }
    fn keys(&self, rt: &mut Runtime) -> Result<IteratorRecord> {
        let iterator = rt.call(self.keys, self.object.into(), &[])?;
        match iterator.as_object() {
            Some(iterator) => rt.iterator_direct(iterator),
            None => rt.throw_type("The 'keys' method must return an object"),
        }
    }
}

fn new_set(rt: &mut Runtime) -> (Object, Data<SetData>) {
    let proto = rt.intrinsic(Intrinsic::SetPrototype);
    let set = rt.new_native(Some(proto), SetData(Table::new()));
    (set, set.data().expect("just made"))
}
fn copy_of(rt: &mut Runtime, from: Data<SetData>) -> (Object, Data<SetData>) {
    let (set, mut data) = new_set(rt);
    for entry in from.0.iter() {
        let grown = data.0.add(entry.key, ());
        note(rt, grown);
    }
    (set, data)
}

/// Calls `f` with the values of a set, which may change meanwhile, until it
/// returns false.
fn visit(
    rt: &mut Runtime,
    set: Data<SetData>,
    mut f: impl FnMut(&mut Runtime, Value) -> Result<bool>,
) -> Result<()> {
    let mut cursor = Cursor::new(&set.0);
    while let Some((value, ())) = cursor.next(&set.0) {
        if !f(rt, value)? {
            break;
        }
    }
    Ok(())
}

fn union(rt: &mut Runtime, args: &Args) -> Result {
    let this = this_set(rt, args, "union")?;
    let other = Other::new(rt, args.get(0))?;
    let keys = other.keys(rt)?;
    let (out, mut data) = copy_of(rt, this);
    while let Some(value) = keys.step(rt)? {
        let grown = data.0.set(value, ());
        note(rt, grown);
    }
    Ok(out.into())
}

fn intersection(rt: &mut Runtime, args: &Args) -> Result {
    let this = this_set(rt, args, "intersection")?;
    let other = Other::new(rt, args.get(0))?;
    let (out, mut data) = new_set(rt);
    if this.0.len() as f64 <= other.size {
        visit(rt, this, |rt, value| {
            if other.has(rt, value)? {
                let grown = data.0.set(value, ());
                note(rt, grown);
            }
            Ok(true)
        })?;
    } else {
        let keys = other.keys(rt)?;
        while let Some(value) = keys.step(rt)? {
            if this.0.has(value) {
                let grown = data.0.set(value, ());
                note(rt, grown);
            }
        }
    }
    Ok(out.into())
}

fn difference(rt: &mut Runtime, args: &Args) -> Result {
    let this = this_set(rt, args, "difference")?;
    let other = Other::new(rt, args.get(0))?;
    if this.0.len() as f64 <= other.size {
        let (out, mut data) = copy_of(rt, this);
        let copy = data;
        visit(rt, copy, |rt, value| {
            if other.has(rt, value)? {
                data.0.remove(value);
            }
            Ok(true)
        })?;
        return Ok(out.into());
    }
    let keys = other.keys(rt)?;
    let (out, mut data) = copy_of(rt, this);
    while let Some(value) = keys.step(rt)? {
        data.0.remove(value);
    }
    Ok(out.into())
}

fn symmetric_difference(rt: &mut Runtime, args: &Args) -> Result {
    let this = this_set(rt, args, "symmetricDifference")?;
    let other = Other::new(rt, args.get(0))?;
    let keys = other.keys(rt)?;
    let (out, mut data) = copy_of(rt, this);
    while let Some(value) = keys.step(rt)? {
        if this.0.has(value) {
            data.0.remove(value);
        } else {
            let grown = data.0.set(value, ());
            note(rt, grown);
        }
    }
    Ok(out.into())
}

fn is_subset_of(rt: &mut Runtime, args: &Args) -> Result {
    let this = this_set(rt, args, "isSubsetOf")?;
    let other = Other::new(rt, args.get(0))?;
    let mut result = this.0.len() as f64 <= other.size;
    if result {
        visit(rt, this, |rt, value| {
            result = other.has(rt, value)?;
            Ok(result)
        })?;
    }
    Ok(result.into())
}

fn is_superset_of(rt: &mut Runtime, args: &Args) -> Result {
    let this = this_set(rt, args, "isSupersetOf")?;
    let other = Other::new(rt, args.get(0))?;
    if (this.0.len() as f64) < other.size {
        return Ok(Value::FALSE);
    }
    let keys = other.keys(rt)?;
    while let Some(value) = keys.step(rt)? {
        if !this.0.has(value) {
            keys.close(rt)?;
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

fn is_disjoint_from(rt: &mut Runtime, args: &Args) -> Result {
    let this = this_set(rt, args, "isDisjointFrom")?;
    let other = Other::new(rt, args.get(0))?;
    let mut result = true;
    if this.0.len() as f64 <= other.size {
        visit(rt, this, |rt, value| {
            result = !other.has(rt, value)?;
            Ok(result)
        })?;
        return Ok(result.into());
    }
    let keys = other.keys(rt)?;
    while let Some(value) = keys.step(rt)? {
        if this.0.has(value) {
            keys.close(rt)?;
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}
