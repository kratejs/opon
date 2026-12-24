//! Objects that wrap a primitive: `new String("x")` and the like.

use crate::cell::{Kind, flag};
use crate::heap::Marker;
use crate::object::{NativeData, Object};
use crate::runtime::Runtime;
use crate::value::Value;

macro_rules! wrappers {
    ($($name:ident: $kind:ident,)*) => {
        $(pub struct $name(pub Value);
        impl NativeData for $name {
            const KIND: Kind = Kind::$kind;
            fn trace(&self, marker: &mut Marker) {
                marker.value(self.0);
            }
        })*
    };
}
wrappers! {
    BooleanData: Boolean, NumberData: Number, StringData: StringObject,
    SymbolData: SymbolObject, BigIntData: BigIntObject,
}

impl Runtime {
    /// The primitive in a wrapper object. Undefined for other objects.
    pub fn primitive_value(&self, o: Object) -> Value {
        match o.kind() {
            Kind::Boolean => o.data::<BooleanData>().unwrap().0,
            Kind::Number => o.data::<NumberData>().unwrap().0,
            Kind::StringObject => o.data::<StringData>().unwrap().0,
            Kind::SymbolObject => o.data::<SymbolData>().unwrap().0,
            Kind::BigIntObject => o.data::<BigIntData>().unwrap().0,
            _ => Value::UNDEFINED,
        }
    }

    pub(crate) fn wrap_primitive(&mut self, value: Value) -> Object {
        let proto = self.prototype_of_primitive(value);
        self.new_wrapper(value, proto)
    }

    /// A wrapper of `value` with a given prototype.
    pub fn new_wrapper(&mut self, value: Value, proto: Object) -> Object {
        let proto = Some(proto);
        if value.is_number() {
            return self.new_native(proto, NumberData(value));
        }
        if value.is_bool() {
            return self.new_native(proto, BooleanData(value));
        }
        match value.kind() {
            Some(Kind::String) => {
                let o = self.new_native(proto, StringData(value));
                o.set_flag(flag::EXOTIC);
                o
            }
            Some(Kind::Symbol) => self.new_native(proto, SymbolData(value)),
            Some(Kind::BigInt) => self.new_native(proto, BigIntData(value)),
            _ => unreachable!("not a primitive that has a wrapper"),
        }
    }
}
