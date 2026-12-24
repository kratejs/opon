//! `sort` and `toSorted`.

use super::{
    array_create, create, get, get_present, is_dense, is_plain_mutable, skip_holes, this_object,
};
use crate::caller::Caller;
use crate::cell::{Kind, flag};
use crate::code::Code;
use crate::function::{Args, is_callable, js};
use crate::hosted::Method;
use crate::object::{Internal, List, Object};
use crate::runtime::{Result, Runtime};
use crate::string::{JsString, Text};
use crate::value::Value;
use opon_bytecode::isa::Op;
use std::cmp::Ordering;

pub(super) fn init(rt: &mut Runtime, proto: Object) {
    rt.define_methods(proto, &[("sort", 1, sort), ("toSorted", 1, to_sorted)]);
}

fn comparator(rt: &mut Runtime, args: &Args) -> Result<()> {
    if args.get(0).is_undefined() || is_callable(args.get(0)) {
        return Ok(());
    }
    rt.throw_type("The comparison function must be either a function or undefined")
}

fn sort(rt: &mut Runtime, args: &Args) -> Result {
    comparator(rt, args)?;
    let o = this_object(rt, args, "sort")?;
    let length = rt.length_of(o)?;
    if length <= 1 {
        return Ok(o.into());
    }
    let mut list;
    if is_dense(rt, o) {
        list = List::with_capacity(rt, o.elements().len());
        for &value in o.elements() {
            if !value.is_empty() {
                list.push(rt, value);
            }
        }
    } else {
        list = List::new(rt);
        let mut k = 0;
        while k < length {
            match get_present(rt, o, k)? {
                Some(value) => {
                    list.push(rt, value);
                    k += 1;
                }
                None => k = skip_holes(rt, o, k + 1, length),
            }
        }
    }
    sort_values(rt, args.callee, &mut list, args.get(0))?;
    let count = list.len();
    if is_plain_mutable(rt, o) && o.elements().len() >= count {
        let elements = o.elements_mut();
        elements[..count].copy_from_slice(&list);
        let end = elements.len().min(length as usize);
        elements[count..end].fill(Value::EMPTY);
        return Ok(o.into());
    }
    for (k, &value) in list.iter().enumerate() {
        rt.set_index(o, k as u64, value)?;
    }
    let mut k = count as u64;
    while k < length {
        k = skip_holes(rt, o, k, length);
        if k < length {
            rt.tick()?;
            let key = rt.index_key(k);
            rt.delete_or_throw(o, key)?;
        }
        k += 1;
    }
    Ok(o.into())
}

fn to_sorted(rt: &mut Runtime, args: &Args) -> Result {
    comparator(rt, args)?;
    let o = this_object(rt, args, "toSorted")?;
    let length = rt.length_of(o)?;
    // Checks the length before anything is read.
    let out = array_create(rt, length, None)?;
    let mut list = List::with_capacity(rt, length.min(1 << 16) as usize);
    for k in 0..length {
        let value = get(rt, o, k)?;
        list.push(rt, value);
    }
    sort_values(rt, args.callee, &mut list, args.get(0))?;
    for (k, &value) in list.iter().enumerate() {
        create(rt, out, k as u64, value)?;
    }
    Ok(out.into())
}

/// Sorts as `SortIndexedProperties` with `CompareArrayElements` does.
fn sort_values(rt: &mut Runtime, callee: Object, list: &mut List, compare: Value) -> Result<()> {
    // Undefined goes last without being compared.
    let mut undefined = 0;
    let all = list.len();
    let mut to = 0;
    for from in 0..all {
        let value = list[from];
        if value.is_undefined() {
            undefined += 1;
        } else {
            list[to] = value;
            to += 1;
        }
    }
    let count = all - undefined;
    // Sorting takes about this many rounds over all elements.
    rt.work(count * count.checked_ilog2().unwrap_or(0) as usize)?;
    if compare.is_undefined() {
        sort_default(rt, list, count)?;
    } else if let Some(ascending) = subtracts(rt, compare)
        && list[..count]
            .iter()
            .all(|&v| v.is_number() && v != Value::NAN)
    {
        sort_numbers(&mut list[..count], ascending);
    } else {
        let compare = Caller::new(compare);
        if let Some(code) = compare.code()
            && rt.has_jit()
            && count > 2
            && (compare.is_compiled() || count >= MANY)
        {
            sort_hosted(rt, callee, list, count, compare.function(), code)?;
            list[count..].fill(Value::UNDEFINED);
            return Ok(());
        }
        merge_sort(rt, list, count, |rt, a, b| {
            let order = compare.call(rt, Value::UNDEFINED, [a, b])?;
            if order.is_int() {
                return Ok(order.as_int() < 0);
            }
            Ok(rt.to_number(order)? < 0.0)
        })?;
    }
    list[count..].fill(Value::UNDEFINED);
    Ok(())
}

/// Elements that make a comparison function hot when they are sorted.
const MANY: usize = 200;

/// `merge_sort` in bytecode; see `hosted`.
fn sort_hosted(
    rt: &mut Runtime,
    callee: Object,
    list: &mut List,
    count: usize,
    compare: Value,
    code: Internal<Code>,
) -> Result<()> {
    /// Far more runs than ever wait to be merged.
    const RUNS: usize = 100;
    // A single run needs neither them nor the buffer.
    let is_short = min_run(count) == count;
    let (runs, room) = if is_short { (1, 0) } else { (RUNS, count) };
    let copy = rt.hosted_copy(Method::Sort, callee, code);
    let values = rt.new_array_from(&list[..count]);
    let buffer = rt.new_array_from(&[]);
    rt.push_repeated(buffer, Value::UNDEFINED, room);
    buffer.set_array_length(room as u32);
    let runs = rt.new_array_from(&[Value::int(0); RUNS][..runs]);
    let args = [
        compare,
        buffer.into(),
        Value::int(0),
        Value::int(count as i32),
        Value::int(min_run(count) as i32),
        runs.into(),
    ];
    rt.run_copy(copy, callee, values.into(), &args)?;
    list[..count].copy_from_slice(values.elements());
    Ok(())
}

// --- Without a comparison function --------------------------------------------------------

/// Sorts the first `count` values by what `ToString` makes of them.
fn sort_default(rt: &mut Runtime, list: &mut List, count: usize) -> Result<()> {
    let values = &mut list[..count];
    if values.iter().all(|v| v.is_int()) {
        sort_ints(values);
        return Ok(());
    }
    if values.iter().all(|v| v.is_string()) {
        let mut strings: Vec<_> = values.iter().map(|v| v.as_string().unwrap()).collect();
        // The vector's strings are all in `list` too, which the collector sees.
        sort_strings(&mut strings, |s| *s);
        values
            .iter_mut()
            .zip(strings)
            .for_each(|(v, s)| *v = s.into());
        return Ok(());
    }
    // Conversions may run user code, so what they return goes into a list.
    let mut texts = List::with_capacity(rt, count);
    for i in 0..count {
        let text = rt.to_string(list[i])?;
        texts.push(rt, text.into());
    }
    let mut pairs: Vec<(JsString, Value)> = texts
        .iter()
        .zip(&list[..count])
        .map(|(t, &v)| (t.as_string().unwrap(), v))
        .collect();
    sort_strings(&mut pairs, |pair| pair.0);
    // Nothing has allocated since the pairs were made, and `texts` lives on.
    list[..count]
        .iter_mut()
        .zip(&pairs)
        .for_each(|(v, pair)| *v = pair.1);
    crate::heap::keep_alive(texts);
    Ok(())
}

/// Sorts int32 values by their decimal text, comparing keys that order alike:
/// the sign, the digits padded to ten, and how many there are.
fn sort_ints(values: &mut [Value]) {
    const POWERS: [u64; 11] = {
        let mut powers = [1; 11];
        let mut i = 1;
        while i < 11 {
            powers[i] = powers[i - 1] * 10;
            i += 1;
        }
        powers
    };
    let key = |v: &Value| {
        let n = v.as_int();
        let size = n.unsigned_abs();
        let digits = if size == 0 {
            1
        } else {
            size.ilog10() as usize + 1
        };
        // '-' comes before every digit.
        ((n >= 0) as u64) << 63 | (size as u64 * POWERS[10 - digits]) << 4 | digits as u64
    };
    let mut keys: Vec<u64> = values.iter().map(key).collect();
    keys.sort_unstable();
    for (value, key) in values.iter_mut().zip(keys) {
        let size = (key << 1 >> 5) / POWERS[10 - (key & 15) as usize];
        let n = if key >> 63 != 0 {
            size as i64
        } else {
            -(size as i64)
        };
        *value = Value::int(n as i32);
    }
}

/// A stable sort by code units. Most comparisons need only the first few,
/// which are kept beside each item.
fn sort_strings<T: Copy>(items: &mut [T], text: impl Fn(&T) -> JsString) {
    let is_narrow = items
        .iter()
        .all(|item| matches!(text(item).text(), Text::Latin1(_)));
    let prefix = |s: JsString| {
        let text = s.text();
        let (units, bits) = if is_narrow { (8, 8) } else { (4, 16) };
        (0..units).fold(0u64, |key, i| key << bits | text.get(i).unwrap_or(0) as u64)
    };
    let mut keyed: Vec<(u64, T)> = items
        .iter()
        .map(|item| (prefix(text(item)), *item))
        .collect();
    keyed.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| text(&a.1).text().cmp(&text(&b.1).text()))
    });
    items
        .iter_mut()
        .zip(keyed)
        .for_each(|(item, (_, sorted))| *item = sorted);
}

/// Whether a function is `(a, b) => a - b`, which gives true, or `b - a`. On
/// numbers there is no need to call it.
pub(crate) fn subtracts(rt: &mut Runtime, f: Value) -> Option<bool> {
    let f = f
        .as_object()
        .filter(|f| f.kind() == Kind::Function && !f.has_flag(flag::CLASS))?;
    let code = js(f).code;
    if code.flags.is_async || code.flags.is_generator || code.param_count != 2 {
        return None;
    }
    rt.ready_code(code).ok()?;
    let [difference, result, ..] = code.instructions[..] else {
        return None;
    };
    if difference.op() != Op::Sub || result.op() != Op::Ret || result.a() != difference.a() {
        return None;
    }
    match (difference.b(), difference.c()) {
        (0, 1) => Some(true),
        (1, 0) => Some(false),
        _ => None,
    }
}

/// Sorts numbers, none of them NaN, by value.
fn sort_numbers(values: &mut [Value], ascending: bool) {
    if values.iter().all(|v| v.is_int()) {
        let mut ints: Vec<i32> = values.iter().map(|v| v.as_int()).collect();
        ints.sort_unstable();
        if !ascending {
            ints.reverse();
        }
        values
            .iter_mut()
            .zip(ints)
            .for_each(|(v, n)| *v = Value::int(n));
        return;
    }
    // Stable, because 0 and -0 are equal but not the same.
    let order = |a: &Value, b: &Value| {
        a.as_number()
            .partial_cmp(&b.as_number())
            .unwrap_or(Ordering::Equal)
    };
    if ascending {
        values.sort_by(order)
    } else {
        values.sort_by(|a, b| order(b, a))
    }
}

// --- With one ---------------------------------------------------------------------------------

/// Sorts the first `count` values, stably, with few calls of `less`: a merge
/// sort that starts from the runs it finds. An inconsistent `less` gives some
/// order; one that fails stops the sort.
pub(crate) fn merge_sort(
    rt: &mut Runtime,
    list: &mut List,
    count: usize,
    mut less: impl FnMut(&mut Runtime, Value, Value) -> Result<bool>,
) -> Result<()> {
    if count < 2 {
        return Ok(());
    }
    // `less` may run a collection, so the buffer is a list as well.
    let mut buffer = List::with_capacity(rt, count);
    for _ in 0..count {
        buffer.push(rt, Value::UNDEFINED);
    }
    let min_run = min_run(count);
    // Start and length of runs waiting to be merged.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < count {
        let mut end = natural_run(rt, list, at, count, &mut less)?;
        let wanted = (at + min_run).min(count);
        if end < wanted {
            insert_all(rt, list, at, end, wanted, &mut less)?;
            end = wanted;
        }
        runs.push((at, end - at));
        at = end;
        // Keep the lengths falling fast, so that merges are balanced.
        while runs.len() > 1 {
            let n = runs.len();
            let (b, c) = (runs[n - 2].1, runs[n - 1].1);
            let a = if n > 2 { runs[n - 3].1 } else { usize::MAX };
            if at < count && a > b + c && b > c {
                break;
            }
            // The older pair first when that is the more even one.
            let i = if n > 2 && a < c { n - 3 } else { n - 2 };
            let ((start, left), (_, right)) = (runs[i], runs[i + 1]);
            merge(
                rt,
                list,
                &mut buffer,
                (start, start + left, start + left + right),
                &mut less,
            )?;
            runs[i].1 = left + right;
            runs.remove(i + 1);
        }
    }
    Ok(())
}

fn min_run(mut n: usize) -> usize {
    let mut odd = 0;
    while n >= 32 {
        odd |= n & 1;
        n >>= 1;
    }
    n + odd
}

type Less<'a> = &'a mut dyn FnMut(&mut Runtime, Value, Value) -> Result<bool>;

/// The end of the ordered run at `start`. A descending one is turned around.
fn natural_run(
    rt: &mut Runtime,
    list: &mut List,
    start: usize,
    end: usize,
    less: Less,
) -> Result<usize> {
    let mut at = start + 1;
    if at == end {
        return Ok(end);
    }
    let falls = less(rt, list[at], list[at - 1])?;
    at += 1;
    while at < end && less(rt, list[at], list[at - 1])? == falls {
        at += 1;
    }
    if falls {
        list[start..at].reverse();
    }
    Ok(at)
}

/// Extends the ordered `start..sorted` to `start..end` by binary insertion.
fn insert_all(
    rt: &mut Runtime,
    list: &mut List,
    start: usize,
    sorted: usize,
    end: usize,
    less: Less,
) -> Result<()> {
    for at in sorted..end {
        let value = list[at];
        let (mut low, mut high) = (start, at);
        while low < high {
            let middle = (low + high) / 2;
            if less(rt, value, list[middle])? {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        list.copy_within(low..at, low + 1);
        list[low] = value;
    }
    Ok(())
}

/// Merges the neighbouring runs `start..middle` and `middle..end`.
fn merge(
    rt: &mut Runtime,
    list: &mut List,
    buffer: &mut List,
    (start, middle, end): (usize, usize, usize),
    less: Less,
) -> Result<()> {
    // What the left run has below the right one's first is in place, and so is
    // what the right run has above the left one's last.
    let first = list[middle];
    let start = {
        let (mut low, mut step) = (start, 1);
        while low + step <= middle && !less(rt, first, list[low + step - 1])? {
            low += step;
            step *= 2;
        }
        let mut high = (low + step - 1).min(middle);
        while low < high {
            let at = (low + high) / 2;
            if less(rt, first, list[at])? {
                high = at
            } else {
                low = at + 1
            }
        }
        low
    };
    if start == middle {
        return Ok(());
    }
    let last = list[middle - 1];
    let end = {
        let (mut high, mut step) = (end, 1);
        while high >= middle + step && !less(rt, list[high - step], last)? {
            high -= step;
            step *= 2;
        }
        let mut low = (high + 1).saturating_sub(step).max(middle);
        while low < high {
            let at = (low + high) / 2;
            if less(rt, list[at], last)? {
                low = at + 1
            } else {
                high = at
            }
        }
        high
    };
    if middle - start <= end - middle {
        let count = middle - start;
        buffer[..count].copy_from_slice(&list[start..middle]);
        let (mut left, mut right, mut to) = (0, middle, start);
        while left < count && right < end {
            if less(rt, list[right], buffer[left])? {
                list[to] = list[right];
                right += 1;
            } else {
                list[to] = buffer[left];
                left += 1;
            }
            to += 1;
        }
        list[to..to + count - left].copy_from_slice(&buffer[left..count]);
    } else {
        let count = end - middle;
        buffer[..count].copy_from_slice(&list[middle..end]);
        let (mut left, mut right, mut to) = (middle, count, end);
        while left > start && right > 0 {
            to -= 1;
            if less(rt, buffer[right - 1], list[left - 1])? {
                left -= 1;
                list[to] = list[left];
            } else {
                right -= 1;
                list[to] = buffer[right];
            }
        }
        list[to - right..to].copy_from_slice(&buffer[..right]);
    }
    Ok(())
}
