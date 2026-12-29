//! Object memory: slots, elements and the data of built-in objects.
//!
//! Nothing here runs user code or knows about prototypes and exotic objects.
//! See `props` for the internal methods built on top.

use crate::cell::{Cell, Kind, flag};
use crate::heap::Marker;
use crate::runtime::Runtime;
use crate::shape::{SHAPE_NONE, Shape, Sort, attr};
pub use crate::sparse::SparseMap;
use crate::symbol::PropertyKey;
use crate::value::Value;
use std::any::TypeId;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// The common start of every object. Inline slots follow, unless the kind has
/// fields of its own there.
#[repr(C)]
pub struct ObjectCell {
    pub header: Cell,
    /// Slots past the shape's `inline_cap`, or null.
    pub slots: *mut SlotsCell,
    /// Never null: `EMPTY_ELEMENTS` when there are none.
    pub elements: *mut ElementsCell,
}

pub const OBJECT_HEADER: usize = size_of::<ObjectCell>();
/// Inline slots of an object whose size nothing predicts.
pub const DEFAULT_INLINE: usize = 5;
pub const MAX_INLINE: usize = 21;

/// `header.shape` holds the capacity; values follow.
#[repr(C)]
pub struct SlotsCell {
    header: Cell,
}
pub const SLOTS_DATA: usize = size_of::<SlotsCell>();

/// Integer-keyed properties `0..len`, all plain writable data properties, or
/// `EMPTY` for an absent one.
///
/// The kind is `SparseElements` for the other representation. That one has
/// `len == 0`, so code that checks the length needs no other check.
#[repr(C)]
pub struct ElementsCell {
    pub header: Cell,
    pub len: u32,
    pub cap: u32,
}
pub const ELEMENTS_DATA: usize = size_of::<ElementsCell>();

/// In the flags of dense elements: the object uses only an end of the cell,
/// which starts with an `ElementsCell` of its own. In both headers `shape`
/// says how many values further on that is. The real cell's `len` and `cap`
/// are overwritten.
const TRIMMED: u16 = 1;
/// In the flags of dense elements or of slots: they are in the object's own cell.
const INLINE: u16 = 2;
/// Arrays made with no more elements than this get them inline.
const MAX_INLINE_ELEMENTS: usize = 16;

/// The same start as `ElementsCell`.
#[repr(C)]
pub struct SparseCell {
    elements: ElementsCell,
    pub map: SparseMap,
}

/// Dense elements may leave at most this many holes in one step.
const MAX_GAP: usize = 1024;
/// Nor may they be much more than this many times larger than what they hold
/// when they need new memory.
const MAX_SPARSITY: usize = 10;
/// Arrays that were made with a length up to this one are filled in any order
/// without a map.
const MAX_FORESEEN: usize = 1 << 17;
/// More elements than this are never allocated ahead of need.
pub const MAX_ELEMENTS: usize = 1 << 28;

pub struct StaticElements(ElementsCell);
// SAFETY: never written: every writer checks the length or capacity first.
unsafe impl Sync for StaticElements {}
pub static EMPTY_ELEMENTS: StaticElements = StaticElements(ElementsCell {
    header: Cell {
        shape: SHAPE_NONE,
        kind: Kind::Elements,
        gc: 0,
        flags: 0,
    },
    len: 0,
    cap: 0,
});

#[inline(always)]
pub fn empty_elements() -> *mut ElementsCell {
    &raw const EMPTY_ELEMENTS.0 as *mut ElementsCell
}

#[repr(C)]
pub struct ArrayCell {
    pub object: ObjectCell,
    pub length: u32,
}

/// How `new_array_from` lays out an array that holds its own elements, for
/// compiled code to do the same.
pub struct InlineArray {
    pub size: usize,
    /// The first word of the elements' cell, which is at `elements`.
    pub elements: usize,
    pub elements_header: u64,
    pub cap: u32,
}

/// `None` for a number of values that is not kept in the array's cell.
pub fn inline_array(count: usize) -> Option<InlineArray> {
    if !(1..=MAX_INLINE_ELEMENTS).contains(&count) {
        return None;
    }
    let cap = count.next_multiple_of(2);
    let header = header(Kind::Elements, INLINE);
    Some(InlineArray {
        size: size_of::<ArrayCell>() + ELEMENTS_DATA + cap * size_of::<Value>(),
        elements: size_of::<ArrayCell>(),
        // SAFETY: a cell header is one word without padding.
        elements_header: unsafe { std::mem::transmute::<Cell, u64>(header) },
        cap: cap as u32,
    })
}

/// A getter/setter pair, held in a property's slot.
#[repr(C)]
pub struct AccessorCell {
    header: Cell,
    /// A callable object or undefined.
    pub get: Value,
    pub set: Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Accessor(NonNull<AccessorCell>);

impl Accessor {
    /// # Safety
    /// `value` came from a slot with the `ACCESSOR` attribute.
    #[inline(always)]
    pub unsafe fn from_slot(value: Value) -> Accessor {
        // SAFETY: by the contract.
        Accessor(unsafe { NonNull::new_unchecked(value.0 as *mut AccessorCell) })
    }
    pub fn to_slot(self) -> Value {
        Value::cell(self.0)
    }
    pub fn get(self) -> Value {
        // SAFETY: points at a live accessor.
        unsafe { self.0.as_ref().get }
    }
    pub fn set(self) -> Value {
        // SAFETY: points at a live accessor.
        unsafe { self.0.as_ref().set }
    }
}

// ---------------------------------------------------------------------------
// Rust data in cells

/// Rust data that lives in an object or an internal cell.
pub trait NativeData: Sized + 'static {
    /// The kind of object that holds the data.
    const KIND: Kind;
    /// Visits every `Value` and cell the data refers to.
    fn trace(&self, _marker: &mut Marker) {}
}

pub struct NativeOps {
    /// Calculated when it is asked for: Rust 1.90 cannot do that earlier.
    type_id: fn() -> TypeId,
    trace: unsafe fn(*const u8, &mut Marker),
    drop: Option<unsafe fn(*mut u8)>,
}

struct OpsOf<T>(T);
impl<T: NativeData> OpsOf<T> {
    const OPS: &'static NativeOps = &NativeOps {
        type_id: TypeId::of::<T>,
        trace: |data, marker| unsafe { (*(data as *const T)).trace(marker) },
        drop: if std::mem::needs_drop::<T>() {
            Some(|data| unsafe { (data as *mut T).drop_in_place() })
        } else {
            None
        },
    };
}

impl NativeOps {
    /// Whether these are the operations of `T`.
    #[inline(always)]
    fn are_of<T: NativeData>(&'static self) -> bool {
        // Usually there is one table for each type. If the compiler made
        // several, the type decides.
        std::ptr::eq(self, OpsOf::<T>::OPS) || (self.type_id)() == TypeId::of::<T>()
    }
}

/// An object with Rust data. The data starts at offset 32.
#[repr(C)]
pub struct NativeCell<T> {
    pub object: ObjectCell,
    ops: &'static NativeOps,
    data: T,
}

/// Offsets in it, for machine code, and the word that tells the type.
pub const NATIVE_OPS: usize = std::mem::offset_of!(NativeCell<u64>, ops);
pub const NATIVE_DATA: usize = std::mem::offset_of!(NativeCell<u64>, data);
pub(crate) fn ops_of<T: NativeData>() -> usize {
    OpsOf::<T>::OPS as *const NativeOps as usize
}

/// An `Internal` cell. The data starts at offset `INTERNAL_DATA`.
#[repr(C)]
struct InternalCell<T> {
    header: Cell,
    ops: &'static NativeOps,
    data: T,
}

/// Where an internal cell's data starts.
pub const INTERNAL_DATA: usize = 16;
const _: () = assert!(std::mem::offset_of!(InternalCell<u64>, data) == INTERNAL_DATA);

/// A copyable reference to data in a cell.
///
/// Dereferencing makes a short borrow. Do not hold one across a call that can
/// run user code or touch the same data: copy what you need out first.
pub struct Data<T>(NonNull<T>);

impl<T> Clone for Data<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Data<T> {}
impl<T> PartialEq for Data<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T> Eq for Data<T> {}
impl<T> Deref for Data<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: the pointer keeps the cell alive (the stack scan accepts
        // interior pointers).
        unsafe { self.0.as_ref() }
    }
}
impl<T> DerefMut for Data<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above; exclusive by the rule on the type.
        unsafe { self.0.as_mut() }
    }
}
impl<T> Data<T> {
    /// # Safety
    /// `ptr` points into a live cell.
    pub(crate) unsafe fn from_ptr(ptr: *mut T) -> Data<T> {
        // SAFETY: by the contract.
        Data(unsafe { NonNull::new_unchecked(ptr) })
    }
}
impl<T: NativeData> Data<T> {
    #[inline(always)]
    pub fn as_ptr(self) -> *mut T {
        self.0.as_ptr()
    }
}

/// A reference to an internal cell, for other cells to store.
#[repr(transparent)]
pub struct Internal<T>(NonNull<InternalCell<T>>);
impl<T> Clone for Internal<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Internal<T> {}
impl<T> PartialEq for Internal<T> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T> Eq for Internal<T> {}
impl<T: NativeData> Internal<T> {
    #[inline(always)]
    pub fn as_cell(self) -> NonNull<Cell> {
        self.0.cast()
    }
    /// A word that keeps the cell alive when traced or on the stack. It must
    /// not reach user code.
    #[inline(always)]
    pub fn to_value(self) -> Value {
        Value::cell(self.0)
    }
    pub fn from_value(value: Value) -> Option<Internal<T>> {
        let cell = value.as_cell()?;
        // SAFETY: the kind and the type id prove the layout.
        unsafe {
            if cell.as_ref().kind != Kind::Internal {
                return None;
            }
            let ops = cell.cast::<InternalCell<()>>().as_ref().ops;
            ops.are_of::<T>().then(|| Internal(cell.cast()))
        }
    }
    /// `from_value` for a word that `to_value` has made.
    ///
    /// # Safety
    /// `value` is a live internal cell with a `T`.
    #[inline(always)]
    pub(crate) unsafe fn from_known(value: Value) -> Internal<T> {
        debug_assert!(Internal::<T>::from_value(value).is_some());
        // SAFETY: by the contract.
        Internal(unsafe { NonNull::new_unchecked(value.0 as *mut InternalCell<T>) })
    }
    #[inline(always)]
    pub fn data(self) -> Data<T> {
        // SAFETY: points at a live cell.
        Data(unsafe { NonNull::new_unchecked(&raw mut (*self.0.as_ptr()).data) })
    }
}
impl<T: NativeData> Deref for Internal<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: points at a live cell.
        unsafe { &self.0.as_ref().data }
    }
}
impl<T: NativeData> DerefMut for Internal<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as `Data`.
        unsafe { &mut self.0.as_mut().data }
    }
}

/// # Safety
/// `cell` is a live object cell made by `new_native`, or an internal cell.
pub(crate) unsafe fn trace_native(cell: NonNull<Cell>, marker: &mut Marker) {
    // SAFETY: by the contract; the header is common to every `T`.
    unsafe {
        let (ops, data) = native_parts(cell);
        (ops.trace)(data, marker);
    }
}
/// # Safety
/// As `trace_native`, and the cell is dead.
pub(crate) unsafe fn drop_native(cell: NonNull<Cell>) {
    // SAFETY: by the contract.
    unsafe {
        let (ops, data) = native_parts(cell);
        if let Some(drop) = ops.drop {
            drop(data);
        }
    }
}
unsafe fn native_parts(cell: NonNull<Cell>) -> (&'static NativeOps, *mut u8) {
    // SAFETY: by the callers' contract. Alignment above 8 is refused when the
    // cell is made, so the data follows `ops` directly.
    unsafe {
        let ops = if cell.as_ref().kind == Kind::Internal {
            &raw mut (*cell.cast::<InternalCell<()>>().as_ptr()).ops
        } else {
            &raw mut (*cell.cast::<NativeCell<()>>().as_ptr()).ops
        };
        (*ops, ops.add(1) as *mut u8)
    }
}

// ---------------------------------------------------------------------------
// Object

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Object(NonNull<ObjectCell>);

impl std::fmt::Debug for Object {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Value::from(*self).fmt(f)
    }
}

impl Object {
    /// # Safety
    /// `addr` is the address of a live object cell.
    #[inline(always)]
    pub unsafe fn from_cell(addr: u64) -> Object {
        // SAFETY: by the contract.
        Object(unsafe { NonNull::new_unchecked(addr as *mut ObjectCell) })
    }
    #[inline(always)]
    pub fn addr(self) -> u64 {
        self.0.as_ptr() as u64
    }
    #[inline(always)]
    pub fn as_cell(self) -> NonNull<Cell> {
        self.0.cast()
    }
    #[inline(always)]
    pub fn as_ptr(self) -> *mut ObjectCell {
        self.0.as_ptr()
    }
    #[inline(always)]
    fn cell(&self) -> &ObjectCell {
        // SAFETY: an `Object` always points at a live object cell.
        unsafe { self.0.as_ref() }
    }

    #[inline(always)]
    pub fn kind(self) -> Kind {
        self.cell().header.kind
    }
    #[inline(always)]
    pub fn is_callable(self) -> bool {
        self.kind().is_callable()
    }
    #[inline(always)]
    pub fn flags(self) -> u16 {
        self.cell().header.flags
    }
    #[inline(always)]
    pub fn has_flag(self, flag: u16) -> bool {
        self.flags() & flag != 0
    }
    pub fn set_flag(self, flag: u16) {
        // SAFETY: a flag write; no reference to the field is held anywhere.
        unsafe { (*self.as_ptr()).header.flags |= flag };
    }
    pub fn clear_flag(self, flag: u16) {
        // SAFETY: as above.
        unsafe { (*self.as_ptr()).header.flags &= !flag };
    }
    #[inline(always)]
    pub fn shape_id(self) -> u32 {
        self.cell().header.shape
    }
    #[inline(always)]
    pub fn shape(self, rt: &Runtime) -> Shape {
        let shape = rt.shapes.get(self.shape_id());
        debug_assert_eq!(
            shape.sort(),
            Sort::of_object(self),
            "the shape of another sort"
        );
        shape
    }
    pub(crate) fn set_shape(self, shape: Shape) {
        debug_assert_eq!(
            shape.sort(),
            Sort::of_object(self),
            "the shape of another sort"
        );
        self.set_shape_id(shape.id());
    }
    /// Of a shape for the same sort of object.
    pub(crate) fn set_shape_id(self, id: u32) {
        // SAFETY: as `set_flag`.
        unsafe { (*self.as_ptr()).header.shape = id };
    }

    // --- Rust data ----------------------------------------------------------

    /// The object's Rust data, if it is a `T`.
    #[inline]
    pub fn data<T: NativeData>(self) -> Option<Data<T>> {
        if self.kind() != T::KIND {
            return None;
        }
        // SAFETY: objects of a kind some `NativeData` names are only made by
        // `new_native`. Shared kinds are told apart by type.
        unsafe {
            let cell = self.0.cast::<NativeCell<T>>();
            if matches!(T::KIND, Kind::Native | Kind::Iterator) && !cell.as_ref().ops.are_of::<T>()
            {
                return None;
            }
            Some(Data(NonNull::new_unchecked(&raw mut (*cell.as_ptr()).data)))
        }
    }

    // --- Named slots ----------------------------------------------------------

    #[inline(always)]
    fn slot_ptr(self, inline_cap: usize, slot: usize) -> *mut Value {
        // SAFETY: `slot` is below the count of the object's shape, for which
        // there is room by construction.
        unsafe {
            if slot < inline_cap {
                (self.as_ptr().add(1) as *mut Value).add(slot)
            } else {
                (self.cell().slots.add(1) as *mut Value).add(slot - inline_cap)
            }
        }
    }
    #[inline(always)]
    pub fn slot(self, shape: Shape, slot: usize) -> Value {
        debug_assert!(slot < shape.count());
        // SAFETY: as `slot_ptr`.
        unsafe { *self.slot_ptr(shape.inline_cap(), slot) }
    }
    /// Copies all named properties of an object with the same shape, for which
    /// there is room.
    pub(crate) fn copy_slots(self, from: Object, shape: Shape) {
        let (count, cap) = (shape.count(), shape.inline_cap());
        let inside = count.min(cap);
        // SAFETY: both have these slots, the rest of them in cells of their own.
        unsafe {
            let slots = |o: Object| (o.addr() as *mut u8).add(OBJECT_HEADER) as *mut Value;
            for i in 0..inside {
                slots(self).add(i).write(slots(from).add(i).read());
            }
            if count > cap {
                let far = |o: Object| (o.cell().slots as *mut u8).add(SLOTS_DATA) as *mut Value;
                far(from).copy_to_nonoverlapping(far(self), count - cap);
            }
        }
    }
    #[inline(always)]
    pub fn set_slot(self, shape: Shape, slot: usize, value: Value) {
        debug_assert!(slot < shape.count());
        // SAFETY: as `slot_ptr`.
        unsafe { *self.slot_ptr(shape.inline_cap(), slot) = value };
    }

    fn slots_cap(self) -> usize {
        let slots = self.cell().slots;
        // SAFETY: not null, so a live cell.
        if slots.is_null() {
            0
        } else {
            unsafe { (*slots).header.shape as usize }
        }
    }

    // --- Elements ---------------------------------------------------------------

    #[inline(always)]
    pub fn elements_ptr(self) -> *mut ElementsCell {
        self.cell().elements
    }
    #[inline(always)]
    pub fn is_sparse(self) -> bool {
        // SAFETY: never null.
        unsafe { (*self.elements_ptr()).header.kind == Kind::SparseElements }
    }
    pub fn sparse(self) -> Option<&'static mut SparseMap> {
        // SAFETY: the kind proves the layout. Callers do not hold the borrow
        // across calls that can touch the same object.
        self.is_sparse()
            .then(|| unsafe { &mut (*(self.elements_ptr() as *mut SparseCell)).map })
    }
    /// The dense elements, holes included. Empty for sparse objects.
    /// Valid until the object's elements change.
    #[inline(always)]
    pub fn elements<'a>(self) -> &'a [Value] {
        // SAFETY: `len` values follow the header.
        unsafe {
            let e = self.elements_ptr();
            std::slice::from_raw_parts(e.add(1) as *const Value, (*e).len as usize)
        }
    }
    /// As `elements`. The caller has checked `ELEMENTS_READONLY`.
    #[inline(always)]
    pub fn elements_mut<'a>(self) -> &'a mut [Value] {
        // SAFETY: as `elements`.
        unsafe {
            let e = self.elements_ptr();
            std::slice::from_raw_parts_mut(e.add(1) as *mut Value, (*e).len as usize)
        }
    }
    /// The dense element at `i`; `None` when absent, a hole or sparse.
    #[inline(always)]
    pub fn dense(self, i: u32) -> Option<Value> {
        match self.elements().get(i as usize) {
            Some(&v) if !v.is_empty() => Some(v),
            _ => None,
        }
    }
    /// An integer-keyed property in either representation.
    pub fn element(self, i: u32) -> Option<(Value, u8)> {
        if let Some(map) = self.sparse() {
            return map.get(i);
        }
        let attrs = if self.has_flag(flag::ELEMENTS_READONLY) {
            attr::ENUMERABLE
        } else {
            attr::ALL
        };
        self.dense(i).map(|v| (v, attrs))
    }
    /// Shortens dense elements.
    pub fn truncate_dense(self, len: usize) {
        if self.elements().len() > len {
            self.elements_mut()[len..].fill(Value::EMPTY);
            // SAFETY: not the shared empty elements, whose length is zero.
            unsafe { (*self.elements_ptr()).len = len as u32 };
        }
    }

    /// Removes the first dense element without moving the others: their header
    /// moves up instead. There is one, and elements may be written.
    pub(crate) fn trim_front(self) {
        debug_assert!(!self.elements().is_empty());
        // SAFETY: not the shared empty elements. The new header takes the place
        // of the old length and the first element.
        unsafe {
            let e = self.elements_ptr();
            let (len, cap, offset) = ((*e).len, (*e).cap, (*e).header.shape + 1);
            let e = (e as *mut Value).add(1) as *mut ElementsCell;
            let mut header = header(Kind::Elements, TRIMMED);
            header.shape = offset;
            e.write(ElementsCell {
                header,
                len: len - 1,
                cap: cap - 1,
            });
            let cell = (e as *mut Value).sub(offset as usize) as *mut Cell;
            (*cell).shape = offset;
            (*cell).flags = TRIMMED;
            (*self.as_ptr()).elements = e;
        }
    }
    /// The start of the cell that holds the elements.
    fn elements_cell(self) -> *mut Cell {
        // SAFETY: never null; a trimmed header says where its cell starts.
        unsafe {
            let e = self.elements_ptr();
            if (*e).header.kind == Kind::Elements && (*e).header.flags & TRIMMED != 0 {
                (e as *mut Value).sub((*e).header.shape as usize) as *mut Cell
            } else {
                e as *mut Cell
            }
        }
    }

    // --- Arrays -----------------------------------------------------------------

    #[inline(always)]
    pub fn is_array_kind(self) -> bool {
        self.kind() == Kind::Array
    }
    /// The `length` of an array.
    #[inline(always)]
    pub fn array_length(self) -> u32 {
        debug_assert!(self.is_array_kind());
        // SAFETY: the kind proves the layout.
        unsafe { (*(self.as_ptr() as *const ArrayCell)).length }
    }
    #[inline(always)]
    pub fn set_array_length(self, length: u32) {
        debug_assert!(self.is_array_kind());
        // SAFETY: the kind proves the layout.
        unsafe { (*(self.as_ptr() as *mut ArrayCell)).length = length };
    }

    /// Visits everything but Rust data.
    pub(crate) fn trace(self, rt: &Runtime, marker: &mut Marker) {
        let shape = self.shape(rt);
        marker.mark_common(shape.as_cell());
        for slot in 0..shape.count().min(shape.inline_cap()) {
            marker.value(self.slot(shape, slot));
        }
        if let Some(slots) = NonNull::new(self.cell().slots) {
            // SAFETY: a slots cell has as many values behind its header as that
            // says, and all are written when it is made.
            unsafe {
                if (*slots.as_ptr()).header.flags & INLINE != 0 {
                    let values = slots.as_ptr().add(1) as *const Value;
                    marker.values(std::slice::from_raw_parts(values, self.slots_cap()));
                } else {
                    marker.mark(slots.cast());
                }
            }
        }
        let elements = self.elements_ptr();
        if elements != empty_elements() {
            // SAFETY: never null.
            unsafe {
                if (*elements).header.kind == Kind::Elements
                    && (*elements).header.flags & INLINE != 0
                {
                    marker.values(self.elements());
                } else {
                    marker.mark(NonNull::new_unchecked(self.elements_cell()));
                }
            }
        }
    }
}

/// # Safety
/// `cell` is a live slots, elements, sparse or accessor cell.
pub(crate) unsafe fn trace_storage(cell: NonNull<Cell>, marker: &mut Marker) {
    // SAFETY: the kind proves each layout.
    unsafe {
        match cell.as_ref().kind {
            Kind::Slots => {
                let data = cell.as_ptr().add(1) as *const Value;
                marker.values(std::slice::from_raw_parts(
                    data,
                    cell.as_ref().shape as usize,
                ));
            }
            Kind::Elements => {
                let mut e = cell.as_ptr() as *const ElementsCell;
                if (*e).header.flags & TRIMMED != 0 {
                    e = (e as *const Value).add((*e).header.shape as usize) as *const ElementsCell;
                }
                let data = e.add(1) as *const Value;
                let len = (*e).len as usize;
                marker.values(std::slice::from_raw_parts(data, len));
                // Machine code adds to it without telling the heap.
                if cell.as_ref().gc != 0 {
                    let end = data.add(len) as usize - cell.as_ptr() as usize;
                    marker.trim_tail(cell, end);
                }
            }
            Kind::SparseElements => {
                let map = &(*(cell.as_ptr() as *const SparseCell)).map;
                map.iter().for_each(|e| marker.value(e.value));
                marker.external += map.bytes();
            }
            Kind::Accessor => {
                let accessor = &*(cell.as_ptr() as *const AccessorCell);
                marker.value(accessor.get);
                marker.value(accessor.set);
            }
            _ => unreachable!(),
        }
    }
}

const fn header(kind: Kind, flags: u16) -> Cell {
    Cell {
        shape: SHAPE_NONE,
        kind,
        gc: 0,
        flags,
    }
}

impl Runtime {
    /// Allocates an object cell of `size` bytes with no slots or elements.
    /// The caller fills in what follows the `ObjectCell` before allocating.
    #[inline(always)]
    pub(crate) fn alloc_object(
        &mut self,
        size: usize,
        kind: Kind,
        flags: u16,
        shape: Shape,
    ) -> Object {
        debug_assert_eq!(shape.count(), 0);
        debug_assert!(shape.sort() == Sort::of(kind) || shape.sort() == Sort::lazy(kind));
        debug_assert_eq!(
            shape.sort() == Sort::lazy(kind),
            flags & flag::LAZY_FUNCTION != 0
        );
        let header = Cell {
            shape: shape.id(),
            kind,
            gc: 0,
            flags,
        };
        let cell = self.alloc_cell(size, header).cast::<ObjectCell>();
        // SAFETY: fresh cell with room for an `ObjectCell`.
        unsafe {
            (*cell.as_ptr()).slots = std::ptr::null_mut();
            (*cell.as_ptr()).elements = empty_elements();
        }
        // Only its id was used above, and the allocation may have collected.
        crate::heap::keep_alive(shape);
        Object(cell)
    }

    /// A plain object whose shape is `shape`, a shape without properties.
    #[inline]
    pub fn new_object_with_shape(&mut self, shape: Shape) -> Object {
        let size = OBJECT_HEADER + shape.inline_cap() * size_of::<Value>();
        // Slots past the shape's count are never read, so they stay garbage.
        self.alloc_object(size, Kind::Object, 0, shape)
    }

    /// A plain object with all of a shape's properties at once. `values`
    /// must be visible to the collector.
    pub fn new_object_with_values(&mut self, shape: Shape, values: &[Value]) -> Object {
        debug_assert_eq!(shape.count(), values.len());
        let size = OBJECT_HEADER + shape.inline_cap() * size_of::<Value>();
        let o = self.alloc_object(size, Kind::Object, 0, self.realm.object_shape);
        // Slots that do not fit inside need a cell, which may collect: the
        // object has a shape without properties until its slots are filled.
        self.reserve_slots(o, shape.inline_cap(), values.len());
        o.set_shape(shape);
        for (i, &value) in values.iter().enumerate() {
            o.set_slot(shape, i, value);
        }
        o
    }

    pub fn new_object_with_proto(&mut self, proto: Option<Object>) -> Object {
        let shape = self.root_shape(proto, DEFAULT_INLINE);
        self.new_object_with_shape(shape)
    }

    pub fn new_array_with_shape(&mut self, shape: Shape) -> Object {
        let array = self.alloc_object(size_of::<ArrayCell>(), Kind::Array, flag::EXOTIC, shape);
        array.set_array_length(0);
        array
    }

    /// An array with a copy of `values`. A few of them go into the array's own
    /// cell, which saves an allocation.
    pub fn new_array_from(&mut self, values: &[Value]) -> Object {
        let count = values.len();
        let array = self.new_array_with_room(count);
        if count > 0 {
            // SAFETY: there is room, in a cell nothing else refers to.
            unsafe {
                let e = array.elements_ptr();
                (e.add(1) as *mut Value).copy_from_nonoverlapping(values.as_ptr(), count);
                (*e).len = count as u32;
            }
        }
        array.set_array_length(count as u32);
        array
    }

    /// An empty array with room for `count` elements.
    pub(crate) fn new_array_with_room(&mut self, count: usize) -> Object {
        let small = (1..=MAX_INLINE_ELEMENTS).contains(&count);
        if small {
            let cap = count.next_multiple_of(2);
            let size = size_of::<ArrayCell>() + ELEMENTS_DATA + cap * size_of::<Value>();
            let shape = self.realm.array_shape;
            let array = self.alloc_object(size, Kind::Array, flag::EXOTIC, shape);
            // SAFETY: fresh cell with room for the array, then its elements.
            unsafe {
                let e = (array.as_ptr() as *mut ArrayCell).add(1) as *mut ElementsCell;
                let header = header(Kind::Elements, INLINE);
                e.write(ElementsCell {
                    header,
                    len: 0,
                    cap: cap as u32,
                });
                (*array.as_ptr()).elements = e;
            }
            array.set_array_length(0);
            array
        } else {
            let array = self.new_array();
            self.reserve_elements(array, count);
            array
        }
    }

    pub fn new_native_with_shape<T: NativeData>(&mut self, shape: Shape, data: T) -> Object {
        const { assert!(align_of::<T>() <= 8) };
        debug_assert_eq!(shape.inline_cap(), 0);
        let object = self.alloc_object(size_of::<NativeCell<T>>(), T::KIND, 0, shape);
        let cell = object.as_ptr() as *mut NativeCell<T>;
        // SAFETY: fresh cell of the right size.
        unsafe {
            (&raw mut (*cell).ops).write(OpsOf::<T>::OPS);
            (&raw mut (*cell).data).write(data);
        }
        object
    }

    /// Puts slots with these values into the object's own cell.
    ///
    /// # Safety
    /// The cell is fresh and has room for a header and the values at `at`.
    unsafe fn write_inline_slots(object: Object, at: *mut Cell, values: &[Value]) {
        let mut head = header(Kind::Slots, INLINE);
        head.shape = values.len() as u32;
        // SAFETY: by the contract.
        unsafe {
            at.write(head);
            (at.add(1) as *mut Value).copy_from_nonoverlapping(values.as_ptr(), values.len());
            (*object.as_ptr()).slots = at.cast();
        }
    }

    /// `new_native_with_shape` with the value of its only property at once.
    /// `root` is the shape without it.
    pub(crate) fn new_native_with_slot<T: NativeData>(
        &mut self,
        root: Shape,
        shape: Shape,
        data: T,
        value: Value,
    ) -> Object {
        const { assert!(align_of::<T>() <= 8) };
        debug_assert!(root.inline_cap() == 0 && shape.inline_cap() == 0 && shape.count() == 1);
        let size = size_of::<NativeCell<T>>() + SLOTS_DATA + size_of::<Value>();
        let object = self.alloc_object(size, T::KIND, 0, root);
        let cell = object.as_ptr() as *mut NativeCell<T>;
        // SAFETY: fresh cell of the right size.
        unsafe {
            (&raw mut (*cell).ops).write(OpsOf::<T>::OPS);
            (&raw mut (*cell).data).write(data);
            Self::write_inline_slots(object, cell.add(1).cast(), &[value]);
        }
        object.set_shape(shape);
        object
    }

    /// An array of a few elements with three named properties, all in one cell.
    /// The values must be visible to the collector.
    pub(crate) fn new_array_with_properties(
        &mut self,
        elements: &[Value],
        shape: Shape,
        properties: &[Value; 3],
    ) -> Object {
        let count = elements.len();
        assert!((1..=MAX_INLINE_ELEMENTS).contains(&count));
        debug_assert!(shape.inline_cap() == 0 && shape.count() == properties.len());
        let slots = size_of::<ArrayCell>() + ELEMENTS_DATA + size_of_val(elements);
        let size = slots + SLOTS_DATA + size_of_val(properties);
        let empty = self.realm.array_shape;
        let array = self.alloc_object(size, Kind::Array, flag::EXOTIC, empty);
        // SAFETY: fresh cell with room for the array, its elements and slots.
        unsafe {
            let e = (array.as_ptr() as *mut ArrayCell).add(1) as *mut ElementsCell;
            e.write(ElementsCell {
                header: header(Kind::Elements, INLINE),
                len: count as u32,
                cap: count as u32,
            });
            (e.add(1) as *mut Value).copy_from_nonoverlapping(elements.as_ptr(), count);
            (*array.as_ptr()).elements = e;
            let at = (array.as_ptr() as *mut u8).add(slots).cast();
            Self::write_inline_slots(array, at, properties);
        }
        array.set_array_length(count as u32);
        array.set_shape(shape);
        array
    }

    pub fn new_native<T: NativeData>(&mut self, proto: Option<Object>, data: T) -> Object {
        let shape = self.root_shape_of(Sort::of(T::KIND), proto, 0);
        self.new_native_with_shape(shape, data)
    }

    /// `new_native` with this many bytes behind the data, for the data to use:
    /// they are zero, at a multiple of 16, and stay where they are. `make` gets
    /// their address.
    pub(crate) fn new_native_with_bytes<T: NativeData>(
        &mut self,
        proto: Object,
        bytes: usize,
        make: impl FnOnce(*mut u8) -> T,
    ) -> Object {
        const { assert!(align_of::<T>() <= 8) };
        let shape = self.root_shape_of(Sort::of(T::KIND), Some(proto), 0);
        let start = size_of::<NativeCell<T>>().next_multiple_of(16);
        let object = self.alloc_object(start + bytes, T::KIND, 0, shape);
        let cell = object.as_ptr() as *mut NativeCell<T>;
        // SAFETY: fresh cell of the right size.
        unsafe {
            let at = (cell as *mut u8).add(start);
            at.write_bytes(0, bytes);
            (&raw mut (*cell).ops).write(OpsOf::<T>::OPS);
            (&raw mut (*cell).data).write(make(at));
        }
        object
    }

    pub fn new_internal<T: NativeData>(&mut self, data: T) -> Internal<T> {
        const { assert!(align_of::<T>() <= 8) };
        assert!(T::KIND == Kind::Internal);
        let cell = self.alloc_cell(size_of::<InternalCell<T>>(), header(Kind::Internal, 0));
        let cell = cell.cast::<InternalCell<T>>();
        // SAFETY: fresh cell of the right size.
        unsafe {
            (&raw mut (*cell.as_ptr()).ops).write(OpsOf::<T>::OPS);
            (&raw mut (*cell.as_ptr()).data).write(data);
        }
        Internal(cell)
    }

    pub fn new_accessor(&mut self, get: Value, set: Value) -> Accessor {
        let cell = self.alloc_cell(size_of::<AccessorCell>(), header(Kind::Accessor, 0));
        let cell = cell.cast::<AccessorCell>();
        // SAFETY: fresh cell of the right size.
        unsafe {
            (*cell.as_ptr()).get = get;
            (*cell.as_ptr()).set = set;
        }
        Accessor(cell)
    }

    // --- Named properties -----------------------------------------------------

    /// Adds a named property the object does not have. Checks nothing.
    pub fn add_slot(&mut self, object: Object, key: PropertyKey, value: Value, attrs: u8) {
        let shape = object.shape(self);
        let slot = shape.count();
        self.reserve_slots(object, shape.inline_cap(), slot + 1);
        self.prototype_changing(object);
        let id = if shape.is_dictionary() {
            self.dictionary_add(shape, key, attrs)
        } else {
            self.shape_after_add(shape, key, attrs).id()
        };
        object.set_shape_id(id);
        // SAFETY: reserved above.
        unsafe { *object.slot_ptr(shape.inline_cap(), slot) = value };
    }

    /// Fills a new object, whose shape is still the root one, with properties:
    /// `shape` is what adding them would lead to.
    pub(crate) fn fill_new(&mut self, object: Object, shape: Shape, values: &[Value]) {
        debug_assert!(object.shape(self).count() == 0 && shape.count() == values.len());
        self.reserve_slots(object, shape.inline_cap(), values.len());
        // SAFETY: reserved above. The collector looks at them once the shape
        // says they exist.
        for (i, &value) in values.iter().enumerate() {
            unsafe { *object.slot_ptr(shape.inline_cap(), i) = value };
        }
        object.set_shape(shape);
    }

    /// Makes room for `count` slots in total.
    pub(crate) fn reserve_slots(&mut self, object: Object, inline_cap: usize, count: usize) {
        let need = count.saturating_sub(inline_cap);
        let cap = object.slots_cap();
        if need <= cap {
            return;
        }
        // Sizes that fill their cell: 8 bytes of header plus an odd count.
        let new_cap = need.max(cap * 2).max(3) | 1;
        let mut head = header(Kind::Slots, 0);
        head.shape = new_cap as u32;
        let cell = self.alloc_cell(SLOTS_DATA + new_cap * size_of::<Value>(), head);
        // SAFETY: fresh cell; the old one holds `cap` values.
        unsafe {
            let data = cell.as_ptr().add(1) as *mut Value;
            let old = object.cell().slots;
            if !old.is_null() {
                (old.add(1) as *const Value).copy_to_nonoverlapping(data, cap);
            }
            for i in cap..new_cap {
                data.add(i).write(Value::EMPTY);
            }
            (*object.as_ptr()).slots = cell.cast().as_ptr();
        }
    }

    /// Prepares an object of which there is only one for getting `more`
    /// properties, without a shape for each step.
    pub(crate) fn expect_properties(&mut self, object: Object, more: usize) {
        // Cells of each size start a page of their own, and a page costs more
        // than what this wastes by making large ones alike.
        const LARGE: usize = 111;
        let shape = self.make_dictionary(object);
        self.dictionary_reserve(shape, more);
        let (inside, count) = (shape.inline_cap(), shape.count() + more);
        let is_large = (12..=LARGE).contains(&count.saturating_sub(inside));
        let count = if is_large { inside + LARGE } else { count };
        self.reserve_slots(object, inside, count);
    }

    /// Gives the object a dictionary shape, to change properties in place.
    fn make_dictionary(&mut self, object: Object) -> Shape {
        let shape = object.shape(self);
        if shape.is_dictionary() {
            return shape;
        }
        let shape = self.dictionary_copy(shape);
        object.set_shape(shape);
        shape
    }

    pub fn set_slot_attrs(&mut self, object: Object, slot: usize, attrs: u8) {
        let old = object.shape(self);
        if old.entries()[slot].attrs == attrs {
            return;
        }
        self.prototype_changing(object);
        let shape = self.make_dictionary(object);
        let id = self.dictionary_set_attrs(shape, slot, attrs);
        object.set_shape_id(id);
    }

    pub fn remove_slot(&mut self, object: Object, slot: usize) {
        self.prototype_changing(object);
        let shape = object.shape(self);
        if let Some(before) = self.shape_before(shape, slot) {
            // The property that came last: as if it had never been there.
            object.set_slot(shape, slot, Value::EMPTY);
            object.set_shape(before);
            return;
        }
        let shape = self.make_dictionary(object);
        object.set_slot(shape, slot, Value::EMPTY);
        let id = self.dictionary_remove(shape, slot);
        let cap = shape.inline_cap();
        // SAFETY: slots only move down, to places that exist.
        let moved = self.dictionary_compact(shape, |from, to| unsafe {
            *object.slot_ptr(cap, to) = *object.slot_ptr(cap, from);
        });
        object.set_shape_id(moved.unwrap_or(id));
    }

    pub fn set_proto_unchecked(&mut self, object: Object, proto: Option<Object>) {
        self.prototype_changing(object);
        let shape = object.shape(self);
        let shape = self.shape_with_proto(shape, proto);
        object.set_shape(shape);
    }

    /// Called when `object` becomes the prototype of some shape.
    pub(crate) fn mark_as_prototype(&mut self, object: Object) {
        if !object.has_flag(flag::IS_PROTOTYPE) {
            object.set_flag(flag::IS_PROTOTYPE);
            // A shape of its own, so that no cache filled by another object
            // changes a prototype without the epoch noticing.
            self.make_dictionary(object);
            let special = matches!(
                object.kind(),
                Kind::Proxy
                    | Kind::CallableProxy
                    | Kind::TypedArray
                    | Kind::ModuleNamespace
                    | Kind::StringObject
                    | Kind::Arguments
            );
            if special || object.elements_ptr() != empty_elements() {
                self.indexed_prototypes = true;
            }
        }
    }

    /// The same for `String.prototype` when a cache is about to rely on it for
    /// strings, which have no shape that names it, and for `Number.prototype`. The
    /// first is a String object, but an empty one: that alone gives it no
    /// integer-keyed properties.
    pub(crate) fn mark_string_prototype(&mut self, object: Object) {
        if !object.has_flag(flag::IS_PROTOTYPE) {
            object.set_flag(flag::IS_PROTOTYPE);
            self.make_dictionary(object);
            if object.elements_ptr() != empty_elements() {
                self.indexed_prototypes = true;
            }
        }
    }

    /// Must be called before a prototype's set of properties changes: inline
    /// caches of inherited properties rely on the epoch.
    #[inline(always)]
    pub(crate) fn prototype_changing(&mut self, object: Object) {
        if object.has_flag(flag::IS_PROTOTYPE) {
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
    }

    // --- Elements ---------------------------------------------------------------

    pub(crate) fn alloc_elements(&mut self, cap: usize) -> NonNull<ElementsCell> {
        // Fill the cell: 16 bytes of header plus an even count.
        let cap = cap.next_multiple_of(2);
        let size = ELEMENTS_DATA + cap * size_of::<Value>();
        let cell = self
            .alloc_cell(size, header(Kind::Elements, 0))
            .cast::<ElementsCell>();
        // SAFETY: fresh cell of the right size.
        unsafe {
            (*cell.as_ptr()).len = 0;
            (*cell.as_ptr()).cap = cap as u32;
        }
        cell
    }

    /// As `alloc_elements`, for a list that grows. Large ones get addresses for
    /// much more, which take memory only when they are used: so they move seldom,
    /// and there are not two of them at the same time.
    fn alloc_growing_elements(&mut self, cap: usize) -> NonNull<ElementsCell> {
        const LARGE: usize = (64 << 10) / size_of::<Value>();
        // Windows counts what is reserved, too. And what machine code adds is not
        // counted before the next collection, so not where there is a limit.
        let is_counted = cfg!(windows) || self.heap.limit != usize::MAX;
        let room = match cap {
            _ if is_counted || cap < LARGE => return self.alloc_elements(cap),
            LARGE..0x20_0000 => cap * 4,
            0x20_0000..0x200_0000 => cap * 2,
            _ => return self.alloc_elements(cap),
        };
        let size = |cap: usize| ELEMENTS_DATA + cap.next_multiple_of(2) * size_of::<Value>();
        self.maybe_collect_for(size(cap));
        let header = header(Kind::Elements, 0);
        let (cell, bytes) = (self.heap).alloc_with_room(size(cap), size(room), header);
        let cell = cell.cast::<ElementsCell>();
        // SAFETY: fresh cell of this size.
        unsafe {
            (*cell.as_ptr()).len = 0;
            (*cell.as_ptr()).cap = ((bytes - ELEMENTS_DATA) / size_of::<Value>()) as u32;
        }
        cell
    }

    /// Makes room for `cap` dense elements. The object is not sparse.
    pub fn reserve_elements(&mut self, object: Object, cap: usize) {
        debug_assert!(!object.is_sparse());
        // SAFETY: never null.
        if cap <= unsafe { (*object.elements_ptr()).cap as usize } {
            return;
        }
        if object.has_flag(flag::IS_PROTOTYPE) {
            self.indexed_prototypes = true;
        }
        let old = object.elements();
        let new_cap = if old.is_empty() {
            // `new Array(n)` says what is coming.
            let length = if object.is_array_kind() {
                object.array_length() as usize
            } else {
                0
            };
            cap.max(4).max(length.min(256))
        } else {
            cap.max(old.len() + old.len() / 2)
        };
        let cell = if old.is_empty() {
            self.alloc_elements(new_cap)
        } else {
            self.alloc_growing_elements(new_cap)
        };
        // SAFETY: room for the old elements; the object is alive.
        unsafe {
            let data = cell.as_ptr().add(1) as *mut Value;
            old.as_ptr().copy_to_nonoverlapping(data, old.len());
            (*cell.as_ptr()).len = old.len() as u32;
            (*object.as_ptr()).elements = cell.as_ptr();
        }
    }

    /// Appends to dense elements. The caller has checked that this is allowed.
    #[inline]
    pub fn push_element(&mut self, object: Object, value: Value) {
        let e = object.elements_ptr();
        // SAFETY: never null; room is made before the write.
        unsafe {
            let len = (*e).len as usize;
            if len == (*e).cap as usize {
                self.reserve_elements(object, len + 1);
            }
            let e = object.elements_ptr();
            (e.add(1) as *mut Value).add(len).write(value);
            (*e).len = len as u32 + 1;
        }
    }

    /// The same `count` times over.
    pub(crate) fn push_repeated(&mut self, object: Object, value: Value, count: usize) {
        if count == 0 {
            return;
        }
        let len = object.elements().len();
        self.reserve_elements(object, len + count);
        let e = object.elements_ptr();
        // SAFETY: never null, and there is room now.
        unsafe {
            let end = (e.add(1) as *mut Value).add(len);
            for i in 0..count {
                end.add(i).write(value);
            }
            (*e).len = (len + count) as u32;
        }
    }

    /// Assigns the element after the last of a dense array that has room for it
    /// and lets it be written. False if that is not so, or a look at more than
    /// the array is needed.
    #[inline(always)]
    pub(crate) fn append_within(&mut self, array: Object, i: u32, value: Value) -> bool {
        const REFUSES: u16 = flag::ELEMENTS_READONLY | flag::NON_EXTENSIBLE | flag::LENGTH_READONLY;
        let e = array.elements_ptr();
        // SAFETY: never null; sparse and shared empty ones have no room.
        unsafe {
            if (*e).len != i
                || i >= (*e).cap
                || self.indexed_prototypes
                || array.flags() & REFUSES != 0
            {
                return false;
            }
            (e.add(1) as *mut Value).add(i as usize).write(value);
            (*e).len = i + 1;
        }
        if i >= array.array_length() {
            array.set_array_length(i + 1);
        }
        true
    }

    /// Appends many. As for `push_element`; also sets an array's length.
    pub(crate) fn extend_elements(&mut self, array: Object, values: &[Value]) {
        let len = array.elements().len();
        self.reserve_elements(array, len + values.len());
        if !values.is_empty() {
            // SAFETY: room was made. The values are not in this very cell's
            // spare room.
            unsafe {
                let e = array.elements_ptr();
                let to = (e.add(1) as *mut Value).add(len);
                values.as_ptr().copy_to_nonoverlapping(to, values.len());
                (*e).len = (len + values.len()) as u32;
            }
        }
        array.set_array_length((len + values.len()) as u32);
    }

    /// Puts values before an object's dense elements, which may be written.
    /// Does not touch an array's `length`.
    pub(crate) fn insert_front(&mut self, object: Object, values: &[Value]) {
        let (len, count) = (object.elements().len(), values.len());
        if count == 0 {
            return;
        }
        // SAFETY: never null.
        let room = unsafe {
            let e = object.elements_ptr();
            if (*e).header.flags & TRIMMED != 0 {
                (*e).header.shape as usize
            } else {
                0
            }
        };
        if room < count {
            // SAFETY: never null.
            let cap = unsafe { (*object.elements_ptr()).cap as usize };
            if len + count <= cap && len <= 32 {
                // Short: just move them up.
                values.iter().for_each(|&v| self.push_element(object, v));
                let elements = object.elements_mut();
                elements.copy_within(..len, count);
                elements[..count].copy_from_slice(values);
                return;
            }
            // Leave as much room in front as there are elements, for more.
            let gap = if len > 32 { count + len } else { 0 };
            let cell = self.alloc_elements(gap + len + count + len / 4);
            // SAFETY: room for all of it. The header at the gap is written
            // before the cell can be traced.
            unsafe {
                let mut e = cell.as_ptr();
                let cap = (*e).cap;
                if gap > 0 {
                    (*e).header.shape = gap as u32;
                    (*e).header.flags = TRIMMED;
                    e = (e as *mut Value).add(gap) as *mut ElementsCell;
                    let mut head = header(Kind::Elements, TRIMMED);
                    head.shape = gap as u32;
                    e.write(ElementsCell {
                        header: head,
                        len: 0,
                        cap: cap - gap as u32,
                    });
                }
                let data = e.add(1) as *mut Value;
                values.as_ptr().copy_to_nonoverlapping(data, count);
                object
                    .elements()
                    .as_ptr()
                    .copy_to_nonoverlapping(data.add(count), len);
                (*e).len = (len + count) as u32;
                (*object.as_ptr()).elements = e;
            }
            if object.has_flag(flag::IS_PROTOTYPE) {
                self.indexed_prototypes = true;
            }
            return;
        }
        // SAFETY: the cell has `room` unused values before the header.
        unsafe {
            let cell = object.elements_cell();
            let old = object.elements_ptr();
            let (cap, offset) = ((*old).cap, room - count);
            let e = (old as *mut Value).sub(count) as *mut ElementsCell;
            let mut head = header(Kind::Elements, if offset == 0 { 0 } else { TRIMMED });
            head.shape = offset as u32;
            // At offset zero this is the cell's own header, whose collector
            // state must stay.
            head.gc = if offset == 0 { (*cell).gc } else { 0 };
            e.write(ElementsCell {
                header: head,
                len: (len + count) as u32,
                cap: cap + count as u32,
            });
            (*cell).shape = offset as u32;
            (*cell).flags = (*e).header.flags;
            (e.add(1) as *mut Value).copy_from_nonoverlapping(values.as_ptr(), count);
            (*object.as_ptr()).elements = e;
        }
    }

    /// Defines an integer-keyed property, choosing the representation. The
    /// caller has done every check and handles an array's `length`.
    pub fn put_element(&mut self, object: Object, i: u32, value: Value, attrs: u8) {
        debug_assert!(!value.is_empty());
        if !object.is_sparse() {
            let len = object.elements().len();
            let at = i as usize;
            let plain = attrs == attr::ALL && !object.has_flag(flag::ELEMENTS_READONLY);
            if plain && at < len {
                object.elements_mut()[at] = value;
                return;
            }
            if plain && at < MAX_ELEMENTS && (at == len || self.stays_dense(object, at)) {
                self.reserve_elements(object, at + 1);
                // SAFETY: room was made; the gap is filled before `len` grows.
                unsafe {
                    let e = object.elements_ptr();
                    let data = e.add(1) as *mut Value;
                    for gap in len..at {
                        data.add(gap).write(Value::EMPTY);
                    }
                    data.add(at).write(value);
                    (*e).len = at as u32 + 1;
                }
                return;
            }
            self.make_sparse(object);
        }
        if object.has_flag(flag::IS_PROTOTYPE) {
            self.indexed_prototypes = true;
        }
        let map = object.sparse().unwrap();
        let before = map.bytes();
        if map.insert(i, value, attrs) {
            let more = map.bytes().saturating_sub(before);
            self.note_external(more);
            if let Some(len) = map.fits_vector() {
                self.make_dense(object, len);
            }
        }
    }

    /// Whether dense elements are still right when one is put at `at`, past
    /// their end.
    pub(crate) fn stays_dense(&self, object: Object, at: usize) -> bool {
        let elements = object.elements();
        // SAFETY: never null.
        let cap = unsafe { (*object.elements_ptr()).cap as usize };
        if object.is_array_kind() && at < object.array_length() as usize {
            let length = object.array_length() as usize;
            return length <= MAX_FORESEEN || at - elements.len() <= MAX_GAP;
        }
        if at < cap {
            return true;
        }
        let cap = (at + 1).max(elements.len() + elements.len() / 2);
        cap <= MAX_GAP / 2
            || at - elements.len() <= MAX_GAP.max(elements.len() / 2)
                && cap / MAX_SPARSITY
                    <= MAX_GAP / 20 + elements.iter().filter(|v| !v.is_empty()).count()
    }

    /// Turns a map of plain properties, all below `len`, into a vector.
    #[cold]
    #[inline(never)]
    fn make_dense(&mut self, object: Object, len: usize) {
        if len > MAX_ELEMENTS || object.has_flag(flag::NON_EXTENSIBLE) {
            return;
        }
        let cell = self.alloc_elements(len);
        let map = object.sparse().unwrap();
        // SAFETY: room for `len` values in a cell nothing else refers to yet.
        unsafe {
            let data = cell.as_ptr().add(1) as *mut Value;
            (0..len).for_each(|i| data.add(i).write(Value::EMPTY));
            map.iter()
                .for_each(|e| data.add(e.key as usize).write(e.value));
            (*cell.as_ptr()).len = len as u32;
            (*object.as_ptr()).elements = cell.as_ptr();
        }
    }

    pub fn remove_element(&mut self, object: Object, i: u32) {
        if let Some(map) = object.sparse() {
            map.remove(i);
        } else if object.has_flag(flag::ELEMENTS_READONLY) {
            self.make_sparse(object);
            self.remove_element(object, i);
        } else if let Some(slot) = object.elements_mut().get_mut(i as usize) {
            *slot = Value::EMPTY;
        }
    }

    pub fn make_sparse(&mut self, object: Object) {
        if object.is_sparse() {
            return;
        }
        if object.has_flag(flag::IS_PROTOTYPE) {
            self.indexed_prototypes = true;
        }
        let present = object.elements().iter().filter(|v| !v.is_empty());
        let mut map = SparseMap::with_capacity(present.count() + 4);
        for i in 0..object.elements().len() as u32 {
            if let Some((value, attrs)) = object.element(i) {
                map.insert(i, value, attrs);
            }
        }
        self.note_external(map.bytes());
        let cell = self.alloc_cell(size_of::<SparseCell>(), header(Kind::SparseElements, 0));
        let cell = cell.cast::<SparseCell>();
        // SAFETY: fresh cell of the right size; the object is alive.
        unsafe {
            (*cell.as_ptr()).elements.len = 0;
            (*cell.as_ptr()).elements.cap = 0;
            (&raw mut (*cell.as_ptr()).map).write(map);
            (*object.as_ptr()).elements = cell.as_ptr() as *mut ElementsCell;
        }
        object.clear_flag(flag::ELEMENTS_READONLY);
    }

    /// The integer keys of an object's own elements, ascending.
    pub fn element_keys(&self, object: Object) -> Vec<u32> {
        if let Some(map) = object.sparse() {
            return map.sorted().map(|e| e.key).collect();
        }
        let elements = object.elements();
        (0..elements.len() as u32)
            .filter(|&i| !elements[i as usize].is_empty())
            .collect()
    }
}

/// A growable list of values that the collector sees, for builtins that
/// gather an unknown number of them. Keep it in a local variable: like any
/// `Value`, it is not seen inside a `Box` or `Vec`.
#[derive(Clone, Copy)]
pub struct List(NonNull<ElementsCell>);

impl List {
    pub fn new(rt: &mut Runtime) -> List {
        List::with_capacity(rt, 6)
    }
    pub fn with_capacity(rt: &mut Runtime, cap: usize) -> List {
        List(rt.alloc_elements(cap.max(2)))
    }
    pub fn from_slice(rt: &mut Runtime, values: &[Value]) -> List {
        let mut list = List::with_capacity(rt, values.len());
        values.iter().for_each(|&v| list.push(rt, v));
        list
    }
    /// Takes over values that only a `Vec` holds, which must have been
    /// reachable until now.
    pub fn from_unrooted(rt: &mut Runtime, values: Vec<Value>) -> List {
        rt.gc_off += 1;
        let list = List::from_slice(rt, &values);
        rt.gc_off -= 1;
        list
    }
    #[inline]
    pub fn push(&mut self, rt: &mut Runtime, value: Value) {
        // SAFETY: points at a live elements cell; room is made before writing.
        unsafe {
            let len = self.0.as_ref().len as usize;
            if len == self.0.as_ref().cap as usize {
                let new = rt.alloc_growing_elements(len * 2);
                let (from, to) = (self.0.as_ptr().add(1), new.as_ptr().add(1));
                (from as *const Value).copy_to_nonoverlapping(to as *mut Value, len);
                (*new.as_ptr()).len = len as u32;
                self.0 = new;
            }
            (self.0.as_ptr().add(1) as *mut Value).add(len).write(value);
            (*self.0.as_ptr()).len = len as u32 + 1;
        }
    }
    /// Drops everything past the first `len` values.
    #[inline]
    pub fn truncate(&mut self, len: usize) {
        if len < self.len() {
            // SAFETY: points at a live elements cell.
            unsafe { (*self.0.as_ptr()).len = len as u32 };
        }
    }
    pub fn pop(&mut self) -> Option<Value> {
        let last = *self.last()?;
        // SAFETY: not empty.
        unsafe { (*self.0.as_ptr()).len -= 1 };
        Some(last)
    }
    /// The cell, for storing the list in another cell and tracing it.
    pub fn as_cell(self) -> NonNull<Cell> {
        self.0.cast()
    }
    /// Turns the list into the elements of an array without copying. The list
    /// must not be used afterwards.
    pub fn into_array(self, rt: &mut Runtime) -> Object {
        let array = rt.new_array();
        // SAFETY: both cells are alive.
        unsafe { (*array.as_ptr()).elements = self.0.as_ptr() };
        array.set_array_length(self.len() as u32);
        array
    }
}
impl Deref for List {
    type Target = [Value];
    #[inline(always)]
    fn deref(&self) -> &[Value] {
        // SAFETY: `len` values follow the header.
        unsafe {
            let data = self.0.as_ptr().add(1) as *const Value;
            std::slice::from_raw_parts(data, self.0.as_ref().len as usize)
        }
    }
}
impl DerefMut for List {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        // SAFETY: as `deref`.
        unsafe {
            let data = self.0.as_ptr().add(1) as *mut Value;
            std::slice::from_raw_parts_mut(data, self.0.as_ref().len as usize)
        }
    }
}
