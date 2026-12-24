//! Properties that are made when they are first looked at, for large built-in
//! objects that most programs never use.
//!
//! Until then, the slot holds an accessor whose getter is a [`LazyValue`]
//! instead of a function. Inline caches make the value before they learn
//! anything about the property, and all else ends up in `get_own_property` and
//! `define_own_property`, which replace the accessor by the ordinary data
//! property it stands for. Nothing else can tell the difference.

use crate::cell::{Kind, flag};
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::props::Property;
use crate::realm::{ALL_INTRINSICS, Intrinsic, Realm};
use crate::runtime::Runtime;
use crate::shape::attr;
use crate::symbol::PropertyKey;
use crate::value::Value;

enum Make {
    Plain(fn(&mut Runtime) -> Value),
    With(fn(&mut Runtime, Value) -> Value, Value),
    /// One for all such properties of an object: the accessor's setter is the
    /// number of the intrinsic.
    Intrinsic,
}
struct LazyValue {
    make: Make,
    /// The realm to make it in.
    realm: Realm,
}
impl NativeData for LazyValue {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.realm.as_cell());
        if let Make::With(_, data) = self.make {
            marker.value(data);
        }
    }
}

impl Runtime {
    /// Defines a data property whose value is made by `make`, in the current
    /// realm, when it is first needed.
    pub fn define_lazy(
        &mut self,
        o: Object,
        name: &str,
        attrs: u8,
        make: fn(&mut Runtime) -> Value,
    ) {
        let key = self.key(name);
        self.put_lazy(o, key, attrs, Make::Plain(make));
    }
    /// `define_lazy` for a `make` that is given `data`.
    pub fn define_lazy_with(
        &mut self,
        o: Object,
        key: PropertyKey,
        attrs: u8,
        make: fn(&mut Runtime, Value) -> Value,
        data: Value,
    ) {
        self.put_lazy(o, key, attrs, Make::With(make, data));
    }
    /// Defines data properties whose values are intrinsics of the current
    /// realm, which are asked for when they are first needed.
    pub(crate) fn define_lazy_intrinsics(
        &mut self,
        o: Object,
        attrs: u8,
        list: &[(&str, Intrinsic)],
    ) {
        let lazy = self.new_internal(LazyValue {
            make: Make::Intrinsic,
            realm: self.realm,
        });
        for &(name, which) in list {
            let key = self.key(name);
            let number = Value::int(which as i32);
            let slot = self.new_accessor(lazy.to_value(), number).to_slot();
            self.put_own(o, key, slot, attrs | attr::ACCESSOR);
        }
        o.set_flag(flag::LAZY_PROPERTIES);
    }
    fn put_lazy(&mut self, o: Object, key: PropertyKey, attrs: u8, make: Make) {
        let lazy = self.new_internal(LazyValue {
            make,
            realm: self.realm,
        });
        let slot = self
            .new_accessor(lazy.to_value(), Value::UNDEFINED)
            .to_slot();
        self.put_own(o, key, slot, attrs | attr::ACCESSOR);
        o.set_flag(flag::LAZY_PROPERTIES);
    }

    /// Makes the value of a property if it is a lazy one.
    #[inline]
    pub(crate) fn make_lazy_property(&mut self, o: Object, key: PropertyKey) {
        if o.has_flag(flag::LAZY_PROPERTIES)
            && let Some(property) = self.ordinary_own_property(o, key)
            && property.attrs & attr::ACCESSOR != 0
        {
            self.make_if_lazy(o, key, property);
        }
    }

    #[cold]
    fn make_if_lazy(&mut self, o: Object, key: PropertyKey, property: Property) {
        let Some(accessor) = property.accessor() else {
            return;
        };
        let Some(lazy) = Internal::<LazyValue>::from_value(accessor.get()) else {
            return;
        };
        let value = match lazy.make {
            Make::Plain(make) => self.in_realm(lazy.realm, make),
            Make::With(make, data) => self.in_realm(lazy.realm, |rt| make(rt, data)),
            Make::Intrinsic => {
                let which = ALL_INTRINSICS[accessor.set().as_int() as usize];
                self.intrinsic_of(lazy.realm, which).into()
            }
        };
        // Its attributes may have changed: by `Object.freeze`, say.
        let attrs = property.attrs & !attr::ACCESSOR;
        let shape = o.shape(self);
        match shape.lookup(key) {
            // Caches never learn the accessor, so to them nothing changes.
            Some((slot, _)) if shape.is_dictionary() => {
                self.dictionary_set_unseen_attrs(shape, slot, attrs);
                o.set_slot(shape, slot, value);
            }
            _ => self.put_own(o, key, value, attrs),
        }
    }
}
