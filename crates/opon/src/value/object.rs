//! Module for types dealing with JS objects.

use crate::{
    Array, Atom, Ctx, FromAtom, FromJs, IntoAtom, IntoJs, Result, Value, convert::FromIteratorJs,
};
use core::{iter::FusedIterator, marker::PhantomData};
use opon_vm::{self as vm, props::KeyFilter, symbol::Key};

mod property;
pub use property::{Accessor, AsProperty, Property, PropertyFlags};

/// Rust representation of a JavaScript object.
#[derive(Debug, PartialEq, Clone, Hash, Eq)]
#[repr(transparent)]
pub struct Object<'js>(pub(crate) Value<'js>);

impl<'js> Object<'js> {
    /// Create a new JavaScript object
    pub fn new(ctx: Ctx<'js>) -> Result<Self> {
        let object = ctx.make(|rt| rt.new_object())?;
        Ok(Object::from_js_value(ctx, object))
    }

    /// Create a new JavaScript object with a specified prototype
    ///
    /// This is equivalent to `Object.create(proto)` in JavaScript.
    /// Pass `None` to create an object with a null prototype.
    pub fn new_proto(ctx: Ctx<'js>, proto: Option<&Object<'js>>) -> Result<Self> {
        let proto = proto.map(|p| p.raw_object());
        let object = ctx.make(|rt| rt.new_object_with_proto(proto))?;
        Ok(Object::from_js_value(ctx, object))
    }

    /// Get a new value
    pub fn get<K: IntoAtom<'js>, V: FromJs<'js>>(&self, k: K) -> Result<V> {
        let key = k.into_key(self.ctx())?;
        let object = self.raw_object();
        V::from_js(
            self.ctx(),
            self.ctx().run_value(|rt| rt.get(object, key.key()))?,
        )
    }

    /// check whether the object contains a certain key.
    pub fn contains_key<K>(&self, k: K) -> Result<bool>
    where
        K: IntoAtom<'js>,
    {
        let key = k.into_key(self.ctx())?;
        let object = self.raw_object();
        self.ctx().run(|rt| rt.has_property(object, key.key()))
    }

    /// Set a member of an object to a certain value
    pub fn set<K: IntoAtom<'js>, V: IntoJs<'js>>(&self, key: K, value: V) -> Result<()> {
        let key = key.into_key(self.ctx())?;
        let value = value.into_js(self.ctx())?;
        let object = self.raw_object();
        self.ctx()
            .run(|rt| rt.set_property(object, key.key(), value.as_js_value()))
    }

    /// Remove a member of an object
    pub fn remove<K: IntoAtom<'js>>(&self, key: K) -> Result<()> {
        let key = key.into_key(self.ctx())?;
        let object = self.raw_object();
        self.ctx().run(|rt| rt.delete_or_throw(object, key.key()))
    }

    /// Check the object for empty
    pub fn is_empty(&self) -> bool {
        self.keys::<Atom>().next().is_none()
    }

    /// Get the number of properties
    pub fn len(&self) -> usize {
        self.keys::<Atom>().count()
    }

    /// Get own string enumerable property names of an object
    pub fn keys<K: FromAtom<'js>>(&self) -> ObjectKeysIter<'js, K> {
        self.own_keys(Filter::default())
    }

    /// Get own property names of an object
    pub fn own_keys<K: FromAtom<'js>>(&self, filter: Filter) -> ObjectKeysIter<'js, K> {
        ObjectKeysIter {
            state: Some(IterState::new(&self.0, filter.flags)),
            marker: PhantomData,
        }
    }

    /// Get own string enumerable properties of an object
    pub fn props<K: FromAtom<'js>, V: FromJs<'js>>(&self) -> ObjectIter<'js, K, V> {
        self.own_props(Filter::default())
    }

    /// Get own properties of an object
    pub fn own_props<K: FromAtom<'js>, V: FromJs<'js>>(
        &self,
        filter: Filter,
    ) -> ObjectIter<'js, K, V> {
        ObjectIter {
            state: Some(IterState::new(&self.0, filter.flags)),
            object: self.clone(),
            marker: PhantomData,
        }
    }

    /// Get own string enumerable property values of an object
    pub fn values<K: FromAtom<'js>>(&self) -> ObjectValuesIter<'js, K> {
        self.own_values(Filter::default())
    }

    /// Get own property values of an object
    pub fn own_values<K: FromAtom<'js>>(&self, filter: Filter) -> ObjectValuesIter<'js, K> {
        ObjectValuesIter {
            state: Some(IterState::new(&self.0, filter.flags)),
            object: self.clone(),
            marker: PhantomData,
        }
    }

    /// Get an object prototype
    ///
    /// Objects can have no prototype, in this case this function will return null.
    pub fn get_prototype(&self) -> Option<Object<'js>> {
        let object = self.raw_object();
        // Only the trap of a proxy can fail.
        let proto = self
            .ctx()
            .run(|rt| rt.get_prototype_of(object))
            .ok()
            .flatten()?;
        Some(Object::from_js_value(self.ctx().clone(), proto))
    }

    /// Set an object prototype
    ///
    /// If called with None the function will set the prototype of the object to null.
    ///
    /// This function will error if setting the prototype causes a cycle in the prototype chain.
    pub fn set_prototype(&self, proto: Option<&Object<'js>>) -> Result<()> {
        let (object, proto) = (self.raw_object(), proto.map(|p| p.raw_object()));
        self.ctx().run(|rt| {
            if rt.set_prototype_of(object, proto)? {
                return Ok(());
            }
            rt.throw_type("The prototype of this object cannot be changed so")
        })
    }

    /// Check instance of object
    pub fn is_instance_of(&self, class: impl AsRef<Value<'js>>) -> bool {
        let class = class.as_ref().as_js_value();
        self.ctx()
            .run(|rt| rt.instance_of(self.as_js_value(), class))
            .unwrap_or(false)
    }

    /// Freezes the object: its properties can neither change nor go away, and
    /// none can be added.
    pub fn freeze(&self) -> Result<()> {
        self.seal_with(true)
    }

    /// Seals the object: properties cannot be added or removed.
    pub fn seal(&self) -> Result<()> {
        self.seal_with(false)
    }

    fn seal_with(&self, freeze: bool) -> Result<()> {
        let object = self.raw_object();
        self.ctx().run(|rt| {
            if rt.set_integrity(object, freeze)? {
                return Ok(());
            }
            rt.throw_type("The object cannot be frozen or sealed")
        })
    }

    /// Prevents that properties are added.
    pub fn prevent_extensions(&self) -> Result<()> {
        let object = self.raw_object();
        self.ctx().run(|rt| {
            if rt.prevent_extensions(object)? {
                return Ok(());
            }
            rt.throw_type("Cannot prevent extensions")
        })
    }

    /// Whether properties can be added.
    pub fn is_extensible(&self) -> Result<bool> {
        let object = self.raw_object();
        self.ctx().run(|rt| rt.is_extensible(object))
    }

    /// An own property with its attributes, without calling getters.
    pub fn get_own_property<K: IntoAtom<'js>>(
        &self,
        key: K,
    ) -> Result<Option<crate::class::PropertyDescriptor<'js>>> {
        let atom = key.into_atom(self.ctx())?;
        let object = self.raw_object();
        let Some(property) = self
            .ctx()
            .run(|rt| rt.get_own_property(object, atom.key()))?
        else {
            return Ok(None);
        };
        let desc = property.descriptor();
        let value = |v: Option<vm::Value>| {
            Value::from_js_value(self.ctx().clone(), v.unwrap_or(vm::Value::UNDEFINED))
        };
        Ok(Some(crate::class::PropertyDescriptor {
            value: value(desc.value),
            getter: value(desc.get),
            setter: value(desc.set),
            configurable: property.is_configurable(),
            enumerable: property.is_enumerable(),
            writable: property.is_writable(),
            is_getset: desc.is_accessor(),
        }))
    }

    /// Convert into an array
    pub fn into_array(self) -> Option<Array<'js>> {
        if self.is_array() {
            Some(Array(self))
        } else {
            None
        }
    }
}

/// The property filter
#[derive(Debug, Clone, Copy)]
#[repr(transparent)]
pub struct Filter {
    flags: u8,
}
const STRING: u8 = 1;
const SYMBOL: u8 = 2;
const PRIVATE: u8 = 4;
const ENUM_ONLY: u8 = 8;

/// Include only enumerable string properties by default
impl Default for Filter {
    fn default() -> Self {
        Self::new().string().enum_only()
    }
}

impl Filter {
    /// Create filter which includes nothing
    pub fn new() -> Self {
        Self { flags: 0 }
    }

    /// Include string properties
    #[must_use]
    pub fn string(mut self) -> Self {
        self.flags |= STRING;
        self
    }

    /// Include symbol properties
    #[must_use]
    pub fn symbol(mut self) -> Self {
        self.flags |= SYMBOL;
        self
    }

    /// Include private properties
    #[must_use]
    pub fn private(mut self) -> Self {
        self.flags |= PRIVATE;
        self
    }

    /// Include only enumerable properties
    #[must_use]
    pub fn enum_only(mut self) -> Self {
        self.flags |= ENUM_ONLY;
        self
    }
}

struct IterState<'js> {
    keys: alloc::vec::IntoIter<Atom<'js>>,
}

impl<'js> IterState<'js> {
    fn new(obj: &Value<'js>, flags: u8) -> Result<Self> {
        let ctx = obj.ctx();
        let object = obj.raw_object();
        let filter = match flags & (STRING | SYMBOL) {
            STRING => KeyFilter::Strings,
            SYMBOL => KeyFilter::Symbols,
            0 => {
                return Ok(IterState {
                    keys: Vec::new().into_iter(),
                });
            }
            _ => KeyFilter::All,
        };
        let atom = |value: vm::Value, rt: &mut vm::Runtime| {
            let key = rt
                .to_property_key(value)
                .expect("keys are strings and symbols");
            Atom::from_key(ctx.clone(), key)
        };
        let mut keys = ctx.run(|rt| {
            if flags & ENUM_ONLY != 0 && filter == KeyFilter::Strings {
                let names = rt.enumerable_own_names(object)?;
                return Ok(names.iter().map(|&name| atom(name, rt)).collect());
            }
            let names = rt.own_keys(object, filter)?;
            let mut keys = Vec::with_capacity(names.len());
            for &name in names.iter() {
                let atom = atom(name, rt);
                if flags & ENUM_ONLY == 0
                    || rt
                        .get_own_property(object, atom.key())?
                        .is_some_and(|p| p.is_enumerable())
                {
                    keys.push(atom);
                }
            }
            Ok(keys)
        })?;
        if flags & PRIVATE != 0 {
            // `#names` are symbols that no JavaScript code can list.
            let entries = object.shape(ctx.rt()).entries();
            let private = entries.iter().filter(|e| match e.key.get() {
                _ if e.key == vm::PropertyKey::NONE => false,
                Key::Symbol(symbol) => symbol.is_private(),
                _ => false,
            });
            keys.extend(private.map(|e| Atom::from_key(ctx.clone(), e.key)));
        }
        Ok(IterState {
            keys: keys.into_iter(),
        })
    }
}

impl<'js> Iterator for IterState<'js> {
    type Item = Atom<'js>;

    fn next(&mut self) -> Option<Self::Item> {
        self.keys.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.keys.size_hint()
    }
}

impl<'js> DoubleEndedIterator for IterState<'js> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.keys.next_back()
    }
}

impl<'js> ExactSizeIterator for IterState<'js> {}

impl<'js> FusedIterator for IterState<'js> {}

/// The iterator for an object own keys
pub struct ObjectKeysIter<'js, K> {
    state: Option<Result<IterState<'js>>>,
    marker: PhantomData<K>,
}

impl<'js, K> Iterator for ObjectKeysIter<'js, K>
where
    K: FromAtom<'js>,
{
    type Item = Result<K>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(Ok(state)) = &mut self.state {
            match state.next() {
                Some(atom) => Some(K::from_atom(atom)),
                None => {
                    self.state = None;
                    None
                }
            }
        } else if self.state.is_none() {
            None
        } else if let Some(Err(error)) = self.state.take() {
            Some(Err(error))
        } else {
            unreachable!();
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}

impl<'js, K> DoubleEndedIterator for ObjectKeysIter<'js, K>
where
    K: FromAtom<'js>,
{
    fn next_back(&mut self) -> Option<Self::Item> {
        if let Some(Ok(state)) = &mut self.state {
            match state.next_back() {
                Some(atom) => Some(K::from_atom(atom)),
                None => {
                    self.state = None;
                    None
                }
            }
        } else if self.state.is_none() {
            None
        } else if let Some(Err(error)) = self.state.take() {
            Some(Err(error))
        } else {
            unreachable!();
        }
    }
}

impl<'js, K> ExactSizeIterator for ObjectKeysIter<'js, K>
where
    K: FromAtom<'js>,
{
    fn len(&self) -> usize {
        if let Some(Ok(state)) = &self.state {
            state.len()
        } else {
            0
        }
    }
}

impl<'js, K> FusedIterator for ObjectKeysIter<'js, K> where K: FromAtom<'js> {}

/// The iterator for an object own properties
pub struct ObjectIter<'js, K, V> {
    state: Option<Result<IterState<'js>>>,
    object: Object<'js>,
    marker: PhantomData<(K, V)>,
}

impl<'js, K, V> Iterator for ObjectIter<'js, K, V>
where
    K: FromAtom<'js>,
    V: FromJs<'js>,
{
    type Item = Result<(K, V)>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(Ok(state)) = &mut self.state {
            match state.next() {
                Some(atom) => Some(
                    K::from_atom(atom.clone())
                        .and_then(|key| self.object.get(atom).map(|val| (key, val))),
                ),
                None => {
                    self.state = None;
                    None
                }
            }
        } else if self.state.is_none() {
            None
        } else if let Some(Err(error)) = self.state.take() {
            Some(Err(error))
        } else {
            unreachable!();
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}

impl<'js, K, V> DoubleEndedIterator for ObjectIter<'js, K, V>
where
    K: FromAtom<'js>,
    V: FromJs<'js>,
{
    fn next_back(&mut self) -> Option<Self::Item> {
        if let Some(Ok(state)) = &mut self.state {
            match state.next_back() {
                Some(atom) => Some(
                    K::from_atom(atom.clone())
                        .and_then(|key| self.object.get(atom).map(|val| (key, val))),
                ),
                None => {
                    self.state = None;
                    None
                }
            }
        } else if self.state.is_none() {
            None
        } else if let Some(Err(error)) = self.state.take() {
            Some(Err(error))
        } else {
            unreachable!();
        }
    }
}

impl<'js, K, V> ExactSizeIterator for ObjectIter<'js, K, V>
where
    K: FromAtom<'js>,
    V: FromJs<'js>,
{
    fn len(&self) -> usize {
        if let Some(Ok(state)) = &self.state {
            state.len()
        } else {
            0
        }
    }
}

impl<'js, K, V> FusedIterator for ObjectIter<'js, K, V>
where
    K: FromAtom<'js>,
    V: FromJs<'js>,
{
}

/// The iterator for an object own property values
pub struct ObjectValuesIter<'js, V> {
    state: Option<Result<IterState<'js>>>,
    object: Object<'js>,
    marker: PhantomData<V>,
}

impl<'js, V> Iterator for ObjectValuesIter<'js, V>
where
    V: FromJs<'js>,
{
    type Item = Result<V>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(Ok(state)) = &mut self.state {
            match state.next() {
                Some(atom) => Some(self.object.get(atom)),
                None => {
                    self.state = None;
                    None
                }
            }
        } else if self.state.is_none() {
            None
        } else if let Some(Err(error)) = self.state.take() {
            Some(Err(error))
        } else {
            unreachable!();
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}

impl<'js, V> DoubleEndedIterator for ObjectValuesIter<'js, V>
where
    V: FromJs<'js>,
{
    fn next_back(&mut self) -> Option<Self::Item> {
        if let Some(Ok(state)) = &mut self.state {
            match state.next_back() {
                Some(atom) => Some(self.object.get(atom)),
                None => {
                    self.state = None;
                    None
                }
            }
        } else if self.state.is_none() {
            None
        } else if let Some(Err(error)) = self.state.take() {
            Some(Err(error))
        } else {
            unreachable!();
        }
    }
}

impl<'js, V> ExactSizeIterator for ObjectValuesIter<'js, V>
where
    V: FromJs<'js>,
{
    fn len(&self) -> usize {
        if let Some(Ok(state)) = &self.state {
            state.len()
        } else {
            0
        }
    }
}

impl<'js, V> FusedIterator for ObjectValuesIter<'js, V> where V: FromJs<'js> {}

impl<'js> IntoIterator for Object<'js> {
    type Item = Result<(Atom<'js>, Value<'js>)>;
    type IntoIter = ObjectIter<'js, Atom<'js>, Value<'js>>;

    fn into_iter(self) -> Self::IntoIter {
        let flags = STRING;
        ObjectIter {
            state: Some(IterState::new(&self.0, flags)),
            object: self,
            marker: PhantomData,
        }
    }
}

impl<'js, K, V> FromIteratorJs<'js, (K, V)> for Object<'js>
where
    K: IntoAtom<'js>,
    V: IntoJs<'js>,
{
    type Item = (Atom<'js>, Value<'js>);

    fn from_iter_js<T>(ctx: &Ctx<'js>, iter: T) -> Result<Self>
    where
        T: IntoIterator<Item = (K, V)>,
    {
        let object = Object::new(ctx.clone())?;
        for (key, value) in iter {
            let key = key.into_atom(ctx)?;
            let value = value.into_js(ctx)?;
            object.set(key, value)?;
        }
        Ok(object)
    }
}

#[cfg(test)]
mod test {
    use crate::*;

    #[test]
    fn from_javascript() {
        test_with(|ctx| {
            let val: Object = ctx
                .eval(
                    r#"
                let obj = {};
                obj['a'] = 3;
                obj[3] = 'a';
                obj
            "#,
                )
                .unwrap();

            let text: StdString = val.get(3).unwrap();
            assert_eq!(text, "a");
            let int: i32 = val.get("a").unwrap();
            assert_eq!(int, 3);
            let int: StdString = val.get(3).unwrap();
            assert_eq!(int, "a");
            val.set("hallo", "foo").unwrap();
            let text: StdString = val.get("hallo").unwrap();
            assert_eq!(text, "foo".to_string());
            val.remove("hallo").unwrap();
            let text: Option<StdString> = val.get("hallo").unwrap();
            assert_eq!(text, None);
        });
    }

    #[test]
    fn types() {
        test_with(|ctx| {
            let val: Object = ctx
                .eval(
                    r#"
                let array_3 = [];
                array_3[3] = "foo";
                array_3[99] = 4;
                ({
                    array_1: [0,1,2,3,4,5],
                    array_2: [0,"foo",{},undefined,4,5],
                    array_3: array_3,
                    func_1: () => 1,
                    func_2: function(){ return "foo"},
                    obj_1: {
                        a: 1,
                        b: "foo",
                    },
                })
                "#,
                )
                .unwrap();
            assert!(val.get::<_, Object>("array_1").unwrap().is_array());
            assert!(val.get::<_, Object>("array_2").unwrap().is_array());
            assert!(val.get::<_, Object>("array_3").unwrap().is_array());
            assert!(val.get::<_, Object>("func_1").unwrap().is_function());
            assert!(val.get::<_, Object>("func_2").unwrap().is_function());
            assert!(!val.get::<_, Object>("obj_1").unwrap().is_function());
            assert!(!val.get::<_, Object>("obj_1").unwrap().is_array());
        })
    }

    #[test]
    fn own_keys_iter() {
        test_with(|ctx| {
            let val: Object = ctx
                .eval(
                    r#"
                   ({
                     123: 123,
                     str: "abc",
                     arr: [],
                     '': undefined,
                   })
                "#,
                )
                .unwrap();
            let keys = val.keys().collect::<Result<Vec<StdString>>>().unwrap();
            assert_eq!(keys.len(), 4);
            assert_eq!(keys[0], "123");
            assert_eq!(keys[1], "str");
            assert_eq!(keys[2], "arr");
            assert_eq!(keys[3], "");
        })
    }

    #[test]
    fn own_props_iter() {
        test_with(|ctx| {
            let val: Object = ctx
                .eval(
                    r#"
                   ({
                     123: "",
                     str: "abc",
                     '': "def",
                   })
                "#,
                )
                .unwrap();
            let pairs = val
                .props()
                .collect::<Result<Vec<(StdString, StdString)>>>()
                .unwrap();
            assert_eq!(pairs.len(), 3);
            assert_eq!(pairs[0].0, "123");
            assert_eq!(pairs[0].1, "");
            assert_eq!(pairs[1].0, "str");
            assert_eq!(pairs[1].1, "abc");
            assert_eq!(pairs[2].0, "");
            assert_eq!(pairs[2].1, "def");
        })
    }

    #[test]
    fn into_iter() {
        test_with(|ctx| {
            let val: Object = ctx
                .eval(
                    r#"
                   ({
                     123: 123,
                     str: "abc",
                     arr: [],
                     '': undefined,
                   })
                "#,
                )
                .unwrap();
            let pairs = val.into_iter().collect::<Result<Vec<_>>>().unwrap();
            assert_eq!(pairs.len(), 4);
            assert_eq!(pairs[0].0.clone().to_string().unwrap(), "123");
            assert_eq!(i32::from_js(&ctx, pairs[0].1.clone()).unwrap(), 123);
            assert_eq!(pairs[1].0.clone().to_string().unwrap(), "str");
            assert_eq!(StdString::from_js(&ctx, pairs[1].1.clone()).unwrap(), "abc");
            assert_eq!(pairs[2].0.clone().to_string().unwrap(), "arr");
            assert_eq!(Array::from_js(&ctx, pairs[2].1.clone()).unwrap().len(), 0);
            assert_eq!(pairs[3].0.clone().to_string().unwrap(), "");
            assert_eq!(
                Undefined::from_js(&ctx, pairs[3].1.clone()).unwrap(),
                Undefined
            );
        })
    }

    #[test]
    fn iter_take() {
        test_with(|ctx| {
            let val: Object = ctx
                .eval(
                    r#"
                   ({
                     123: 123,
                     str: "abc",
                     arr: [],
                     '': undefined,
                   })
                "#,
                )
                .unwrap();
            let keys = val
                .keys()
                .take(1)
                .collect::<Result<Vec<StdString>>>()
                .unwrap();
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0], "123");
        })
    }

    #[test]
    fn new_proto_with_empty_prototype() {
        test_with(|ctx| {
            // Object.create({}) equivalent — prototype should be an empty object
            let proto = Object::new(ctx.clone()).unwrap();
            let obj = Object::new_proto(ctx.clone(), Some(&proto)).unwrap();
            obj.set("a", 1).unwrap();

            let got_proto = obj.get_prototype().expect("should have a prototype");
            // The prototype itself should have no own enumerable properties
            assert_eq!(got_proto.keys::<StdString>().count(), 0);
            // But the object's own properties should work
            let v: i32 = obj.get("a").unwrap();
            assert_eq!(v, 1);
        })
    }

    #[test]
    fn new_proto_with_null_prototype() {
        test_with(|ctx| {
            // Object.create(null) equivalent
            let obj = Object::new_proto(ctx.clone(), None).unwrap();
            obj.set("x", 42).unwrap();

            assert!(obj.get_prototype().is_none());
            let v: i32 = obj.get("x").unwrap();
            assert_eq!(v, 42);
        })
    }

    #[test]
    fn new_proto_console_namespace() {
        // Reproduces the exact scenario from issue #572
        test_with(|ctx| {
            let proto = Object::new(ctx.clone()).unwrap();
            let console = Object::new_proto(ctx.clone(), Some(&proto)).unwrap();
            ctx.globals().set("console", console).unwrap();

            let names: Array = ctx
                .eval("Object.getOwnPropertyNames(Object.getPrototypeOf(console))")
                .unwrap();
            assert_eq!(names.len(), 0);
        })
    }

    #[test]
    fn collect_js() {
        test_with(|ctx| {
            let object = [("a", "bc"), ("$_", ""), ("", "xyz")]
                .iter()
                .cloned()
                .collect_js::<Object>(&ctx)
                .unwrap();
            assert_eq!(
                StdString::from_js(&ctx, object.get("a").unwrap()).unwrap(),
                "bc"
            );
            assert_eq!(
                StdString::from_js(&ctx, object.get("$_").unwrap()).unwrap(),
                ""
            );
            assert_eq!(
                StdString::from_js(&ctx, object.get("").unwrap()).unwrap(),
                "xyz"
            );
        })
    }
}
