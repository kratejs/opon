//! What the builder knows at a point of the program: where the value of every
//! frame register is, and facts that hold there about objects and memory.
//!
//! Facts are flow-sensitive. They are how checks and loads are not repeated:
//! a check adds one, whatever could make it false removes it. An [`Effects`]
//! says what a stretch of code may do to facts; loops are entered with the
//! facts that survive one round of their own body.

use super::ir::*;
use std::collections::BTreeSet;
use std::rc::Rc;

/// A frame register, by its distance from the outermost frame's base.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    /// Its value, or `NO_VALUE` when it is only in memory or dead.
    pub v: V,
    /// Memory holds the value too.
    pub clean: bool,
    /// The type of the word in memory, if it holds the value. It can differ
    /// from the type of `v`: 1 may be an int there and a double here.
    pub ty: Ty,
}
impl Slot {
    pub const DEAD: Slot = Slot {
        v: NO_VALUE,
        clean: false,
        ty: Ty::NONE,
    };
    pub fn is_dead(&self) -> bool {
        self.v == NO_VALUE && !self.clean
    }
    pub fn in_memory(ty: Ty) -> Slot {
        Slot {
            v: NO_VALUE,
            clean: true,
            ty,
        }
    }
}

/// A place in memory. Places of different sort or offset never overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Place {
    /// A property slot inside an object, by byte offset.
    Inline(u32),
    /// `ObjectCell::slots`
    Slots,
    /// A property slot in a slots cell.
    Far(u32),
    /// `ObjectCell::elements`
    Elements,
    /// `ElementsCell::len`
    ElementsLen,
    /// An element; its index is the second value of the key.
    Element,
    /// `ArrayCell::length`
    Length,
    /// A variable in a scope.
    Scoped(u32),
    /// Fields that never change once set: a scope's parent, a function's
    /// scope, by offset.
    Fixed(u32),
    /// Fields of a typed array, by offset.
    Typed(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known {
    pub base: V,
    pub index: V,
    pub place: Place,
    pub value: V,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The prototype epoch is the one the code was compiled for.
    pub epoch: bool,
    /// No prototype has integer-keyed properties.
    pub no_indexed: bool,
    /// Shapes of objects.
    pub shapes: Vec<(V, u32)>,
    /// Arrays whose elements may be written.
    pub writable: Vec<V>,
    /// Element cells known to be dense.
    pub dense: Vec<V>,
    /// Checked `index < limit`.
    pub in_bounds: Vec<(V, V)>,
    /// Memory contents.
    pub memory: Vec<Known>,
    /// Words that were found to be numbers, with the double of each. Values
    /// never change, so only losing the registers ends this.
    pub floats: Vec<(V, V)>,
}

/// What code may have done, without saying to which object.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Effects {
    /// Machine registers were lost, and anything may have happened.
    pub calls: bool,
    /// Anything may have happened.
    pub all: bool,
    /// Places written.
    pub places: BTreeSet<Place>,
    /// Shapes that objects may have lost.
    pub shapes: BTreeSet<u32>,
}
impl Effects {
    pub fn covers(&self, other: &Effects) -> bool {
        (self.calls || !other.calls)
            && (self.all
                || !other.all
                    && self.places.is_superset(&other.places)
                    && self.shapes.is_superset(&other.shapes))
    }
    pub fn add(&mut self, other: &Effects) {
        self.calls |= other.calls;
        self.all |= other.all;
        self.places.extend(&other.places);
        self.shapes.extend(&other.shapes);
    }
}

/// Remembered facts per kind; the oldest go first.
const MAX_KNOWN: usize = 48;

impl Facts {
    pub fn shape(&self, v: V) -> Option<u32> {
        self.shapes.iter().find(|s| s.0 == v).map(|s| s.1)
    }
    pub fn set_shape(&mut self, v: V, shape: u32) {
        self.shapes.retain(|s| s.0 != v);
        self.shapes.push((v, shape));
    }
    pub fn load(&self, base: V, index: V, place: Place) -> Option<V> {
        self.memory
            .iter()
            .find(|k| k.base == base && k.index == index && k.place == place)
            .map(|k| k.value)
    }
    pub fn learn(&mut self, base: V, index: V, place: Place, value: V) {
        if self.memory.len() >= MAX_KNOWN {
            self.memory.remove(0);
        }
        self.memory.push(Known {
            base,
            index,
            place,
            value,
        });
    }
    pub fn float(&self, v: V) -> Option<V> {
        self.floats.iter().find(|f| f.0 == v).map(|f| f.1)
    }
    pub fn learn_float(&mut self, v: V, float: V) {
        if self.floats.len() >= MAX_KNOWN {
            self.floats.remove(0);
        }
        self.floats.push((v, float));
    }
    /// Forgets what a write to `place` of some object may change. `distinct`
    /// tells bases that cannot be that object.
    pub fn wrote(&mut self, place: Place, distinct: impl Fn(V) -> bool) {
        self.memory.retain(|k| k.place != place || distinct(k.base));
    }
    /// Some object with shape `old` got another one.
    pub fn left_shape(&mut self, old: u32) {
        self.shapes.retain(|s| s.1 != old);
    }
    pub fn apply(&mut self, effects: &Effects) {
        if effects.calls {
            *self = Facts::default();
            return;
        }
        if effects.all {
            self.clobber();
            return;
        }
        effects
            .places
            .iter()
            .for_each(|&p| self.wrote(p, |_| false));
        effects.shapes.iter().for_each(|&s| self.left_shape(s));
    }
    /// JavaScript may have run, but values are still in registers.
    pub fn clobber(&mut self) {
        self.epoch = false;
        self.no_indexed = false;
        self.shapes.clear();
        self.writable.clear();
        self.dense.clear();
        self.memory.retain(|k| matches!(k.place, Place::Fixed(_)));
        self.in_bounds.clear();
    }
    /// `new` is the same JavaScript value as `old`, better known.
    pub fn rename(&mut self, old: V, new: V) {
        let fix = |v: &mut V| {
            if *v == old {
                *v = new;
            }
        };
        self.shapes.iter_mut().for_each(|s| fix(&mut s.0));
        self.writable.iter_mut().for_each(fix);
        self.floats.iter_mut().for_each(|f| fix(&mut f.0));
        for k in &mut self.memory {
            fix(&mut k.base);
            fix(&mut k.index);
            fix(&mut k.value);
        }
    }
    /// Keeps what also holds in `other`.
    pub fn intersect(&mut self, other: &Facts) {
        self.epoch &= other.epoch;
        self.no_indexed &= other.no_indexed;
        self.shapes.retain(|s| other.shapes.contains(s));
        self.writable.retain(|v| other.writable.contains(v));
        self.dense.retain(|v| other.dense.contains(v));
        self.in_bounds.retain(|b| other.in_bounds.contains(b));
        self.memory.retain(|k| other.memory.contains(k));
        self.floats.retain(|f| other.floats.contains(f));
    }
}

/// Something that is copied when it is changed: most copies of an environment,
/// one for each way out of a block, are only looked at.
#[derive(Debug)]
pub struct Shared<T>(Option<Rc<T>>);
/// What `Shared` holds without having been given anything.
pub trait Empty: Clone + 'static {
    const EMPTY: &'static Self;
}
impl Empty for Facts {
    const EMPTY: &'static Facts = &Facts {
        epoch: false,
        no_indexed: false,
        shapes: Vec::new(),
        writable: Vec::new(),
        dense: Vec::new(),
        in_bounds: Vec::new(),
        memory: Vec::new(),
        floats: Vec::new(),
    };
}
impl Empty for Vec<Slot> {
    const EMPTY: &'static Vec<Slot> = &Vec::new();
}
impl<T> Default for Shared<T> {
    fn default() -> Shared<T> {
        Shared(None)
    }
}
impl<T> Clone for Shared<T> {
    #[inline]
    fn clone(&self) -> Shared<T> {
        Shared(self.0.clone())
    }
}
impl<T> Shared<T> {
    /// Whether both are one, so that there is nothing to compare.
    pub fn is_same(&self, other: &Shared<T>) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}
impl<T> From<T> for Shared<T> {
    fn from(from: T) -> Shared<T> {
        Shared(Some(Rc::new(from)))
    }
}
impl<T: Empty> std::ops::Deref for Shared<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        self.0.as_deref().unwrap_or(T::EMPTY)
    }
}
impl<T: Empty> std::ops::DerefMut for Shared<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        Rc::make_mut(self.0.get_or_insert_with(|| Rc::new(T::EMPTY.clone())))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Env {
    /// Index 0 is the outermost frame's callee, 1 its `this`.
    pub slots: Shared<Vec<Slot>>,
    pub facts: Shared<Facts>,
    /// Backward jumps left before the runtime wants to be asked.
    pub fuel: V,
}
impl Env {
    pub fn slot(&self, s: i32) -> Slot {
        self.slots
            .get((s + 2) as usize)
            .copied()
            .unwrap_or(Slot::DEAD)
    }
    pub fn set(&mut self, s: i32, slot: Slot) {
        let i = (s + 2) as usize;
        if i >= self.slots.len() {
            self.slots.resize(i + 1, Slot::DEAD);
        }
        self.slots[i] = slot;
    }
    /// All registers that are not dead.
    pub fn live(&self) -> impl Iterator<Item = (i32, Slot)> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|s| !s.1.is_dead())
            .map(|(i, s)| (i as i32 - 2, *s))
    }
}
