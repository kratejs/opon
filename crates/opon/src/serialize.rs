//! Values as bytes, and back: `JS_WriteObject` and `JS_ReadObject` of QuickJS.
//!
//! This is a copy of data, much as `structuredClone` makes one. It keeps
//! primitives, plain objects and arrays, `Date`, `RegExp`, `Map`, `Set`,
//! errors, boxed primitives, array buffers and their views, and how all of
//! these refer to each other, cycles included. Functions, symbols and other
//! objects are refused. Getters are called; prototypes and attributes of
//! properties are not kept.
//!
//! ```
//! use opon::{Context, Runtime, Value, serialize};
//!
//! let rt = Runtime::new().unwrap();
//! let ctx = Context::full(&rt).unwrap();
//! ctx.with(|ctx| {
//!     let value: Value = ctx.eval("const a = [1, new Map([['k', 2n]])]; a.push(a); a").unwrap();
//!     let bytes = serialize::write_object(&ctx, &value).unwrap();
//!     let copy = serialize::read_object(&ctx, &bytes).unwrap();
//!     ctx.globals().set("copy", copy).unwrap();
//!     assert!(ctx.eval::<bool, _>("copy[2] === copy && copy[1].get('k') === 2n").unwrap());
//! });
//! ```
//!
//! Reading is safe for any bytes: broken data is an error. For the code of
//! modules see [`Module::write`](crate::Module::write).

use crate::{Ctx, Error, Exception, Result, Value};
use opon_vm::{
    List, Object, PropertyKey, Result as VmResult, Runtime, Value as Raw,
    cell::Kind,
    error::ErrorKind,
    realm::Intrinsic,
    string::Text,
    typed_array::{Element, TypedArrayData, buffer_bytes, is_shared, length},
};
use std::collections::HashMap;

const MAGIC: &[u8; 4] = b"OPVL";
/// Raise this when the format changes.
pub const VERSION: u8 = 1;
/// How deep objects may be nested.
const MAX_DEPTH: usize = 10_000;

pub(crate) fn throw(ctx: &Ctx, error: &opon_bytecode::serialize::ReadError) -> Error {
    Exception::throw_syntax(ctx, &error.to_string())
}

/// The bytes that stand for a value.
pub fn write_object<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Vec<u8>> {
    let value = value.as_js_value();
    ctx.run(|rt| {
        let mut out = MAGIC.to_vec();
        out.push(VERSION);
        let objects = List::new(rt);
        let mut w = Writer {
            out,
            objects,
            seen: HashMap::new(),
            depth: 0,
        };
        w.value(rt, value)?;
        Ok(w.out)
    })
}

/// The value that bytes from [`write_object`] stand for.
pub fn read_object<'js>(ctx: &Ctx<'js>, bytes: &[u8]) -> Result<Value<'js>> {
    ctx.run_value(|rt| {
        let Some(rest) = bytes
            .strip_prefix(MAGIC)
            .and_then(|b| b.strip_prefix(&[VERSION]))
        else {
            return rt.throw_syntax("The data is no serialized value of this version");
        };
        let objects = List::new(rt);
        let mut r = Reader {
            rest,
            objects,
            depth: 0,
        };
        let value = r.value(rt)?;
        if !r.rest.is_empty() {
            return corrupt(rt);
        }
        Ok(value)
    })
}

#[cold]
fn corrupt<T>(rt: &mut Runtime) -> VmResult<T> {
    rt.throw_syntax("The serialized value is damaged")
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Tag {
    Undefined,
    Null,
    False,
    True,
    Hole,
    Int,
    Double,
    Latin1,
    Utf16,
    BigInt,
    /// An object that was there before.
    Ref,
    Object,
    Array,
    Date,
    RegExp,
    Map,
    Set,
    Error,
    Boxed,
    ArrayBuffer,
    TypedArray,
    DataView,
}
impl Tag {
    const ALL: [Tag; 22] = {
        use Tag::*;
        [
            Undefined,
            Null,
            False,
            True,
            Hole,
            Int,
            Double,
            Latin1,
            Utf16,
            BigInt,
            Ref,
            Object,
            Array,
            Date,
            RegExp,
            Map,
            Set,
            Error,
            Boxed,
            ArrayBuffer,
            TypedArray,
            DataView,
        ]
    };
}

struct Writer {
    out: Vec<u8>,
    /// Keeps every object alive, so that addresses stay unique.
    objects: List,
    /// Places in `objects` by address.
    seen: HashMap<u64, u32>,
    depth: usize,
}

impl Writer {
    fn int(&mut self, mut n: u64) {
        while n >= 0x80 {
            self.out.push(n as u8 | 0x80);
            n >>= 7;
        }
        self.out.push(n as u8);
    }
    fn tag(&mut self, tag: Tag) {
        self.out.push(tag as u8);
    }
    fn bytes(&mut self, bytes: &[u8]) {
        self.int(bytes.len() as u64);
        self.out.extend_from_slice(bytes);
    }
    fn text(&mut self, text: Text) {
        match text {
            Text::Latin1(t) => {
                self.tag(Tag::Latin1);
                self.bytes(t);
            }
            Text::Utf16(t) => {
                self.tag(Tag::Utf16);
                self.int(t.len() as u64);
                t.iter()
                    .for_each(|u| self.out.extend_from_slice(&u.to_le_bytes()));
            }
        }
    }

    fn value(&mut self, rt: &mut Runtime, value: Raw) -> VmResult<()> {
        match value {
            Raw::UNDEFINED => self.tag(Tag::Undefined),
            Raw::NULL => self.tag(Tag::Null),
            Raw::FALSE => self.tag(Tag::False),
            Raw::TRUE => self.tag(Tag::True),
            Raw::EMPTY => self.tag(Tag::Hole),
            v if v.is_int() => {
                self.tag(Tag::Int);
                let n = v.as_int();
                self.int(((n << 1) ^ (n >> 31)) as u32 as u64);
            }
            v if v.is_number() => {
                self.tag(Tag::Double);
                self.out
                    .extend_from_slice(&v.as_double().to_bits().to_le_bytes());
            }
            v if v.is_bigint() => {
                self.tag(Tag::BigInt);
                let digits = opon_vm::bigint::to_string(rt, v, 16)?.to_rust_string();
                self.bytes(digits.as_bytes());
            }
            v => {
                if let Some(s) = v.as_string() {
                    self.text(s.text());
                } else if let Some(o) = v.as_object() {
                    return self.object(rt, o);
                } else {
                    return refuse(rt, "A symbol");
                }
            }
        }
        Ok(())
    }

    fn object(&mut self, rt: &mut Runtime, o: Object) -> VmResult<()> {
        if let Some(&index) = self.seen.get(&o.addr()) {
            self.tag(Tag::Ref);
            self.int(index as u64);
            return Ok(());
        }
        self.seen.insert(o.addr(), self.objects.len() as u32);
        self.objects.push(rt, o.into());
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return rt.throw_range("The value is nested too deeply");
        }
        rt.check_stack()?;
        self.contents(rt, o)?;
        self.depth -= 1;
        Ok(())
    }

    fn contents(&mut self, rt: &mut Runtime, o: Object) -> VmResult<()> {
        match o.kind() {
            Kind::Object | Kind::Arguments => {
                self.tag(Tag::Object);
                self.properties(rt, o)
            }
            Kind::Array => {
                self.tag(Tag::Array);
                let length = o.array_length();
                self.int(length as u64);
                // Dense elements first; anything else is a property.
                let dense = if o.is_sparse() { 0 } else { o.elements().len() };
                self.int(dense as u64);
                for i in 0..dense {
                    // Getters of other elements may have changed the array.
                    let value = o.elements().get(i).copied().unwrap_or(Raw::EMPTY);
                    self.value(rt, value)?;
                }
                self.properties(rt, o)
            }
            Kind::Date => {
                self.tag(Tag::Date);
                let time = rt.date_value(o).expect("a date");
                self.out.extend_from_slice(&time.to_bits().to_le_bytes());
                Ok(())
            }
            Kind::RegExp => {
                self.tag(Tag::RegExp);
                for name in ["source", "flags"] {
                    let part = rt.get_str(o, name)?;
                    let part = rt.to_string(part)?;
                    self.text(part.text());
                }
                Ok(())
            }
            Kind::Map | Kind::Set => {
                self.tag(if o.kind() == Kind::Map {
                    Tag::Map
                } else {
                    Tag::Set
                });
                let contents = rt.collection_contents(o).expect("a map or set");
                self.int(contents.len() as u64);
                contents.iter().try_for_each(|&v| self.value(rt, v))
            }
            Kind::Error => {
                self.tag(Tag::Error);
                for key in [
                    rt.names.name,
                    rt.names.message,
                    rt.names.stack,
                    rt.names.cause,
                ] {
                    let has = rt.has_property(o, key)?;
                    let part = if has { rt.get(o, key)? } else { Raw::EMPTY };
                    if key != rt.names.cause && !part.is_empty() {
                        let part = rt.to_string(part)?;
                        self.text(part.text());
                    } else {
                        self.value(rt, part)?;
                    }
                }
                Ok(())
            }
            Kind::Boolean | Kind::Number | Kind::StringObject | Kind::BigIntObject => {
                self.tag(Tag::Boxed);
                let value = rt.primitive_value(o);
                self.value(rt, value)
            }
            Kind::ArrayBuffer | Kind::SharedArrayBuffer => {
                let (ptr, len, is_detached) = buffer_bytes(o);
                if is_detached {
                    return rt.throw_type("A detached ArrayBuffer cannot be serialized");
                }
                self.tag(Tag::ArrayBuffer);
                self.out.push(is_shared(o) as u8);
                self.int(len as u64);
                let at = self.out.len();
                self.out.resize(at + len, 0);
                // SAFETY: the buffer has `len` bytes. Other threads may write
                // to a shared one, so the bytes are read one by one.
                (0..len).for_each(|i| self.out[at + i] = unsafe { ptr.add(i).read_volatile() });
                Ok(())
            }
            Kind::TypedArray => {
                let Some(len) = length(o) else {
                    return rt
                        .throw_type("A typed array of a detached buffer cannot be serialized");
                };
                let view = o.data::<TypedArrayData>().expect("a typed array");
                let (buffer, offset, element) = (view.buffer, view.offset, view.element);
                self.tag(Tag::TypedArray);
                let index = Element::ALL
                    .iter()
                    .position(|e| *e == element)
                    .expect("all are listed");
                self.out.push(index as u8);
                self.int(offset as u64);
                self.int(len as u64);
                self.object(rt, buffer)
            }
            Kind::DataView => {
                let view = opon_vm::typed_array::data_view(o).expect("a data view");
                if view.out_of_bounds {
                    return rt.throw_type("A DataView of a detached buffer cannot be serialized");
                }
                let (buffer, offset, len) = (view.buffer, view.offset, view.length);
                self.tag(Tag::DataView);
                self.int(offset as u64);
                self.int(len as u64);
                self.object(rt, buffer)
            }
            kind if kind.is_callable() => refuse(rt, "A function"),
            kind => refuse(rt, &format!("An object of type {kind:?}")),
        }
    }

    /// Own enumerable properties with string keys, but no dense elements.
    fn properties(&mut self, rt: &mut Runtime, o: Object) -> VmResult<()> {
        let names = rt.enumerable_own_names(o)?;
        let skip_dense = o.is_array_kind() && !o.is_sparse();
        for &name in names.iter() {
            let key = rt.to_property_key(name)?;
            if skip_dense && key.is_index() {
                continue;
            }
            let value = rt.get(o, key)?;
            self.text(name.as_string().expect("names are strings").text());
            self.value(rt, value)?;
        }
        self.tag(Tag::Undefined);
        Ok(())
    }
}

#[cold]
fn refuse<T>(rt: &mut Runtime, what: &str) -> VmResult<T> {
    rt.throw_type(&format!("{what} cannot be serialized"))
}

struct Reader<'a> {
    rest: &'a [u8],
    /// Every object in the order of its appearance.
    objects: List,
    depth: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, rt: &mut Runtime, n: usize) -> VmResult<&'a [u8]> {
        match self.rest.split_at_checked(n) {
            Some((taken, rest)) => {
                self.rest = rest;
                Ok(taken)
            }
            None => corrupt(rt),
        }
    }
    fn byte(&mut self, rt: &mut Runtime) -> VmResult<u8> {
        Ok(self.take(rt, 1)?[0])
    }
    fn int(&mut self, rt: &mut Runtime) -> VmResult<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte(rt)?;
            n |= ((byte & 0x7F) as u64) << shift;
            if byte < 0x80 {
                return Ok(n);
            }
        }
        corrupt(rt)
    }
    /// The length of what takes at least a byte each.
    fn count(&mut self, rt: &mut Runtime) -> VmResult<usize> {
        let n = self.int(rt)?;
        if n > self.rest.len() as u64 {
            corrupt(rt)
        } else {
            Ok(n as usize)
        }
    }
    fn f64(&mut self, rt: &mut Runtime) -> VmResult<f64> {
        let bytes = self.take(rt, 8)?;
        Ok(f64::from_bits(u64::from_le_bytes(
            bytes.try_into().expect("eight bytes"),
        )))
    }
    fn tag(&mut self, rt: &mut Runtime) -> VmResult<Tag> {
        let byte = self.byte(rt)?;
        match Tag::ALL.get(byte as usize) {
            Some(&tag) => Ok(tag),
            None => corrupt(rt),
        }
    }

    fn value(&mut self, rt: &mut Runtime) -> VmResult {
        let tag = self.tag(rt)?;
        self.tagged(rt, tag)
    }
    /// A value where user code will see it.
    fn full_value(&mut self, rt: &mut Runtime) -> VmResult {
        match self.value(rt)? {
            Raw::EMPTY => corrupt(rt),
            value => Ok(value),
        }
    }

    fn tagged(&mut self, rt: &mut Runtime, tag: Tag) -> VmResult {
        Ok(match tag {
            Tag::Undefined => Raw::UNDEFINED,
            Tag::Null => Raw::NULL,
            Tag::False => Raw::FALSE,
            Tag::True => Raw::TRUE,
            Tag::Hole => Raw::EMPTY,
            Tag::Int => {
                let Ok(n) = u32::try_from(self.int(rt)?) else {
                    return corrupt(rt);
                };
                Raw::int((n >> 1) as i32 ^ -((n & 1) as i32))
            }
            Tag::Double => Raw::double(self.f64(rt)?),
            Tag::Latin1 => {
                let n = self.count(rt)?;
                let bytes = self.take(rt, n)?;
                rt.new_latin1(bytes).into()
            }
            Tag::Utf16 => {
                let n = self.count(rt)?;
                let bytes = self.take(rt, n * 2)?;
                let units = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_le_bytes([b[0], b[1]]));
                rt.new_utf16(&units.collect::<Vec<_>>()).into()
            }
            Tag::BigInt => {
                let n = self.count(rt)?;
                let digits = self.take(rt, n)?;
                let (minus, digits) = match digits.strip_prefix(b"-") {
                    Some(digits) => (true, digits),
                    None => (false, digits),
                };
                if digits.is_empty() || !digits.iter().all(u8::is_ascii_hexdigit) {
                    return corrupt(rt);
                }
                let text = rt.new_latin1(&[b"0x", digits].concat());
                let Some(value) = opon_vm::bigint::parse(rt, text) else {
                    return corrupt(rt);
                };
                if minus {
                    opon_vm::bigint::unary(rt, opon_bytecode::isa::Op::Neg, value)?
                } else {
                    value
                }
            }
            Tag::Ref => {
                let index = self.int(rt)?;
                match usize::try_from(index)
                    .ok()
                    .and_then(|i| self.objects.get(i).copied())
                {
                    // Empty while the object is being made.
                    Some(value) if !value.is_empty() => value,
                    _ => return corrupt(rt),
                }
            }
            _ => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return corrupt(rt);
                }
                rt.check_stack()?;
                rt.check_memory()?;
                let o = self.object(rt, tag)?;
                self.depth -= 1;
                o.into()
            }
        })
    }

    /// Makes the object known before its contents are read.
    fn known(&mut self, rt: &mut Runtime, o: Object) -> Object {
        self.objects.push(rt, o.into());
        o
    }
    /// Keeps the place of an object that needs its contents to be made.
    fn reserve(&mut self, rt: &mut Runtime) -> usize {
        self.objects.push(rt, Raw::EMPTY);
        self.objects.len() - 1
    }
    fn fill(&mut self, place: usize, o: Object) -> Object {
        self.objects[place] = o.into();
        o
    }

    fn object(&mut self, rt: &mut Runtime, tag: Tag) -> VmResult<Object> {
        Ok(match tag {
            Tag::Object => {
                let o = rt.new_object();
                self.known(rt, o);
                self.properties(rt, o)?;
                o
            }
            Tag::Array => {
                let o = rt.new_array();
                self.known(rt, o);
                let Ok(length) = u32::try_from(self.int(rt)?) else {
                    return corrupt(rt);
                };
                let dense = self.count(rt)?;
                if dense > length as usize {
                    return corrupt(rt);
                }
                for i in 0..dense {
                    let value = self.value(rt)?;
                    if !value.is_empty() {
                        rt.create_data(o, PropertyKey::index(i as u32), value)?;
                    }
                }
                rt.set(o, rt.names.length, length.into())?;
                self.properties(rt, o)?;
                o
            }
            Tag::Date => {
                let time = self.f64(rt)?;
                let o = rt.new_date(if time.abs() <= 8.64e15 {
                    time.trunc() + 0.0
                } else {
                    f64::NAN
                });
                self.known(rt, o)
            }
            Tag::RegExp => {
                let place = self.reserve(rt);
                let (source, flags) = (self.string(rt)?, self.string(rt)?);
                let constructor = rt.intrinsic(Intrinsic::RegExpConstructor).into();
                let o = rt.construct(constructor, &[source, flags], constructor)?;
                self.fill(place, o.as_object().expect("constructors return objects"))
            }
            Tag::Map => {
                let o = rt.new_map();
                self.known(rt, o);
                let n = self.count(rt)?;
                if n % 2 != 0 {
                    return corrupt(rt);
                }
                for _ in 0..n / 2 {
                    let (key, value) = (self.full_value(rt)?, self.full_value(rt)?);
                    rt.collection_add(o, key, Some(value));
                }
                o
            }
            Tag::Set => {
                let o = rt.new_set();
                self.known(rt, o);
                for _ in 0..self.count(rt)? {
                    let key = self.full_value(rt)?;
                    rt.collection_add(o, key, None);
                }
                o
            }
            Tag::Error => {
                let place = self.reserve(rt);
                let name = self.value(rt)?;
                let name = name
                    .as_string()
                    .map_or(String::new(), |s| s.to_rust_string());
                let kinds = [
                    ErrorKind::Type,
                    ErrorKind::Range,
                    ErrorKind::Syntax,
                    ErrorKind::Reference,
                    ErrorKind::Eval,
                    ErrorKind::Uri,
                    ErrorKind::Internal,
                    ErrorKind::Aggregate,
                ];
                let kind = kinds
                    .into_iter()
                    .find(|k| k.name() == name)
                    .unwrap_or(ErrorKind::Error);
                let o = rt.new_error(kind, "");
                self.fill(place, o);
                for key in [rt.names.message, rt.names.stack, rt.names.cause] {
                    let value = self.value(rt)?;
                    if !value.is_empty() {
                        rt.set(o, key, value)?;
                    }
                }
                o
            }
            Tag::Boxed => {
                let place = self.reserve(rt);
                let value = self.value(rt)?;
                let is_boxable =
                    value.is_bool() || value.is_number() || value.is_bigint() || value.is_string();
                if !is_boxable {
                    return corrupt(rt);
                }
                let o = rt.to_object(value)?;
                self.fill(place, o)
            }
            Tag::ArrayBuffer => {
                let shared = self.byte(rt)? != 0;
                let n = self.count(rt)?;
                let bytes = self.take(rt, n)?;
                let o = if shared {
                    let Some(storage) = opon_vm::typed_array::Storage::new(n, n) else {
                        return rt.throw_range("Array buffer allocation failed");
                    };
                    // SAFETY: room for all of them, which nobody else sees.
                    unsafe { storage.ptr().copy_from_nonoverlapping(bytes.as_ptr(), n) };
                    rt.new_shared_buffer(std::sync::Arc::new(storage), false)
                } else {
                    rt.new_array_buffer(bytes)?
                };
                self.known(rt, o)
            }
            Tag::TypedArray => {
                let place = self.reserve(rt);
                let element = self.byte(rt)?;
                let Some(&element) = Element::ALL.get(element as usize) else {
                    return corrupt(rt);
                };
                let (offset, len) = (self.int(rt)?, self.int(rt)?);
                let buffer = self.buffer(rt)?;
                let size = element.size() as u64;
                let end = len.checked_mul(size).and_then(|n| n.checked_add(offset));
                if offset % size != 0 || end.is_none_or(|end| end > buffer_bytes(buffer).1 as u64) {
                    return corrupt(rt);
                }
                let proto = rt.intrinsic(element.prototype());
                let (offset, len) = (offset as usize, Some(len as usize));
                let o = rt.new_typed_array(proto, element, buffer, offset, len);
                self.fill(place, o)
            }
            Tag::DataView => {
                let place = self.reserve(rt);
                let (offset, len) = (self.int(rt)?, self.int(rt)?);
                let buffer = self.buffer(rt)?;
                let end = offset.checked_add(len);
                if end.is_none_or(|end| end > buffer_bytes(buffer).1 as u64) {
                    return corrupt(rt);
                }
                let proto = rt.intrinsic(Intrinsic::DataViewPrototype);
                let o = rt.new_data_view(proto, buffer, offset as usize, Some(len as usize));
                self.fill(place, o)
            }
            _ => return corrupt(rt),
        })
    }

    fn string(&mut self, rt: &mut Runtime) -> VmResult {
        let value = self.value(rt)?;
        if value.is_string() {
            Ok(value)
        } else {
            corrupt(rt)
        }
    }
    fn buffer(&mut self, rt: &mut Runtime) -> VmResult<Object> {
        let value = self.value(rt)?;
        match value.as_object() {
            Some(o) if matches!(o.kind(), Kind::ArrayBuffer | Kind::SharedArrayBuffer) => Ok(o),
            _ => corrupt(rt),
        }
    }
    fn properties(&mut self, rt: &mut Runtime, o: Object) -> VmResult<()> {
        loop {
            let tag = self.tag(rt)?;
            if tag == Tag::Undefined {
                return Ok(());
            }
            if !matches!(tag, Tag::Latin1 | Tag::Utf16) {
                return corrupt(rt);
            }
            let name = self.tagged(rt, tag)?;
            let key = rt.to_property_key(name)?;
            let value = self.full_value(rt)?;
            // Defined, so that `__proto__` is a property like others.
            if !rt.create_data_property(o, key, value)? {
                return corrupt(rt);
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{CatchResultExt, test_with};

    /// Expressions with a check of their copy `c` against the original `o`.
    const CASES: &[(&str, &str)] = &[
        ("undefined", "c === undefined"),
        ("null", "c === null"),
        ("-0", "Object.is(c, -0)"),
        ("NaN", "Object.is(c, NaN)"),
        (
            "[0, 1, -1, 2147483647, -2147483648, 4294967296, 0.1]",
            "c.every((x, i) => x === o[i])",
        ),
        ("'h\\u00e4 \\ud83d\\ude00 \\ud800'", "c === o"),
        (
            "[0n, -5n, 2n ** 200n, -(2n ** 64n)]",
            "c.every((x, i) => x === o[i])",
        ),
        ("[1, , 3]", "c.length === 3 && !(1 in c)"),
        ("Object.assign([1], { x: 2 })", "c[0] === 1 && c.x === 2"),
        (
            "{ const a = []; a[4000000000] = 1; a }",
            "c.length === 4000000001 && c[4000000000] === 1",
        ),
        (
            "({ a: 1, b: { c: [true, false] }, 7: 'x' })",
            "JSON.stringify(c) === JSON.stringify(o)",
        ),
        ("({ ['__proto__']: 1 })", "Object.hasOwn(c, '__proto__')"),
        (
            "({ get a() { return 5 } })",
            "Object.getOwnPropertyDescriptor(c, 'a').value === 5",
        ),
        (
            "new Date(1234567)",
            "c instanceof Date && c.getTime() === 1234567",
        ),
        ("new Date(NaN)", "Number.isNaN(c.getTime())"),
        (
            "/a(b)/gi",
            "c instanceof RegExp && String(c) === '/a(b)/gi' && c.test('AB')",
        ),
        (
            "new Map([[1, 'a'], ['k', new Set([1, 2])]])",
            "c.get(1) === 'a' && c.get('k').has(2)",
        ),
        (
            "new RangeError('no', { cause: 1 })",
            "c instanceof RangeError && c.message === 'no' && c.cause === 1",
        ),
        (
            "[new Number(1), new String('s'), new Boolean(false), Object(1n)]",
            "c.every((x, i) => typeof x === 'object' && x.valueOf() === o[i].valueOf())",
        ),
        (
            "new Float64Array([1.5, 2])",
            "c instanceof Float64Array && c[0] === 1.5 && c.length === 2",
        ),
        (
            "{ const b = new ArrayBuffer(16); [new Uint8Array(b, 4, 8), new DataView(b, 2, 3), b] }",
            "c[0].buffer === c[2] && c[1].buffer === c[2] && c[0].byteOffset === 4 && c[1].byteLength === 3",
        ),
        (
            "{ const a = {}; a.self = a; a.list = [a]; a }",
            "c.self === c && c.list[0] === c && c !== o",
        ),
        ("{ const m = new Map; m.set(m, m); m }", "c.get(c) === c"),
        ("{ const s = {}; [s, s] }", "c[0] === c[1]"),
    ];

    #[test]
    fn copies() {
        test_with(|ctx| {
            for (source, check) in CASES {
                let value: Value = ctx.eval(*source).catch(&ctx).unwrap();
                let bytes = write_object(&ctx, &value).catch(&ctx).unwrap();
                let copy = read_object(&ctx, &bytes).catch(&ctx).unwrap();
                ctx.globals().set("o", value).unwrap();
                ctx.globals().set("c", copy).unwrap();
                assert!(
                    ctx.eval::<bool, _>(*check).catch(&ctx).unwrap(),
                    "{source}: {check}"
                );
            }
        });
    }

    #[test]
    fn refusals() {
        test_with(|ctx| {
            for source in [
                "() => {}",
                "Symbol()",
                "new WeakMap",
                "[new Promise(() => {})]",
            ] {
                let value: Value = ctx.eval(source).unwrap();
                write_object(&ctx, &value).catch(&ctx).unwrap_err();
            }
            let deep: Value = ctx
                .eval("let d = []; for (let i = 0; i < 2e4; i++) d = [d]; d")
                .unwrap();
            write_object(&ctx, &deep).catch(&ctx).unwrap_err();
        });
    }

    #[test]
    fn broken_data_is_an_error() {
        test_with(|ctx| {
            let mut seed = 7u64;
            for (source, _) in CASES {
                let value: Value = ctx.eval(*source).unwrap();
                let bytes = write_object(&ctx, &value).unwrap();
                for n in 0..bytes.len() {
                    assert!(
                        read_object(&ctx, &bytes[..n]).is_err(),
                        "{source} cut off at {n}"
                    );
                }
                for _ in 0..100 {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    let mut bad = bytes.clone();
                    let at = (seed >> 33) as usize % bad.len();
                    bad[at] = (seed >> 20) as u8;
                    // An error or some other value, but nothing worse.
                    let _ = read_object(&ctx, &bad);
                    ctx.catch();
                }
            }
        });
    }
}
