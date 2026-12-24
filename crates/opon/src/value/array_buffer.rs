use crate::{Ctx, Error, FromJs, IntoJs, JsLifetime, Object, Result, Value, markers::ParallelSend};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::{
    fmt,
    mem::{self, ManuallyDrop},
    ops::Deref,
    ptr::NonNull,
    result::Result as StdResult,
    slice,
};
use opon_vm::{
    self as vm,
    cell::Kind,
    typed_array::{BufferData, Bytes, buffer_bytes},
};

use super::typed_array::TypedArrayItem;

/// A contiguous byte region owned by `self` and usable as the backing store
/// of an [`ArrayBuffer`].
///
/// # Safety
///
/// * `as_ptr()` must return a pointer that is valid for reads (and writes,
///   when used via [`ArrayBuffer::from_source`] / [`ArrayBuffer::from_source_shared`])
///   of `len()` bytes.
/// * The returned pointer must remain valid until `self` is dropped, including
///   across moves of `self`.
pub unsafe trait ArrayBufferSource {
    /// Whether JavaScript may write to the memory: nobody else can see it, or
    /// they expect it to change. If not, a buffer that is not immutable gets a
    /// copy.
    const WRITABLE: bool;

    fn as_ptr(&self) -> *mut u8;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

macro_rules! impl_array_buffer_source {
    ($writable:literal: $($t:ty),* $(,)?) => {
        $(
            unsafe impl ArrayBufferSource for $t {
                const WRITABLE: bool = $writable;

                fn as_ptr(&self) -> *mut u8 {
                    <[u8]>::as_ptr(self) as *mut u8
                }
                fn len(&self) -> usize {
                    <[u8]>::len(self)
                }
            }
        )*
    };
}

impl_array_buffer_source!(true: Vec<u8>, alloc::boxed::Box<[u8]>);
impl_array_buffer_source!(false: Arc<[u8]>, Arc<Vec<u8>>);

#[cfg(feature = "bytes")]
impl_array_buffer_source!(false: bytes::Bytes);

/// More than any address space has.
const MAX_LENGTH: usize = 1 << 47;

/// What owns the memory of a buffer. The collector drops it, and a panic must
/// not unwind through that.
struct Owner<S>(ManuallyDrop<S>);
impl<S> Owner<S> {
    fn new(source: S) -> Self {
        Owner(ManuallyDrop::new(source))
    }
}
impl<S> Drop for Owner<S> {
    fn drop(&mut self) {
        // SAFETY: not used again.
        let drop = || unsafe { ManuallyDrop::drop(&mut self.0) };
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(drop)) {
            // The panic hook has reported it. Dropping this could panic again.
            mem::forget(panic);
        }
    }
}

/// Why a buffer cannot be seen as a slice.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum AsSliceError {
    BufferUsed,
    InvalidAlignment,
}

impl fmt::Display for AsSliceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AsSliceError::BufferUsed => write!(f, "Buffer was already used"),
            AsSliceError::InvalidAlignment => {
                write!(f, "Buffer had a different alignment than was requested")
            }
        }
    }
}

/// Rust representation of a JavaScript object of class ArrayBuffer.
///
#[derive(Debug, PartialEq, Clone, Eq, Hash)]
#[repr(transparent)]
pub struct ArrayBuffer<'js>(pub(crate) Object<'js>);

unsafe impl<'js> JsLifetime<'js> for ArrayBuffer<'js> {
    type Changed<'to> = ArrayBuffer<'to>;
}

impl<'js> ArrayBuffer<'js> {
    /// Create array buffer from vector data
    ///
    /// The memory of the vector is used without a copy.
    pub fn new<T: TypedArrayItem>(ctx: Ctx<'js>, src: impl Into<Vec<T>>) -> Result<Self> {
        let mut src: Vec<T> = src.into();
        let ptr = src.as_mut_ptr().cast::<u8>();
        let len = mem::size_of_val(&*src);
        // SAFETY: a vector's memory stays where it is, and items have no
        // padding.
        unsafe { Self::from_external(ctx, ptr, len, false, src) }
    }

    /// Create array buffer from slice
    pub fn new_copy<T: TypedArrayItem>(ctx: Ctx<'js>, src: impl AsRef<[T]>) -> Result<Self> {
        let src = src.as_ref();
        // SAFETY: items are plain numbers.
        let bytes =
            unsafe { slice::from_raw_parts(src.as_ptr().cast::<u8>(), mem::size_of_val(src)) };
        let buffer = ctx.run(|rt| rt.new_array_buffer(bytes))?;
        Ok(Self(Object::from_js_value(ctx, buffer)))
    }

    /// Create an `ArrayBuffer` from a source that owns its backing bytes.
    ///
    /// The source is moved into the buffer; JS has exclusive mutable access
    /// until the buffer is collected, at which point the source is dropped.
    /// Using this with a shared-immutable source (`Arc<[u8]>`, `bytes::Bytes`,
    /// …) is unsound; use [`from_source_immutable`](Self::from_source_immutable) for those.
    pub fn from_source<S>(ctx: Ctx<'js>, src: S) -> Result<Self>
    where
        S: ArrayBufferSource + ParallelSend + 'static,
    {
        let (ptr, len) = (src.as_ptr(), src.len());
        if !S::WRITABLE {
            // SAFETY: by the contract of the trait.
            return Self::new_copy(ctx, unsafe { slice::from_raw_parts(ptr, len) });
        }
        // SAFETY: by the contract of the trait.
        unsafe { Self::from_external(ctx, ptr, len, false, src) }
    }

    /// Create a `SharedArrayBuffer` from a source that owns its backing bytes.
    ///
    /// See [`from_source`](Self::from_source) for ownership semantics.
    pub fn from_source_shared<S>(ctx: Ctx<'js>, src: S) -> Result<Self>
    where
        S: ArrayBufferSource + Send + Sync + 'static,
    {
        let (ptr, len) = (src.as_ptr(), src.len());
        if len > MAX_LENGTH {
            return Err(crate::Exception::throw_range(
                &ctx,
                "The array buffer is too long",
            ));
        }
        let storage = if S::WRITABLE && ptr.cast::<u64>().is_aligned() {
            // SAFETY: by the contract of the trait.
            unsafe { vm::typed_array::Storage::external(ptr, len, Box::new(Owner::new(src))) }
        } else {
            let storage = vm::typed_array::Storage::new(len, len).ok_or(Error::Allocation)?;
            // SAFETY: both have `len` bytes.
            unsafe { storage.ptr().copy_from_nonoverlapping(ptr, len) };
            storage
        };
        let buffer = ctx.in_realm(|rt| rt.new_shared_buffer(std::sync::Arc::new(storage), false));
        Ok(Self(Object::from_js_value(ctx, buffer)))
    }

    /// Create an `ArrayBuffer` that JS sees as immutable, backed by a
    /// possibly shared-immutable source.
    ///
    /// JS writes throw, so it is sound for the caller to keep holding
    /// shared-immutable references to the backing store (`Arc<[u8]>`,
    /// `bytes::Bytes`, …).
    pub fn from_source_immutable<S>(ctx: Ctx<'js>, src: S) -> Result<Self>
    where
        S: ArrayBufferSource + ParallelSend + 'static,
    {
        let (ptr, len) = (src.as_ptr(), src.len());
        // SAFETY: by the contract of the trait.
        unsafe { Self::from_external(ctx, ptr, len, true, src) }
    }

    /// Internal helper backing the safe `from_source*` constructors.
    ///
    /// `drop_fn` is invoked exactly once: when the buffer is garbage-collected,
    /// or synchronously if construction fails.
    ///
    /// # Safety
    ///
    /// `ptr` must point to `len` bytes of valid memory until `drop_fn` runs.
    unsafe fn from_external<S: 'static>(
        ctx: Ctx<'js>,
        ptr: *mut u8,
        len: usize,
        immutable: bool,
        owner: S,
    ) -> Result<Self> {
        if len > MAX_LENGTH {
            return Err(crate::Exception::throw_range(
                &ctx,
                "The array buffer is too long",
            ));
        }
        if !ptr.cast::<u64>().is_aligned() {
            // The engine wants aligned memory.
            // SAFETY: by the caller.
            let copy = Self::new_copy(ctx, unsafe { slice::from_raw_parts(ptr, len) })?;
            if immutable && let Some(mut data) = copy.raw_object().data::<BufferData>() {
                data.make_immutable();
            }
            return Ok(copy);
        }
        let bytes = Bytes::External {
            ptr,
            len,
            owner: Box::new(Owner::new(owner)),
        };
        let data = BufferData::new(bytes, None, immutable);
        let buffer = ctx.in_realm(|rt| {
            let proto = rt.intrinsic(vm::realm::Intrinsic::ArrayBufferPrototype);
            rt.new_buffer_object(Some(proto), data)
        });
        Ok(Self(Object::from_js_value(ctx, buffer)))
    }

    /// Get the length of the array buffer in bytes.
    pub fn len(&self) -> usize {
        Self::get_raw(&self.0).map_or(0, |raw| raw.len())
    }

    /// Returns whether an array buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the underlying bytes of the buffer,
    ///
    /// Returns `None` if the array is detached.
    ///
    /// # Safety
    ///
    /// The returned slice aliases memory owned by the JS engine. The caller must not run
    /// any JavaScript for as long as the slice is alive, since JS can write into, detach,
    /// or (for a resizable buffer) reallocate the backing store, invalidating the slice.
    pub unsafe fn as_bytes(&self) -> Option<&[u8]> {
        // SAFETY: by the contract, nobody writes to it.
        Some(unsafe { self.as_raw()?.as_ref() })
    }

    /// Returns a slice if the buffer underlying buffer is properly aligned for the type and the
    /// buffer is not detached.
    ///
    /// # Safety
    ///
    /// The returned slice aliases memory owned by the JS engine. The caller must not run
    /// any JavaScript for as long as the slice is alive, since JS can write into, detach,
    /// or (for a resizable buffer) reallocate the backing store, invalidating the slice.
    pub unsafe fn as_slice<T: TypedArrayItem>(&self) -> StdResult<&[T], AsSliceError> {
        let raw = Self::get_raw(&self.0).ok_or(AsSliceError::BufferUsed)?;
        if raw.cast::<u8>().align_offset(mem::align_of::<T>()) != 0 {
            return Err(AsSliceError::InvalidAlignment);
        }
        let len = raw.len() / size_of::<T>();
        // SAFETY: inside the buffer and aligned; by the contract, nobody
        // writes to it.
        Ok(unsafe { slice::from_raw_parts(raw.as_ptr().cast(), len) })
    }

    /// Detach array buffer
    pub fn detach(&mut self) {
        // The engine may refuse: shared and immutable buffers stay.
        if let Some(mut data) = self.raw_object().data::<BufferData>()
            && !data.is_immutable()
        {
            drop(data.detach());
        }
    }

    /// Reference to value
    #[inline]
    pub fn as_value(&self) -> &Value<'js> {
        self.0.as_value()
    }

    /// Convert into value
    #[inline]
    pub fn into_value(self) -> Value<'js> {
        self.0.into_value()
    }

    /// Convert from value
    pub fn from_value(value: Value<'js>) -> Option<Self> {
        Self::from_object(Object::from_value(value).ok()?)
    }

    /// Reference as an object
    #[inline]
    pub fn as_object(&self) -> &Object<'js> {
        &self.0
    }

    /// Convert into an object
    #[inline]
    pub fn into_object(self) -> Object<'js> {
        self.0
    }

    /// Convert from an object
    pub fn from_object(object: Object<'js>) -> Option<Self> {
        object.is_array_buffer().then_some(Self(object))
    }

    /// Returns a pointer to the underlying bytes of the buffer,
    ///
    /// The returned pointer is only guaranteed valid until the next time
    /// JavaScript runs: JS can write through it, detach the buffer, or, for a
    /// resizable buffer, reallocate the backing store and free this pointer.
    /// Treat the pointer as invalidated after any call back into the engine.
    ///
    /// Returns None if the buffer was already detached.
    pub fn as_raw(&self) -> Option<NonNull<[u8]>> {
        Self::get_raw(self.as_value())
    }

    pub(crate) fn get_raw(val: &Value<'js>) -> Option<NonNull<[u8]>> {
        let object = val.as_js_value().as_object()?;
        if !matches!(object.kind(), Kind::ArrayBuffer | Kind::SharedArrayBuffer) {
            return None;
        }
        let (ptr, len, is_detached) = buffer_bytes(object);
        if is_detached {
            return None;
        }
        Some(NonNull::slice_from_raw_parts(NonNull::new(ptr)?, len))
    }
}

impl<'js> Deref for ArrayBuffer<'js> {
    type Target = Object<'js>;

    fn deref(&self) -> &Self::Target {
        self.as_object()
    }
}

impl<'js> AsRef<Object<'js>> for ArrayBuffer<'js> {
    fn as_ref(&self) -> &Object<'js> {
        self.as_object()
    }
}

impl<'js> AsRef<Value<'js>> for ArrayBuffer<'js> {
    fn as_ref(&self) -> &Value<'js> {
        self.as_value()
    }
}

impl<'js> FromJs<'js> for ArrayBuffer<'js> {
    fn from_js(_: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let ty_name = value.type_name();
        if let Some(v) = Self::from_value(value) {
            Ok(v)
        } else {
            Err(Error::new_from_js(ty_name, "ArrayBuffer"))
        }
    }
}

impl<'js> IntoJs<'js> for ArrayBuffer<'js> {
    fn into_js(self, _: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.into_value())
    }
}

impl<'js> Object<'js> {
    /// Returns whether the object is an instance of [`ArrayBuffer`].
    pub fn is_array_buffer(&self) -> bool {
        ArrayBuffer::get_raw(&self.0).is_some()
    }

    /// Interpret as [`ArrayBuffer`]
    ///
    /// # Safety
    /// You should be sure that the object actually is the required type.
    pub unsafe fn ref_array_buffer(&self) -> &ArrayBuffer<'js> {
        // SAFETY: by the contract; the types are transparent.
        unsafe { mem::transmute(self) }
    }

    /// Turn the object into an array buffer if the object is an instance of [`ArrayBuffer`].
    pub fn as_array_buffer(&self) -> Option<&ArrayBuffer<'js>> {
        self.is_array_buffer()
            .then_some(unsafe { self.ref_array_buffer() })
    }
}

#[cfg(test)]
mod test {
    use crate::*;
    use alloc::sync::Arc;

    #[test]
    fn from_javascript_i8() {
        test_with(|ctx| {
            let val: ArrayBuffer = ctx
                .eval(
                    r#"
                        new Int8Array([0, -5, 1, 11]).buffer
                    "#,
                )
                .unwrap();
            assert_eq!(val.len(), 4);
            assert_eq!(
                unsafe { val.as_slice() }.unwrap() as &[i8],
                &[0i8, -5, 1, 11]
            );
        });
    }

    #[test]
    fn into_javascript_i8() {
        test_with(|ctx| {
            let val = ArrayBuffer::new(ctx.clone(), [-1i8, 0, 22, 5]).unwrap();
            ctx.globals().set("a", val).unwrap();
            let res: i8 = ctx
                .eval(
                    r#"
                        let v = new Int8Array(a);
                        v.length != 4 ? 1 :
                        v[0] != -1 ? 2 :
                        v[1] != 0 ? 3 :
                        v[2] != 22 ? 4 :
                        v[3] != 5 ? 5 :
                        0
                    "#,
                )
                .unwrap();
            assert_eq!(res, 0);
        })
    }

    #[test]
    fn from_javascript_f32() {
        test_with(|ctx| {
            let val: ArrayBuffer = ctx
                .eval(
                    r#"
                        new Float32Array([0.5, -5.25, 123.125]).buffer
                    "#,
                )
                .unwrap();
            assert_eq!(val.len(), 12);
            assert_eq!(
                unsafe { val.as_slice() }.unwrap() as &[f32],
                &[0.5f32, -5.25, 123.125]
            );
        });
    }

    #[test]
    fn into_javascript_f32() {
        test_with(|ctx| {
            let val = ArrayBuffer::new(ctx.clone(), [-1.5f32, 0.0, 2.25]).unwrap();
            ctx.globals().set("a", val).unwrap();
            let res: i8 = ctx
                .eval(
                    r#"
                        let v = new Float32Array(a);
                        a.byteLength != 12 ? 1 :
                        v.length != 3 ? 2 :
                        v[0] != -1.5 ? 3 :
                        v[1] != 0 ? 4 :
                        v[2] != 2.25 ? 5 :
                        0
                    "#,
                )
                .unwrap();
            assert_eq!(res, 0);
        })
    }

    #[test]
    fn as_bytes() {
        test_with(|ctx| {
            let val: ArrayBuffer = ctx
                .eval(
                    r#"
                        new Uint32Array([0xCAFEDEAD,0xFEEDBEAD]).buffer
                    "#,
                )
                .unwrap();
            let mut res = [0; 8];
            let bytes_0 = 0xCAFEDEADu32.to_ne_bytes();
            res[..4].copy_from_slice(&bytes_0);
            let bytes_1 = 0xFEEDBEADu32.to_ne_bytes();
            res[4..].copy_from_slice(&bytes_1);

            assert_eq!(unsafe { val.as_bytes() }.unwrap(), &res)
        });
    }

    #[test]
    fn from_source_external_buffer() {
        use core::sync::atomic::{AtomicBool, Ordering};

        static DROPPED: AtomicBool = AtomicBool::new(false);

        struct Tracker(alloc::boxed::Box<[u8]>);
        unsafe impl ArrayBufferSource for Tracker {
            const WRITABLE: bool = true;

            fn as_ptr(&self) -> *mut u8 {
                self.0.as_ptr()
            }
            fn len(&self) -> usize {
                self.0.len()
            }
        }
        impl Drop for Tracker {
            fn drop(&mut self) {
                DROPPED.store(true, Ordering::SeqCst);
            }
        }

        let rt = crate::Runtime::new().unwrap();
        let c = crate::Context::full(&rt).unwrap();
        c.with(|ctx| {
            let src = Tracker(alloc::vec![1u8, 2, 3, 4].into_boxed_slice());
            let ab = ArrayBuffer::from_source(ctx.clone(), src).unwrap();
            assert_eq!(ab.len(), 4);
            assert_eq!(unsafe { ab.as_bytes() }.unwrap(), &[1, 2, 3, 4]);
        });
        rt.run_gc();
        assert!(DROPPED.load(Ordering::SeqCst));
    }

    #[test]
    fn from_source_error_invokes_drop_fn() {
        use core::sync::atomic::{AtomicBool, Ordering};

        static DROPPED: AtomicBool = AtomicBool::new(false);

        // A source that lies about its length to force construction failure,
        // and signals via `Drop` that the source was released exactly once.
        struct BadSource(#[allow(dead_code)] alloc::boxed::Box<[u8]>);
        unsafe impl ArrayBufferSource for BadSource {
            const WRITABLE: bool = true;

            fn as_ptr(&self) -> *mut u8 {
                self.0.as_ptr()
            }
            fn len(&self) -> usize {
                i64::MAX as usize
            }
        }
        impl Drop for BadSource {
            fn drop(&mut self) {
                DROPPED.store(true, Ordering::SeqCst);
            }
        }

        let rt = crate::Runtime::new().unwrap();
        let c = crate::Context::full(&rt).unwrap();
        c.with(|ctx| {
            let src = BadSource(alloc::vec![1u8, 2, 3, 4].into_boxed_slice());
            let err = ArrayBuffer::from_source(ctx.clone(), src);
            assert!(err.is_err());
        });
        assert!(DROPPED.load(Ordering::SeqCst));
    }

    #[test]
    fn from_source_immutable_arc_slices() {
        struct ArcSlice {
            arc: Arc<Vec<u8>>,
            offset: usize,
            len: usize,
        }
        unsafe impl ArrayBufferSource for ArcSlice {
            const WRITABLE: bool = true;

            fn as_ptr(&self) -> *mut u8 {
                unsafe { self.arc.as_ptr().add(self.offset) }
            }
            fn len(&self) -> usize {
                self.len
            }
        }

        let buf: Arc<Vec<u8>> = Arc::new((0u8..16).collect());
        let weak = Arc::downgrade(&buf);

        let rt = crate::Runtime::new().unwrap();
        let c = crate::Context::full(&rt).unwrap();
        c.with(|ctx| {
            let mk = |offset: usize, len: usize| -> ArrayBuffer<'_> {
                ArrayBuffer::from_source_immutable(
                    ctx.clone(),
                    ArcSlice {
                        arc: buf.clone(),
                        offset,
                        len,
                    },
                )
                .unwrap()
            };
            let full = mk(0, 16);
            let head = mk(0, 4);
            let tail = mk(12, 4);
            let middle = mk(4, 8);

            assert_eq!(
                unsafe { full.as_bytes() }.unwrap(),
                (0u8..16).collect::<Vec<_>>()
            );
            assert_eq!(unsafe { head.as_bytes() }.unwrap(), &[0, 1, 2, 3]);
            assert_eq!(unsafe { tail.as_bytes() }.unwrap(), &[12, 13, 14, 15]);
            assert_eq!(
                unsafe { middle.as_bytes() }.unwrap(),
                (4u8..12).collect::<Vec<_>>()
            );
            // The engine wants memory that is aligned to 8 bytes, and copies
            // what is not.
            assert_eq!(Arc::strong_count(&buf), 3);

            ctx.globals().set("buf", full).unwrap();

            let after: u8 = ctx
                .eval::<u8, _>(
                    r#"
                        const arr = new Uint8Array(buf);
                        try { arr[0] = 99 } catch {}
                        arr[0];
                    "#,
                )
                .unwrap();
            assert_eq!(after, 0, "immutable ArrayBuffer must not accept writes");

            let writer = ctx.eval::<(), _>(
                r#"
                    "use strict";
                    new DataView(buf).setUint8(0, 99);
                "#,
            );
            assert!(
                writer.is_err(),
                "DataView write on immutable buffer must throw"
            );
        });

        drop(buf);
        rt.run_gc();
        drop(c);
        drop(rt);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn from_source_vec() {
        let rt = crate::Runtime::new().unwrap();
        let c = crate::Context::full(&rt).unwrap();
        c.with(|ctx| {
            let ab = ArrayBuffer::from_source(ctx.clone(), alloc::vec![1u8, 2, 3, 4]).unwrap();
            assert_eq!(unsafe { ab.as_bytes() }.unwrap(), &[1, 2, 3, 4]);
        });
    }

    #[test]
    fn transfer_to_different_length_grows_vec_buffer() {
        test_with(|ctx| {
            let ab = ArrayBuffer::new(ctx.clone(), alloc::vec![1u8, 2, 3, 4]).unwrap();
            ctx.globals().set("buf", ab).unwrap();

            ctx.eval::<(), _>("globalThis.grown = buf.transfer(8);")
                .unwrap();

            // A detached buffer fails `FromJs`, so fetch it as a plain `Object`.
            let original: Object = ctx.globals().get("buf").unwrap();
            assert!(
                ArrayBuffer::from_object(original).is_none(),
                "source buffer must be detached by transfer"
            );

            let grown: ArrayBuffer = ctx.globals().get("grown").unwrap();
            assert_eq!(
                unsafe { grown.as_bytes() }.unwrap(),
                &[1, 2, 3, 4, 0, 0, 0, 0]
            );
        });
    }

    #[test]
    fn transfer_to_different_length_shrinks_vec_buffer() {
        test_with(|ctx| {
            let ab = ArrayBuffer::new(ctx.clone(), alloc::vec![1u8, 2, 3, 4]).unwrap();
            ctx.globals().set("buf", ab).unwrap();

            ctx.eval::<(), _>("globalThis.shrunk = buf.transfer(2);")
                .unwrap();

            let shrunk: ArrayBuffer = ctx.globals().get("shrunk").unwrap();
            assert_eq!(unsafe { shrunk.as_bytes() }.unwrap(), &[1, 2]);
        });
    }

    #[test]
    fn transfer_chain_grows_then_shrinks_vec_buffer() {
        test_with(|ctx| {
            let ab = ArrayBuffer::new(ctx.clone(), alloc::vec![1u8, 2, 3, 4]).unwrap();
            ctx.globals().set("buf", ab).unwrap();

            // Grow far enough to force a real move, then shrink, then grow again.
            ctx.eval::<(), _>(
                r#"
                    globalThis.mid = buf.transfer(64);
                    globalThis.small = mid.transfer(3);
                    globalThis.end = small.transfer(50);
                "#,
            )
            .unwrap();

            let end: ArrayBuffer = ctx.globals().get("end").unwrap();
            let bytes = unsafe { end.as_bytes() }.unwrap();
            assert_eq!(bytes.len(), 50);
            assert_eq!(&bytes[..3], &[1, 2, 3]);
            assert!(bytes[3..].iter().all(|&b| b == 0));
        });
    }

    #[test]
    fn transfer_to_different_length_preserves_external_buffer() {
        use core::sync::atomic::{AtomicUsize, Ordering};

        struct Tracker {
            data: alloc::boxed::Box<[u8]>,
            drops: Arc<AtomicUsize>,
        }

        unsafe impl ArrayBufferSource for Tracker {
            const WRITABLE: bool = true;

            fn as_ptr(&self) -> *mut u8 {
                self.data.as_ptr()
            }

            fn len(&self) -> usize {
                self.data.len()
            }
        }

        impl Drop for Tracker {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let rt = crate::Runtime::new().unwrap();
        let c = crate::Context::full(&rt).unwrap();
        c.with(|ctx| {
            let src = Tracker {
                data: alloc::vec![1u8, 2, 3, 4].into_boxed_slice(),
                drops: drops.clone(),
            };
            let ab = ArrayBuffer::from_source(ctx.clone(), src).unwrap();
            ctx.globals().set("buf", ab).unwrap();

            // Memory that cannot grow is copied, unlike in QuickJS.
            ctx.eval::<(), _>("globalThis.grown = buf.transfer(8)")
                .unwrap();
            assert_eq!(
                ctx.eval::<Vec<u8>, _>("Array.from(new Uint8Array(grown))")
                    .unwrap(),
                [1, 2, 3, 4, 0, 0, 0, 0]
            );
            ctx.eval::<(), _>("buf = grown.transfer(4)").unwrap();

            let ab: ArrayBuffer = ctx.globals().get("buf").unwrap();
            assert_eq!(unsafe { ab.as_bytes() }.unwrap(), &[1, 2, 3, 4]);
        });

        drop(c);
        drop(rt);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn from_source_immutable_arc() {
        let arc: Arc<[u8]> = Arc::from((0u8..8).collect::<Vec<_>>().into_boxed_slice());
        let weak = Arc::downgrade(&arc);
        assert_eq!(Arc::strong_count(&arc), 1);

        let rt = crate::Runtime::new().unwrap();
        let c = crate::Context::full(&rt).unwrap();

        // Case 1: JS drops first while Rust keeps its Arc clone.
        c.with(|ctx| {
            let _ab = ArrayBuffer::from_source_immutable(ctx.clone(), arc.clone()).unwrap();
            assert_eq!(Arc::strong_count(&arc), 2, "Arc cloned into drop closure");
        });
        rt.run_gc();
        assert_eq!(
            Arc::strong_count(&arc),
            1,
            "drop closure must release its Arc clone when ArrayBuffer is freed"
        );
        assert!(
            weak.upgrade().is_some(),
            "allocation must stay alive while Rust still holds the Arc"
        );

        // Case 2: Rust drops first, JS keeps the buffer (stored in globals).
        c.with(|ctx| {
            let ab = ArrayBuffer::from_source_immutable(ctx.clone(), arc.clone()).unwrap();
            ctx.globals().set("buf", ab).unwrap();
            assert_eq!(Arc::strong_count(&arc), 2);
        });
        drop(arc);
        assert!(
            weak.upgrade().is_some(),
            "allocation must stay alive: JS still holds the buffer via the Arc clone in the closure"
        );
        assert_eq!(
            weak.strong_count(),
            1,
            "only the closure's Arc clone should remain"
        );

        // Drop the context: JS buffer is freed, shim runs, Arc clone released.
        drop(c);
        drop(rt);
        assert!(
            weak.upgrade().is_none(),
            "allocation must be freed after both Rust and JS release their handles"
        );
    }

    #[cfg(feature = "bytes")]
    #[test]
    fn from_source_immutable_bytes() {
        let data: bytes::Bytes = (0u8..8).collect::<Vec<_>>().into();
        let rt = crate::Runtime::new().unwrap();
        let c = crate::Context::full(&rt).unwrap();
        c.with(|ctx| {
            let ab = ArrayBuffer::from_source_immutable(ctx.clone(), data.clone()).unwrap();
            assert_eq!(
                unsafe { ab.as_bytes() }.unwrap(),
                (0u8..8).collect::<Vec<_>>()
            );
        });
    }
}
