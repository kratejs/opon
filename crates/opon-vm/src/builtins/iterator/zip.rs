//! `Iterator.zip` and `Iterator.zipKeyed`.

use super::flattenable;
use super::helper::{self, Helper, Source, trace_record};
use crate::function::Args;
use crate::heap::Marker;
use crate::iterate::IteratorRecord;
use crate::object::{Data, List, Object};
use crate::props::{KeyFilter, Property};
use crate::runtime::{Result, Runtime};
use crate::value::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Shortest,
    Longest,
    Strict,
}

pub(super) struct Zip {
    /// `None` once done.
    iterators: Vec<Option<IteratorRecord>>,
    mode: Mode,
    /// For `Longest`: what stands for values of finished iterators.
    padding: Vec<Value>,
    /// For `zipKeyed`: the keys of the results.
    keys: Option<Vec<Value>>,
}

impl Zip {
    pub(super) fn trace(&self, marker: &mut Marker) {
        self.iterators
            .iter()
            .flatten()
            .for_each(|r| trace_record(r, marker));
        marker.values(&self.padding);
        self.keys.iter().for_each(|keys| marker.values(keys));
        marker.external += self.iterators.capacity() * 16 + self.padding.capacity() * 8;
    }
    /// The iterators that are not done, as pairs in a list.
    pub(super) fn open(&self, rt: &mut Runtime) -> Records {
        let mut open = Records(List::with_capacity(rt, self.iterators.len() * 2));
        self.iterators
            .iter()
            .flatten()
            .for_each(|&record| open.push(rt, record));
        open
    }
}

/// Iterator records where the collector sees them: iterator, `next`, ...
pub(super) struct Records(List);
impl Records {
    fn push(&mut self, rt: &mut Runtime, record: IteratorRecord) {
        self.0.push(rt, record.iterator.into());
        self.0.push(rt, record.next);
    }
    fn iter(&self) -> impl DoubleEndedIterator<Item = IteratorRecord> {
        self.0.as_chunks::<2>().0.iter().map(|pair| IteratorRecord {
            iterator: pair[0].as_object().expect("an iterator"),
            next: pair[1],
        })
    }
}

/// `IteratorCloseAll`: the last first; the first error wins.
pub(super) fn close_all<T>(
    rt: &mut Runtime,
    records: &Records,
    mut result: Result<T>,
) -> Result<T> {
    for record in records.iter().rev() {
        result = match result {
            Ok(value) => record.close(rt).map(|()| value),
            error => record.close_with(rt, error),
        };
    }
    result
}

/// Closes all of `records` if `result` is an error.
fn or_close<T>(rt: &mut Runtime, records: &Records, result: Result<T>) -> Result<T> {
    if result.is_err() {
        close_all(rt, records, result)
    } else {
        result
    }
}

/// The second argument: a mode and the padding option.
fn options(rt: &mut Runtime, value: Value) -> Result<(Mode, Value)> {
    if value.is_undefined() {
        return Ok((Mode::Shortest, value));
    }
    let Some(options) = value.as_object() else {
        return rt.throw_type("The options argument must be an object");
    };
    let mode = rt.get_str(options, "mode")?;
    let mode = match mode.as_string() {
        _ if mode.is_undefined() => Mode::Shortest,
        Some(s) if s == *"shortest" => Mode::Shortest,
        Some(s) if s == *"longest" => Mode::Longest,
        Some(s) if s == *"strict" => Mode::Strict,
        _ => return rt.throw_type("The mode must be 'shortest', 'longest' or 'strict'"),
    };
    let mut padding = Value::UNDEFINED;
    if mode == Mode::Longest {
        padding = rt.get_str(options, "padding")?;
        if !padding.is_undefined() && !padding.is_object() {
            return rt.throw_type("The padding must be an object");
        }
    }
    Ok((mode, padding))
}

fn iterables(rt: &mut Runtime, value: Value) -> Result<Object> {
    match value.as_object() {
        Some(o) => Ok(o),
        None => {
            let what = rt.describe(value);
            rt.throw_type(&format!("{what} is not an object"))
        }
    }
}

fn finish(
    rt: &mut Runtime,
    records: Records,
    mode: Mode,
    padding: List,
    keys: Option<List>,
) -> Value {
    let zip = Zip {
        iterators: records.iter().map(Some).collect(),
        mode,
        padding: padding.to_vec(),
        keys: keys.map(|keys| keys.to_vec()),
    };
    helper::new(rt, Source::Zip(zip))
}

pub(super) fn zip(rt: &mut Runtime, args: &Args) -> Result {
    let iterables = iterables(rt, args.get(0))?;
    let (mode, padding_option) = options(rt, args.get(1))?;
    let input = rt.get_iterator(iterables.into())?;
    let mut records = Records(List::new(rt));
    loop {
        let value = input.step(rt);
        let Some(value) = or_close(rt, &records, value)? else {
            break;
        };
        let record = flattenable(rt, value, false);
        if record.is_err() {
            // The input counts as opened before the others.
            let record = close_all(rt, &records, record);
            return input.close_with(rt, record.map(|_| Value::UNDEFINED));
        }
        records.push(rt, record?);
    }
    let count = records.iter().count();
    let mut padding = List::new(rt);
    if !padding_option.is_undefined() {
        let source = rt.get_iterator(padding_option);
        let source = or_close(rt, &records, source)?;
        let mut is_open = true;
        while is_open && padding.len() < count {
            let value = source.step(rt);
            match or_close(rt, &records, value)? {
                Some(value) => padding.push(rt, value),
                None => is_open = false,
            }
        }
        if is_open {
            let closed = source.close(rt);
            or_close(rt, &records, closed)?;
        }
    }
    pad(rt, &mut padding, count);
    Ok(finish(rt, records, mode, padding, None))
}

fn pad(rt: &mut Runtime, padding: &mut List, count: usize) {
    while padding.len() < count {
        padding.push(rt, Value::UNDEFINED);
    }
}

pub(super) fn zip_keyed(rt: &mut Runtime, args: &Args) -> Result {
    let iterables = iterables(rt, args.get(0))?;
    let (mode, padding_option) = options(rt, args.get(1))?;
    let mut records = Records(List::new(rt));
    let mut keys = List::new(rt);
    for &key in rt.own_keys(iterables, KeyFilter::All)?.iter() {
        let opened = open_property(rt, iterables, key);
        if let Some(record) = or_close(rt, &records, opened)? {
            keys.push(rt, key);
            records.push(rt, record);
        }
    }
    let mut padding = List::new(rt);
    if let Some(source) = padding_option.as_object() {
        for &key in keys.iter() {
            let value = rt.to_property_key(key).and_then(|key| rt.get(source, key));
            let value = or_close(rt, &records, value)?;
            padding.push(rt, value);
        }
    }
    pad(rt, &mut padding, keys.len());
    Ok(finish(rt, records, mode, padding, Some(keys)))
}

/// The iterator in a property, unless that is hidden or undefined.
fn open_property(rt: &mut Runtime, o: Object, key: Value) -> Result<Option<IteratorRecord>> {
    let key = rt.to_property_key(key)?;
    if !rt
        .get_own_property(o, key)?
        .is_some_and(Property::is_enumerable)
    {
        return Ok(None);
    }
    let value = rt.get(o, key)?;
    if value.is_undefined() {
        Ok(None)
    } else {
        flattenable(rt, value, false).map(Some)
    }
}

/// One step of `IteratorZip`.
pub(super) fn advance(rt: &mut Runtime, mut data: Data<Helper>) -> Result<Option<Value>> {
    let count = data.zip().iterators.len();
    let mode = data.zip().mode;
    if count == 0 {
        return Ok(None);
    }
    let mut results = List::with_capacity(rt, count);
    for i in 0..count {
        let Some(record) = data.zip().iterators[i] else {
            let padding = data.zip().padding[i];
            results.push(rt, padding);
            continue;
        };
        let value = record.step(rt);
        if let Ok(Some(value)) = value {
            results.push(rt, value);
            continue;
        }
        data.zip().iterators[i] = None;
        let open = data.zip().open(rt);
        if value.is_err() {
            return close_all(rt, &open, value);
        }
        match mode {
            Mode::Shortest => return close_all(rt, &open, Ok(None)),
            Mode::Longest => {
                if data.zip().iterators.iter().all(Option::is_none) {
                    return Ok(None);
                }
                let padding = data.zip().padding[i];
                results.push(rt, padding);
            }
            Mode::Strict if i > 0 => return uneven(rt, &open),
            Mode::Strict => {
                // The others must be done as well.
                for k in 1..count {
                    let record = data.zip().iterators[k].expect("not visited yet");
                    let more = record.skip(rt);
                    if let Ok(true) = more {
                        let open = data.zip().open(rt);
                        return uneven(rt, &open);
                    }
                    data.zip().iterators[k] = None;
                    if more.is_err() {
                        let open = data.zip().open(rt);
                        return close_all(rt, &open, more.map(|_| None));
                    }
                }
                return Ok(None);
            }
        }
    }
    if data.zip().keys.is_none() {
        return Ok(Some(results.into_array(rt).into()));
    }
    let o = rt.new_object_with_proto(None);
    for i in 0..count {
        let key = data.zip().keys.as_ref().expect("checked")[i];
        let key = rt.to_property_key(key)?;
        rt.create_data(o, key, results[i])?;
    }
    Ok(Some(o.into()))
}

fn uneven(rt: &mut Runtime, open: &Records) -> Result<Option<Value>> {
    let error = rt.throw_type("The iterators have different lengths");
    close_all(rt, open, error)
}
