//! Array buffers and typed arrays: storage and the exotic internal methods.
//! Constructors and prototype methods are in `builtins`.

use crate::cell::{Cell, Kind, flag};
use crate::elem::{Elem, F16, with_elem};
use crate::heap::Marker;
use crate::object::{NativeData, Object};
use crate::props::{Descriptor, Property};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::Text;
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Bytes at a fixed address. Resizable buffers reserve their maximum at once,
/// which costs address space but no memory, so pointers stay valid.
pub struct Storage {
    ptr: *mut u8,
    capacity: usize,
    /// Current length. Atomic because growing a shared buffer races.
    len: AtomicUsize,
    /// What the memory belongs to, if not to this. Boxed twice, as it is rare
    /// and small buffers are not.
    #[allow(clippy::redundant_allocation)]
    owner: Option<Box<Box<dyn std::any::Any + Send + Sync>>>,
    /// The memory is part of the cell that this is in, which `BufferData` sees
    /// to: it never gives such a storage away.
    is_inside: bool,
}
// SAFETY: the bytes are plain memory; shared buffers are racy by design and
// are accessed with atomic or volatile operations.
unsafe impl Send for Storage {}
// SAFETY: as above.
unsafe impl Sync for Storage {}

impl Storage {
    /// Buffers of at least this come from the system one by one. It gives zeros
    /// without writing them, and memory only where a program writes. The C
    /// library does that as well, but only until the first one is freed.
    const MAPPED: usize = 128 << 10;
    fn is_mapped(capacity: usize) -> bool {
        cfg!(unix) && capacity >= Storage::MAPPED
    }

    /// Buffers up to this have their bytes in their own cell: most small ones do
    /// not live long, and asking the system for memory takes longer than all
    /// the rest.
    const INSIDE: usize = 64;

    /// `None` when there is not enough memory.
    pub fn new(len: usize, capacity: usize) -> Option<Storage> {
        debug_assert!(len <= capacity);
        #[cfg(unix)]
        if Storage::is_mapped(capacity) {
            // SAFETY: new memory at an address of the system's choice.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    capacity,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            return (ptr != libc::MAP_FAILED).then(|| Storage {
                ptr: ptr.cast(),
                capacity,
                len: AtomicUsize::new(len),
                owner: None,
                is_inside: false,
            });
        }
        // At least one byte, so that the pointer is real.
        let layout = Layout::from_size_align(capacity.max(1), 16).ok()?;
        // SAFETY: the size is not zero.
        let ptr = unsafe { alloc_zeroed(layout) };
        (!ptr.is_null()).then(|| Storage {
            ptr,
            capacity,
            len: AtomicUsize::new(len),
            owner: None,
            is_inside: false,
        })
    }
    /// Memory of the embedder.
    ///
    /// # Safety
    /// `ptr` is aligned to 8 bytes, and `len` bytes from there on can be read
    /// and written by any thread as long as `owner` exists.
    pub unsafe fn external(
        ptr: *mut u8,
        len: usize,
        owner: Box<dyn std::any::Any + Send + Sync>,
    ) -> Storage {
        Storage {
            ptr,
            capacity: len,
            len: AtomicUsize::new(len),
            owner: Some(Box::new(owner)),
            is_inside: false,
        }
    }
    #[inline(always)]
    pub fn ptr(&self) -> *mut u8 {
        self.ptr
    }
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn len_atomic(&self) -> &AtomicUsize {
        &self.len
    }
}
impl Drop for Storage {
    fn drop(&mut self) {
        if self.owner.is_some() || self.is_inside {
            return;
        }
        #[cfg(unix)]
        if Storage::is_mapped(self.capacity) {
            // SAFETY: mapped with this size, and nobody has the address any more.
            unsafe { libc::munmap(self.ptr.cast(), self.capacity) };
            return;
        }
        let layout = Layout::from_size_align(self.capacity.max(1), 16).unwrap();
        // SAFETY: allocated with this layout.
        unsafe { dealloc(self.ptr, layout) };
    }
}

pub enum Bytes {
    Owned(Storage),
    /// Memory of the embedder, aligned to 8 bytes, with what keeps it alive.
    External {
        ptr: *mut u8,
        len: usize,
        owner: Box<dyn std::any::Any>,
    },
    Detached,
}

/// Data of `ArrayBuffer` objects. `SharedArrayBuffer` has `SharedBufferData`.
///
/// Whatever changes the address, the length or `immutable` must go through
/// the functions here, which update the views.
pub struct BufferData {
    bytes: Bytes,
    /// Its bytes have room for its maximum length.
    resizable: bool,
    immutable: bool,
    /// The first of a chain of all views of this buffer. Weak: the collector
    /// takes dead views out.
    views: *mut View,
}
impl NativeData for BufferData {
    const KIND: Kind = Kind::ArrayBuffer;
    fn trace(&self, marker: &mut Marker) {
        marker.external += self.len();
        marker.leaf += self.len();
        if !self.views.is_null() {
            marker.weak.push(cell_of(self));
        }
    }
}
impl BufferData {
    pub fn new(bytes: Bytes, max_len: Option<usize>, immutable: bool) -> BufferData {
        if let Bytes::External { ptr, .. } = &bytes {
            assert!(
                (*ptr as usize).is_multiple_of(8),
                "external buffers must be aligned to 8 bytes"
            );
        }
        if let (Some(max), Bytes::Owned(storage)) = (max_len, &bytes) {
            debug_assert_eq!(max, storage.capacity(), "room for the maximum");
        }
        BufferData {
            bytes,
            resizable: max_len.is_some(),
            immutable,
            views: std::ptr::null_mut(),
        }
    }
    #[inline(always)]
    pub fn len(&self) -> usize {
        match &self.bytes {
            Bytes::Owned(s) => s.len(),
            Bytes::External { len, .. } => *len,
            Bytes::Detached => 0,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline(always)]
    pub fn ptr(&self) -> *mut u8 {
        match &self.bytes {
            Bytes::Owned(s) => s.ptr(),
            Bytes::External { ptr, .. } => *ptr,
            Bytes::Detached => std::ptr::null_mut(),
        }
    }
    pub fn is_detached(&self) -> bool {
        matches!(self.bytes, Bytes::Detached)
    }
    pub fn is_immutable(&self) -> bool {
        self.immutable
    }
    /// The maximum length of a resizable buffer; 0 once it is detached.
    pub fn max_len(&self) -> Option<usize> {
        self.resizable.then(|| match &self.bytes {
            Bytes::Owned(storage) => storage.capacity(),
            Bytes::External { len, .. } => *len,
            Bytes::Detached => 0,
        })
    }

    /// For good. Existing views become read-only.
    pub fn make_immutable(&mut self) {
        self.immutable = true;
        self.refresh_views();
    }

    /// Takes the bytes out and leaves the buffer detached.
    pub fn detach(&mut self) -> Bytes {
        let mut bytes = std::mem::replace(&mut self.bytes, Bytes::Detached);
        if let Bytes::Owned(storage) = &mut bytes
            && storage.is_inside
        {
            let len = storage.len();
            let Some(copy) = Storage::new(len, storage.capacity) else {
                std::alloc::handle_alloc_error(Layout::new::<[u8; Storage::INSIDE]>());
            };
            // SAFETY: both have this many bytes, and one is new.
            unsafe { storage.ptr.copy_to_nonoverlapping(copy.ptr, len) };
            *storage = copy;
        }
        self.refresh_views();
        bytes
    }

    /// Changes the length of a resizable buffer to at most its maximum.
    pub fn resize(&mut self, len: usize) {
        let Bytes::Owned(storage) = &self.bytes else {
            unreachable!("resizable buffers own")
        };
        assert!(len <= storage.capacity());
        let old = storage.len();
        if len < old {
            // Growing again must show zeros.
            // SAFETY: inside the storage, which no other thread sees.
            unsafe { storage.ptr().add(len).write_bytes(0, old - len) };
        }
        storage.len.store(len, Ordering::Relaxed);
        self.refresh_views();
    }

    fn refresh_views(&mut self) {
        let (ptr, len, writable) = (self.ptr(), self.len(), !self.immutable);
        let detached = self.is_detached();
        let mut next = self.views;
        while !next.is_null() {
            // SAFETY: the collector removes views from the chain before it
            // frees them.
            let view = unsafe { &mut *next };
            view.refresh(ptr, len, detached, writable);
            next = view.next;
        }
    }

    /// Takes views that were not marked out of the chain.
    fn drop_dead_views(&mut self, is_live: impl Fn(NonNull<Cell>) -> bool) {
        let mut link = &raw mut self.views;
        // SAFETY: unmarked views have not been freed yet, and freed ones were
        // taken out by the collection that freed them.
        unsafe {
            while let Some(view) = (*link).as_mut() {
                if is_live(cell_of(view)) {
                    link = &raw mut view.next;
                } else {
                    *link = view.next;
                }
            }
        }
    }
}

/// The cell that holds an object's data, which starts 32 bytes in.
fn cell_of<T>(data: &T) -> NonNull<Cell> {
    let cell = data as *const T as usize - 32;
    // SAFETY: data is inside a cell, so the address is not null.
    unsafe { NonNull::new_unchecked(cell as *mut _) }
}

/// Called by the collector for marked cells that asked for it.
pub(crate) fn clear_dead(o: Object, marker: &Marker) {
    if let Some(mut data) = o.data::<BufferData>() {
        data.drop_dead_views(|cell| marker.is_marked(cell));
    }
}

pub struct SharedBufferData {
    pub storage: Arc<Storage>,
    pub growable: bool,
}
impl NativeData for SharedBufferData {
    const KIND: Kind = Kind::SharedArrayBuffer;
    fn trace(&self, marker: &mut Marker) {
        let share = self.storage.len() / Arc::strong_count(&self.storage);
        marker.external += share;
        marker.leaf += share;
    }
}

/// Address, length in bytes and whether it is detached, for either sort of
/// buffer object.
#[inline(always)]
pub fn buffer_bytes(buffer: Object) -> (*mut u8, usize, bool) {
    if let Some(data) = buffer.data::<BufferData>() {
        return (data.ptr(), data.len(), data.is_detached());
    }
    let data = buffer.data::<SharedBufferData>().expect("a buffer");
    (data.storage.ptr(), data.storage.len(), false)
}
pub fn is_buffer(o: Object) -> bool {
    matches!(o.kind(), Kind::ArrayBuffer | Kind::SharedArrayBuffer)
}
pub fn is_shared(buffer: Object) -> bool {
    buffer.kind() == Kind::SharedArrayBuffer
}
pub fn is_immutable(buffer: Object) -> bool {
    buffer.data::<BufferData>().is_some_and(|b| b.immutable)
}
/// Whether the buffer's length can change.
pub fn is_resizable(buffer: Object) -> bool {
    match buffer.data::<BufferData>() {
        Some(data) => data.resizable,
        None => buffer
            .data::<SharedBufferData>()
            .is_some_and(|d| d.growable),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Element {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    BigInt64,
    BigUint64,
    Float16,
    Float32,
    Float64,
}

impl Element {
    pub const ALL: [Element; 12] = [
        Element::Int8,
        Element::Uint8,
        Element::Uint8Clamped,
        Element::Int16,
        Element::Uint16,
        Element::Int32,
        Element::Uint32,
        Element::BigInt64,
        Element::BigUint64,
        Element::Float16,
        Element::Float32,
        Element::Float64,
    ];
    #[inline(always)]
    pub const fn size(self) -> usize {
        match self {
            Element::Int8 | Element::Uint8 | Element::Uint8Clamped => 1,
            Element::Int16 | Element::Uint16 | Element::Float16 => 2,
            Element::Int32 | Element::Uint32 | Element::Float32 => 4,
            Element::BigInt64 | Element::BigUint64 | Element::Float64 => 8,
        }
    }
    pub const fn is_bigint(self) -> bool {
        matches!(self, Element::BigInt64 | Element::BigUint64)
    }
    pub const fn name(self) -> &'static str {
        match self {
            Element::Int8 => "Int8Array",
            Element::Uint8 => "Uint8Array",
            Element::Uint8Clamped => "Uint8ClampedArray",
            Element::Int16 => "Int16Array",
            Element::Uint16 => "Uint16Array",
            Element::Int32 => "Int32Array",
            Element::Uint32 => "Uint32Array",
            Element::BigInt64 => "BigInt64Array",
            Element::BigUint64 => "BigUint64Array",
            Element::Float16 => "Float16Array",
            Element::Float32 => "Float32Array",
            Element::Float64 => "Float64Array",
        }
    }
    pub const fn prototype(self) -> Intrinsic {
        match self {
            Element::Int8 => Intrinsic::Int8ArrayPrototype,
            Element::Uint8 => Intrinsic::Uint8ArrayPrototype,
            Element::Uint8Clamped => Intrinsic::Uint8ClampedArrayPrototype,
            Element::Int16 => Intrinsic::Int16ArrayPrototype,
            Element::Uint16 => Intrinsic::Uint16ArrayPrototype,
            Element::Int32 => Intrinsic::Int32ArrayPrototype,
            Element::Uint32 => Intrinsic::Uint32ArrayPrototype,
            Element::BigInt64 => Intrinsic::BigInt64ArrayPrototype,
            Element::BigUint64 => Intrinsic::BigUint64ArrayPrototype,
            Element::Float16 => Intrinsic::Float16ArrayPrototype,
            Element::Float32 => Intrinsic::Float32ArrayPrototype,
            Element::Float64 => Intrinsic::Float64ArrayPrototype,
        }
    }
    pub const fn constructor(self) -> Intrinsic {
        match self {
            Element::Int8 => Intrinsic::Int8ArrayConstructor,
            Element::Uint8 => Intrinsic::Uint8ArrayConstructor,
            Element::Uint8Clamped => Intrinsic::Uint8ClampedArrayConstructor,
            Element::Int16 => Intrinsic::Int16ArrayConstructor,
            Element::Uint16 => Intrinsic::Uint16ArrayConstructor,
            Element::Int32 => Intrinsic::Int32ArrayConstructor,
            Element::Uint32 => Intrinsic::Uint32ArrayConstructor,
            Element::BigInt64 => Intrinsic::BigInt64ArrayConstructor,
            Element::BigUint64 => Intrinsic::BigUint64ArrayConstructor,
            Element::Float16 => Intrinsic::Float16ArrayConstructor,
            Element::Float32 => Intrinsic::Float32ArrayConstructor,
            Element::Float64 => Intrinsic::Float64ArrayConstructor,
        }
    }

    /// Reads an element in native byte order.
    ///
    /// # Safety
    /// `ptr` is readable for `size` bytes and aligned to them.
    #[inline(always)]
    pub unsafe fn read(self, rt: &mut Runtime, ptr: *const u8) -> Value {
        // SAFETY: by the contract.
        with_elem!(self, T => unsafe { T::load(ptr) }.to_value(rt))
    }

    /// Writes a number or BigInt that `to_element` returned.
    ///
    /// # Safety
    /// `ptr` is writable for `size` bytes and aligned to them.
    #[inline(always)]
    pub unsafe fn write(self, ptr: *mut u8, value: Value) {
        // SAFETY: by the contract.
        with_elem!(self, T => unsafe { T::from_value(value).store(ptr) })
    }
}

// ---------------------------------------------------------------------------
// Views

/// Where a typed array or `DataView` looks: the data of both.
///
/// # For compiled code
///
/// The view starts 32 bytes into the object. After checking the object's kind
/// (`Kind::TypedArray`) and `element`, an access of element `i` is
///
/// 1. compare `i` with `length` (for a read) or `write_length` (for a write),
///    unsigned; if it is not below, leave it to the runtime,
/// 2. load `ptr`,
/// 3. load or store `ptr + i * size_of(element)`.
///
/// No other check is needed. Every buffer has a chain of its views and updates
/// these fields whenever it is resized, detached or transferred. A view that
/// is detached or out of bounds has length 0. A view of an immutable buffer
/// has `write_length` 0.
///
/// One case is inexact: a view that follows the length of a growable
/// `SharedArrayBuffer`, which other threads can grow at any time. Its length
/// may be too small, never too large, as those buffers cannot shrink. This is
/// why failing the check means "ask the runtime" and not "undefined".
#[repr(C)]
pub struct View {
    /// The address of the first element. Never dereferenced when `length` is 0.
    pub ptr: *mut u8,
    /// Elements that can be read now.
    pub length: usize,
    /// Elements that can be written now: `length`, or 0 if immutable.
    pub write_length: usize,
    pub element: Element,
    /// Detached, or no longer inside the buffer.
    pub out_of_bounds: bool,
    /// Follows the length of a growable shared buffer: see above.
    follows_shared: bool,
    pub buffer: Object,
    /// In bytes, as constructed.
    pub offset: usize,
    /// In elements, as constructed.
    pub fixed_length: FixedLength,
    /// The next view of the same buffer.
    next: *mut View,
}
/// The length a view was given, or that it follows the length of its buffer.
/// An `Option<usize>` would take twice the space.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FixedLength(usize);
impl FixedLength {
    pub fn new(length: Option<usize>) -> FixedLength {
        debug_assert!(length != Some(usize::MAX));
        FixedLength(length.unwrap_or(usize::MAX))
    }
    #[inline(always)]
    pub fn get(self) -> Option<usize> {
        (self.0 != usize::MAX).then_some(self.0)
    }
    pub fn is_none(self) -> bool {
        self.get().is_none()
    }
    pub fn is_some(self) -> bool {
        !self.is_none()
    }
}
/// What the documentation of [`View`] promises.
pub const VIEW_OFFSET: usize = 32;
const _: () = {
    use std::mem::offset_of;
    assert!(offset_of!(View, ptr) == 0 && offset_of!(View, length) == 8);
    assert!(offset_of!(View, write_length) == 16 && offset_of!(View, element) == 24);
};

impl View {
    /// Works out the cached fields again from the buffer's.
    fn refresh(&mut self, base: *mut u8, bytes: usize, detached: bool, writable: bool) {
        let size = self.element.size();
        let length = match self.fixed_length.get() {
            _ if detached || self.offset > bytes => None,
            Some(n) => (n * size <= bytes - self.offset).then_some(n),
            None => Some((bytes - self.offset) / size),
        };
        self.out_of_bounds = length.is_none();
        self.length = length.unwrap_or(0);
        self.write_length = if writable { self.length } else { 0 };
        self.ptr = match length {
            // SAFETY: the offset is inside the buffer.
            Some(_) => unsafe { base.add(self.offset) },
            None => std::ptr::null_mut(),
        };
    }

    /// The current length in elements; `None` when detached or out of bounds.
    #[inline(always)]
    pub fn current_length(&mut self) -> Option<usize> {
        if self.follows_shared {
            let (ptr, bytes, _) = buffer_bytes(self.buffer);
            self.refresh(ptr, bytes, false, true);
        }
        (!self.out_of_bounds).then_some(self.length)
    }
}

/// Data of typed arrays.
#[repr(transparent)]
pub struct TypedArrayData(View);
impl std::ops::Deref for TypedArrayData {
    type Target = View;
    fn deref(&self) -> &View {
        &self.0
    }
}
impl NativeData for TypedArrayData {
    const KIND: Kind = Kind::TypedArray;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.buffer.into());
    }
}
/// Data of `DataView` objects. The element type is `Uint8`.
#[repr(transparent)]
pub struct DataViewData(View);
impl NativeData for DataViewData {
    const KIND: Kind = Kind::DataView;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.buffer.into());
    }
}

/// The view of a typed array. The borrow must not be held across anything
/// that can run user code or make another borrow of it.
#[inline(always)]
pub fn view<'a>(o: Object) -> Option<&'a mut View> {
    // SAFETY: `TypedArrayData` is a `View`; the caller's use of `o` keeps the
    // cell alive.
    o.data::<TypedArrayData>()
        .map(|d| unsafe { &mut *(d.as_ptr() as *mut View) })
}
/// The view of a `DataView`, under the same rule.
#[inline(always)]
pub fn data_view<'a>(o: Object) -> Option<&'a mut View> {
    // SAFETY: as above.
    o.data::<DataViewData>()
        .map(|d| unsafe { &mut *(d.as_ptr() as *mut View) })
}

/// The current length in elements; `None` when detached, out of bounds or no
/// typed array.
#[inline(always)]
pub fn length(o: Object) -> Option<usize> {
    view(o)?.current_length()
}

/// The address of element `i` if it exists.
#[inline(always)]
pub fn element_ptr(o: Object, i: usize) -> Option<(*mut u8, Element)> {
    let view = view(o)?;
    if i >= view.length && i >= view.current_length()? {
        return None;
    }
    // SAFETY: the element is inside the buffer.
    Some((
        unsafe { view.ptr.add(i * view.element.size()) },
        view.element,
    ))
}

/// Element `i` of an object if that is a typed array of numbers and has one.
/// For the interpreter; anything else goes the long way.
#[inline(always)]
pub fn get_number(o: Object, i: u32) -> Option<Value> {
    let view = view(o)?;
    if i as usize >= view.length {
        return None;
    }
    // SAFETY: the element is inside the buffer.
    unsafe {
        let ptr = view.ptr.add(i as usize * view.element.size());
        Some(match view.element {
            Element::Int8 => Value::int(i8::load(ptr) as i32),
            Element::Uint8 | Element::Uint8Clamped => Value::int(u8::load(ptr) as i32),
            Element::Int16 => Value::int(i16::load(ptr) as i32),
            Element::Uint16 => Value::int(u16::load(ptr) as i32),
            Element::Int32 => Value::int(i32::load(ptr)),
            Element::Uint32 => Value::from(u32::load(ptr)),
            Element::Float16 => Value::double(F16::load(ptr).to_f64()),
            // Left as doubles: finding out whether they are integers costs
            // more than it gains.
            Element::Float32 => Value::double(f32::load(ptr) as f64),
            Element::Float64 => Value::double(f64::load(ptr)),
            Element::BigInt64 | Element::BigUint64 => return None,
        })
    }
}

/// Stores a number, under the same conditions. False when it did nothing.
#[inline(always)]
pub fn put_number(o: Object, i: u32, value: Value) -> bool {
    let Some(view) = view(o) else { return false };
    if i as usize >= view.write_length || !value.is_number() || view.element.is_bigint() {
        return false;
    }
    // SAFETY: the element is inside the buffer.
    unsafe {
        let ptr = view.ptr.add(i as usize * view.element.size());
        view.element.write(ptr, value);
    }
    true
}

/// Whether typed arrays treat a named property specially: its name is what
/// some number converts to, but no array index.
pub(crate) fn is_numeric_name(key: PropertyKey) -> bool {
    match key.get() {
        Key::String(s) => canonical_number(s.text()).is_some(),
        _ => false,
    }
}

/// `CanonicalNumericIndexString`
fn canonical_number(text: Text) -> Option<f64> {
    // Cheaply rule out what cannot be one.
    if !matches!(text.get(0)?, 0x2D | 0x30..=0x39 | 0x49 | 0x4E) {
        return None;
    }
    match text {
        Text::Latin1(t) => opon_num::parse::canonical_numeric(t),
        Text::Utf16(t) => opon_num::parse::canonical_numeric(t),
    }
}

/// What a key means to a typed array.
enum Index {
    /// Not a number: an ordinary property.
    Ordinary,
    /// A number that is no valid index.
    Invalid,
    At(usize),
}

fn index(o: Object, key: PropertyKey) -> Index {
    let i = match key.get() {
        Key::Index(i) => i as usize,
        Key::Symbol(_) => return Index::Ordinary,
        Key::String(s) => match canonical_number(s.text()) {
            None => return Index::Ordinary,
            Some(n) if n.trunc() != n || n < 0.0 || n.to_bits() == (-0.0f64).to_bits() => {
                return Index::Invalid;
            }
            Some(n) => n as usize,
        },
    };
    if length(o).is_some_and(|len| i < len) {
        Index::At(i)
    } else {
        Index::Invalid
    }
}

// The functions below return `None` when the key is an ordinary one.

pub(crate) fn own_property(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
) -> Option<Option<Property>> {
    match index(o, key) {
        Index::Ordinary => None,
        Index::Invalid => Some(None),
        Index::At(i) => {
            let (ptr, element) = element_ptr(o, i)?;
            // SAFETY: `element_ptr` checked the range.
            let value = unsafe { element.read(rt, ptr) };
            let immutable = is_immutable(view(o)?.buffer);
            let attrs = if immutable {
                attr::ENUMERABLE
            } else {
                attr::ALL
            };
            Some(Some(Property::new(value, attrs)))
        }
    }
}

pub(crate) fn has(_: &mut Runtime, o: Object, key: PropertyKey) -> Option<bool> {
    match index(o, key) {
        Index::Ordinary => None,
        Index::Invalid => Some(false),
        Index::At(_) => Some(true),
    }
}

pub(crate) fn get(rt: &mut Runtime, o: Object, key: PropertyKey) -> Option<Value> {
    match index(o, key) {
        Index::Ordinary => None,
        Index::Invalid => Some(Value::UNDEFINED),
        Index::At(i) => {
            let (ptr, element) = element_ptr(o, i)?;
            // SAFETY: `element_ptr` checked the range.
            Some(unsafe { element.read(rt, ptr) })
        }
    }
}

pub(crate) fn define(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
    desc: &Descriptor,
) -> Option<Result<bool>> {
    match index(o, key) {
        Index::Ordinary => return None,
        Index::Invalid => return Some(Ok(false)),
        Index::At(_) => {}
    }
    if is_immutable(view(o)?.buffer) {
        let current = own_property(rt, o, key).flatten();
        return Some(Ok(crate::props::is_compatible(current, false, desc)));
    }
    if desc.configurable == Some(false)
        || desc.enumerable == Some(false)
        || desc.is_accessor()
        || desc.writable == Some(false)
    {
        return Some(Ok(false));
    }
    if let Some(value) = desc.value
        && let Err(throw) = set_element(rt, o, key, value)
    {
        return Some(Err(throw));
    }
    Some(Ok(true))
}

/// `TypedArraySetElement`
fn set_element(rt: &mut Runtime, o: Object, key: PropertyKey, value: Value) -> Result<()> {
    let element = view(o).expect("a typed array").element;
    let value = rt.to_element(element, value)?;
    // Converting may have shrunk or detached the buffer.
    if let Index::At(i) = index(o, key)
        && let Some((ptr, element)) = element_ptr(o, i)
    {
        // SAFETY: `element_ptr` checked the range.
        unsafe { element.write(ptr, value) };
    }
    Ok(())
}

pub(crate) fn set(
    rt: &mut Runtime,
    o: Object,
    key: PropertyKey,
    value: Value,
    receiver: Value,
) -> Option<Result<bool>> {
    let at = match index(o, key) {
        Index::Ordinary => return None,
        Index::Invalid => false,
        Index::At(_) => true,
    };
    if is_immutable(view(o)?.buffer) {
        return Some(Ok(false));
    }
    if receiver == o.into() {
        return Some(set_element(rt, o, key, value).map(|()| true));
    }
    // An invalid index swallows the assignment; a valid one leaves it to the
    // receiver, as an inherited writable property does.
    if at { None } else { Some(Ok(true)) }
}

pub(crate) fn delete(_: &mut Runtime, o: Object, key: PropertyKey) -> Option<bool> {
    match index(o, key) {
        Index::Ordinary => None,
        Index::Invalid => Some(true),
        Index::At(_) => Some(false),
    }
}

/// A typed array whose length can change cannot be made non-extensible.
pub(crate) fn can_prevent_extensions(o: Object) -> bool {
    let view = view(o).expect("a typed array");
    view.fixed_length.is_some() && (!is_resizable(view.buffer) || is_shared(view.buffer))
}

impl Runtime {
    /// Converts a value to what an element type stores: a BigInt or a number.
    #[inline]
    pub fn to_element(&mut self, element: Element, value: Value) -> Result {
        if element.is_bigint() {
            return self.to_bigint(value);
        }
        if value.is_number() {
            Ok(value)
        } else {
            Ok(self.to_number(value)?.into())
        }
    }

    /// Zeroed bytes for a buffer, or a RangeError.
    pub fn new_storage(&mut self, len: usize, capacity: usize) -> Result<Storage> {
        // Large buffers belong to few cells, whose allocation alone would not
        // notice how much there is.
        let is_mapped = Storage::is_mapped(capacity);
        self.maybe_collect_for(if is_mapped { len / 4 } else { len });
        if self.memory_used().saturating_add(len) > self.heap.limit {
            self.collect();
            if self.memory_used().saturating_add(len) > self.heap.limit {
                return self.throw_range("Array buffer allocation failed");
            }
        }
        if let Some(storage) = Storage::new(len, capacity) {
            return Ok(storage);
        }
        // Dead buffers may hold what is missing.
        self.collect();
        match Storage::new(len, capacity) {
            Some(storage) => Ok(storage),
            None => self.throw_range("Array buffer allocation failed"),
        }
    }

    pub fn new_buffer_object(&mut self, proto: Option<Object>, data: BufferData) -> Object {
        self.note_external(data.len());
        if matches!(&data.bytes, Bytes::Owned(s) if Storage::is_mapped(s.capacity)) {
            self.heap.note_unused(data.len());
        }
        self.new_native(proto, data)
    }

    /// A `SharedArrayBuffer` of the current realm for memory that other
    /// runtimes may use too.
    pub fn new_shared_buffer(&mut self, storage: Arc<Storage>, growable: bool) -> Object {
        let proto = self.intrinsic(Intrinsic::SharedArrayBufferPrototype);
        self.note_external(storage.len() / Arc::strong_count(&storage));
        self.new_native(Some(proto), SharedBufferData { storage, growable })
    }

    /// An `ArrayBuffer` of `len` zeros.
    pub fn new_zeroed_buffer(&mut self, len: usize) -> Result<Object> {
        if len <= Storage::INSIDE {
            let proto = self.intrinsic(Intrinsic::ArrayBufferPrototype);
            let make = |ptr| {
                let storage = Storage {
                    ptr,
                    capacity: len,
                    len: AtomicUsize::new(len),
                    owner: None,
                    is_inside: true,
                };
                BufferData::new(Bytes::Owned(storage), None, false)
            };
            // Counted like any other, as it may be given away.
            self.note_external(len);
            // Never none, so that the address is in this cell.
            let room = len.next_multiple_of(16).max(16);
            return Ok(self.new_native_with_bytes(proto, room, make));
        }
        let storage = self.new_storage(len, len)?;
        let proto = self.intrinsic(Intrinsic::ArrayBufferPrototype);
        let data = BufferData::new(Bytes::Owned(storage), None, false);
        Ok(self.new_buffer_object(Some(proto), data))
    }

    /// An `ArrayBuffer` that owns a copy of `bytes`.
    pub fn new_array_buffer(&mut self, bytes: &[u8]) -> Result<Object> {
        let buffer = self.new_zeroed_buffer(bytes.len())?;
        // SAFETY: a fresh buffer with room for all of `bytes`.
        unsafe {
            bytes
                .as_ptr()
                .copy_to_nonoverlapping(buffer_bytes(buffer).0, bytes.len())
        };
        Ok(buffer)
    }

    /// A typed array over part of a buffer. The caller has checked that it
    /// fits and is aligned. `length` is in elements; `None` follows the buffer.
    pub fn new_typed_array(
        &mut self,
        proto: Object,
        element: Element,
        buffer: Object,
        offset: usize,
        length: Option<usize>,
    ) -> Object {
        debug_assert!(offset.is_multiple_of(element.size()));
        let data = TypedArrayData(detached_view(element, buffer, offset, length));
        let o = self.new_native(Some(proto), data);
        o.set_flag(flag::EXOTIC);
        link(view(o).expect("just made"));
        o
    }

    /// A `DataView`, under the same conditions.
    pub fn new_data_view(
        &mut self,
        proto: Object,
        buffer: Object,
        offset: usize,
        length: Option<usize>,
    ) -> Object {
        let data = DataViewData(detached_view(Element::Uint8, buffer, offset, length));
        let o = self.new_native(Some(proto), data);
        link(data_view(o).expect("just made"));
        o
    }

    /// A typed array of the current realm with a new buffer of `length` zeros.
    pub fn new_zeroed_array(&mut self, element: Element, length: usize) -> Result<Object> {
        let proto = self.intrinsic(element.prototype());
        self.new_zeroed_array_with_proto(proto, element, length)
    }
    pub fn new_zeroed_array_with_proto(
        &mut self,
        proto: Object,
        element: Element,
        length: usize,
    ) -> Result<Object> {
        let Some(bytes) = length.checked_mul(element.size()) else {
            return self.throw_range(&format!("Invalid typed array length: {length}"));
        };
        let buffer = self.new_zeroed_buffer(bytes)?;
        Ok(self.new_typed_array(proto, element, buffer, 0, Some(length)))
    }

    /// A `Uint8Array` that owns a copy of `bytes`.
    pub fn new_uint8_array(&mut self, bytes: &[u8]) -> Result<Object> {
        let array = self.new_zeroed_array(Element::Uint8, bytes.len())?;
        let view = view(array).expect("just made");
        // SAFETY: a fresh array with room for all of `bytes`.
        unsafe { bytes.as_ptr().copy_to_nonoverlapping(view.ptr, bytes.len()) };
        Ok(array)
    }
}

fn detached_view(element: Element, buffer: Object, offset: usize, length: Option<usize>) -> View {
    View {
        ptr: std::ptr::null_mut(),
        length: 0,
        write_length: 0,
        element,
        out_of_bounds: true,
        follows_shared: length.is_none() && is_shared(buffer) && is_resizable(buffer),
        buffer,
        offset,
        fixed_length: FixedLength::new(length),
        next: std::ptr::null_mut(),
    }
}

/// Fills in the cached fields of a view that is in its cell now, and adds it
/// to its buffer's chain.
fn link(view: &mut View) {
    let (ptr, bytes, detached) = buffer_bytes(view.buffer);
    view.refresh(ptr, bytes, detached, !is_immutable(view.buffer));
    // Shared buffers never move, shrink or detach.
    if let Some(mut data) = view.buffer.data::<BufferData>() {
        view.next = data.views;
        data.views = view;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> Box<Runtime> {
        let mut rt = Runtime::new();
        rt.new_realm();
        rt
    }

    #[test]
    fn views_follow_their_buffer() {
        let mut rt = runtime();
        rt.enter(|rt| {
            let storage = rt.new_storage(8, 32).unwrap();
            let data = BufferData::new(Bytes::Owned(storage), Some(32), false);
            let buffer = rt.new_buffer_object(None, data);
            let proto = rt.intrinsic(Intrinsic::Int32ArrayPrototype);
            let fixed = rt.new_typed_array(proto, Element::Int32, buffer, 4, Some(1));
            let follows = rt.new_typed_array(proto, Element::Int32, buffer, 0, None);
            // Dead views, for the collector to take out of the chain.
            for _ in 0..100 {
                rt.new_typed_array(proto, Element::Int32, buffer, 0, None);
            }
            rt.collect();
            let mut data = buffer.data::<BufferData>().unwrap();
            let mut chain = 0;
            let mut next = data.views;
            // SAFETY: the chain only holds live views.
            while let Some(view) = unsafe { next.as_ref() } {
                chain += 1;
                next = view.next;
            }
            // The stack may still hold one or two of the others.
            assert!((2..10).contains(&chain), "{chain}");

            data.resize(32);
            assert_eq!((length(fixed), length(follows)), (Some(1), Some(8)));
            assert!(put_number(follows, 7, Value::int(5)));
            data.resize(4);
            assert_eq!((length(fixed), length(follows)), (None, Some(1)));
            assert_eq!(get_number(fixed, 0), None);
            data.resize(32);
            assert_eq!(
                get_number(follows, 7),
                Some(Value::int(0)),
                "shrinking clears"
            );
            data.make_immutable();
            assert!(!put_number(follows, 0, Value::int(1)) && get_number(follows, 0).is_some());
            data.detach();
            assert_eq!((length(fixed), length(follows)), (None, None));
        });
    }

    #[test]
    fn buffers_count_towards_the_memory_limit() {
        let mut rt = runtime();
        rt.set_memory_limit(8 << 20);
        rt.enter(|rt| {
            assert!(rt.new_zeroed_buffer(64 << 20).is_err());
            rt.take_exception();
            // Garbage makes room.
            for _ in 0..20 {
                assert!(rt.new_zeroed_buffer(2 << 20).is_ok());
            }
        });
    }
}
