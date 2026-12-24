//! The `arguments` object.

use crate::cell::{Kind, flag};
use crate::heap::Marker;
use crate::object::{NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::Runtime;
use crate::scope::Scope;
use crate::shape::{Shape, attr};
use crate::symbol::PropertyKey;
use crate::value::Value;

/// For mapped arguments: the scope that holds the parameters and the slot of
/// each argument that still shares one.
pub struct ArgumentsData {
    scope: Value,
    slots: Vec<Option<u16>>,
}
impl NativeData for ArgumentsData {
    const KIND: Kind = Kind::Arguments;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.scope);
    }
}

fn slot(o: Object, i: u32) -> Option<(Scope, usize)> {
    let data = o.data::<ArgumentsData>()?;
    let slot = (*data.slots.get(i as usize)?)?;
    // SAFETY: a mapped slot exists only when the scope does.
    Some((unsafe { Scope::from_value(data.scope) }, slot as usize))
}

/// The value of an element that shares a parameter's variable.
pub fn mapped(o: Object, i: u32) -> Option<Value> {
    slot(o, i).map(|(scope, slot)| scope.get(slot))
}
pub fn set_mapped(o: Object, i: u32, value: Value) {
    if let Some((scope, slot)) = slot(o, i) {
        scope.set(slot, value);
    }
}
pub fn unmap(o: Object, i: u32) {
    if let Some(mut data) = o.data::<ArgumentsData>()
        && let Some(slot) = data.slots.get_mut(i as usize)
    {
        *slot = None;
    }
}

impl Runtime {
    /// Makes the arguments object of a call. Sloppy functions with simple
    /// parameters let it show the `callee`. `mapping` gives the scope and slots
    /// of the parameters it shares.
    pub(crate) fn new_arguments(
        &mut self,
        args: &[Value],
        callee: Option<Object>,
        mapping: Option<(Scope, Vec<Option<u16>>)>,
    ) -> Object {
        let is_mapped = mapping.is_some();
        let data = match mapping {
            Some((scope, mut slots)) => {
                slots.truncate(args.len());
                ArgumentsData {
                    scope: scope.to_value(),
                    slots,
                }
            }
            None => ArgumentsData {
                scope: Value::EMPTY,
                slots: Vec::new(),
            },
        };
        let proto = self.intrinsic(Intrinsic::ObjectPrototype);
        let o = self.new_native(Some(proto), data);
        if is_mapped {
            o.set_flag(flag::EXOTIC);
        }
        self.reserve_elements(o, args.len());
        args.iter().for_each(|&v| self.push_element(o, v));
        let shape = self.arguments_shape(o, callee.is_none());
        let callee = match callee {
            Some(callee) => callee.into(),
            None => self.callee_thrower(),
        };
        let values = self.intrinsic(Intrinsic::ArrayValues).into();
        self.fill_new(o, shape, &[args.len().into(), values, callee]);
        o
    }

    /// The shape of arguments objects that have all their properties. `o` is
    /// one that has none yet.
    fn arguments_shape(&mut self, o: Object, throws: bool) -> Shape {
        if let Some(shape) = self.realm.arguments_shapes[throws as usize] {
            return shape;
        }
        let iterator = PropertyKey::symbol(self.symbols.iterator);
        let callee = if throws { attr::ACCESSOR } else { attr::HIDDEN };
        let mut shape = o.shape(self);
        for (key, attrs) in [
            (self.names.length, attr::HIDDEN),
            (iterator, attr::HIDDEN),
            (self.names.callee, callee),
        ] {
            shape = self.shape_after_add(shape, key, attrs);
        }
        self.realm.arguments_shapes[throws as usize] = Some(shape);
        shape
    }

    /// What strict functions have for `callee`.
    fn callee_thrower(&mut self) -> Value {
        if let Some(accessor) = self.realm.callee_thrower {
            return accessor.to_slot();
        }
        let thrower = self.intrinsic(Intrinsic::ThrowTypeError).into();
        let accessor = self.new_accessor(thrower, thrower);
        self.realm.callee_thrower = Some(accessor);
        accessor.to_slot()
    }
}
