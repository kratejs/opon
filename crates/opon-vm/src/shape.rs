//! Shapes: which properties an object has, and in which slots.
//!
//! Objects built the same way share a shape, found by following transitions
//! from the root shape of their prototype. Shapes on one path share a single
//! append-only property table; each uses the first `count` entries of it. A
//! property's slot is its position in the table.
//!
//! A *dictionary* shape belongs to one object and is changed in place. When an
//! inline cache may have seen it, a change gives it a new id, so that a cache
//! hit always means "nothing changed", for either sort of shape.

use crate::cell::{Cell, Kind, flag};
use crate::object::Object;
use crate::runtime::Runtime;
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::cell::UnsafeCell;
use std::ptr::NonNull;
use std::rc::Rc;

/// `Cell::shape` of cells that have no shape. Matches no inline cache.
pub const SHAPE_NONE: u32 = 0;
/// `Cell::shape` of strings, so that one compare can recognise them.
pub const SHAPE_STRING: u32 = 1;
/// In inline caches only, for methods of numbers, which are no cells. No cell has
/// it, and it names no shape, so a collection forgets such a cache.
pub const SHAPE_NUMBER: u32 = 2;
const FIRST_ID: u32 = 3;

pub mod attr {
    pub const WRITABLE: u8 = 1;
    pub const ENUMERABLE: u8 = 2;
    pub const CONFIGURABLE: u8 = 4;
    /// The slot holds an `Accessor` cell.
    pub const ACCESSOR: u8 = 8;
    /// Writable, enumerable and configurable.
    pub const ALL: u8 = 7;
    /// Writable and configurable, as built-in methods are.
    pub const HIDDEN: u8 = 5;
    pub const NONE: u8 = 0;
}

/// An object with more named properties than this gets a dictionary shape.
const MAX_FAST: usize = 512;
/// Tables at least this long get a hash index.
const INDEX_MIN: usize = 9;

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    /// `NONE` when deleted (dictionaries only).
    pub key: PropertyKey,
    /// Of the key, even when it is deleted, so that an index can be made
    /// without a look at every string. It takes no room of its own.
    hash: u32,
    pub attrs: u8,
}
const _: () = assert!(size_of::<Entry>() == 16);
impl Entry {
    fn new(key: PropertyKey, attrs: u8) -> Entry {
        let hash = key.hash();
        Entry { key, hash, attrs }
    }
}

#[derive(Default)]
struct Table {
    entries: Vec<Entry>,
    /// Open addressing over `entry + 1`; empty while the table is short.
    index: Vec<u32>,
    /// A bit for each value that the top of some entry's hash has. Most look-ups
    /// on prototypes find nothing, which this tells at once.
    present: u64,
}

impl Table {
    #[inline(always)]
    fn bit(hash: u32) -> u64 {
        1 << (hash >> 26)
    }

    #[inline]
    fn find(&self, key: PropertyKey) -> Option<usize> {
        if self.present & Table::bit(key.hash()) == 0 {
            return None;
        }
        if self.index.is_empty() {
            return self.entries.iter().position(|e| e.key == key);
        }
        let mask = self.index.len() - 1;
        let mut i = key.hash() as usize & mask;
        loop {
            match self.index[i] {
                0 => return None,
                n if self.entries[n as usize - 1].key == key => return Some(n as usize - 1),
                _ => i = (i + 1) & mask,
            }
        }
    }

    fn push(&mut self, entry: Entry) {
        self.present |= Table::bit(entry.hash);
        self.entries.push(entry);
        let n = self.entries.len();
        if n < INDEX_MIN && self.index.is_empty() {
            return;
        }
        if n * 4 > self.index.len() * 3 {
            self.index = vec![0; (n * 2).next_power_of_two()];
            for i in 0..n {
                self.index_entry(i);
            }
        } else {
            self.index_entry(n - 1);
        }
    }

    fn index_entry(&mut self, i: usize) {
        let key = self.entries[i].key;
        if key == PropertyKey::NONE {
            return;
        }
        let mask = self.index.len() - 1;
        let mut at = self.entries[i].hash as usize & mask;
        while self.index[at] != 0 {
            at = (at + 1) & mask;
        }
        self.index[at] = i as u32 + 1;
    }

    fn reserve(&mut self, more: usize) {
        self.entries.reserve_exact(more);
        let n = self.entries.len() + more;
        if n >= INDEX_MIN && n * 4 > self.index.len() * 3 {
            self.index = vec![0; (n * 2).next_power_of_two()];
            (0..self.entries.len()).for_each(|i| self.index_entry(i));
        }
    }

    fn prefix(&self, count: usize) -> Table {
        let mut table = Table::default();
        table.entries.reserve(count + 1);
        self.entries[..count].iter().for_each(|&e| table.push(e));
        table
    }
}

/// What leads from one shape to the next.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Transition {
    key: PropertyKey,
    attrs: u8,
}

#[derive(Default)]
enum Transitions {
    #[default]
    None,
    One(Transition, Shape),
    Many(FxHashMap<Transition, Shape>),
}

/// What a shape has in common with all that are made from it, besides the
/// prototype: `ShapeCell::inline_cap` and `sort`.
type Form = (u8, Sort);

/// What the objects with a shape are: their kind, and whether they are functions
/// that `materialize_function` has yet to give their properties.
///
/// Objects of two sorts never have the same shape. Everything that has compared
/// a shape relies on it, down to machine code that reads or writes memory: that
/// this is an array, that it has a `length`, that no proxy is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sort(u8);
impl Sort {
    const LAZY: u8 = 0x80;
    #[inline(always)]
    pub const fn of(kind: Kind) -> Sort {
        Sort(kind as u8)
    }
    /// Of functions with the flag `LAZY_FUNCTION`.
    #[inline(always)]
    pub const fn lazy(kind: Kind) -> Sort {
        Sort(kind as u8 | Sort::LAZY)
    }
    pub fn is_proxy(self) -> bool {
        self == Sort::of(Kind::Proxy) || self == Sort::of(Kind::CallableProxy)
    }
    /// What an object is.
    #[inline(always)]
    pub fn of_object(o: Object) -> Sort {
        if o.has_flag(flag::LAZY_FUNCTION) {
            Sort::lazy(o.kind())
        } else {
            Sort::of(o.kind())
        }
    }
}

#[repr(C)]
pub struct ShapeCell {
    pub header: Cell,
    pub id: u32,
    /// Entries of the table that belong to this shape.
    count: u32,
    /// How many of them were deleted.
    removed: u32,
    /// Slots inside the object. The rest are in its `Slots` cell.
    pub inline_cap: u8,
    sort: Sort,
    dictionary: bool,
    /// An inline cache may hold this shape's id.
    cached: UnsafeCell<bool>,
    /// Lookups by keys that are no names in the program, since a dictionary
    /// last changed.
    lookups: std::cell::Cell<u8>,
    /// The prototype epoch in which objects with this shape were found to be
    /// copied by copying their slots. Epochs start at 1.
    pub(crate) copied_in: std::cell::Cell<u32>,
    /// Compiled code compares with this shape's id, which nothing cleans.
    pinned: UnsafeCell<bool>,
    /// Null or an object.
    pub proto: Value,
    table: Rc<UnsafeCell<Table>>,
    transitions: Transitions,
    /// The shape this one was made from, kept alive so that the next object
    /// built the same way finds the same path, and caches stay good.
    parent: Option<Shape>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Shape(NonNull<ShapeCell>);

impl Shape {
    /// # Safety
    /// `cell` is a live shape cell.
    #[inline(always)]
    pub unsafe fn from_cell(cell: NonNull<Cell>) -> Shape {
        Shape(cell.cast())
    }
    #[inline(always)]
    pub fn as_cell(self) -> NonNull<Cell> {
        self.0.cast()
    }
    #[inline(always)]
    fn cell(&self) -> &ShapeCell {
        // SAFETY: a `Shape` always points at a live shape cell.
        unsafe { self.0.as_ref() }
    }
    #[allow(clippy::mut_from_ref)]
    fn cell_mut(&self) -> &mut ShapeCell {
        // SAFETY: as above; the runtime is single-threaded and no caller keeps
        // a borrow of a shape across a call that changes shapes.
        unsafe { &mut *self.0.as_ptr() }
    }
    #[inline(always)]
    fn table(&self) -> &Table {
        // SAFETY: as `cell_mut`.
        unsafe { &*self.cell().table.get() }
    }

    #[inline(always)]
    pub fn id(self) -> u32 {
        self.cell().id
    }
    #[inline(always)]
    pub fn proto(self) -> Option<Object> {
        self.cell().proto.as_object()
    }
    #[inline(always)]
    pub fn inline_cap(self) -> usize {
        self.cell().inline_cap as usize
    }
    /// What the objects with this shape are.
    #[inline(always)]
    pub fn sort(self) -> Sort {
        self.cell().sort
    }
    /// Whether the objects have a property of a name that is no index if and only
    /// if the shape or a prototype has it. `length` is one that arrays and
    /// strings have besides.
    pub fn tells_of(self, is_length: bool) -> bool {
        let sort = self.cell().sort;
        let is = |kinds: &[Kind]| kinds.iter().any(|&k| sort == Sort::of(k));
        is(&[
            Kind::Object,
            Kind::Map,
            Kind::Set,
            Kind::Date,
            Kind::RegExp,
            Kind::Promise,
        ]) || is(&[Kind::Array]) && !is_length
    }
    fn form(self) -> Form {
        (self.cell().inline_cap, self.cell().sort)
    }
    /// Slots in use, including those of deleted dictionary entries.
    #[inline(always)]
    pub fn count(self) -> usize {
        self.cell().count as usize
    }
    #[inline(always)]
    pub fn is_dictionary(self) -> bool {
        self.cell().dictionary
    }
    /// The id, for an inline cache to keep.
    pub fn cache_id(self) -> u32 {
        // SAFETY: a flag write; no reference to the field is held anywhere.
        unsafe { *self.cell().cached.get() = true };
        self.id()
    }

    pub(crate) fn copied_in(&self) -> &std::cell::Cell<u32> {
        &self.cell().copied_in
    }

    /// Whether to keep what looking up a computed key finds. An object that is
    /// used as a table has to be left alone for a while first: its id changes
    /// with every key it gets after the id was kept.
    #[inline]
    pub fn is_settled(self) -> bool {
        let lookups = &self.cell().lookups;
        if !self.is_dictionary() || lookups.get() >= 16 {
            return true;
        }
        lookups.set(lookups.get() + 1);
        false
    }

    /// The id, for compiled code to compare with. The code keeps the shape
    /// alive; if the shape gives the id up, no other will ever have it.
    pub fn pin(self) -> u32 {
        // SAFETY: as `cache_id`.
        unsafe { *self.cell().pinned.get() = true };
        self.cache_id()
    }

    /// The slot and attributes of a property.
    #[inline]
    pub fn lookup(self, key: PropertyKey) -> Option<(usize, u8)> {
        let i = self.table().find(key)?;
        // Later entries belong to shapes further down the path.
        (i < self.count()).then(|| (i, self.table().entries[i].attrs))
    }

    /// The entries in insertion order. Deleted ones have the key `NONE`.
    pub fn entries<'a>(self) -> &'a [Entry] {
        // SAFETY: valid until the shape changes; callers copy keys out before
        // they run user code.
        unsafe { std::slice::from_raw_parts(self.table().entries.as_ptr(), self.count()) }
    }

    /// Visits what the shape keeps alive. Transitions are weak.
    pub(crate) fn trace(self, marker: &mut crate::heap::Marker) {
        marker.value(self.cell().proto);
        if let Some(parent) = self.cell().parent {
            marker.mark(parent.as_cell());
        }
        for entry in self.entries() {
            if let Some(cell) = entry.key.cell() {
                marker.mark(cell);
            }
        }
        if !matches!(self.cell().transitions, Transitions::None) {
            marker.weak.push(self.as_cell());
        }
        // Shared tables are counted more than once; this only steers when the
        // next collection happens.
        if self.is_dictionary() {
            marker.external += self.table().entries.capacity() * size_of::<Entry>();
        }
    }

    fn add_transition(self, transition: Transition, to: Shape) {
        to.cell_mut().parent = Some(self);
        let transitions = &mut self.cell_mut().transitions;
        *transitions = match std::mem::take(transitions) {
            Transitions::None => Transitions::One(transition, to),
            Transitions::One(t, s) => {
                Transitions::Many([(t, s), (transition, to)].into_iter().collect())
            }
            Transitions::Many(mut map) => {
                map.insert(transition, to);
                Transitions::Many(map)
            }
        };
    }

    /// Forgets transitions to shapes about to be freed.
    pub(crate) fn drop_dead_transitions(self, is_live: impl Fn(Shape) -> bool) {
        let transitions = &mut self.cell_mut().transitions;
        match transitions {
            Transitions::One(_, to) if !is_live(*to) => *transitions = Transitions::None,
            Transitions::Many(map) => map.retain(|_, to| is_live(*to)),
            _ => {}
        }
    }

    /// Runs the cell's Rust destructor.
    ///
    /// # Safety
    /// The cell is dead.
    pub(crate) unsafe fn drop_in_place(self) {
        // SAFETY: by the contract.
        unsafe { self.0.as_ptr().drop_in_place() };
    }
}

/// Shape ids, and the root shape of each prototype.
pub struct ShapeTable {
    by_id: Vec<Option<Shape>>,
    free_ids: Vec<u32>,
    /// Ids that changed dictionaries gave up. A cache may still hold one, so
    /// they are reused only after a collection has cleaned the caches.
    retired: Vec<u32>,
    /// Weak in both key and value.
    roots: FxHashMap<(Value, Form), Shape>,
    /// Some of `roots` that were asked for last, in places by prototype: most
    /// objects are made with one of few.
    recent: [Option<((Value, Form), Shape)>; RECENT],
}
const RECENT: usize = 8;

impl ShapeTable {
    pub fn new() -> ShapeTable {
        ShapeTable {
            by_id: vec![None; FIRST_ID as usize],
            free_ids: Vec::new(),
            retired: Vec::new(),
            roots: FxHashMap::default(),
            recent: [None; RECENT],
        }
    }

    #[inline(always)]
    pub fn get(&self, id: u32) -> Shape {
        debug_assert!(self.by_id[id as usize].is_some());
        // SAFETY: objects only hold ids of live shapes.
        unsafe { self.by_id.get_unchecked(id as usize).unwrap_unchecked() }
    }

    /// Whether caches must forget `id`: it was a shape's. Those of cells without
    /// a shape are not, and strings are the ones that caches know.
    pub(crate) fn is_dead(&self, id: u32) -> bool {
        id > SHAPE_STRING && !self.is_live(id)
    }

    /// Whether `id` names a shape. Inline caches drop ids that do not.
    pub fn is_live(&self, id: u32) -> bool {
        self.by_id.get(id as usize).is_some_and(|s| s.is_some())
    }

    fn new_id(&mut self, shape: Shape) -> u32 {
        match self.free_ids.pop() {
            Some(id) => {
                self.by_id[id as usize] = Some(shape);
                id
            }
            None => {
                self.by_id.push(Some(shape));
                self.by_id.len() as u32 - 1
            }
        }
    }

    /// Runs after marking, before anything is freed. Ids become reusable at
    /// once, so inline caches must be cleaned in the same collection.
    pub(crate) fn sweep(&mut self, is_live: impl Fn(NonNull<Cell>) -> bool) {
        for (id, entry) in self.by_id.iter_mut().enumerate() {
            if entry.is_some_and(|s| !is_live(s.as_cell())) {
                *entry = None;
                self.free_ids.push(id as u32);
            }
        }
        self.free_ids.append(&mut self.retired);
        self.roots.retain(|_, shape| is_live(shape.as_cell()));
        self.recent = [None; RECENT];
    }
}

impl Default for ShapeTable {
    fn default() -> Self {
        ShapeTable::new()
    }
}

impl Runtime {
    fn new_shape(
        &mut self,
        proto: Value,
        (inline_cap, sort): Form,
        table: Rc<UnsafeCell<Table>>,
        count: u32,
        dictionary: bool,
    ) -> Shape {
        let header = Cell {
            shape: SHAPE_NONE,
            kind: Kind::Shape,
            gc: 0,
            flags: 0,
        };
        let cell = self.alloc_cell(size_of::<ShapeCell>(), header);
        let shape = Shape(cell.cast());
        let id = self.shapes.new_id(shape);
        // SAFETY: fresh cell of the right size. `write` drops nothing.
        unsafe {
            shape.0.write(ShapeCell {
                header: *cell.as_ptr(),
                id,
                count,
                removed: 0,
                inline_cap,
                sort,
                dictionary,
                cached: UnsafeCell::new(false),
                lookups: Default::default(),
                copied_in: Default::default(),
                pinned: UnsafeCell::new(false),
                proto,
                table,
                transitions: Transitions::None,
                parent: None,
            });
        }
        shape
    }

    /// The shape of a plain object with this prototype and no properties.
    #[inline]
    pub fn root_shape(&mut self, proto: Option<Object>, inline_cap: usize) -> Shape {
        self.root_shape_of(Sort::of(Kind::Object), proto, inline_cap)
    }
    /// The same for any sort of object.
    #[inline]
    pub fn root_shape_of(&mut self, sort: Sort, proto: Option<Object>, inline_cap: usize) -> Shape {
        let key = (Value::from(proto), (inline_cap as u8, sort));
        let place = ((key.0.0 >> 5) as usize ^ inline_cap) % RECENT;
        if let Some((known, shape)) = self.shapes.recent[place]
            && known == key
        {
            return shape;
        }
        if let Some(&shape) = self.shapes.roots.get(&key) {
            self.shapes.recent[place] = Some((key, shape));
            return shape;
        }
        if let Some(proto) = proto {
            self.mark_as_prototype(proto);
        }
        let shape = self.new_shape(key.0, key.1, Default::default(), 0, false);
        self.shapes.roots.insert(key, shape);
        shape
    }

    /// The shape after adding a property that `shape` does not have. Its slot
    /// is `shape.count()`. `shape` is not a dictionary.
    pub fn shape_after_add(&mut self, shape: Shape, key: PropertyKey, attrs: u8) -> Shape {
        debug_assert!(!shape.is_dictionary() && !key.is_index());
        let transition = Transition { key, attrs };
        match &shape.cell().transitions {
            Transitions::One(t, to) if *t == transition => return *to,
            Transitions::Many(map) => {
                if let Some(&to) = map.get(&transition) {
                    return to;
                }
            }
            _ => {}
        }
        let count = shape.count();
        let proto = shape.cell().proto;
        let form = shape.form();
        if count >= MAX_FAST {
            return self.dictionary_with(shape, Entry::new(key, attrs));
        }
        let table = if shape.table().entries.len() == count {
            // This shape is the end of its path, so the table can grow.
            shape.cell().table.clone()
        } else {
            Rc::new(UnsafeCell::new(shape.table().prefix(count)))
        };
        // Allocate first: a collection must not see a half-made transition.
        let to = self.new_shape(proto, form, table.clone(), count as u32 + 1, false);
        // SAFETY: as `Shape::cell_mut`.
        unsafe { (*table.get()).push(Entry::new(key, attrs)) };
        shape.add_transition(transition, to);
        to
    }

    fn dictionary_with(&mut self, shape: Shape, entry: Entry) -> Shape {
        let to = self.dictionary_copy(shape);
        self.dictionary_add(to, entry.key, entry.attrs);
        to
    }

    /// A dictionary shape with the same properties in the same slots.
    pub fn dictionary_copy(&mut self, shape: Shape) -> Shape {
        let table = Rc::new(UnsafeCell::new(shape.table().prefix(shape.count())));
        let (proto, form) = (shape.cell().proto, shape.form());
        let to = self.new_shape(proto, form, table, shape.count() as u32, true);
        to.cell_mut().removed = shape.cell().removed;
        to
    }

    /// The shape an object had before it got its last property, in `slot`.
    pub(crate) fn shape_before(&self, shape: Shape, slot: usize) -> Option<Shape> {
        let before = shape.cell().parent?;
        // A shape that forbids extensions has as many as the one before it.
        (!shape.is_dictionary() && slot + 1 == shape.count() && before.count() == slot)
            .then_some(before)
    }

    /// The shape after adding all that `shape` has to `to`, so that objects
    /// treated alike share a shape.
    fn replay(&mut self, mut to: Shape, shape: Shape) -> Shape {
        for i in 0..shape.count() {
            let Entry { key, attrs, .. } = shape.entries()[i];
            to = self.shape_after_add(to, key, attrs);
        }
        to
    }

    /// The same properties in the same slots for an object that has just become
    /// one of another sort.
    pub(crate) fn shape_of_sort(&mut self, shape: Shape, sort: Sort) -> Shape {
        if shape.is_dictionary() {
            // It belongs to this object alone.
            shape.cell_mut().sort = sort;
            return shape;
        }
        let root = self.root_shape_of(sort, shape.proto(), shape.inline_cap());
        self.replay(root, shape)
    }

    /// The same properties in the same slots under another prototype.
    pub fn shape_with_proto(&mut self, shape: Shape, proto: Option<Object>) -> Shape {
        if let Some(proto) = proto {
            self.mark_as_prototype(proto);
        }
        if !shape.is_dictionary() && shape.count() < 32 {
            let root = self.root_shape_of(shape.sort(), proto, shape.inline_cap());
            return self.replay(root, shape);
        }
        let to = self.dictionary_copy(shape);
        to.cell_mut().proto = proto.into();
        to
    }

    /// The shape for an object that no longer takes new properties, and whose
    /// properties lose the attributes `without`. No extensible object has this shape, as
    /// cached additions check nothing else.
    pub fn shape_without_extensions(&mut self, shape: Shape, without: u8) -> Shape {
        if shape.is_dictionary() {
            debug_assert!(without == 0, "dictionaries are changed in place");
            return self.dictionary_copy(shape);
        }
        // Stored like the addition of a property that cannot exist.
        let transition = Transition {
            key: PropertyKey::NONE,
            attrs: without,
        };
        let known = match &shape.cell().transitions {
            Transitions::One(t, to) if *t == transition => Some(*to),
            Transitions::Many(map) => map.get(&transition).copied(),
            _ => None,
        };
        if let Some(to) = known {
            return to;
        }
        let mut table = shape.table().prefix(shape.count());
        for entry in table.entries.iter_mut().filter(|e| !e.key.is_private()) {
            entry.attrs &= !without;
        }
        let (proto, form) = (shape.cell().proto, shape.form());
        let table = Rc::new(UnsafeCell::new(table));
        let to = self.new_shape(proto, form, table, shape.count() as u32, false);
        shape.add_transition(transition, to);
        to
    }

    // --- Changing a dictionary in place ------------------------------------

    /// Call before any change to a dictionary shape. Returns the id the owning
    /// object must have from now on.
    fn dictionary_changed(&mut self, shape: Shape) -> u32 {
        debug_assert!(shape.is_dictionary());
        let cell = shape.cell_mut();
        cell.lookups.set(0);
        if std::mem::take(cell.cached.get_mut()) {
            if !std::mem::take(cell.pinned.get_mut()) {
                self.shapes.retired.push(cell.id);
            }
            self.shapes.by_id[cell.id as usize] = None;
            cell.id = self.shapes.new_id(shape);
        }
        cell.id
    }

    /// Adds a property. Returns the shape's current id.
    pub fn dictionary_add(&mut self, shape: Shape, key: PropertyKey, attrs: u8) -> u32 {
        let id = self.dictionary_changed(shape);
        // SAFETY: as `Shape::cell_mut`; a dictionary's table is not shared.
        unsafe { (*shape.cell().table.get()).push(Entry::new(key, attrs)) };
        shape.cell_mut().count += 1;
        id
    }

    /// Makes room for more properties.
    pub(crate) fn dictionary_reserve(&mut self, shape: Shape, more: usize) {
        debug_assert!(shape.is_dictionary());
        // SAFETY: as `dictionary_add`.
        unsafe { (*shape.cell().table.get()).reserve(more) };
    }

    /// `dictionary_set_attrs` where no cache can know the property, so that
    /// what caches know about others stays good.
    pub(crate) fn dictionary_set_unseen_attrs(&mut self, shape: Shape, slot: usize, attrs: u8) {
        debug_assert!(shape.is_dictionary());
        // SAFETY: as `dictionary_add`.
        unsafe { (&mut (*shape.cell().table.get()).entries)[slot].attrs = attrs };
    }

    pub fn dictionary_set_attrs(&mut self, shape: Shape, slot: usize, attrs: u8) -> u32 {
        let id = self.dictionary_changed(shape);
        // SAFETY: as `dictionary_add`.
        unsafe { (&mut (*shape.cell().table.get()).entries)[slot].attrs = attrs };
        id
    }

    /// Removes a property. Its slot stays unused.
    pub fn dictionary_remove(&mut self, shape: Shape, slot: usize) -> u32 {
        let id = self.dictionary_changed(shape);
        // SAFETY: as `dictionary_add`.
        let table = unsafe { &mut *shape.cell().table.get() };
        let home = table.entries[slot].hash;
        table.entries[slot].key = PropertyKey::NONE;
        shape.cell_mut().removed += 1;
        // Rebuilding the index is linear, so do it by backward shifting.
        if !table.index.is_empty() {
            let mask = table.index.len() - 1;
            let mut hole = home as usize & mask;
            while table.index[hole] as usize != slot + 1 {
                hole = (hole + 1) & mask;
            }
            let mut i = hole;
            loop {
                i = (i + 1) & mask;
                let n = table.index[i];
                if n == 0 {
                    break;
                }
                let home = table.entries[n as usize - 1].hash as usize & mask;
                // Move the entry unless its home lies after the hole.
                if (i.wrapping_sub(home) & mask) >= (i.wrapping_sub(hole) & mask) {
                    table.index[hole] = n;
                    hole = i;
                }
            }
            table.index[hole] = 0;
        }
        id
    }

    /// Squeezes out deleted entries once they dominate: `keep` moves the value
    /// from one slot to another, further down. Returns the shape's new id.
    pub fn dictionary_compact(
        &mut self,
        shape: Shape,
        mut keep: impl FnMut(usize, usize),
    ) -> Option<u32> {
        let (count, removed) = (shape.count(), shape.cell().removed as usize);
        if count < 32 || removed * 2 < count {
            return None;
        }
        let id = self.dictionary_changed(shape);
        // SAFETY: as `dictionary_add`.
        let table = unsafe { &mut *shape.cell().table.get() };
        let mut to = 0;
        for from in 0..count {
            if table.entries[from].key != PropertyKey::NONE {
                table.entries[to] = table.entries[from];
                keep(from, to);
                to += 1;
            }
        }
        table.entries.truncate(to);
        table.present = table.entries.iter().fold(0, |p, e| p | Table::bit(e.hash));
        let index = &mut table.index;
        if to * 8 < index.len() {
            index.truncate((to * 4).next_power_of_two().max(32));
        }
        index.fill(0);
        if !index.is_empty() {
            (0..to).for_each(|i| table.index_entry(i));
        }
        shape.cell_mut().count = to as u32;
        shape.cell_mut().removed = 0;
        Some(id)
    }
}
