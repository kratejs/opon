//! The iteration protocol, for instructions and for built-in functions.

use crate::builtins::{array, collections, iterator, regexp, string};
use crate::cell::{Kind, flag};
use crate::convert::to_boolean;
use crate::object::{List, Object};
use crate::promise::GeneratorData;
use crate::props::KeyFilter;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_bytecode::isa::resume;

/// Whether `o` is one of the objects that decide how arrays iterate.
pub(crate) fn is_array_iteration(rt: &Runtime, o: Object) -> bool {
    use Intrinsic::*;
    rt.all_realms().any(|r| {
        [ArrayPrototype, ArrayIteratorPrototype, IteratorPrototype]
            .iter()
            .any(|&i| r.try_get(i) == Some(o))
    })
}

/// An iterator with its `next` method.
#[derive(Clone, Copy)]
pub struct IteratorRecord {
    pub iterator: Object,
    pub next: Value,
}

impl IteratorRecord {
    /// `IteratorStepValue`: `None` when done. On an error the iterator counts
    /// as done: do not close it.
    pub fn step(&self, rt: &mut Runtime) -> Result<Option<Value>> {
        rt.step(self.iterator.into(), self.next)
    }

    /// `IteratorStep`: whether there was another value, which is not read.
    pub fn skip(&self, rt: &mut Runtime) -> Result<bool> {
        if let Some(result) = rt.step_known(self.iterator, self.next) {
            return result.map(|value| value.is_some());
        }
        let result = rt.call(self.next, self.iterator.into(), &[])?;
        let Some(result) = result.as_object() else {
            let what = rt.describe(result);
            return rt.throw_type(&format!("Iterator result {what} is not an object"));
        };
        Ok(!to_boolean(rt.get(result, rt.names.done)?))
    }

    /// `IteratorClose` for a normal completion.
    pub fn close(&self, rt: &mut Runtime) -> Result<()> {
        if let Some(method) = rt.get_method(self.iterator.into(), rt.names.return_)?
            && !rt.call(method, self.iterator.into(), &[])?.is_object()
        {
            return rt.throw_type("Iterator result is not an object");
        }
        Ok(())
    }

    /// `IteratorClose` for a throw completion: returns `result` again, with
    /// its exception, whatever closing does.
    pub fn close_with<T>(&self, rt: &mut Runtime, result: Result<T>) -> Result<T> {
        if result.is_err() && !rt.uncatchable {
            let exception = rt.take_exception();
            if self.close(rt).is_err() {
                if rt.uncatchable {
                    return result;
                }
                rt.take_exception();
            }
            return rt.throw(exception);
        }
        result
    }
}

/// Sorts of built-in iterators that can be stepped without running code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stepper {
    Map,
    Set,
    Array,
    String,
}
impl Stepper {
    pub const ALL: [Stepper; 4] = [Stepper::Map, Stepper::Set, Stepper::Array, Stepper::String];
    /// Their `next`.
    pub fn next(self) -> Intrinsic {
        match self {
            Stepper::Map => Intrinsic::MapIteratorNext,
            Stepper::Set => Intrinsic::SetIteratorNext,
            Stepper::Array => Intrinsic::ArrayIteratorNext,
            Stepper::String => Intrinsic::StringIteratorNext,
        }
    }
}

impl Runtime {
    /// `IteratorStepValue`
    #[inline]
    pub(crate) fn step(&mut self, iterator: Value, next: Value) -> Result<Option<Value>> {
        if let Some(o) = iterator.as_object()
            && let Some(result) = self.step_known(o, next)
        {
            return result;
        }
        let result = self.call(next, iterator, &[])?;
        self.unwrap_result(result)
    }

    /// Steps a built-in iterator that has its original `next`, without making
    /// a result object. `None` for others.
    #[inline]
    fn step_known(&mut self, o: Object, next: Value) -> Option<Result<Option<Value>>> {
        let is = |rt: &Runtime, which| {
            next.as_object()
                .is_some_and(|next| rt.realm.try_get(which) == Some(next))
        };
        match o.kind() {
            Kind::Iterator => {
                if is(self, Intrinsic::ArrayIteratorNext) {
                    array::step(self, o)
                } else if is(self, Intrinsic::IteratorHelperNext) {
                    iterator::step_helper(self, o)
                } else if is(self, Intrinsic::MapIteratorNext) {
                    collections::step_map(self, o)
                } else if is(self, Intrinsic::SetIteratorNext) {
                    collections::step_set(self, o)
                } else if is(self, Intrinsic::StringIteratorNext) {
                    string::step(self, o)
                } else if is(self, Intrinsic::RegExpStringIteratorNext) {
                    regexp::step(self, o)
                } else {
                    None
                }
            }
            Kind::Generator if is(self, Intrinsic::GeneratorNext) => {
                let coroutine = o.data::<GeneratorData>().expect("a generator").coroutine;
                let result = self.generator_resume(o.into(), resume::NEXT, Value::UNDEFINED);
                Some(result.and_then(|(value, done)| match done {
                    true => Ok(None),
                    // `yield*` passes result objects on as they are.
                    false if coroutine.raw_result => self.unwrap_result(value),
                    false => Ok(Some(value)),
                }))
            }
            _ => None,
        }
    }

    /// The sort of built-in iterators that has this `next`.
    pub(crate) fn stepper(&self, next: Value) -> Option<Stepper> {
        let next = Some(next.as_object()?);
        let is = |s: &Stepper| self.realm.try_get(s.next()) == next;
        Stepper::ALL.into_iter().find(is)
    }

    /// Steps an iterator with the original `next` of its sort. With `pairs` it
    /// has to be one of entries, else one of single values. The outer `None`
    /// means that it is not, or that this may run code, and nothing was done.
    #[inline(always)]
    pub(crate) fn step_parts(
        &mut self,
        stepper: Stepper,
        iterator: Value,
        pairs: bool,
    ) -> Option<Option<[Value; 2]>> {
        let o = iterator.as_object()?;
        match stepper {
            Stepper::Map => collections::step_map_parts(o, pairs),
            Stepper::Set => collections::step_set_parts(o, pairs),
            Stepper::Array => array::step_parts(self, o, pairs),
            Stepper::String if pairs => None,
            Stepper::String => string::advance(self, o).map(|step| step.map(|c| [c, c])),
        }
    }

    /// Whether iterating `value` would simply visit an array's elements.
    #[inline]
    pub fn is_plain_array(&self, value: Value) -> Option<Object> {
        let o = value.as_object()?;
        (o.kind() == Kind::Array
            && !self.array_iteration_patched
            && o.shape_id() == self.realm.array_shape.id())
        .then_some(o)
    }

    /// `GetIterator(value, sync)`
    pub fn get_iterator(&mut self, value: Value) -> Result<IteratorRecord> {
        let key = PropertyKey::symbol(self.symbols.iterator);
        let method = self.get_v_method(value, key)?;
        self.iterator_from_method(value, method)
    }

    /// The method that makes an iterator, with an error that says so.
    fn get_v_method(&mut self, value: Value, key: PropertyKey) -> Result {
        // Loops over short maps and generators ask for this all the time.
        if let Some(o) = value.as_object()
            && let Some(method) = self.get_known(o, key)
            && crate::function::is_callable(method)
        {
            return Ok(method);
        }
        if !value.is_nullish()
            && let Some(method) = self.get_method(value, key)?
        {
            return Ok(method);
        }
        let what = self.describe(value);
        self.throw_type(&format!("{what} is not iterable"))
    }

    /// `GetIteratorFromMethod`
    pub fn iterator_from_method(&mut self, value: Value, method: Value) -> Result<IteratorRecord> {
        let iterator = self.call(method, value, &[])?;
        let Some(iterator) = iterator.as_object() else {
            return self.throw_type("Result of the Symbol.iterator method is not an object");
        };
        self.iterator_direct(iterator)
    }

    /// `GetIteratorDirect`
    pub fn iterator_direct(&mut self, iterator: Object) -> Result<IteratorRecord> {
        let next = match self.get_known(iterator, self.names.next) {
            Some(next) => next,
            None => self.get(iterator, self.names.next)?,
        };
        Ok(IteratorRecord { iterator, next })
    }

    /// `GetIterator(value, async)`
    pub fn get_async_iterator(&mut self, value: Value) -> Result<IteratorRecord> {
        let key = PropertyKey::symbol(self.symbols.async_iterator);
        if !value.is_nullish()
            && let Some(method) = self.get_method(value, key)?
        {
            return self.iterator_from_method(value, method);
        }
        let sync = self.get_iterator(value)?;
        self.async_from_sync_iterator(sync)
    }

    /// Calls `f` with every value of an iterable, closing the iterator if `f`
    /// fails.
    pub fn iterate(
        &mut self,
        iterable: Value,
        mut f: impl FnMut(&mut Runtime, Value) -> Result<()>,
    ) -> Result<()> {
        if let Some(array) = self.is_plain_array(iterable) {
            let mut i = 0;
            // The array may change under way, so its length is read each time.
            while i < array.array_length() {
                self.tick()?;
                let value = self.get_index(array, i as u64)?;
                f(self, value)?;
                i += 1;
            }
            return Ok(());
        }
        let record = self.get_iterator(iterable)?;
        while let Some(value) = record.step(self)? {
            self.tick()?;
            let result = f(self, value);
            record.close_with(self, result)?;
        }
        Ok(())
    }

    /// Appends the values of an iterable to an array literal, which is dense.
    pub(crate) fn spread_into(&mut self, array: Object, iterable: Value) -> Result<()> {
        if let Some(source) = self.is_plain_array(iterable)
            && !source.is_sparse()
            && !self.indexed_prototypes
        {
            self.work(source.array_length() as usize)?;
            self.spread_plain(array, source);
            return self.check_memory();
        }
        self.iterate(iterable, |rt, value| {
            rt.push_element(array, value);
            array.set_array_length(array.array_length() + 1);
            Ok(())
        })
    }
    /// The same for a plain array that is not sparse, while no prototype has
    /// elements. Checks neither fuel nor memory.
    pub(crate) fn spread_plain(&mut self, array: Object, source: Object) {
        let (start, length) = (array.elements().len(), source.array_length() as usize);
        self.extend_elements(array, source.elements());
        for value in array.elements_mut()[start..]
            .iter_mut()
            .filter(|v| v.is_empty())
        {
            *value = Value::UNDEFINED;
        }
        while array.elements().len() < start + length {
            self.push_element(array, Value::UNDEFINED);
        }
        array.set_array_length((start + length) as u32);
    }

    /// The arguments that a `CallSpread` takes from its array. That is a new one
    /// without holes, but for optimized code, which may give the array that was
    /// to be copied: its holes are undefined.
    pub(crate) fn spread_list(&mut self, array: Object) -> List {
        let mut list = List::from_slice(self, array.elements());
        for _ in array.elements().len()..array.array_length() as usize {
            list.push(self, Value::UNDEFINED);
        }
        for value in list.iter_mut().filter(|v| v.is_empty()) {
            *value = Value::UNDEFINED;
        }
        list
    }

    /// `IteratorToList`
    pub fn iterate_to_list(&mut self, iterable: Value) -> Result<List> {
        let mut list = List::new(self);
        self.iterate(iterable, |rt, value| {
            list.push(rt, value);
            Ok(())
        })?;
        Ok(list)
    }

    /// `CreateListFromArrayLike`
    pub fn list_from_array_like(&mut self, value: Value) -> Result<List> {
        let Some(o) = value.as_object() else {
            return self.throw_type("CreateListFromArrayLike called on non-object");
        };
        let length = self.length_of(o)?;
        let mut list = List::with_capacity(self, length.min(1 << 16) as usize);
        for i in 0..length {
            self.tick()?;
            let value = self.get_index(o, i)?;
            list.push(self, value);
        }
        Ok(list)
    }

    // --- for-in -------------------------------------------------------------------

    /// The keys `for`-`in` visits, gathered up front. The loop checks each
    /// again before it is visited, as it may have been deleted.
    /// Also says whether all are the object's own by its shape.
    pub(crate) fn for_in_keys(&mut self, o: Object) -> Result<(List, bool)> {
        if let Some(names) = self.names_for_in(o) {
            return Ok((names, true));
        }
        if (!o.has_flag(flag::EXOTIC) || o.is_array_kind()) && self.inherits_no_names(o) {
            // Nothing to leave out, so there is no need to remember names.
            self.work(o.elements().len().saturating_mul(8))?;
            return Ok((self.enumerable_names_of_ordinary(o), false));
        }
        let mut out = List::new(self);
        let mut seen: opon_syntax::names::FxHashMap<PropertyKey, ()> = Default::default();
        let mut next = Some(o);
        let mut is_first = true;
        while let Some(o) = next {
            next = self.get_prototype_of(o)?;
            // Most prototypes have nothing enumerable; skip building lists.
            let ordinary = !matches!(
                o.kind(),
                Kind::Proxy
                    | Kind::CallableProxy
                    | Kind::TypedArray
                    | Kind::StringObject
                    | Kind::ModuleNamespace
            );
            if ordinary
                && !is_first
                && o.elements_ptr() == crate::object::empty_elements()
                && !o
                    .shape(self)
                    .entries()
                    .iter()
                    .filter(|e| e.key != PropertyKey::NONE)
                    .any(|e| e.attrs & crate::shape::attr::ENUMERABLE != 0 && !e.key.is_symbol())
            {
                // Its hidden properties still shadow later ones.
                let entries = o.shape(self).entries().iter();
                let present = entries.filter(|e| e.key != PropertyKey::NONE);
                seen.extend(present.map(|e| (e.key, ())));
                continue;
            }
            for &key in self.own_keys(o, KeyFilter::Strings)?.iter() {
                let property_key = self.to_property_key(key)?;
                if seen.insert(property_key, ()).is_some() {
                    continue;
                }
                match self.get_own_property(o, property_key)? {
                    Some(p) if p.is_enumerable() => out.push(self, key),
                    Some(_) => {}
                    // Gone since: it shadows nothing.
                    None => {
                        seen.remove(&property_key);
                    }
                }
            }
            is_first = false;
        }
        Ok((out, false))
    }
}

/// Data of `%AsyncFromSyncIteratorPrototype%` objects.
pub struct AsyncFromSyncData {
    pub record: IteratorRecord,
}
impl crate::object::NativeData for AsyncFromSyncData {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut crate::heap::Marker) {
        marker.values(&[self.record.iterator.into(), self.record.next]);
    }
}

impl Runtime {
    /// `CreateAsyncFromSyncIterator`
    pub fn async_from_sync_iterator(&mut self, record: IteratorRecord) -> Result<IteratorRecord> {
        let proto = self.intrinsic(Intrinsic::AsyncFromSyncIteratorPrototype);
        let iterator = self.new_native(Some(proto), AsyncFromSyncData { record });
        self.iterator_direct(iterator)
    }
}
