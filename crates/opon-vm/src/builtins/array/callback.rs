//! Methods that call a function for elements, except `sort`.

use super::{
    MAX_LENGTH, array_create, callback, create, dense_get, get, get_present, has_default_species,
    is_plain_mutable, number, skip_holes, skip_holes_down, species_create, this_object,
};
use crate::caller::Caller;
use crate::convert::to_boolean;
use crate::function::{Args, NativeFn};
use crate::hosted::Method;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::value::Value;

pub(super) fn init(rt: &mut Runtime, proto: Object) {
    let methods: [(&str, u32, NativeFn); 13] = [
        ("every", 1, every),
        ("filter", 1, filter),
        ("find", 1, find),
        ("findIndex", 1, find_index),
        ("findLast", 1, find_last),
        ("findLastIndex", 1, find_last_index),
        ("flat", 0, flat),
        ("flatMap", 1, flat_map),
        ("forEach", 1, for_each),
        ("map", 1, map),
        ("reduce", 1, reduce),
        ("reduceRight", 1, reduce_right),
        ("some", 1, some),
    ];
    for (name, length, f) in methods {
        let hosted = HOSTED.iter().find(|h| std::ptr::fn_addr_eq(h.1, f));
        rt.define_method_fn(proto, name, length, f, hosted.map_or(0, |h| h.0.magic()));
    }
}

/// The methods whose loops `hosted` can take over, in its order.
pub(crate) const HOSTED: [(Method, NativeFn); 11] = [
    (Method::ForEach, for_each),
    (Method::Map, map),
    (Method::Filter, filter),
    (Method::Some, some),
    (Method::Every, every),
    (Method::Find, find),
    (Method::FindIndex, find_index),
    (Method::Reduce, reduce),
    (Method::FindLast, find_last),
    (Method::FindLastIndex, find_last_index),
    (Method::ReduceRight, reduce_right),
];

/// What every method here starts with.
struct Visit {
    o: Object,
    length: u64,
    f: Caller,
    this: Value,
}

/// How a loop over elements ended.
enum Ended {
    Done,
    /// Before the element at this index: `hosted` can go on from there.
    Hot(u64),
}

impl Visit {
    #[inline]
    fn new(rt: &mut Runtime, args: &Args, method: &str) -> Result<Visit> {
        let o = this_object(rt, args, method)?;
        let length = rt.length_of(o)?;
        let f = callback(rt, args.get(0))?;
        Ok(Visit {
            o,
            length,
            f: Caller::new(f),
            this: args.get(1),
        })
    }

    #[inline]
    fn call(&self, rt: &mut Runtime, value: Value, k: u64) -> Result {
        self.f
            .call(rt, self.this, [value, number(k), self.o.into()])
    }

    /// Whether the rest from `k` on should be left to `hosted`: the callback
    /// is hot, and enough is left. `asked` is for one loop, which asks once.
    #[inline(always)]
    fn is_hot(&self, rt: &Runtime, k: u64, asked: &mut bool) -> bool {
        // Tests that compile everything at once want this for all arrays, too.
        let few = if rt.hot == 1 { 1 } else { 4 };
        if *asked || !self.f.is_compiled() || self.length < k + few {
            return false;
        }
        *asked = true;
        is_plain_mutable(rt, self.o) && self.length <= self.o.elements().len() as u64
    }

    /// Goes on with `method` from `k` in bytecode. `second` and `out` are the
    /// arguments of the copy that depend on the method.
    #[cold]
    fn hosted(
        &self,
        rt: &mut Runtime,
        args: &Args,
        method: Method,
        k: u64,
        second: Value,
        out: Option<Object>,
    ) -> Result {
        let code = self.f.code().expect("it is compiled");
        let copy = rt.hosted_copy(method, args.callee, code);
        let all = [
            self.f.function(),
            second,
            number(k),
            number(self.length),
            out.into(),
        ];
        rt.run_copy(
            copy,
            args.callee,
            self.o.into(),
            &all[..copy.param_count as usize],
        )
    }

    /// Calls the function for each element there is, holes left out, and then
    /// `each` with the element, its index and the result. Stops when that
    /// returns true, or when the callback has become hot.
    #[inline]
    fn present(
        &self,
        rt: &mut Runtime,
        mut each: impl FnMut(&mut Runtime, Value, u64, Value) -> Result<bool>,
    ) -> Result<Ended> {
        let mut k = 0;
        let mut asked = false;
        if !rt.has_jit() {
            let mut value = Value::UNDEFINED;
            self.f.each(rt, self.this, |rt, result| {
                if let Some(result) = result {
                    if each(rt, value, k, result)? {
                        return Ok(None);
                    }
                    k += 1;
                }
                while k < self.length {
                    if let Some(found) = get_present(rt, self.o, k)? {
                        value = found;
                        return Ok(Some([value, number(k), self.o.into()]));
                    }
                    k = skip_holes(rt, self.o, k + 1, self.length);
                }
                Ok(None)
            })?;
            return Ok(Ended::Done);
        }
        while k < self.length {
            if self.is_hot(rt, k, &mut asked) {
                return Ok(Ended::Hot(k));
            }
            k = match self.one(rt, k, &mut each)? {
                Some(next) => next,
                None => break,
            };
        }
        Ok(Ended::Done)
    }
    /// The same to the end, whatever the callback is.
    fn present_from(
        &self,
        rt: &mut Runtime,
        mut k: u64,
        mut each: impl FnMut(&mut Runtime, Value, u64, Value) -> Result<bool>,
    ) -> Result<()> {
        while k < self.length {
            k = match self.one(rt, k, &mut each)? {
                Some(next) => next,
                None => break,
            };
        }
        Ok(())
    }
    /// One round of `present`: where to go on, or `None` at the end.
    #[inline(always)]
    fn one(
        &self,
        rt: &mut Runtime,
        k: u64,
        each: &mut impl FnMut(&mut Runtime, Value, u64, Value) -> Result<bool>,
    ) -> Result<Option<u64>> {
        let Some(value) = get_present(rt, self.o, k)? else {
            return Ok(Some(skip_holes(rt, self.o, k + 1, self.length)));
        };
        let result = self.call(rt, value, k)?;
        Ok((!each(rt, value, k, result)?).then_some(k + 1))
    }
}

fn for_each(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "forEach")?;
    match visit.present(rt, |_, _, _, _| Ok(false))? {
        Ended::Hot(k) => visit.hosted(rt, args, Method::ForEach, k, visit.this, None),
        Ended::Done => Ok(Value::UNDEFINED),
    }
}

/// Whether an array holds `count` elements and can take more as `ArrayPush`
/// adds them. Its length then is made to fit.
fn can_push(rt: &Runtime, out: Object, count: u64) -> bool {
    let can = is_plain_mutable(rt, out) && out.elements().len() as u64 == count;
    if can {
        out.set_array_length(count as u32);
    }
    can
}

fn map(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "map")?;
    // Nobody else knows an array made here.
    let is_new = has_default_species(rt, visit.o);
    let out = species_create(rt, visit.o, visit.length)?;
    if is_plain_mutable(rt, out) && out.array_length() as u64 == visit.length {
        rt.reserve_elements(
            out,
            visit.length.min(visit.o.elements().len() as u64) as usize,
        );
    }
    let each = |rt: &mut Runtime, _, k, result| create(rt, out, k, result).map(|()| false);
    if let Ended::Hot(k) = visit.present(rt, each)? {
        if is_new && can_push(rt, out, k) {
            return visit.hosted(rt, args, Method::Map, k, visit.this, Some(out));
        }
        visit.present_from(rt, k, each)?;
    }
    Ok(out.into())
}

fn filter(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "filter")?;
    let is_new = has_default_species(rt, visit.o);
    let out = species_create(rt, visit.o, 0)?;
    let mut to = 0;
    let mut each = |rt: &mut Runtime, value, _, result| {
        if to_boolean(result) {
            create(rt, out, to, value)?;
            to += 1;
        }
        Ok(false)
    };
    if let Ended::Hot(k) = visit.present(rt, &mut each)? {
        if is_new && can_push(rt, out, out.array_length() as u64) {
            return visit.hosted(rt, args, Method::Filter, k, visit.this, Some(out));
        }
        visit.present_from(rt, k, each)?;
    }
    Ok(out.into())
}

fn some(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "some")?;
    let mut found = false;
    let ended = visit.present(rt, |_, _, _, result| {
        found = to_boolean(result);
        Ok(found)
    })?;
    match ended {
        Ended::Hot(k) => visit.hosted(rt, args, Method::Some, k, visit.this, None),
        Ended::Done => Ok(found.into()),
    }
}

fn every(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "every")?;
    let mut all = true;
    let ended = visit.present(rt, |_, _, _, result| {
        all = to_boolean(result);
        Ok(!all)
    })?;
    match ended {
        Ended::Hot(k) => visit.hosted(rt, args, Method::Every, k, visit.this, None),
        Ended::Done => Ok(all.into()),
    }
}

// --- find ----------------------------------------------------------------------------

/// The first or last element the function accepts, holes counting as
/// undefined.
fn search(rt: &mut Runtime, visit: &Visit, down: bool) -> Result<(Option<(u64, Value)>, Ended)> {
    let mut asked = false;
    if !rt.has_jit() {
        let (mut i, mut k, mut value, mut found) = (0, 0, Value::UNDEFINED, None);
        visit.f.each(rt, visit.this, |rt, result| {
            if let Some(result) = result {
                if to_boolean(result) {
                    found = Some((k, value));
                    return Ok(None);
                }
                i += 1;
            }
            if i >= visit.length {
                return Ok(None);
            }
            k = if down { visit.length - 1 - i } else { i };
            value = get(rt, visit.o, k)?;
            Ok(Some([value, number(k), visit.o.into()]))
        })?;
        return Ok((found, Ended::Done));
    }
    for i in 0..visit.length {
        if visit.is_hot(rt, i, &mut asked) {
            return Ok((None, Ended::Hot(i)));
        }
        let k = if down { visit.length - 1 - i } else { i };
        let value = get(rt, visit.o, k)?;
        let result = visit.call(rt, value, k)?;
        if to_boolean(result) {
            return Ok((Some((k, value)), Ended::Done));
        }
    }
    Ok((None, Ended::Done))
}

fn find(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "find")?;
    match search(rt, &visit, false)? {
        (_, Ended::Hot(k)) => visit.hosted(rt, args, Method::Find, k, visit.this, None),
        (found, _) => Ok(found.map_or(Value::UNDEFINED, |f| f.1)),
    }
}
fn find_index(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "findIndex")?;
    match search(rt, &visit, false)? {
        (_, Ended::Hot(k)) => visit.hosted(rt, args, Method::FindIndex, k, visit.this, None),
        (found, _) => Ok(found.map_or(Value::int(-1), |f| number(f.0))),
    }
}
fn find_last(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "findLast")?;
    match search(rt, &visit, true)? {
        (_, Ended::Hot(k)) => visit.hosted(rt, args, Method::FindLast, k, visit.this, None),
        (found, _) => Ok(found.map_or(Value::UNDEFINED, |f| f.1)),
    }
}
fn find_last_index(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "findLastIndex")?;
    match search(rt, &visit, true)? {
        (_, Ended::Hot(k)) => visit.hosted(rt, args, Method::FindLastIndex, k, visit.this, None),
        (found, _) => Ok(found.map_or(Value::int(-1), |f| number(f.0))),
    }
}

// --- reduce --------------------------------------------------------------------------

fn reduce(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "reduce")?;
    let (o, length) = (visit.o, visit.length);
    let mut k = 0;
    let mut asked = false;
    let mut result = args.list.get(1).copied();
    if !rt.has_jit() {
        visit.f.each(rt, Value::UNDEFINED, |rt, returned| {
            result = returned.or(result);
            while k < length {
                let at = k;
                let Some(value) = get_present(rt, o, at)? else {
                    k = skip_holes(rt, o, at + 1, length);
                    continue;
                };
                k += 1;
                match result {
                    Some(so_far) => return Ok(Some([so_far, value, number(at), o.into()])),
                    None => result = Some(value),
                }
            }
            Ok(None)
        })?;
        return finish_reduce(rt, result);
    }
    while k < length {
        if let Some(so_far) = result
            && visit.is_hot(rt, k, &mut asked)
        {
            return visit.hosted(rt, args, Method::Reduce, k, so_far, None);
        }
        let Some(value) = get_present(rt, o, k)? else {
            k = skip_holes(rt, o, k + 1, length);
            continue;
        };
        result = Some(match result {
            Some(so_far) => {
                visit
                    .f
                    .call(rt, Value::UNDEFINED, [so_far, value, number(k), o.into()])?
            }
            None => value,
        });
        k += 1;
    }
    finish_reduce(rt, result)
}

fn reduce_right(rt: &mut Runtime, args: &Args) -> Result {
    let visit = Visit::new(rt, args, "reduceRight")?;
    let o = visit.o;
    let mut end = visit.length;
    let mut asked = false;
    let mut result = args.list.get(1).copied();
    if !rt.has_jit() {
        visit.f.each(rt, Value::UNDEFINED, |rt, returned| {
            result = returned.or(result);
            while end > 0 {
                let at = end - 1;
                let Some(value) = get_present(rt, o, at)? else {
                    end = skip_holes_down(rt, o, at);
                    continue;
                };
                end = at;
                match result {
                    Some(so_far) => return Ok(Some([so_far, value, number(at), o.into()])),
                    None => result = Some(value),
                }
            }
            Ok(None)
        })?;
        return finish_reduce(rt, result);
    }
    while end > 0 {
        let done = visit.length - end;
        if let Some(so_far) = result
            && visit.is_hot(rt, done, &mut asked)
        {
            return visit.hosted(rt, args, Method::ReduceRight, done, so_far, None);
        }
        let k = end - 1;
        let Some(value) = get_present(rt, o, k)? else {
            end = skip_holes_down(rt, o, k);
            continue;
        };
        result = Some(match result {
            Some(so_far) => {
                visit
                    .f
                    .call(rt, Value::UNDEFINED, [so_far, value, number(k), o.into()])?
            }
            None => value,
        });
        end = k;
    }
    finish_reduce(rt, result)
}

fn finish_reduce(rt: &mut Runtime, result: Option<Value>) -> Result {
    match result {
        Some(value) => Ok(value),
        None => rt.throw_type("Reduce of empty array with no initial value"),
    }
}

// --- flat ----------------------------------------------------------------------------

/// `FlattenIntoArray`, without a mapper function. Returns the next index to
/// write.
fn flatten(
    rt: &mut Runtime,
    out: Object,
    o: Object,
    length: u64,
    start: u64,
    depth: f64,
) -> Result<u64> {
    rt.check_stack()?;
    // Less than one for most inner arrays, which are short.
    rt.tick()?;
    rt.work(length.min(crate::object::MAX_ELEMENTS as u64) as usize)?;
    let mut to = start;
    let mut k = 0;
    while k < length {
        let Some(value) = get_present(rt, o, k)? else {
            k = skip_holes(rt, o, k + 1, length);
            continue;
        };
        to = flatten_one(rt, out, value, to, depth)?;
        k += 1;
    }
    Ok(to)
}

/// Adds an element, or what is in it if it is an array and `depth` allows.
fn flatten_one(rt: &mut Runtime, out: Object, value: Value, to: u64, depth: f64) -> Result<u64> {
    if depth > 0.0
        && value.is_object()
        && rt.is_array(value)?
        && let Some(inner) = value.as_object()
    {
        let length = rt.length_of(inner)?;
        return flatten(rt, out, inner, length, to, depth - 1.0);
    }
    if to >= MAX_LENGTH {
        return rt.throw_type("Array too large");
    }
    create(rt, out, to, value)?;
    Ok(to + 1)
}

fn flat(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "flat")?;
    let length = rt.length_of(o)?;
    let depth = match args.get(0) {
        Value::UNDEFINED => 1.0,
        value => rt.to_integer(value)?.max(0.0),
    };
    let out = species_create(rt, o, 0)?;
    flatten(rt, out, o, length, 0, depth)?;
    Ok(out.into())
}

fn flat_map(rt: &mut Runtime, args: &Args) -> Result {
    let o = this_object(rt, args, "flatMap")?;
    let length = rt.length_of(o)?;
    if !crate::function::is_callable(args.get(0)) {
        return rt.throw_type("flatMap mapper function is not callable");
    }
    let visit = Visit {
        o,
        length,
        f: Caller::new(args.get(0)),
        this: args.get(1),
    };
    let out = if has_default_species(rt, o) {
        array_create(rt, 0, None)?
    } else {
        species_create(rt, o, 0)?
    };
    let mut to = 0;
    visit.present_from(rt, 0, |rt, _, _, result| {
        // Small arrays of plain elements are what most mappers return.
        if let Some(inner) = result.as_object()
            && inner.is_array_kind()
            && let Some(value) = dense_get(inner, 0)
            && inner.array_length() == 1
            && to < MAX_LENGTH
        {
            create(rt, out, to, value)?;
            to += 1;
            return Ok(false);
        }
        to = flatten_one(rt, out, result, to, 1.0)?;
        Ok(false)
    })?;
    Ok(out.into())
}
