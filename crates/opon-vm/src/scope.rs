//! Heap scopes: captured variables.

use crate::cell::{Cell, Kind};
use crate::heap::Marker;
use crate::runtime::Runtime;
use crate::value::Value;
use std::ptr::NonNull;

/// `header.shape` is the slot count. Slots follow.
#[repr(C)]
pub struct ScopeCell {
    header: Cell,
    /// A scope, or null at the end of the chain.
    pub parent: Value,
    /// The scope's names (an `Internal<ScopeInfo>`) if it can be searched by
    /// name, else empty.
    pub info: Value,
}

pub const SCOPE_DATA: usize = size_of::<ScopeCell>();

/// `Cell::flags` of scopes.
pub mod scope_flag {
    /// `with`: slot 0 holds the object.
    pub const WITH: u16 = 1;
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Scope(NonNull<ScopeCell>);

impl Scope {
    /// # Safety
    /// `cell` is a live scope.
    #[inline(always)]
    pub unsafe fn from_cell(cell: NonNull<Cell>) -> Scope {
        Scope(cell.cast())
    }
    /// # Safety
    /// `value` was made by `to_value`.
    #[inline(always)]
    pub unsafe fn from_value(value: Value) -> Scope {
        // SAFETY: by the contract.
        Scope(unsafe { NonNull::new_unchecked(value.0 as *mut ScopeCell) })
    }
    #[inline(always)]
    pub fn to_value(self) -> Value {
        Value::cell(self.0)
    }
    #[inline(always)]
    fn cell(&self) -> &ScopeCell {
        // SAFETY: points at a live scope.
        unsafe { self.0.as_ref() }
    }
    #[inline(always)]
    pub fn parent(self) -> Option<Scope> {
        let parent = self.cell().parent;
        // SAFETY: a parent that is a cell is a scope.
        parent
            .is_cell()
            .then(|| unsafe { Scope::from_value(parent) })
    }
    /// The scope `depth` levels up, which exists.
    #[inline(always)]
    pub fn up(self, depth: usize) -> Scope {
        let mut scope = self;
        for _ in 0..depth {
            // SAFETY: the compiler counted the levels.
            scope = unsafe { Scope::from_value(scope.cell().parent) };
        }
        scope
    }
    pub fn info(self) -> Value {
        self.cell().info
    }
    pub fn set_info(self, info: Value) {
        // SAFETY: points at a live scope; no reference to the field is held.
        unsafe { (*self.0.as_ptr()).info = info };
    }
    pub fn is_with(self) -> bool {
        self.cell().header.flags & scope_flag::WITH != 0
    }
    pub fn len(self) -> usize {
        self.cell().header.shape as usize
    }
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }
    #[inline(always)]
    fn slot_ptr(self, slot: usize) -> *mut Value {
        debug_assert!(slot < self.len());
        // SAFETY: slots follow the header.
        unsafe { (self.0.as_ptr().add(1) as *mut Value).add(slot) }
    }
    #[inline(always)]
    pub fn get(self, slot: usize) -> Value {
        // SAFETY: as `slot_ptr`.
        unsafe { *self.slot_ptr(slot) }
    }
    #[inline(always)]
    pub fn set(self, slot: usize, value: Value) {
        // SAFETY: as `slot_ptr`.
        unsafe { *self.slot_ptr(slot) = value };
    }
    pub(crate) fn trace(self, marker: &mut Marker) {
        marker.value(self.cell().parent);
        marker.value(self.cell().info);
        (0..self.len()).for_each(|i| marker.value(self.get(i)));
    }
}

impl Runtime {
    #[inline]
    pub fn new_scope(&mut self, parent: Option<Scope>, slots: usize, fill: Value) -> Scope {
        let header = Cell {
            shape: slots as u32,
            kind: Kind::Scope,
            gc: 0,
            flags: 0,
        };
        let cell = self.alloc_cell(SCOPE_DATA + slots * size_of::<Value>(), header);
        let scope = Scope(cell.cast());
        // SAFETY: fresh cell of the right size.
        unsafe {
            (*scope.0.as_ptr()).parent = parent.map_or(Value::NULL, Scope::to_value);
            (*scope.0.as_ptr()).info = Value::EMPTY;
            for i in 0..slots {
                scope.slot_ptr(i).write(fill);
            }
        }
        scope
    }

    pub fn copy_scope(&mut self, scope: Scope) -> Scope {
        let copy = self.new_scope(scope.parent(), scope.len(), Value::EMPTY);
        copy.set_info(scope.info());
        (0..scope.len()).for_each(|i| copy.set(i, scope.get(i)));
        copy
    }

    pub fn new_with_scope(&mut self, parent: Option<Scope>, object: Value) -> Scope {
        let scope = self.new_scope(parent, 1, object);
        // SAFETY: points at a live scope; no reference to the field is held.
        unsafe { (*scope.0.as_ptr()).header.flags = scope_flag::WITH };
        scope
    }
}
