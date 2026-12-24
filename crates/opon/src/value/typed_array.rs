use alloc::vec::Vec;

use crate::{
    ArrayBuffer, Ctx, Error, FromJs, IntoJs, JsLifetime, Object, Result, Value,
    atom::PredefinedAtom,
};
use core::{fmt, marker::PhantomData, mem, ops::Deref, ptr::NonNull, slice};
use opon_vm::typed_array::{Element, TypedArrayData, buffer_bytes, length};

/// The trait which implements types which capable to be TypedArray items
///
///
/// # Safety
/// The type is a number of the size of the element type, for which every bit
/// pattern is valid.
pub unsafe trait TypedArrayItem: Copy + 'static {
    const CLASS_NAME: PredefinedAtom;
    #[doc(hidden)]
    const ARRAY_TYPE: Element;
}

macro_rules! typedarray_items {
    ($($name:ident: $type:ty, $element:ident,)*) => {
        $(
        // SAFETY: a number of this size.
        unsafe impl TypedArrayItem for $type {
            const CLASS_NAME: PredefinedAtom = PredefinedAtom::$name;
            const ARRAY_TYPE: Element = Element::$element;
        })*
    };
}

typedarray_items! {
    Int8Array: i8, Int8,
    Uint8Array: u8, Uint8,
    Int16Array: i16, Int16,
    Uint16Array: u16, Uint16,
    Int32Array: i32, Int32,
    Uint32Array: u32, Uint32,
// XXX introduce when f16 is
// Float16Array: f16, Float16,
    Float32Array: f32, Float32,
    Float64Array: f64, Float64,
    BigInt64Array: i64, BigInt64,
    BigUint64Array: u64, BigUint64,
}

/// Element type for [`TypedArray`] over a `Uint8ClampedArray`.
///
/// `Uint8ClampedArray` stores `u8` values but is a distinct class from
/// `Uint8Array`. This one-byte marker lets it be represented as
/// `TypedArray<U8Clamped>`, since a bare `u8` already maps to `Uint8Array`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct U8Clamped(pub u8);

// SAFETY: a transparent wrapper of a number.
unsafe impl TypedArrayItem for U8Clamped {
    const CLASS_NAME: PredefinedAtom = PredefinedAtom::Uint8ClampedArray;
    const ARRAY_TYPE: Element = Element::Uint8Clamped;
}

unsafe impl<'js> JsLifetime<'js> for U8Clamped {
    type Changed<'to> = U8Clamped;
}

impl From<u8> for U8Clamped {
    fn from(value: u8) -> Self {
        Self(value)
    }
}

impl From<U8Clamped> for u8 {
    fn from(value: U8Clamped) -> Self {
        value.0
    }
}

#[cfg(feature = "half")]
typedarray_items! {
    Float16Array: half::f16, Float16,
}

/// Rust representation of a JavaScript objects of TypedArray classes.
///
/// | ES Type            | Rust Type             |
/// | ------------------ | --------------------- |
/// | `Int8Array`        | [`TypedArray<i8>`]    |
/// | `Uint8Array`       | [`TypedArray<u8>`]    |
/// | `Int16Array`       | [`TypedArray<i16>`]   |
/// | `Uint16Array`      | [`TypedArray<u16>`]   |
/// | `Int32Array`       | [`TypedArray<i32>`]   |
/// | `Uint32Array`      | [`TypedArray<u32>`]   |
/// | `Uint8ClampedArray` | [`TypedArray<U8Clamped>`] |
/// | `Float32Array`     | [`TypedArray<f32>`]   |
/// | `Float64Array`     | [`TypedArray<f64>`]   |
/// | `BigInt64Array`    | [`TypedArray<i64>`]   |
/// | `BigUint64Array`   | [`TypedArray<u64>`]   |
///
#[repr(transparent)]
pub struct TypedArray<'js, T>(pub(crate) Object<'js>, PhantomData<T>);

unsafe impl<'js, T: JsLifetime<'js>> JsLifetime<'js> for TypedArray<'js, T> {
    type Changed<'to> = TypedArray<'to, T::Changed<'to>>;
}

impl<'js, T> fmt::Debug for TypedArray<'js, T> {
    fn fmt(&self, fmt: &mut fmt::Formatter) -> fmt::Result {
        fmt.debug_tuple("TypedArray").field(&self.0).finish()
    }
}

impl<'js, T> PartialEq for TypedArray<'js, T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<'js, T> Clone for TypedArray<'js, T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}

impl<'js, T> TypedArray<'js, T> {
    /// Create typed array from vector data
    pub fn new(ctx: Ctx<'js>, src: impl Into<Vec<T>>) -> Result<Self>
    where
        T: Copy + TypedArrayItem,
    {
        let ab = ArrayBuffer::new(ctx, src)?;
        Self::from_arraybuffer(ab)
    }

    /// Create typed array from slice
    pub fn new_copy(ctx: Ctx<'js>, src: impl AsRef<[T]>) -> Result<Self>
    where
        T: Copy + TypedArrayItem,
    {
        let ab = ArrayBuffer::new_copy(ctx, src)?;
        Self::from_arraybuffer(ab)
    }

    /// Get the length of the typed array in elements.
    pub fn len(&self) -> usize {
        length(self.raw_object()).unwrap_or(0)
    }

    /// Returns whether a typed array is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
    pub fn from_value(value: Value<'js>) -> Result<Self>
    where
        T: TypedArrayItem,
    {
        Self::from_object(Object::from_value(value)?)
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
    pub fn from_object(object: Object<'js>) -> Result<Self>
    where
        T: TypedArrayItem,
    {
        if object.is_typed_array::<T>() {
            return Ok(Self(object, PhantomData));
        }
        Err(Error::new_from_js("object", T::CLASS_NAME.to_str()))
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

    /// Returns a pointer to the underlying bytes of the buffer,
    ///
    /// The returned pointer is only guaranteed valid until the next time
    /// JavaScript runs: JS can write through it, detach the buffer, or, for a
    /// resizable buffer, reallocate the backing store and free this pointer.
    /// Treat the pointer as invalidated after any call back into the engine.
    ///
    /// Returns None if the buffer was already detached.
    pub fn as_raw(&self) -> Option<NonNull<[u8]>> {
        let (_, len, ptr) = Self::get_raw_bytes(self.as_value())?;
        Some(NonNull::slice_from_raw_parts(ptr, len))
    }

    /// Get underlying ArrayBuffer
    pub fn arraybuffer(&self) -> Result<ArrayBuffer<'js>> {
        let Some(data) = self.raw_object().data::<TypedArrayData>() else {
            return Err(Error::new_from_js("object", "TypedArray"));
        };
        Ok(ArrayBuffer(Object::from_js_value(
            self.ctx().clone(),
            data.buffer,
        )))
    }

    /// Convert from an ArrayBuffer
    pub fn from_arraybuffer(arraybuffer: ArrayBuffer<'js>) -> Result<Self>
    where
        T: TypedArrayItem,
    {
        let ctx = arraybuffer.ctx().clone();
        let buffer = arraybuffer.raw_object();
        let constructor = ctx
            .rt()
            .intrinsic_of(ctx.realm(), T::ARRAY_TYPE.constructor())
            .into();
        let array = ctx.run(|rt| rt.construct(constructor, &[buffer.into()], constructor))?;
        Self::from_value(Value::from_js_value(ctx, array))
    }

    pub(crate) fn get_raw_bytes(val: &Value<'js>) -> Option<(usize, usize, NonNull<u8>)> {
        let object = val.as_js_value().as_object()?;
        let data = object.data::<TypedArrayData>()?;
        let (buffer, offset, element) = (data.buffer, data.offset, data.element.size());
        let len = length(object)? * element;
        let (ptr, size, is_detached) = buffer_bytes(buffer);
        if is_detached || offset + len > size {
            return None;
        }
        // SAFETY: inside the buffer.
        Some((element, len, NonNull::new(unsafe { ptr.add(offset) })?))
    }

    pub(crate) fn get_raw(val: &Value<'js>) -> Option<(usize, NonNull<T>)> {
        let (stp, len, ptr) = Self::get_raw_bytes(val)?;
        if stp != mem::size_of::<T>() {
            return None;
        }
        // Memory of the embedder may be aligned for bytes only.
        if !ptr.cast::<T>().is_aligned() {
            return None;
        }
        let ptr = ptr.cast::<T>();
        Some((len / mem::size_of::<T>(), ptr))
    }

    /// Returns the underlying elements of the typed array as a slice.
    ///
    /// # Panics
    ///
    /// Panics if the array is detached or the class does not match `T`.
    ///
    /// # Safety
    ///
    /// The returned slice aliases memory owned by the JS engine. The caller must not run
    /// any JavaScript for as long as the slice is alive, since JS can write into, detach,
    /// or (for a resizable buffer) reallocate the backing store, invalidating the slice.
    pub unsafe fn as_slice(&self) -> &[T]
    where
        T: TypedArrayItem,
    {
        let (len, ptr) =
            Self::get_raw(&self.0).unwrap_or_else(|| panic!("{}", T::CLASS_NAME.to_str()));
        // SAFETY: inside the buffer and aligned; by the contract, nobody
        // writes to it.
        unsafe { slice::from_raw_parts(ptr.as_ptr().cast(), len) }
    }
}

impl<'js, T> Deref for TypedArray<'js, T> {
    type Target = Object<'js>;

    fn deref(&self) -> &Self::Target {
        self.as_object()
    }
}

impl<'js, T> AsRef<Object<'js>> for TypedArray<'js, T> {
    fn as_ref(&self) -> &Object<'js> {
        self.as_object()
    }
}

impl<'js, T> AsRef<Value<'js>> for TypedArray<'js, T> {
    fn as_ref(&self) -> &Value<'js> {
        self.as_value()
    }
}

impl<'js, T> TryFrom<TypedArray<'js, T>> for ArrayBuffer<'js> {
    type Error = Error;

    fn try_from(ta: TypedArray<'js, T>) -> Result<Self> {
        ta.arraybuffer()
    }
}

impl<'js, T> TryFrom<ArrayBuffer<'js>> for TypedArray<'js, T>
where
    T: TypedArrayItem,
{
    type Error = Error;

    fn try_from(ab: ArrayBuffer<'js>) -> Result<Self> {
        Self::from_arraybuffer(ab)
    }
}

impl<'js, T> FromJs<'js> for TypedArray<'js, T>
where
    T: TypedArrayItem,
{
    fn from_js(_: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Self::from_value(value)
    }
}

impl<'js, T> IntoJs<'js> for TypedArray<'js, T> {
    fn into_js(self, _: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.into_value())
    }
}

impl<'js> Object<'js> {
    pub fn is_typed_array<T: TypedArrayItem>(&self) -> bool {
        let data = self
            .as_js_value()
            .as_object()
            .and_then(|o| o.data::<TypedArrayData>());
        data.is_some_and(|data| data.element == T::ARRAY_TYPE)
    }

    /// Interpret as [`TypedArray`]
    ///
    /// # Safety
    /// You should be sure that the object actually is the required type.
    pub unsafe fn ref_typed_array<'a, T: TypedArrayItem>(&'a self) -> &'a TypedArray<'js, T> {
        // SAFETY: by the contract; the types are transparent.
        unsafe { mem::transmute(self) }
    }

    pub fn as_typed_array<T: TypedArrayItem>(&self) -> Option<&TypedArray<'js, T>> {
        self.is_typed_array::<T>()
            .then(|| unsafe { self.ref_typed_array() })
    }
}

#[cfg(test)]
mod test {
    use crate::*;

    #[test]
    fn from_javascript_i8() {
        test_with(|ctx| {
            let val: TypedArray<i8> = ctx
                .eval(
                    r#"
                        new Int8Array([0, -5, 1, 11])
                    "#,
                )
                .unwrap();
            assert_eq!(val.len(), 4);
            assert_eq!(unsafe { val.as_slice() } as &[i8], &[0i8, -5, 1, 11]);
        });
    }

    #[test]
    fn into_javascript_i8() {
        test_with(|ctx| {
            let val = TypedArray::<i8>::new(ctx.clone(), [-1i8, 0, 22, 5]).unwrap();
            ctx.globals().set("v", val).unwrap();
            let res: i8 = ctx
                .eval(
                    r#"
                    v.length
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
            let val: TypedArray<f32> = ctx
                .eval(
                    r#"
                        new Float32Array([0.5, -5.25, 123.125])
                    "#,
                )
                .unwrap();
            assert_eq!(val.len(), 3);
            assert_eq!(unsafe { val.as_slice() } as &[f32], &[0.5, -5.25, 123.125]);
        });
    }

    #[test]
    fn into_javascript_f32() {
        test_with(|ctx| {
            let val = TypedArray::<f32>::new(ctx.clone(), [-1.5, 0.0, 2.25]).unwrap();
            ctx.globals().set("v", val).unwrap();
            let res: i8 = ctx
                .eval(
                    r#"
                        v.length != 3 ? 1 :
                        v[0] != -1.5 ? 2 :
                        v[1] != 0 ? 3 :
                        v[2] != 2.25 ? 4 :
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
            let val: TypedArray<u32> = ctx
                .eval(
                    r#"
                        new Uint32Array([0xCAFEDEAD,0xFEEDBEAD])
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
    fn is_typed_array() {
        test_with(|ctx| {
            let val: Value = ctx
                .eval(
                    r#"
                        new Uint32Array([0xCAFEDEAD, 0xFEEDBEAD])
                    "#,
                )
                .unwrap();
            let obj = val.into_object().unwrap();
            assert!(obj.is_typed_array::<u32>());
            assert!(!obj.is_typed_array::<i32>());

            let obj = Object::new(ctx).unwrap();
            assert!(!obj.is_typed_array::<u8>());
        });
    }

    #[test]
    fn clamped_array() {
        test_with(|ctx| {
            // Uint8ClampedArray is a distinct class from Uint8Array.
            let val: TypedArray<U8Clamped> =
                ctx.eval("new Uint8ClampedArray([0, 300, 11])").unwrap();
            assert_eq!(val.len(), 3);
            // Values are clamped to the 0..=255 range by the engine.
            assert_eq!(
                unsafe { val.as_slice() },
                &[U8Clamped(0), U8Clamped(255), U8Clamped(11)]
            );

            let obj: Object = ctx.eval("new Uint8ClampedArray(1)").unwrap();
            assert!(obj.is_typed_array::<U8Clamped>());
            assert!(!obj.is_typed_array::<u8>());

            let plain: Object = ctx.eval("new Uint8Array(1)").unwrap();
            assert!(!plain.is_typed_array::<U8Clamped>());
            assert!(plain.is_typed_array::<u8>());
        });
    }

    #[test]
    fn clamped_array_roundtrip() {
        test_with(|ctx| {
            let ta = TypedArray::new(ctx.clone(), [U8Clamped(1), U8Clamped(2)]).unwrap();
            assert_eq!(ta.len(), 2);
            assert_eq!(unsafe { ta.as_slice() }, &[U8Clamped(1), U8Clamped(2)]);
            assert!(ta.as_object().is_typed_array::<U8Clamped>());
        });
    }

    #[cfg(feature = "half")]
    #[test]
    fn from_javascript_f16() {
        use half::f16;
        test_with(|ctx| {
            let val: TypedArray<f16> = ctx
                .eval(
                    r#"
                        new Float16Array([0.5, -5.25, 123.125])
                    "#,
                )
                .unwrap();
            assert_eq!(val.len(), 3);
            assert_eq!(
                unsafe { val.as_slice() } as &[f16],
                &[
                    f16::from_f32(0.5),
                    f16::from_f32(-5.25),
                    f16::from_f32(123.125)
                ]
            );
        });
    }

    #[cfg(feature = "half")]
    #[test]
    fn into_javascript_f16() {
        use half::f16;
        test_with(|ctx| {
            let val = TypedArray::<f16>::new(
                ctx.clone(),
                [f16::from_f32(-1.5), f16::from_f32(0.0), f16::from_f32(2.25)],
            )
            .unwrap();
            ctx.globals().set("v", val).unwrap();
            let res: i8 = ctx
                .eval(
                    r#"
                        v.length != 3 ? 1 :
                        v[0] != -1.5 ? 2 :
                        v[1] != 0 ? 3 :
                        v[2] != 2.25 ? 4 :
                        0
                    "#,
                )
                .unwrap();
            assert_eq!(res, 0);
        })
    }
}
