//! Conversions between JavaScript values and types that implement the traits
//! of [`serde`](https://docs.rs/serde), without a detour through text.
//!
//! The mapping is that of JSON, with these additions: `NaN` and infinities are
//! kept, integers that a number cannot hold become a `BigInt`, and bytes
//! become a `Uint8Array`. When reading, `undefined` counts as `null`, and
//! `Map`, `Set` and typed arrays are accepted too.
//!
//! ```
//! use opon::{Context, Function, Runtime, serde::Serde};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize, Debug, PartialEq)]
//! struct Point { x: i32, y: Option<f64> }
//!
//! let rt = Runtime::new().unwrap();
//! let ctx = Context::full(&rt).unwrap();
//! ctx.with(|ctx| {
//!     let flip = Function::new(ctx.clone(), |Serde(p): Serde<Point>| {
//!         Serde(Point { x: -p.x, y: p.y.map(|y| -y) })
//!     }).unwrap();
//!     ctx.globals().set("flip", flip).unwrap();
//!     let Serde(p): Serde<Point> = ctx.eval("flip({ x: 1, y: 2.5 })").unwrap();
//!     assert_eq!(p, Point { x: -1, y: Some(-2.5) });
//! });
//! ```

use crate::{
    Array, Ctx, Error as JsError, FromJs, IntoJs, Object, Result as JsResult, StdString, Value,
};
use ::serde::{
    Deserialize, Serialize,
    de::{
        self, DeserializeSeed, Deserializer as _, EnumAccess, IntoDeserializer, MapAccess,
        SeqAccess, VariantAccess, Visitor,
    },
    ser::{self, SerializeMap as _},
};
use core::fmt;
use opon_vm::{self as vm, cell::Kind};

/// Converts anything that is `Serialize` to JavaScript, and anything that is
/// `Deserialize` from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Serde<T>(pub T);

impl<'js, T: Serialize> IntoJs<'js> for Serde<T> {
    fn into_js(self, ctx: &Ctx<'js>) -> JsResult<Value<'js>> {
        to_value(ctx, &self.0)
    }
}
impl<'js, T: for<'de> Deserialize<'de>> FromJs<'js> for Serde<T> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> JsResult<Self> {
        from_value(value).map(Serde)
    }
}

/// Makes a JavaScript value.
pub fn to_value<'js, T: Serialize + ?Sized>(ctx: &Ctx<'js>, value: &T) -> JsResult<Value<'js>> {
    value
        .serialize(Serializer { ctx })
        .map_err(|error| match error {
            Error::Js(error) => error,
            Error::Message(message) => JsError::new_into_js_message("serde", "value", message),
        })
}

/// Reads a JavaScript value.
pub fn from_value<'js, T: for<'de> Deserialize<'de>>(value: Value<'js>) -> JsResult<T> {
    let from = value.type_name();
    T::deserialize(Deserializer { value, depth: 0 }).map_err(|error| match error {
        Error::Js(error) => error,
        Error::Message(message) => JsError::new_from_js_message(from, "serde", message),
    })
}

/// What can go wrong in between.
#[derive(Debug)]
pub enum Error {
    Js(JsError),
    Message(StdString),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Js(error) => error.fmt(f),
            Error::Message(message) => f.write_str(message),
        }
    }
}
impl core::error::Error for Error {}
impl ser::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Error::Message(message.to_string())
    }
}
impl de::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Error::Message(message.to_string())
    }
}
impl From<JsError> for Error {
    fn from(error: JsError) -> Self {
        Error::Js(error)
    }
}
type Result<T> = core::result::Result<T, Error>;

// ---------------------------------------------------------------------------
// To JavaScript

#[derive(Clone, Copy)]
struct Serializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
}

/// Integers up to this are exact as numbers.
const MAX_SAFE: u64 = (1 << 53) - 1;

impl<'a, 'js> Serializer<'a, 'js> {
    fn raw(self, value: vm::Value) -> Result<Value<'js>> {
        Ok(Value::from_js_value(self.ctx.clone(), value))
    }
    fn list(self) -> Result<List<'a, 'js>> {
        Ok(List {
            ser: self,
            array: Array::new(self.ctx.clone())?,
            len: 0,
            variant: None,
        })
    }
    fn object(self) -> Result<Map<'a, 'js>> {
        Ok(Map {
            ser: self,
            object: Object::new(self.ctx.clone())?,
            key: None,
            variant: None,
        })
    }
    /// `{ variant: value }`
    fn tagged(self, variant: &'static str, value: Value<'js>) -> Result<Value<'js>> {
        let object = Object::new(self.ctx.clone())?;
        object.set(variant, value)?;
        Ok(object.into_value())
    }
}

impl<'a, 'js> ser::Serializer for Serializer<'a, 'js> {
    type Ok = Value<'js>;
    type Error = Error;
    type SerializeSeq = List<'a, 'js>;
    type SerializeTuple = List<'a, 'js>;
    type SerializeTupleStruct = List<'a, 'js>;
    type SerializeTupleVariant = List<'a, 'js>;
    type SerializeMap = Map<'a, 'js>;
    type SerializeStruct = Map<'a, 'js>;
    type SerializeStructVariant = Map<'a, 'js>;

    fn serialize_bool(self, v: bool) -> Result<Value<'js>> {
        self.raw(vm::Value::bool(v))
    }
    fn serialize_i8(self, v: i8) -> Result<Value<'js>> {
        self.raw(vm::Value::int(v as i32))
    }
    fn serialize_i16(self, v: i16) -> Result<Value<'js>> {
        self.raw(vm::Value::int(v as i32))
    }
    fn serialize_i32(self, v: i32) -> Result<Value<'js>> {
        self.raw(vm::Value::int(v))
    }
    fn serialize_i64(self, v: i64) -> Result<Value<'js>> {
        if v.unsigned_abs() <= MAX_SAFE {
            return self.raw(vm::Value::number(v as f64));
        }
        self.raw(vm::bigint::from_i64(self.ctx.rt(), v))
    }
    fn serialize_u8(self, v: u8) -> Result<Value<'js>> {
        self.raw(vm::Value::int(v as i32))
    }
    fn serialize_u16(self, v: u16) -> Result<Value<'js>> {
        self.raw(vm::Value::int(v as i32))
    }
    fn serialize_u32(self, v: u32) -> Result<Value<'js>> {
        self.raw(v.into())
    }
    fn serialize_u64(self, v: u64) -> Result<Value<'js>> {
        if v <= MAX_SAFE {
            return self.raw(vm::Value::number(v as f64));
        }
        self.raw(vm::bigint::from_u64(self.ctx.rt(), v))
    }
    fn serialize_i128(self, v: i128) -> Result<Value<'js>> {
        match i64::try_from(v) {
            Ok(v) => self.serialize_i64(v),
            Err(_) => Ok(crate::BigInt::from_str(self.ctx.clone(), &v.to_string())?.into_value()),
        }
    }
    fn serialize_u128(self, v: u128) -> Result<Value<'js>> {
        match u64::try_from(v) {
            Ok(v) => self.serialize_u64(v),
            Err(_) => Ok(crate::BigInt::from_str(self.ctx.clone(), &v.to_string())?.into_value()),
        }
    }
    fn serialize_f32(self, v: f32) -> Result<Value<'js>> {
        self.raw(vm::Value::number(v as f64))
    }
    fn serialize_f64(self, v: f64) -> Result<Value<'js>> {
        self.raw(vm::Value::number(v))
    }
    fn serialize_char(self, v: char) -> Result<Value<'js>> {
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }
    fn serialize_str(self, v: &str) -> Result<Value<'js>> {
        self.raw(self.ctx.rt().new_string(v).into())
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Value<'js>> {
        Ok(crate::TypedArray::<u8>::new_copy(self.ctx.clone(), v)?.into_value())
    }
    fn serialize_none(self) -> Result<Value<'js>> {
        self.raw(vm::Value::NULL)
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Value<'js>> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Value<'js>> {
        self.raw(vm::Value::NULL)
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<Value<'js>> {
        self.serialize_unit()
    }
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result<Value<'js>> {
        self.serialize_str(variant)
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<Value<'js>> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Value<'js>> {
        let value = value.serialize(self)?;
        self.tagged(variant, value)
    }
    fn serialize_seq(self, _len: Option<usize>) -> Result<List<'a, 'js>> {
        self.list()
    }
    fn serialize_tuple(self, _len: usize) -> Result<List<'a, 'js>> {
        self.list()
    }
    fn serialize_tuple_struct(self, _name: &'static str, _len: usize) -> Result<List<'a, 'js>> {
        self.list()
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<List<'a, 'js>> {
        Ok(List {
            variant: Some(variant),
            ..self.list()?
        })
    }
    fn serialize_map(self, _len: Option<usize>) -> Result<Map<'a, 'js>> {
        self.object()
    }
    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Map<'a, 'js>> {
        self.object()
    }
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Map<'a, 'js>> {
        Ok(Map {
            variant: Some(variant),
            ..self.object()?
        })
    }
}

/// An array in the making.
struct List<'a, 'js> {
    ser: Serializer<'a, 'js>,
    array: Array<'js>,
    len: usize,
    variant: Option<&'static str>,
}

impl<'js> ser::SerializeSeq for List<'_, 'js> {
    type Ok = Value<'js>;
    type Error = Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let value = value.serialize(self.ser)?;
        self.array.set(self.len, value)?;
        self.len += 1;
        Ok(())
    }
    fn end(self) -> Result<Value<'js>> {
        let value = self.array.into_value();
        match self.variant {
            Some(variant) => self.ser.tagged(variant, value),
            None => Ok(value),
        }
    }
}
macro_rules! like_seq {
    ($($trait:ident $method:ident)*) => {$(
        impl<'js> ser::$trait for List<'_, 'js> {
            type Ok = Value<'js>;
            type Error = Error;
            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
                ser::SerializeSeq::serialize_element(self, value)
            }
            fn end(self) -> Result<Value<'js>> {
                ser::SerializeSeq::end(self)
            }
        }
    )*};
}
like_seq! {
    SerializeTuple serialize_element
    SerializeTupleStruct serialize_field
    SerializeTupleVariant serialize_field
}

/// An object in the making.
struct Map<'a, 'js> {
    ser: Serializer<'a, 'js>,
    object: Object<'js>,
    key: Option<Value<'js>>,
    variant: Option<&'static str>,
}

impl<'js> ser::SerializeMap for Map<'_, 'js> {
    type Ok = Value<'js>;
    type Error = Error;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<()> {
        let key = key.serialize(self.ser)?;
        if key.is_object() || key.is_null() {
            return Err(ser::Error::custom(
                "the key of a map must be a string or a number",
            ));
        }
        self.key = Some(key);
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let value = value.serialize(self.ser)?;
        let key = self.key.take().expect("a key comes before its value");
        self.object.set(key, value)?;
        Ok(())
    }
    fn end(self) -> Result<Value<'js>> {
        let value = self.object.into_value();
        match self.variant {
            Some(variant) => self.ser.tagged(variant, value),
            None => Ok(value),
        }
    }
}
macro_rules! like_map {
    ($($trait:ident)*) => {$(
        impl<'js> ser::$trait for Map<'_, 'js> {
            type Ok = Value<'js>;
            type Error = Error;
            fn serialize_field<T: Serialize + ?Sized>(
                &mut self,
                key: &'static str,
                value: &T,
            ) -> Result<()> {
                self.serialize_entry(key, value)
            }
            fn end(self) -> Result<Value<'js>> {
                ser::SerializeMap::end(self)
            }
        }
    )*};
}
like_map! { SerializeStruct SerializeStructVariant }

// ---------------------------------------------------------------------------
// From JavaScript

/// A cycle ends here, before the stack does.
const MAX_DEPTH: usize = 256;

struct Deserializer<'js> {
    value: Value<'js>,
    depth: usize,
}

impl<'js> Deserializer<'js> {
    fn child(&self, value: Value<'js>) -> Result<Deserializer<'js>> {
        if self.depth >= MAX_DEPTH {
            return Err(de::Error::custom(
                "the value is nested too deeply, or refers to itself",
            ));
        }
        Ok(Deserializer {
            value,
            depth: self.depth + 1,
        })
    }

    /// The values of whatever looks like a list.
    fn items(&self) -> Result<Option<Vec<Value<'js>>>> {
        let ctx = self.value.ctx();
        if let Some(array) = self.value.as_array() {
            return Ok(Some(array.iter().collect::<JsResult<_>>()?));
        }
        let Some(object) = self.value.as_js_value().as_object() else {
            return Ok(None);
        };
        let rt = ctx.rt();
        let items = match object.kind() {
            Kind::Set => rt.collection_contents(object).expect("a set").to_vec(),
            Kind::TypedArray => {
                let length = vm::typed_array::length(object).unwrap_or(0);
                let items: JsResult<Vec<_>> = (0..length)
                    .map(|i| ctx.run_value(|rt| rt.get_index(object, i as u64)))
                    .collect();
                return Ok(Some(items?));
            }
            _ => return Ok(None),
        };
        // No collection happens between getting the values and this.
        Ok(Some(
            items
                .into_iter()
                .map(|v| Value::from_js_value(ctx.clone(), v))
                .collect(),
        ))
    }

    /// Keys and values of whatever looks like a map.
    fn entries(&self) -> Result<Option<Vec<(Value<'js>, Value<'js>)>>> {
        let ctx = self.value.ctx();
        let Some(object) = self.value.as_object() else {
            return Ok(None);
        };
        let raw = object.raw_object();
        if raw.kind() == Kind::Map {
            let contents = ctx.rt().collection_contents(raw).expect("a map");
            let value = |v| Value::from_js_value(ctx.clone(), v);
            return Ok(Some(
                contents
                    .chunks(2)
                    .map(|e| (value(e[0]), value(e[1])))
                    .collect(),
            ));
        }
        if raw.is_callable() {
            return Ok(None);
        }
        let entries = object
            .props::<Value, Value>()
            .collect::<JsResult<Vec<_>>>()?;
        // As in JSON, a property that is undefined does not count.
        Ok(Some(
            entries
                .into_iter()
                .filter(|(_, v)| !v.is_undefined())
                .collect(),
        ))
    }

    /// What `toJSON` returns, if there is such a method: dates have one.
    fn simplified(self) -> Result<Self> {
        let Some(object) = self.value.as_object() else {
            return Ok(self);
        };
        if object.is_array() || object.is_function() {
            return Ok(self);
        }
        let to_json: Value = object.get("toJSON")?;
        let Some(to_json) = to_json.as_function() else {
            return Ok(self);
        };
        let value = to_json.call((crate::function::This(self.value.clone()),))?;
        Ok(Deserializer {
            value,
            depth: self.depth,
        })
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        // SAFETY: copied at once.
        unsafe {
            match crate::TypedArray::<u8>::from_value(self.value.clone()) {
                Ok(array) => array.as_bytes().map(<[u8]>::to_vec),
                Err(_) => crate::ArrayBuffer::from_value(self.value.clone())?
                    .as_bytes()
                    .map(<[u8]>::to_vec),
            }
        }
    }

    fn string(&self) -> Result<Option<StdString>> {
        Ok(self.value.as_string().map(|s| s.to_string()).transpose()?)
    }
}

macro_rules! integers {
    ($($method:ident $visit:ident $type:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            // Numbers come as floats when they are large, and as keys of
            // objects they are strings.
            let n = match self.value.as_number() {
                Some(n) => Some(n),
                None if self.value.is_big_int() => {
                    let digits = self.value.as_big_int().expect("just checked").to_std_string();
                    return match digits.parse::<$type>() {
                        Ok(n) => visitor.$visit(n),
                        Err(_) => Err(de::Error::custom("the BigInt is out of range")),
                    };
                }
                None => match self.string()? {
                    Some(text) => return match text.parse::<$type>() {
                        Ok(n) => visitor.$visit(n),
                        Err(_) => visitor.visit_string(text),
                    },
                    None => None,
                },
            };
            match n {
                // The cast saturates; the way back tells whether it was exact.
                Some(n) if (n as $type) as f64 == n => visitor.$visit(n as $type),
                _ => self.deserialize_any(visitor),
            }
        }
    )*};
}

impl<'de, 'js> de::Deserializer<'de> for Deserializer<'js> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let this = self.simplified()?;
        let value = &this.value;
        if value.is_undefined() || value.is_null() {
            return visitor.visit_unit();
        }
        if let Some(b) = value.as_bool() {
            return visitor.visit_bool(b);
        }
        if let Some(n) = value.as_int() {
            return visitor.visit_i64(n as i64);
        }
        if let Some(n) = value.as_float() {
            return visitor.visit_f64(n);
        }
        if let Some(s) = this.string()? {
            return visitor.visit_string(s);
        }
        if let Some(n) = value.as_big_int() {
            let digits = n.to_std_string();
            return if let Ok(n) = digits.parse::<i64>() {
                visitor.visit_i64(n)
            } else if let Ok(n) = digits.parse::<u64>() {
                visitor.visit_u64(n)
            } else if let Ok(n) = digits.parse::<i128>() {
                visitor.visit_i128(n)
            } else {
                visitor.visit_string(digits)
            };
        }
        if let Some(items) = this.items()? {
            return visitor.visit_seq(Items {
                parent: &this,
                items: items.into_iter(),
            });
        }
        if let Some(bytes) = this.bytes() {
            return visitor.visit_byte_buf(bytes);
        }
        if let Some(entries) = this.entries()? {
            return visitor.visit_map(Entries {
                parent: &this,
                items: entries.into_iter(),
                value: None,
            });
        }
        Err(de::Error::custom(format_args!(
            "a {} cannot be converted",
            value.type_name()
        )))
    }

    integers! {
        deserialize_i8 visit_i8 i8
        deserialize_i16 visit_i16 i16
        deserialize_i32 visit_i32 i32
        deserialize_i64 visit_i64 i64
        deserialize_i128 visit_i128 i128
        deserialize_u8 visit_u8 u8
        deserialize_u16 visit_u16 u16
        deserialize_u32 visit_u32 u32
        deserialize_u64 visit_u64 u64
        deserialize_u128 visit_u128 u128
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        if self.value.is_undefined() || self.value.is_null() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        if let Some(name) = self.string()? {
            return visitor.visit_enum(name.into_deserializer());
        }
        let mut entries = self.entries()?.unwrap_or_default().into_iter();
        match (entries.next(), entries.next()) {
            (Some((name, content)), None) => visitor.visit_enum(Variant {
                name: self.child(name)?,
                content: self.child(content)?,
            }),
            _ => Err(de::Error::custom(
                "an enum is a string or an object with one property",
            )),
        }
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_byte_buf(visitor)
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.bytes() {
            Some(bytes) => visitor.visit_byte_buf(bytes),
            None => self.deserialize_any(visitor),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_unit()
    }

    ::serde::forward_to_deserialize_any! {
        bool f32 f64 char str string unit unit_struct seq tuple tuple_struct map struct identifier
    }
}

struct Items<'a, 'js> {
    parent: &'a Deserializer<'js>,
    items: std::vec::IntoIter<Value<'js>>,
}
impl<'de> SeqAccess<'de> for Items<'_, '_> {
    type Error = Error;
    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        let Some(value) = self.items.next() else {
            return Ok(None);
        };
        seed.deserialize(self.parent.child(value)?).map(Some)
    }
    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len())
    }
}

struct Entries<'a, 'js> {
    parent: &'a Deserializer<'js>,
    items: std::vec::IntoIter<(Value<'js>, Value<'js>)>,
    value: Option<Value<'js>>,
}
impl<'de> MapAccess<'de> for Entries<'_, '_> {
    type Error = Error;
    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        let Some((key, value)) = self.items.next() else {
            return Ok(None);
        };
        self.value = Some(value);
        seed.deserialize(self.parent.child(key)?).map(Some)
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        let value = self.value.take().expect("a key comes before its value");
        seed.deserialize(self.parent.child(value)?)
    }
    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len())
    }
}

struct Variant<'js> {
    name: Deserializer<'js>,
    content: Deserializer<'js>,
}
impl<'de, 'js> EnumAccess<'de> for Variant<'js> {
    type Error = Error;
    type Variant = Deserializer<'js>;
    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Deserializer<'js>)> {
        Ok((seed.deserialize(self.name)?, self.content))
    }
}
impl<'de> VariantAccess<'de> for Deserializer<'_> {
    type Error = Error;
    fn unit_variant(self) -> Result<()> {
        Ok(())
    }
    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value> {
        seed.deserialize(self)
    }
    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }
    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{CatchResultExt, test_with};
    use std::collections::{BTreeMap, HashMap};

    #[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
    enum Shape {
        Empty,
        Circle(f64),
        Line(i32, i32),
        Rect { w: u8, h: u8 },
    }
    #[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
    struct All {
        flag: bool,
        small: i8,
        big: u64,
        negative: i64,
        float: f32,
        letter: char,
        text: String,
        none: Option<i32>,
        some: Option<String>,
        unit: (),
        pair: (u8, String),
        shapes: Vec<Shape>,
        map: BTreeMap<String, i32>,
        numbers: BTreeMap<u32, bool>,
    }

    #[test]
    fn round_trip() {
        let all = All {
            flag: true,
            small: -5,
            big: u64::MAX,
            negative: i64::MIN,
            float: 1.5,
            letter: 'ä',
            text: "a\u{1F600}b".into(),
            none: None,
            some: Some("x".into()),
            unit: (),
            pair: (1, "two".into()),
            shapes: vec![
                Shape::Empty,
                Shape::Circle(1.0),
                Shape::Line(1, 2),
                Shape::Rect { w: 3, h: 4 },
            ],
            map: [("a".into(), 1)].into(),
            numbers: [(7, true)].into(),
        };
        test_with(|ctx| {
            let value = to_value(&ctx, &all).catch(&ctx).unwrap();
            ctx.globals().set("v", value.clone()).unwrap();
            let check =
                "v.big === 18446744073709551615n && v.shapes[3].Rect.w === 3 && v.none === null
                && v.shapes[0] === 'Empty' && v.pair[1] === 'two' && v.numbers[7]";
            assert!(ctx.eval::<bool, _>(check).unwrap());
            assert_eq!(from_value::<All>(value).catch(&ctx).unwrap(), all);
        });
    }

    #[test]
    fn from_javascript() {
        test_with(|ctx| {
            let eval = |source: &str| ctx.eval::<Value, _>(source).catch(&ctx).unwrap();
            let list: Vec<i32> = from_value(eval("new Set([1, 2])")).unwrap();
            assert_eq!(list, [1, 2]);
            let list: Vec<f64> = from_value(eval("new Float32Array([1.5, 2])")).unwrap();
            assert_eq!(list, [1.5, 2.0]);
            let map: HashMap<String, u8> = from_value(eval("new Map([['a', 1]])")).unwrap();
            assert_eq!(map["a"], 1);
            let map: HashMap<String, u8> = from_value(eval("({ a: 1, b: undefined })")).unwrap();
            assert_eq!(map.len(), 1);
            let date: String = from_value(eval("new Date(0)")).unwrap();
            assert_eq!(date, "1970-01-01T00:00:00.000Z");
            assert_eq!(
                from_value::<u32>(eval("3000000000")).unwrap(),
                3_000_000_000
            );
            for bad in ["1.5", "-1", "'x'", "({})", "2 ** 40"] {
                from_value::<u32>(eval(bad)).unwrap_err();
            }
            from_value::<Vec<i32>>(eval("() => 1")).unwrap_err();
        });
    }

    #[derive(Deserialize, Debug)]
    #[allow(dead_code)]
    struct Nested(Vec<Nested>);

    #[test]
    fn cycles_end() {
        test_with(|ctx| {
            let cycle: Value = ctx.eval("const a = []; a.push(a); a").unwrap();
            from_value::<Nested>(cycle).unwrap_err();
        });
    }
}
