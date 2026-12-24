//! Values as bytes, and back: `bjson`, messages between threads and
//! `structuredClone`.
//!
//! ```text
//!   version: u8  checksum: u32  value
//! ```
//!
//! A value is a tag and what the tag asks for. Integers are variable-length
//! unless their size is part of the format, and then little-endian. Property
//! keys are written once and numbered after that. With
//! [`WriteOptions::references`] objects are numbered too, in the order in which
//! they begin, so that cycles and shared objects survive.
//!
//! The format is quickjs-ng's in spirit, not in detail: bytes are only good for
//! the version of the engine that wrote them.

use crate::builtins::collections::table::Table;
use crate::builtins::collections::{MapData, OrUndefined, SetData};
use crate::builtins::date::DateData;
use crate::builtins::regexp::{self, RegExpData};
use crate::cell::Kind;
use crate::error::{ErrorData, ErrorKind};
use crate::object::{List, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::{JsString, Text};
use crate::symbol::{Key, PropertyKey, Symbol, sym_flag};
use crate::typed_array::{
    self, BufferData, Bytes, Element, SharedBufferData, Storage, TypedArrayData,
};
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::sync::Arc;

const VERSION: u8 = 1;
const HEADER: usize = 5;
/// Stands for a checksum that is not there.
const NO_CHECKSUM: u32 = u32::MAX;

#[derive(Clone, Copy, Default)]
pub struct WriteOptions {
    /// Allow objects that are met more than once. Without it, a cycle is an
    /// error and shared objects are written again.
    pub references: bool,
    /// Allow `SharedArrayBuffer`s, which go into [`Written::shared`].
    pub shared: bool,
    /// Follow the rules of `structuredClone`: getters run, errors and
    /// `DataView`s are allowed, symbols are not.
    pub clone: bool,
    /// Leave the checksum out, for bytes that stay in the process.
    pub trusted: bool,
}

#[derive(Clone, Copy, Default)]
pub struct ReadOptions {
    pub references: bool,
}

/// A value as bytes. Any thread may read it.
#[derive(Clone, Default)]
pub struct Written {
    pub bytes: Vec<u8>,
    /// Shared memory that the bytes refer to by position: storage and whether
    /// it can grow.
    pub shared: Vec<(Arc<Storage>, bool)>,
}

/// Lets an embedder write and read objects its own way.
pub trait HostObjects {
    /// Called for each object the first time it is met. A number is written in
    /// its place, for `read` to know what to make; `None` leaves the object to
    /// the serializer.
    fn write(&mut self, rt: &mut Runtime, o: Object) -> std::result::Result<Option<u32>, Refused>;
    /// Makes the object for a number that `write` returned.
    fn read(&mut self, rt: &mut Runtime, n: u32) -> Result<Object>;
}

/// Why a value was not written.
pub enum Refused {
    /// An exception was thrown.
    Thrown(crate::Throw),
    /// `structuredClone` cannot copy this: a description.
    Uncloneable(String),
}
impl From<crate::Throw> for Refused {
    fn from(throw: crate::Throw) -> Refused {
        Refused::Thrown(throw)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Tag {
    Null = 1,
    Undefined,
    False,
    True,
    Int,
    Double,
    String,
    Object,
    Array,
    BigInt,
    /// An array with holes or named properties.
    SparseArray,
    TypedArray,
    ArrayBuffer,
    SharedArrayBuffer,
    RegExp,
    Date,
    /// An object around a primitive.
    Wrapper,
    Reference,
    Map,
    Set,
    Symbol,
    DataView,
    Error,
    /// Something of the embedder's: see [`HostObjects`].
    Host,
}
impl Tag {
    fn from_u8(byte: u8) -> Option<Tag> {
        // SAFETY: the tags are all numbers from `Null` to `Host`.
        (Tag::Null as u8..=Tag::Host as u8)
            .contains(&byte)
            .then(|| unsafe { std::mem::transmute::<u8, Tag>(byte) })
    }
}

/// The low bits of a key's number.
mod key {
    pub const KNOWN: u64 = 0;
    pub const INDEX: u64 = 1;
    pub const STRING: u64 = 2;
    pub const SYMBOL: u64 = 3;
}

/// Every single changed byte changes it, as each step can be undone.
fn checksum(bytes: &[u8]) -> u32 {
    let hash = bytes.iter().fold(0x811C_9DC5, |h: u32, &b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    if hash == NO_CHECKSUM { 0 } else { hash }
}

const ERROR_KINDS: [ErrorKind; 7] = [
    ErrorKind::Error,
    ErrorKind::Eval,
    ErrorKind::Range,
    ErrorKind::Reference,
    ErrorKind::Syntax,
    ErrorKind::Type,
    ErrorKind::Uri,
];

// ---------------------------------------------------------------------------
// Writing

struct Writer<'h> {
    out: Vec<u8>,
    options: WriteOptions,
    shared: Vec<(Arc<Storage>, bool)>,
    keys: FxHashMap<PropertyKey, u64>,
    /// Numbers of objects by address, or those being written if `references`
    /// is off.
    objects: FxHashMap<u64, u64>,
    /// The same objects for the collector: a getter may return one that
    /// nothing else refers to, and its address must not be used again.
    held: List,
    host: Option<&'h mut dyn HostObjects>,
}

type Outcome<T = ()> = std::result::Result<T, Refused>;

impl Writer<'_> {
    fn tag(&mut self, tag: Tag) {
        self.out.push(tag as u8);
    }
    fn number(&mut self, mut n: u64) {
        while n >= 0x80 {
            self.out.push(n as u8 | 0x80);
            n >>= 7;
        }
        self.out.push(n as u8);
    }
    fn string(&mut self, s: JsString) {
        match s.text() {
            Text::Latin1(t) => {
                self.number((t.len() as u64) << 1);
                self.out.extend_from_slice(t);
            }
            Text::Utf16(t) => {
                self.number((t.len() as u64) << 1 | 1);
                self.out.extend(t.iter().flat_map(|u| u.to_le_bytes()));
            }
        }
    }

    fn key(&mut self, rt: &Runtime, key: PropertyKey) {
        if let Some(i) = key.as_index() {
            return self.number((i as u64) << 2 | key::INDEX);
        }
        if let Some(&n) = self.keys.get(&key) {
            return self.number(n << 2 | key::KNOWN);
        }
        self.keys.insert(key, self.keys.len() as u64);
        match key.get() {
            Key::String(s) => {
                self.number(key::STRING);
                self.string(s);
            }
            Key::Symbol(symbol) => {
                self.number(key::SYMBOL);
                self.symbol(rt, symbol);
            }
            Key::Index(_) => unreachable!("handled above"),
        }
    }

    fn symbol(&mut self, rt: &Runtime, symbol: Symbol) {
        let well_known = rt.symbols.all().iter().position(|&(_, s)| s == symbol);
        let description = symbol.description().as_string();
        match (well_known, description) {
            (Some(i), _) => {
                self.out.push(0);
                self.out.push(i as u8);
            }
            (None, None) => self.out.push(3),
            (None, Some(description)) => {
                self.out.push(if symbol.is_registered() { 1 } else { 2 });
                self.string(description);
            }
        }
    }

    fn value(&mut self, rt: &mut Runtime, value: Value) -> Outcome {
        match value {
            Value::NULL => self.tag(Tag::Null),
            Value::UNDEFINED | Value::EMPTY => self.tag(Tag::Undefined),
            _ if value.is_bool() => self.tag(if value.as_bool() {
                Tag::True
            } else {
                Tag::False
            }),
            _ if value.is_int() => {
                self.tag(Tag::Int);
                // Small numbers of either sign are short.
                let n = value.as_int();
                self.number(((n << 1) ^ (n >> 31)) as u32 as u64);
            }
            _ if value.is_number() => {
                self.tag(Tag::Double);
                self.out
                    .extend_from_slice(&value.as_number().to_bits().to_le_bytes());
            }
            _ => {
                if let Some(s) = value.as_string() {
                    self.tag(Tag::String);
                    self.string(s);
                } else if let Some(o) = value.as_object() {
                    return self.object(rt, o);
                } else if value.is_bigint() {
                    self.tag(Tag::BigInt);
                    let mut text = Vec::new();
                    opon_num::bigint::write_text(crate::bigint::int(value), 16, &mut text);
                    self.number(text.len() as u64);
                    self.out.extend_from_slice(&text);
                } else if let Some(symbol) = value.as_symbol() {
                    if self.options.clone {
                        let text = PropertyKey::symbol(symbol).display();
                        return Err(Refused::Uncloneable(text));
                    }
                    self.tag(Tag::Symbol);
                    self.key(rt, PropertyKey::symbol(symbol));
                } else {
                    unreachable!("internal cells are not values");
                }
            }
        }
        Ok(())
    }

    fn unsupported(&self, rt: &mut Runtime, o: Object) -> Refused {
        if self.options.clone {
            return Refused::Uncloneable(description(rt, o));
        }
        Refused::Thrown(rt.throw_type::<()>("unsupported object class").unwrap_err())
    }

    fn object(&mut self, rt: &mut Runtime, o: Object) -> Outcome {
        rt.check_stack()?;
        if let Some(&n) = self.objects.get(&o.addr()) {
            if !self.options.references {
                rt.throw_type::<()>("circular reference")?;
            }
            self.tag(Tag::Reference);
            self.number(n);
            return Ok(());
        }
        self.objects.insert(o.addr(), self.objects.len() as u64);
        if self.options.clone {
            self.held.push(rt, o.into());
        }
        self.contents(rt, o)?;
        if !self.options.references {
            self.objects.remove(&o.addr());
        }
        Ok(())
    }

    fn contents(&mut self, rt: &mut Runtime, o: Object) -> Outcome {
        if let Some(host) = &mut self.host
            && let Some(n) = host.write(rt, o)?
        {
            self.tag(Tag::Host);
            self.number(n as u64);
            return Ok(());
        }
        match o.kind() {
            Kind::Object => self.plain_object(rt, o)?,
            Kind::Arguments if self.options.clone => self.plain_object(rt, o)?,
            Kind::Array => self.array(rt, o)?,
            Kind::ArrayBuffer => {
                let data = o.data::<BufferData>().expect("the kind says so");
                if data.is_detached() {
                    if self.options.clone {
                        let text = "An ArrayBuffer is detached and".to_string();
                        return Err(Refused::Uncloneable(text));
                    }
                    rt.throw_type::<()>("ArrayBuffer is detached")?;
                }
                self.tag(Tag::ArrayBuffer);
                self.number(data.len() as u64);
                self.number(data.max_len().map_or(0, |n| n as u64 + 1));
                if !data.is_empty() {
                    // SAFETY: the buffer has `len` bytes; nothing runs meanwhile.
                    let bytes = unsafe { std::slice::from_raw_parts(data.ptr(), data.len()) };
                    self.out.extend_from_slice(bytes);
                }
            }
            Kind::SharedArrayBuffer if self.options.shared => {
                let data = o.data::<SharedBufferData>().expect("the kind says so");
                self.tag(Tag::SharedArrayBuffer);
                self.number(self.shared.len() as u64);
                self.shared.push((data.storage.clone(), data.growable));
            }
            Kind::TypedArray => {
                let data = o.data::<TypedArrayData>().expect("the kind says so");
                if data.out_of_bounds {
                    return Err(self.unsupported(rt, o));
                }
                self.tag(Tag::TypedArray);
                self.out.push(data.element as u8);
                self.view(rt, data.fixed_length.get(), data.offset, data.buffer)?;
            }
            Kind::DataView if self.options.clone => {
                let view = typed_array::data_view(o).expect("the kind says so");
                if view.out_of_bounds {
                    return Err(self.unsupported(rt, o));
                }
                let (length, offset, buffer) = (view.fixed_length.get(), view.offset, view.buffer);
                self.tag(Tag::DataView);
                self.view(rt, length, offset, buffer)?;
            }
            Kind::RegExp => {
                let compiled = o.data::<RegExpData>().expect("the kind says so").compiled;
                let flags = regexp::flags_text(rt, compiled.flags);
                self.tag(Tag::RegExp);
                self.string(compiled.source);
                self.string(flags);
            }
            Kind::Date => {
                let time = o.data::<DateData>().expect("the kind says so").time;
                self.tag(Tag::Date);
                self.out.extend_from_slice(&time.to_bits().to_le_bytes());
            }
            Kind::Boolean | Kind::Number | Kind::StringObject | Kind::BigIntObject => {
                self.tag(Tag::Wrapper);
                let value = rt.primitive_value(o);
                self.value(rt, value)?;
            }
            Kind::Map | Kind::Set => {
                // A copy: getters in the entries may change the original.
                let contents = crate::builtins::collections::contents(rt, o);
                let contents = contents.expect("the kind says so");
                self.tag(if o.kind() == Kind::Map {
                    Tag::Map
                } else {
                    Tag::Set
                });
                self.number(contents.len() as u64);
                for &value in contents.iter() {
                    self.value(rt, value)?;
                }
            }
            Kind::Error if self.options.clone => self.error(rt, o)?,
            _ => return Err(self.unsupported(rt, o)),
        }
        Ok(())
    }

    fn view(
        &mut self,
        rt: &mut Runtime,
        length: Option<usize>,
        offset: usize,
        buffer: Object,
    ) -> Outcome {
        self.number(length.map_or(0, |n| n as u64 + 1));
        self.number(offset as u64);
        self.object(rt, buffer)
    }

    /// Enumerable own properties: the number of them, then keys and values.
    fn plain_object(&mut self, rt: &mut Runtime, o: Object) -> Outcome {
        self.tag(Tag::Object);
        if self.options.clone {
            return self.properties_by_name(rt, o);
        }
        let elements = rt.element_keys(o);
        // The object is not changed meanwhile, as no code runs.
        let shape = o.shape(rt);
        let named = || {
            shape.entries().iter().enumerate().filter(|(_, e)| {
                e.key != PropertyKey::NONE && !e.key.is_private() && e.attrs & attr::ENUMERABLE != 0
            })
        };
        let visible = |i: &u32| {
            o.element(*i)
                .filter(|(_, attrs)| attrs & attr::ENUMERABLE != 0)
        };
        let count = elements.iter().filter(|i| visible(i).is_some()).count() + named().count();
        self.number(count as u64);
        for i in elements {
            if let Some((value, attrs)) = visible(&i) {
                self.data_property(rt, PropertyKey::index(i), value, attrs)?;
            }
        }
        for (slot, entry) in named() {
            self.data_property(rt, entry.key, o.slot(shape, slot), entry.attrs)?;
        }
        if count > 0 {
            self.number(0);
        }
        Ok(())
    }

    fn data_property(
        &mut self,
        rt: &mut Runtime,
        key: PropertyKey,
        value: Value,
        attrs: u8,
    ) -> Outcome {
        if attrs & attr::ACCESSOR != 0 {
            rt.throw_type::<()>("only value properties are supported")?;
        }
        self.key(rt, key);
        self.value(rt, value)
    }

    /// As `structuredClone` reads them: names first, then one `Get` each. Those
    /// that are gone by then are left out, so the count comes last.
    fn properties_by_name(&mut self, rt: &mut Runtime, o: Object) -> Outcome {
        let names = rt.enumerable_own_names(o)?;
        for &name in names.iter() {
            let key = rt.to_property_key(name)?;
            if !rt.has_own_property(o, key)? {
                continue;
            }
            let value = rt.get(o, key)?;
            // As for `held`: a key may belong to an object that is gone soon.
            self.held.push(rt, name);
            self.number(1);
            self.key(rt, key);
            self.value(rt, value)?;
        }
        self.number(0);
        Ok(())
    }

    fn array(&mut self, rt: &mut Runtime, o: Object) -> Outcome {
        let length = o.array_length();
        let dense = o.elements();
        let is_dense = dense.len() == length as usize && !dense.iter().any(|v| v.is_empty());
        if self.options.clone && (!is_dense || o.shape(rt).count() > 0) {
            self.tag(Tag::SparseArray);
            self.number(length as u64);
            return self.properties_by_name(rt, o);
        }
        self.tag(Tag::Array);
        self.number(length as u64);
        for i in 0..length {
            let value = match o.dense(i) {
                Some(value) => value,
                None => rt.get(o, PropertyKey::index(i))?,
            };
            self.value(rt, value)?;
        }
        Ok(())
    }

    fn error(&mut self, rt: &mut Runtime, o: Object) -> Outcome {
        let name = rt.get(o, rt.names.name)?;
        let name = if name.is_undefined() {
            None
        } else {
            Some(rt.to_string(name)?)
        };
        let kind = ERROR_KINDS
            .iter()
            .position(|k| name.is_some_and(|n| n == *k.name()));
        let own = |rt: &mut Runtime, key| -> Outcome<Option<Value>> {
            let property = rt.get_own_property(o, key)?;
            Ok(property.filter(|p| p.accessor().is_none()).map(|p| p.value))
        };
        let message = match own(rt, rt.names.message)? {
            Some(message) => Value::from(rt.to_string(message)?),
            None => Value::UNDEFINED,
        };
        let cause = own(rt, rt.names.cause)?;
        let stack = rt.get(o, rt.names.stack)?;
        let stack = if stack.is_string() {
            stack
        } else {
            Value::UNDEFINED
        };
        self.tag(Tag::Error);
        self.out.push(kind.unwrap_or(0) as u8);
        self.value(rt, message)?;
        self.value(rt, stack)?;
        self.out.push(cause.is_some() as u8);
        if let Some(cause) = cause {
            self.value(rt, cause)?;
        }
        Ok(())
    }
}

/// What V8 calls a value that cannot be cloned.
fn description(rt: &mut Runtime, o: Object) -> String {
    if o.kind() == Kind::Function
        && let Some(text) = crate::function::js(o).code.source_text(rt)
        && let Some(text) = text.as_string()
    {
        return text.to_rust_string();
    }
    if o.is_callable() {
        return "function () { [native code] }".into();
    }
    let constructor = rt.get(o, rt.names.constructor);
    let name = constructor.and_then(|c| match c.as_object() {
        Some(c) => rt.get(c, rt.names.name),
        None => Ok(Value::UNDEFINED),
    });
    match rt.catch(name) {
        Ok(Ok(name)) if name.as_string().is_some_and(|s| !s.is_empty()) => {
            format!(
                "#<{}>",
                name.as_string().expect("just checked").to_rust_string()
            )
        }
        _ => "#<Object>".into(),
    }
}

// ---------------------------------------------------------------------------
// Reading

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    options: ReadOptions,
    shared: &'a [(Arc<Storage>, bool)],
    /// Objects by number, and keys as values.
    objects: List,
    keys: List,
    host: Option<&'a mut (dyn HostObjects + 'a)>,
}

#[cold]
fn cut_off<T>(rt: &mut Runtime) -> Result<T> {
    rt.throw_syntax("read after the end of the buffer")
}

impl<'a> Reader<'a> {
    fn byte(&mut self, rt: &mut Runtime) -> Result<u8> {
        let Some(&byte) = self.bytes.get(self.at) else {
            return cut_off(rt);
        };
        self.at += 1;
        Ok(byte)
    }
    fn take(&mut self, rt: &mut Runtime, len: usize) -> Result<&'a [u8]> {
        let bytes = self.bytes;
        let rest = &bytes[self.at..];
        if len > rest.len() {
            return cut_off(rt);
        }
        self.at += len;
        Ok(&rest[..len])
    }
    fn number(&mut self, rt: &mut Runtime) -> Result<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte(rt)?;
            n |= (byte as u64 & 0x7F) << shift;
            if byte < 0x80 {
                return Ok(n);
            }
        }
        rt.throw_syntax("invalid number")
    }
    /// A number that is a size in memory.
    fn size(&mut self, rt: &mut Runtime) -> Result<usize> {
        match usize::try_from(self.number(rt)?) {
            Ok(n) if n <= isize::MAX as usize => Ok(n),
            _ => rt.throw_syntax("invalid size"),
        }
    }
    fn double(&mut self, rt: &mut Runtime) -> Result<f64> {
        let bytes = self.take(rt, 8)?;
        Ok(f64::from_bits(u64::from_le_bytes(
            bytes.try_into().expect("eight of them"),
        )))
    }
    fn string(&mut self, rt: &mut Runtime) -> Result<JsString> {
        let n = self.size(rt)?;
        let len = n >> 1;
        if n & 1 == 0 {
            let text = self.take(rt, len)?;
            return Ok(rt.new_latin1(text));
        }
        let bytes = self.take(rt, len * 2)?;
        let (units, _) = bytes.as_chunks::<2>();
        let text: Vec<u16> = units.iter().map(|&unit| u16::from_le_bytes(unit)).collect();
        Ok(rt.new_utf16(&text))
    }

    fn key(&mut self, rt: &mut Runtime) -> Result<PropertyKey> {
        let n = self.number(rt)?;
        let value = match n & 3 {
            key::KNOWN => match self.keys.get((n >> 2) as usize) {
                Some(&value) => value,
                None => return rt.throw_syntax("invalid key"),
            },
            key::INDEX => {
                let index = u32::try_from(n >> 2).ok().filter(|&i| i < u32::MAX);
                return match index {
                    Some(index) => Ok(PropertyKey::index(index)),
                    None => rt.throw_syntax("invalid key"),
                };
            }
            key::STRING => {
                let s = self.string(rt)?;
                let value = rt.intern(s).into();
                self.keys.push(rt, value);
                value
            }
            _ => {
                let value = self.symbol(rt)?.into();
                self.keys.push(rt, value);
                value
            }
        };
        rt.to_property_key(value)
    }

    fn symbol(&mut self, rt: &mut Runtime) -> Result<Symbol> {
        match self.byte(rt)? {
            0 => {
                let i = self.byte(rt)? as usize;
                match rt.symbols.all().get(i) {
                    Some(&(_, symbol)) => Ok(symbol),
                    None => rt.throw_syntax("invalid symbol"),
                }
            }
            1 => {
                let key = self.string(rt)?;
                Ok(rt.registered_symbol(key))
            }
            2 => {
                let description = self.string(rt)?;
                Ok(rt.new_symbol(Some(description), 0))
            }
            3 => Ok(rt.new_symbol(None, 0)),
            _ => rt.throw_syntax("invalid symbol"),
        }
    }

    /// Numbers an object that is about to be read. Its place is filled in
    /// once it exists.
    fn begin(&mut self, rt: &mut Runtime) -> usize {
        self.objects.push(rt, Value::UNDEFINED);
        self.objects.len() - 1
    }
    fn add(&mut self, rt: &mut Runtime, o: Object) -> Object {
        self.objects.push(rt, o.into());
        o
    }

    fn value(&mut self, rt: &mut Runtime) -> Result {
        rt.check_stack()?;
        let byte = self.byte(rt)?;
        let Some(tag) = Tag::from_u8(byte) else {
            return self.bad_tag(rt, byte);
        };
        Ok(match tag {
            Tag::Null => Value::NULL,
            Tag::Undefined => Value::UNDEFINED,
            Tag::False => false.into(),
            Tag::True => true.into(),
            Tag::Int => {
                let n = self.number(rt)? as u32;
                Value::int((n >> 1) as i32 ^ -((n & 1) as i32))
            }
            Tag::Double => Value::number(self.double(rt)?),
            Tag::String => self.string(rt)?.into(),
            Tag::BigInt => {
                let len = self.size(rt)?;
                let text = self.take(rt, len)?;
                let (negative, digits) = match text.strip_prefix(b"-") {
                    Some(digits) => (true, digits),
                    None => (false, text),
                };
                let is_number = !digits.is_empty() && digits.iter().all(u8::is_ascii_hexdigit);
                let parsed = is_number.then(|| opon_num::bigint::from_digits(negative, digits, 16));
                match parsed {
                    Some(Ok(value)) => crate::bigint::from_owned(rt, &value),
                    _ => return rt.throw_syntax("invalid BigInt"),
                }
            }
            Tag::Symbol => {
                let key = self.key(rt)?;
                match key.as_symbol() {
                    Some(symbol) => symbol.into(),
                    None => return rt.throw_syntax("invalid symbol"),
                }
            }
            Tag::Reference => {
                if !self.options.references {
                    return rt.throw_syntax("object references are not allowed");
                }
                let n = self.size(rt)?;
                match self.objects.get(n) {
                    Some(o) if o.is_object() => *o,
                    _ => return rt.throw_syntax("invalid object reference"),
                }
            }
            Tag::Object => self.plain_object(rt)?.into(),
            Tag::Array => {
                let length = self.size(rt)?;
                // Every element takes a byte or more.
                if length > self.bytes.len() - self.at {
                    return cut_off(rt);
                }
                let array = rt.new_array();
                self.add(rt, array);
                for _ in 0..length {
                    let value = self.value(rt)?;
                    rt.push_element(array, value);
                    array.set_array_length(array.elements().len() as u32);
                }
                array.into()
            }
            Tag::SparseArray => {
                let length = self.size(rt)?;
                let Ok(length) = u32::try_from(length) else {
                    return rt.throw_syntax("invalid array length");
                };
                let array = rt.new_array();
                self.add(rt, array);
                self.properties(rt, array)?;
                let key = rt.names.length;
                rt.set(array, key, length.into())?;
                array.into()
            }
            Tag::TypedArray => {
                let element = self.byte(rt)? as usize;
                let Some(&element) = Element::ALL.get(element) else {
                    return rt.throw_type("invalid typed array");
                };
                self.view(rt, Some(element))?
            }
            Tag::DataView => self.view(rt, None)?,
            Tag::ArrayBuffer => self.buffer(rt)?,
            Tag::SharedArrayBuffer => {
                let n = self.size(rt)?;
                let Some((storage, growable)) = self.shared.get(n).cloned() else {
                    return self.bad_tag(rt, byte);
                };
                let buffer = rt.new_shared_buffer(storage, growable);
                self.add(rt, buffer).into()
            }
            Tag::RegExp => {
                let source = self.string(rt)?;
                let flags = self.string(rt)?;
                let o = regexp::create(rt, source.into(), flags.into())?;
                self.add(rt, o).into()
            }
            Tag::Date => {
                let time = opon_num::date::time_clip(self.double(rt)?);
                let o = rt.new_date(time);
                self.add(rt, o).into()
            }
            Tag::Wrapper => {
                let index = self.begin(rt);
                let value = self.value(rt)?;
                if value.is_nullish() || value.is_object() || value.is_symbol() {
                    return rt.throw_syntax("invalid primitive");
                }
                let o = rt.to_object(value)?;
                self.objects[index] = o.into();
                o.into()
            }
            Tag::Map => {
                let proto = rt.intrinsic(Intrinsic::MapPrototype);
                let map = rt.new_native(Some(proto), MapData(Table::new()));
                self.add(rt, map);
                let mut data = map.data::<MapData>().expect("just made");
                for _ in 0..self.size(rt)? / 2 {
                    let key = self.value(rt)?;
                    let value = self.value(rt)?;
                    let grown = data.0.set(key, OrUndefined(value));
                    rt.note_external(grown);
                }
                map.into()
            }
            Tag::Set => {
                let proto = rt.intrinsic(Intrinsic::SetPrototype);
                let set = rt.new_native(Some(proto), SetData(Table::new()));
                self.add(rt, set);
                let mut data = set.data::<SetData>().expect("just made");
                for _ in 0..self.size(rt)? {
                    let key = self.value(rt)?;
                    let grown = data.0.set(key, ());
                    rt.note_external(grown);
                }
                set.into()
            }
            Tag::Error => self.error(rt)?,
            Tag::Host => {
                let n = self.number(rt)? as u32;
                let index = self.begin(rt);
                let Some(host) = &mut self.host else {
                    return self.bad_tag(rt, byte);
                };
                let o = host.read(rt, n)?;
                self.objects[index] = o.into();
                o.into()
            }
        })
    }

    #[cold]
    fn bad_tag(&self, rt: &mut Runtime, tag: u8) -> Result {
        rt.throw_syntax(&format!("invalid tag (tag={tag} pos={})", self.at))
    }

    fn plain_object(&mut self, rt: &mut Runtime) -> Result<Object> {
        let o = rt.new_object();
        self.add(rt, o);
        self.properties(rt, o)?;
        Ok(o)
    }

    /// Runs of properties, each after its length, up to an empty one.
    fn properties(&mut self, rt: &mut Runtime, o: Object) -> Result<()> {
        loop {
            let count = self.size(rt)?;
            if count == 0 {
                return Ok(());
            }
            for _ in 0..count {
                let key = self.key(rt)?;
                let value = self.value(rt)?;
                rt.create_data_property(o, key, value)?;
            }
        }
    }

    /// `None` is a `DataView`.
    fn view(&mut self, rt: &mut Runtime, element: Option<Element>) -> Result {
        let length = self.size(rt)?.checked_sub(1);
        let offset = self.size(rt)?;
        let index = self.begin(rt);
        let buffer = self.value(rt)?;
        let Some(buffer) = buffer.as_object().filter(|&o| typed_array::is_buffer(o)) else {
            return rt.throw_type("invalid typed array");
        };
        let size = element.map_or(1, Element::size);
        let bytes = typed_array::buffer_bytes(buffer).1;
        let fits = match length {
            Some(n) => n
                .checked_mul(size)
                .and_then(|n| n.checked_add(offset))
                .is_some_and(|n| n <= bytes),
            None => offset <= bytes && typed_array::is_resizable(buffer),
        };
        if !fits || !offset.is_multiple_of(size) {
            return rt.throw_range("invalid typed array");
        }
        let o = match element {
            Some(element) => {
                let proto = rt.intrinsic(element.prototype());
                rt.new_typed_array(proto, element, buffer, offset, length)
            }
            None => {
                let proto = rt.intrinsic(Intrinsic::DataViewPrototype);
                rt.new_data_view(proto, buffer, offset, length)
            }
        };
        self.objects[index] = o.into();
        Ok(o.into())
    }

    fn buffer(&mut self, rt: &mut Runtime) -> Result {
        let len = self.size(rt)?;
        let max_len = self.size(rt)?.checked_sub(1);
        if len > self.bytes.len() - self.at {
            return cut_off(rt);
        }
        if max_len.is_some_and(|max| max < len) {
            return rt.throw_type("invalid array buffer");
        }
        let storage = rt.new_storage(len, max_len.unwrap_or(len))?;
        let bytes = self.take(rt, len)?;
        // SAFETY: fresh storage with room for `len` bytes.
        unsafe { bytes.as_ptr().copy_to_nonoverlapping(storage.ptr(), len) };
        let proto = rt.intrinsic(Intrinsic::ArrayBufferPrototype);
        let data = BufferData::new(Bytes::Owned(storage), max_len, false);
        let o = rt.new_buffer_object(Some(proto), data);
        Ok(self.add(rt, o).into())
    }

    fn error(&mut self, rt: &mut Runtime) -> Result {
        let kind = self.byte(rt)? as usize;
        let Some(kind) = ERROR_KINDS.get(kind) else {
            return rt.throw_syntax("invalid error");
        };
        let proto = rt.intrinsic(kind.prototype());
        let o = rt.new_native(Some(proto), ErrorData::default());
        self.add(rt, o);
        let message = self.value(rt)?;
        let stack = self.value(rt)?;
        if message.is_string() {
            rt.put_own(o, rt.names.message, message, attr::HIDDEN);
        }
        let mut data = o.data::<ErrorData>().expect("just made");
        data.text = Some(stack);
        if self.byte(rt)? != 0 {
            let cause = self.value(rt)?;
            rt.put_own(o, rt.names.cause, cause, attr::HIDDEN);
        }
        Ok(o.into())
    }
}

impl Runtime {
    /// Turns a value into bytes.
    pub fn write_value(&mut self, value: Value, options: WriteOptions) -> Outcome<Written> {
        self.write_value_with(value, options, None)
    }
    /// `write_value` with a say for the embedder.
    pub fn write_value_with(
        &mut self,
        value: Value,
        options: WriteOptions,
        host: Option<&mut dyn HostObjects>,
    ) -> Outcome<Written> {
        self.enter(|rt| {
            let mut writer = Writer {
                out: vec![0; HEADER],
                options,
                shared: Vec::new(),
                keys: FxHashMap::default(),
                objects: FxHashMap::default(),
                held: List::new(rt),
                host,
            };
            writer.value(rt, value)?;
            let mut bytes = writer.out;
            let sum = if options.trusted {
                NO_CHECKSUM
            } else {
                checksum(&bytes[HEADER..])
            };
            bytes[0] = VERSION;
            bytes[1..HEADER].copy_from_slice(&sum.to_le_bytes());
            Ok(Written {
                bytes,
                shared: writer.shared,
            })
        })
    }

    /// Makes a value of the current realm from bytes. Any bytes are safe to
    /// read: they make a value or an error.
    pub fn read_value(
        &mut self,
        bytes: &[u8],
        shared: &[(Arc<Storage>, bool)],
        options: ReadOptions,
    ) -> Result {
        self.read_value_with(bytes, shared, options, None)
    }
    /// `read_value` for bytes of `write_value_with`.
    pub fn read_value_with<'a>(
        &mut self,
        bytes: &'a [u8],
        shared: &'a [(Arc<Storage>, bool)],
        options: ReadOptions,
        host: Option<&'a mut (dyn HostObjects + 'a)>,
    ) -> Result {
        self.enter(|rt| {
            let (objects, keys) = (List::new(rt), List::new(rt));
            let mut reader = Reader {
                bytes,
                at: 0,
                options,
                shared,
                objects,
                keys,
                host,
            };
            let version = reader.byte(rt)?;
            if version != VERSION {
                let message = format!("invalid version ({version} expected={VERSION})");
                return rt.throw_syntax(&message);
            }
            let sum = reader.take(rt, 4)?;
            let sum = u32::from_le_bytes(sum.try_into().expect("four bytes"));
            if sum != NO_CHECKSUM && sum != checksum(&bytes[HEADER..]) {
                return rt.throw_syntax("checksum error");
            }
            reader.value(rt)
        })
    }

    /// `Symbol.for(key)`
    pub fn registered_symbol(&mut self, key: JsString) -> Symbol {
        // Equal strings intern to the same one.
        let key = self.intern(key);
        if let Some(&symbol) = self.symbol_registry.get(&key) {
            return symbol;
        }
        let symbol = self.new_symbol(Some(key), sym_flag::REGISTERED);
        self.symbol_registry.insert(key, symbol);
        symbol
    }
}
