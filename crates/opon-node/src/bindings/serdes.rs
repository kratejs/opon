//! `serdes`: `v8.Serializer` and `v8.Deserializer`, in version 15 of V8's
//! format, which other processes may read.

use crate::support::{
    Binding, call_method, class, new_target_prototype, object_arg, push, set, slice_of, throw_plain,
};
use opon_syntax::names::FxHashMap;
use opon_vm::builtins::date::DateData;
use opon_vm::cell::Kind;
use opon_vm::error::{ErrorData, ErrorKind};
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::{Data, NativeData};
use opon_vm::props::KeyFilter;
use opon_vm::realm::Intrinsic;
use opon_vm::shape::attr;
use opon_vm::string::{JsString, Text};
use opon_vm::typed_array::{self, BufferData, Element, SharedBufferData};
use opon_vm::{Args, List, Object, Result, Runtime, Value};

pub static BINDING: Binding = Binding {
    name: "serdes",
    init: |rt, target| {
        let serializer = class(rt, "Serializer", None, new_serializer, WRITER);
        set(rt, target, "Serializer", serializer.into());
        let deserializer = class(rt, "Deserializer", None, new_deserializer, READER);
        set(rt, target, "Deserializer", deserializer.into());
        Ok(())
    },
};

const VERSION: u32 = 15;

fn view_tag(element: Element) -> u8 {
    match element {
        Element::Int8 => b'b',
        Element::Uint8 => b'B',
        Element::Uint8Clamped => b'C',
        Element::Int16 => b'w',
        Element::Uint16 => b'W',
        Element::Int32 => b'd',
        Element::Uint32 => b'D',
        Element::Float16 => b'h',
        Element::Float32 => b'f',
        Element::Float64 => b'F',
        Element::BigInt64 => b'q',
        Element::BigUint64 => b'Q',
    }
}

// ---------------------------------------------------------------------------
// Writing

struct Writer {
    out: Vec<u8>,
    /// Numbers of the objects written so far, and the objects, which keeps
    /// their addresses taken.
    ids: FxHashMap<u64, u32>,
    held: Vec<Value>,
    transferred: Vec<(Value, u32)>,
    views_are_host_objects: bool,
}
impl NativeData for Writer {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&self.held);
        self.transferred.iter().for_each(|t| marker.value(t.0));
    }
}

fn new_serializer(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Serializer")?;
    let proto = new_target_prototype(rt, args)?;
    let writer = Writer {
        out: Vec::new(),
        ids: FxHashMap::default(),
        held: Vec::new(),
        transferred: Vec::new(),
        views_are_host_objects: false,
    };
    Ok(rt.new_native(Some(proto), writer).into())
}
fn writer(rt: &mut Runtime, args: &Args) -> Result<(Object, Data<Writer>)> {
    match args
        .this
        .as_object()
        .and_then(|o| Some((o, o.data::<Writer>()?)))
    {
        Some(found) => Ok(found),
        None => rt.throw_type("Illegal invocation"),
    }
}

const WRITER: &[(&str, NativeFn)] = &[
    ("writeHeader", |rt, args| {
        let mut w = writer(rt, args)?.1;
        w.out.extend_from_slice(&[0xFF, VERSION as u8]);
        Ok(Value::UNDEFINED)
    }),
    ("writeValue", |rt, args| {
        let (this, w) = writer(rt, args)?;
        write_value(rt, this, w, args.get(0))?;
        Ok(true.into())
    }),
    ("releaseBuffer", |rt, args| {
        let mut w = writer(rt, args)?.1;
        w.ids.clear();
        w.held.clear();
        let bytes = std::mem::take(&mut w.out);
        Ok(crate::support::new_buffer(rt, &bytes)?.into())
    }),
    ("transferArrayBuffer", |rt, args| {
        let mut w = writer(rt, args)?.1;
        let id = rt.to_uint32(args.get(0))?;
        w.transferred.push((args.get(1), id));
        Ok(Value::UNDEFINED)
    }),
    ("writeUint32", |rt, args| {
        let n = rt.to_uint32(args.get(0))?;
        writer(rt, args)?.1.int(n as u64);
        Ok(Value::UNDEFINED)
    }),
    ("writeUint64", |rt, args| {
        let (high, low) = (rt.to_uint32(args.get(0))?, rt.to_uint32(args.get(1))?);
        writer(rt, args)?.1.int((high as u64) << 32 | low as u64);
        Ok(Value::UNDEFINED)
    }),
    ("writeDouble", |rt, args| {
        let n = rt.to_number(args.get(0))?;
        writer(rt, args)?.1.out.extend_from_slice(&n.to_le_bytes());
        Ok(Value::UNDEFINED)
    }),
    ("writeRawBytes", |rt, args| {
        let mut w = writer(rt, args)?.1;
        let Some(bytes) = slice_of(args.get(0)) else {
            return crate::support::throw_code(
                rt,
                ErrorKind::Type,
                "ERR_INVALID_ARG_TYPE",
                "source must be a TypedArray or a DataView",
            );
        };
        w.out.extend_from_slice(bytes);
        Ok(Value::UNDEFINED)
    }),
    ("_setTreatArrayBufferViewsAsHostObjects", |rt, args| {
        writer(rt, args)?.1.views_are_host_objects = crate::support::bool_arg(args, 0);
        Ok(Value::UNDEFINED)
    }),
];

impl Writer {
    fn int(&mut self, mut n: u64) {
        while n >= 0x80 {
            self.out.push(n as u8 | 0x80);
            n >>= 7;
        }
        self.out.push(n as u8);
    }
    fn double(&mut self, n: f64) {
        self.out.extend_from_slice(&n.to_le_bytes());
    }
    fn string(&mut self, s: JsString) {
        match s.text() {
            Text::Latin1(t) => {
                self.out.push(b'"');
                self.int(t.len() as u64);
                self.out.extend_from_slice(t);
            }
            Text::Utf16(t) => {
                // The units are aligned, by a byte of padding if need be.
                let length = t.len() as u64 * 2;
                let head = (64 - (length | 1).leading_zeros()).div_ceil(7) as usize;
                if (self.out.len() + 1 + head) % 2 == 1 {
                    self.out.push(0);
                }
                self.out.push(b'c');
                self.int(length);
                t.iter()
                    .for_each(|u| self.out.extend_from_slice(&u.to_le_bytes()));
            }
        }
    }
    fn bigint(&mut self, value: Value) {
        let int = opon_vm::bigint::int(value);
        let bytes = int.limbs.len() * 8;
        self.int((bytes as u64) << 1 | int.negative as u64);
        int.limbs
            .iter()
            .for_each(|limb| self.out.extend_from_slice(&limb.to_le_bytes()));
    }
}

/// Throws what `_getDataCloneError` makes.
fn refuse<T>(rt: &mut Runtime, this: Object, what: Value) -> Result<T> {
    let text = match what.as_object() {
        Some(o) if o.is_callable() => {
            let text = rt.key("toString");
            let text = rt.invoke(what, text, &[])?;
            rt.to_string(text)?.to_rust_string()
        }
        _ => crate::errors::display(rt, what),
    };
    let message = rt.string_value(&format!("{text} could not be cloned."));
    let error = call_method(rt, this, "_getDataCloneError", &[message])?;
    rt.throw(error)
}

fn write_value(rt: &mut Runtime, this: Object, mut w: Data<Writer>, value: Value) -> Result<()> {
    match value {
        Value::UNDEFINED => w.out.push(b'_'),
        Value::NULL => w.out.push(b'0'),
        Value::TRUE => w.out.push(b'T'),
        Value::FALSE => w.out.push(b'F'),
        _ if value.is_number() => {
            let n = value.as_number();
            // Small integers of V8 have 31 bits, or 32 without compression.
            if n as i32 as f64 == n && !(n == 0.0 && n.is_sign_negative()) {
                let n = n as i32;
                w.out.push(b'I');
                w.int(((n << 1) ^ (n >> 31)) as u32 as u64);
            } else {
                w.out.push(b'N');
                w.double(n);
            }
        }
        _ if value.is_bigint() => {
            w.out.push(b'Z');
            w.bigint(value);
        }
        _ => match (value.as_string(), value.as_object()) {
            (Some(s), _) => w.string(s),
            (_, Some(o)) => return write_object(rt, this, w, o),
            _ => return refuse(rt, this, value),
        },
    }
    Ok(())
}

fn write_object(rt: &mut Runtime, this: Object, mut w: Data<Writer>, o: Object) -> Result<()> {
    rt.check_stack()?;
    // The buffer of a view comes before it.
    if matches!(o.kind(), Kind::TypedArray | Kind::DataView)
        && !w.ids.contains_key(&o.addr())
        && !w.views_are_host_objects
    {
        let view = typed_array::view(o)
            .or(typed_array::data_view(o))
            .expect("the kind says so");
        let buffer = view.buffer;
        write_object(rt, this, w, buffer)?;
    }
    if let Some(&id) = w.ids.get(&o.addr()) {
        w.out.push(b'^');
        w.int(id as u64);
        return Ok(());
    }
    let id = w.ids.len() as u32;
    w.ids.insert(o.addr(), id);
    w.held.push(o.into());
    match o.kind() {
        Kind::Object | Kind::Arguments | Kind::Global => {
            w.out.push(b'o');
            let count = write_properties(rt, this, w, o, false)?;
            w.out.push(b'{');
            w.int(count);
        }
        Kind::Array => write_array(rt, this, w, o)?,
        Kind::Date => {
            let time = o.data::<DateData>().expect("the kind says so").time;
            w.out.push(b'D');
            w.double(time);
        }
        Kind::Boolean => {
            let is_true = rt.primitive_value(o) == Value::TRUE;
            w.out.push(if is_true { b'y' } else { b'x' });
        }
        Kind::Number => {
            let n = rt.primitive_value(o).as_number();
            w.out.push(b'n');
            w.double(n);
        }
        Kind::BigIntObject => {
            let value = rt.primitive_value(o);
            w.out.push(b'z');
            w.bigint(value);
        }
        Kind::StringObject => {
            let s = rt.primitive_value(o).as_string().expect("holds a string");
            w.out.push(b's');
            w.string(s);
        }
        Kind::RegExp => {
            let [source, flags] = ["source", "flags"].map(|name| rt.get_str(o, name));
            let (source, flags) = (
                rt.to_string(source?)?,
                rt.to_string(flags?)?.to_rust_string(),
            );
            w.out.push(b'R');
            w.string(source);
            let bits = flags
                .chars()
                .map(|c| "gimyusdlv".find(c).map_or(0, |i| 1 << i))
                .sum::<u64>();
            w.int(bits);
        }
        Kind::Map | Kind::Set => {
            let is_map = o.kind() == Kind::Map;
            let entries =
                opon_vm::builtins::collections::contents(rt, o).expect("the kind says so");
            w.out.push(if is_map { b';' } else { b'\'' });
            for &entry in entries.iter() {
                write_value(rt, this, w, entry)?;
            }
            w.out.push(if is_map { b':' } else { b',' });
            w.int(entries.len() as u64);
        }
        Kind::ArrayBuffer => {
            if let Some(&(_, id)) = w.transferred.iter().find(|t| t.0 == o.into()) {
                w.out.push(b't');
                w.int(id as u64);
                return Ok(());
            }
            let buffer = o.data::<BufferData>().expect("the kind says so");
            if buffer.is_detached() {
                let message =
                    rt.string_value("An ArrayBuffer is detached and could not be cloned.");
                let error = call_method(rt, this, "_getDataCloneError", &[message])?;
                return rt.throw(error);
            }
            let bytes = slice_of(o.into()).expect("a buffer");
            match buffer.max_len() {
                Some(max) => {
                    w.out.push(b'~');
                    w.int(bytes.len() as u64);
                    w.int(max as u64);
                }
                None => {
                    w.out.push(b'B');
                    w.int(bytes.len() as u64);
                }
            }
            w.out.extend_from_slice(bytes);
        }
        Kind::SharedArrayBuffer => {
            let id = call_method(rt, this, "_getSharedArrayBufferId", &[o.into()])?;
            let id = rt.to_uint32(id)?;
            w.out.push(b'u');
            w.int(id as u64);
        }
        Kind::TypedArray | Kind::DataView if !w.views_are_host_objects => {
            let (tag, view) = match typed_array::view(o) {
                Some(view) => (view_tag(view.element), view),
                None => (b'?', typed_array::data_view(o).expect("the kind says so")),
            };
            let length = view.current_length().unwrap_or(0) * view.element.size();
            let follows = view.fixed_length.is_none();
            let is_resizable = typed_array::is_resizable(view.buffer);
            w.out.push(b'V');
            w.out.push(tag);
            w.int(view.offset as u64);
            w.int(length as u64);
            w.int(follows as u64 | (is_resizable as u64) << 1);
        }
        Kind::Error => write_error(rt, this, w, o)?,
        Kind::TypedArray | Kind::DataView | Kind::Native => {
            w.out.push(b'\\');
            let key = rt.key("_writeHostObject");
            let write = rt.get(this, key)?;
            if !opon_vm::function::is_callable(write) {
                return refuse(rt, this, o.into());
            }
            rt.call(write, this.into(), &[o.into()])?;
        }
        _ => return refuse(rt, this, o.into()),
    }
    Ok(())
}

/// Own enumerable properties. Returns how many there were.
fn write_properties(
    rt: &mut Runtime,
    this: Object,
    mut w: Data<Writer>,
    o: Object,
    named: bool,
) -> Result<u64> {
    let mut count = 0;
    for &key in rt.own_keys(o, KeyFilter::Strings)?.iter() {
        let property = rt.to_property_key(key)?;
        if named && property.is_index() {
            continue;
        }
        // One may be gone by now: getters run in between.
        if !rt
            .get_own_property(o, property)?
            .is_some_and(|p| p.is_enumerable())
        {
            continue;
        }
        let value = rt.get(o, property)?;
        match property.as_index() {
            Some(i) => write_value(rt, this, w, i.into())?,
            None => w.string(key.as_string().expect("asked for strings")),
        }
        write_value(rt, this, w, value)?;
        count += 1;
    }
    Ok(count)
}

fn write_array(rt: &mut Runtime, this: Object, mut w: Data<Writer>, o: Object) -> Result<()> {
    let length = o.array_length();
    let is_dense = !o.is_sparse()
        && o.elements().len() == length as usize
        && o.elements().iter().all(|v| !v.is_empty());
    if is_dense {
        w.out.push(b'A');
        w.int(length as u64);
        for i in 0..length {
            let value = rt.get_index(o, i as u64)?;
            write_value(rt, this, w, value)?;
        }
        let count = write_properties(rt, this, w, o, true)?;
        w.out.push(b'$');
        w.int(count);
    } else {
        w.out.push(b'a');
        w.int(length as u64);
        let count = write_properties(rt, this, w, o, false)?;
        w.out.push(b'@');
        w.int(count);
    }
    w.int(length as u64);
    Ok(())
}

const ERRORS: [(u8, ErrorKind); 6] = [
    (b'E', ErrorKind::Eval),
    (b'R', ErrorKind::Range),
    (b'F', ErrorKind::Reference),
    (b'S', ErrorKind::Syntax),
    (b'T', ErrorKind::Type),
    (b'U', ErrorKind::Uri),
];

fn write_error(rt: &mut Runtime, this: Object, mut w: Data<Writer>, o: Object) -> Result<()> {
    w.out.push(b'r');
    let name = rt.get(o, rt.names.name)?;
    let name = rt.to_string(name)?.to_rust_string();
    if let Some((tag, _)) = ERRORS.iter().find(|(_, kind)| kind.name() == name) {
        w.out.push(*tag);
    }
    let own_data = |rt: &mut Runtime, key| {
        Ok(rt
            .get_own_property(o, key)?
            .filter(|p| p.accessor().is_none()))
    };
    if let Some(message) = own_data(rt, rt.names.message)? {
        let message = rt.to_string(message.value)?;
        w.out.push(b'm');
        w.string(message);
    }
    if let Some(cause) = own_data(rt, rt.names.cause)? {
        w.out.push(b'c');
        write_value(rt, this, w, cause.value)?;
    }
    if let Some(stack) = rt.get(o, rt.names.stack)?.as_string() {
        w.out.push(b's');
        w.string(stack);
    }
    w.out.push(b'.');
    Ok(())
}

// ---------------------------------------------------------------------------
// Reading

struct Reader {
    /// The buffer it was made with.
    source: Value,
    at: usize,
    version: u32,
    objects: Vec<Value>,
    transferred: Vec<(u32, Value)>,
}
impl NativeData for Reader {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.source);
        marker.values(&self.objects);
        self.transferred.iter().for_each(|t| marker.value(t.1));
    }
}

fn new_deserializer(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Deserializer")?;
    if !matches!(args.get(0).kind(), Some(Kind::TypedArray | Kind::DataView)) {
        let message = "buffer must be a TypedArray or a DataView";
        return crate::support::throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_TYPE", message);
    }
    let proto = new_target_prototype(rt, args)?;
    let reader = Reader {
        source: args.get(0),
        at: 0,
        version: 0,
        objects: Vec::new(),
        transferred: Vec::new(),
    };
    let object = rt.new_native(Some(proto), reader);
    set(rt, object, "buffer", args.get(0));
    Ok(object.into())
}
fn reader(rt: &mut Runtime, args: &Args) -> Result<(Object, Data<Reader>)> {
    match args
        .this
        .as_object()
        .and_then(|o| Some((o, o.data::<Reader>()?)))
    {
        Some(found) => Ok(found),
        None => rt.throw_type("Illegal invocation"),
    }
}

const READER: &[(&str, NativeFn)] = &[
    ("readHeader", |rt, args| {
        let mut r = reader(rt, args)?.1;
        if r.peek() == Some(0xFF) {
            r.at += 1;
            r.version = r.int().unwrap_or(u64::MAX) as u32;
            if r.version > VERSION {
                return throw_plain(
                    rt,
                    "Unable to deserialize cloned data due to invalid or unsupported version.",
                );
            }
        }
        Ok(true.into())
    }),
    ("readValue", |rt, args| {
        let (this, r) = reader(rt, args)?;
        read_value(rt, this, r)
    }),
    ("getWireFormatVersion", |rt, args| {
        Ok(reader(rt, args)?.1.version.into())
    }),
    ("transferArrayBuffer", |rt, args| {
        let id = rt.to_uint32(args.get(0))?;
        let buffer = object_arg(rt, args, 1)?;
        if !typed_array::is_buffer(buffer) {
            let message = "arrayBuffer must be an ArrayBuffer or SharedArrayBuffer";
            return crate::support::throw_code(
                rt,
                ErrorKind::Type,
                "ERR_INVALID_ARG_TYPE",
                message,
            );
        }
        reader(rt, args)?.1.transferred.push((id, buffer.into()));
        Ok(Value::UNDEFINED)
    }),
    ("readUint32", |rt, args| match reader(rt, args)?.1.int() {
        Some(n) => Ok((n as u32).into()),
        None => throw_plain(rt, "ReadUint32() failed"),
    }),
    ("readUint64", |rt, args| match reader(rt, args)?.1.int() {
        Some(n) => Ok(rt
            .new_array_from(&[((n >> 32) as u32).into(), (n as u32).into()])
            .into()),
        None => throw_plain(rt, "ReadUint64() failed"),
    }),
    ("readDouble", |rt, args| {
        match reader(rt, args)?.1.double() {
            Some(n) => Ok(Value::number(n)),
            None => throw_plain(rt, "ReadDouble() failed"),
        }
    }),
    // Returns where the bytes begin.
    ("_readRawBytes", |rt, args| {
        let mut r = reader(rt, args)?.1;
        let count = rt.to_number(args.get(0))? as usize;
        let at = r.at;
        match r.take(count) {
            Some(_) => Ok(at.into()),
            None => throw_plain(rt, "ReadRawBytes() failed"),
        }
    }),
];

impl Reader {
    fn bytes(&self) -> &'static [u8] {
        slice_of(self.source).map_or(&[], |b| b)
    }
    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.at).copied()
    }
    fn take(&mut self, count: usize) -> Option<&'static [u8]> {
        let bytes = self.bytes().get(self.at..self.at.checked_add(count)?)?;
        self.at += count;
        Some(bytes)
    }
    /// The next tag, past padding.
    fn tag(&mut self) -> Option<u8> {
        loop {
            let tag = self.take(1)?[0];
            if tag != 0 {
                return Some(tag);
            }
        }
    }
    fn int(&mut self) -> Option<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.take(1)?[0];
            n |= ((byte & 0x7F) as u64) << shift;
            if byte < 0x80 {
                return Some(n);
            }
        }
        None
    }
    fn double(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn string(&mut self, rt: &mut Runtime, tag: u8) -> Option<JsString> {
        let length = self.int()? as usize;
        let bytes = self.take(length)?;
        Some(match tag {
            b'"' => rt.new_latin1(bytes),
            b'c' => {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect();
                rt.new_utf16(&units)
            }
            b'S' => crate::encoding::decode_utf8(rt, bytes),
            _ => return None,
        })
    }
    fn any_string(&mut self, rt: &mut Runtime) -> Option<JsString> {
        let tag = self.tag()?;
        self.string(rt, tag)
    }
    fn bigint(&mut self, rt: &mut Runtime) -> Option<Value> {
        let head = self.int()?;
        let bytes = self.take((head >> 1) as usize)?;
        let digits: String = bytes.iter().rev().map(|b| format!("{b:02x}")).collect();
        let value = opon_num_from_hex(head & 1 != 0, &digits)?;
        Some(opon_vm::bigint::from_owned(rt, &value))
    }
}
fn opon_num_from_hex(negative: bool, digits: &str) -> Option<opon_vm::num::BigInt> {
    let digits = if digits.is_empty() { "0" } else { digits };
    opon_vm::num::from_digits(negative, digits.as_bytes(), 16).ok()
}

#[cold]
fn damaged<T>(rt: &mut Runtime) -> Result<T> {
    throw_plain(rt, "Unable to deserialize cloned data.")
}

fn read_value(rt: &mut Runtime, this: Object, mut r: Data<Reader>) -> Result {
    let value = read_plain(rt, this, r)?;
    // A view follows its buffer.
    if value.as_object().is_some_and(typed_array::is_buffer) && r.peek() == Some(b'V') {
        r.at += 1;
        return read_view(rt, r, value.as_object().expect("just seen"));
    }
    Ok(value)
}

macro_rules! some {
    ($rt:expr, $e:expr) => {
        match $e {
            Some(value) => value,
            None => return damaged($rt),
        }
    };
}

fn add(mut r: Data<Reader>, o: Object) -> Object {
    r.objects.push(o.into());
    o
}

fn read_plain(rt: &mut Runtime, this: Object, mut r: Data<Reader>) -> Result {
    rt.check_stack()?;
    let tag = some!(rt, r.tag());
    Ok(match tag {
        b'_' => Value::UNDEFINED,
        b'0' => Value::NULL,
        b'T' => Value::TRUE,
        b'F' => Value::FALSE,
        // Before a value: the number of objects so far, which nobody needs.
        b'?' => {
            some!(rt, r.int());
            return read_plain(rt, this, r);
        }
        b'I' => {
            let n = some!(rt, r.int()) as u32;
            Value::int((n >> 1) as i32 ^ -((n & 1) as i32))
        }
        b'U' => (some!(rt, r.int()) as u32).into(),
        b'N' => Value::number(some!(rt, r.double())),
        b'Z' => some!(rt, r.bigint(rt)),
        b'"' | b'c' | b'S' => some!(rt, r.string(rt, tag)).into(),
        b'^' => {
            let id = some!(rt, r.int()) as usize;
            some!(rt, r.objects.get(id).copied())
        }
        b'o' => {
            let object = rt.new_object();
            add(r, object);
            let count = read_properties(rt, this, r, object, b'{')?;
            if some!(rt, r.int()) != count {
                return damaged(rt);
            }
            object.into()
        }
        b'A' => {
            let length = some!(rt, r.int());
            if length > (r.bytes().len() - r.at) as u64 {
                return damaged(rt);
            }
            let array = rt.new_array();
            add(r, array);
            for i in 0..length {
                if r.peek() == Some(b'-') {
                    r.at += 1;
                    rt.set(array, rt.names.length, ((i + 1) as f64).into())?;
                    continue;
                }
                let value = read_value(rt, this, r)?;
                if i == array.array_length() as u64 && array.elements().len() as u64 == i {
                    push(rt, array, value);
                } else {
                    rt.set_index(array, i, value)?;
                }
            }
            let count = read_properties(rt, this, r, array, b'$')?;
            if some!(rt, r.int()) != count || some!(rt, r.int()) != length {
                return damaged(rt);
            }
            array.into()
        }
        b'a' => {
            let length = some!(rt, r.int());
            let array = rt.new_array();
            add(r, array);
            rt.set(array, rt.names.length, (length as f64).into())?;
            let count = read_properties(rt, this, r, array, b'@')?;
            if some!(rt, r.int()) != count || some!(rt, r.int()) != length {
                return damaged(rt);
            }
            array.into()
        }
        b'D' => {
            let time = some!(rt, r.double());
            let date = rt.new_date(time);
            add(r, date).into()
        }
        b'y' | b'x' => wrapped(rt, r, (tag == b'y').into())?,
        b'n' => {
            let n = some!(rt, r.double());
            wrapped(rt, r, Value::number(n))?
        }
        b'z' => {
            let n = some!(rt, r.bigint(rt));
            wrapped(rt, r, n)?
        }
        b's' => {
            let s = some!(rt, r.any_string(rt));
            wrapped(rt, r, s.into())?
        }
        b'R' => {
            let source = some!(rt, r.any_string(rt));
            let bits = some!(rt, r.int());
            let flags: String = "gimyusdlv"
                .chars()
                .enumerate()
                .filter(|(i, _)| bits >> i & 1 != 0)
                .map(|(_, c)| c)
                .collect();
            let flags = rt.string_value(&flags);
            let regexp = opon_vm::builtins::regexp::create(rt, source.into(), flags)?;
            add(r, regexp).into()
        }
        b';' | b'\'' => {
            let is_map = tag == b';';
            let object =
                crate::support::construct_global(rt, if is_map { "Map" } else { "Set" }, &[])?;
            add(r, object);
            let mut count = 0;
            loop {
                while r.peek() == Some(0) {
                    r.at += 1;
                }
                if r.peek() == Some(if is_map { b':' } else { b',' }) {
                    r.at += 1;
                    break;
                }
                let key = read_value(rt, this, r)?;
                count += 1;
                if is_map {
                    let value = read_value(rt, this, r)?;
                    count += 1;
                    call_method(rt, object, "set", &[key, value])?;
                } else {
                    call_method(rt, object, "add", &[key])?;
                }
            }
            if some!(rt, r.int()) != count {
                return damaged(rt);
            }
            object.into()
        }
        b'B' | b'~' => {
            let length = some!(rt, r.int()) as usize;
            let max = if tag == b'~' {
                Some(some!(rt, r.int()) as usize)
            } else {
                None
            };
            let bytes = some!(rt, r.take(length));
            let buffer = match max {
                None => rt.new_array_buffer(bytes)?,
                Some(max) if max >= length => {
                    let storage = rt.new_storage(length, max)?;
                    // SAFETY: fresh storage with room for the bytes.
                    unsafe {
                        storage
                            .ptr()
                            .copy_from_nonoverlapping(bytes.as_ptr(), length)
                    };
                    let proto = rt.intrinsic(Intrinsic::ArrayBufferPrototype);
                    let data =
                        BufferData::new(typed_array::Bytes::Owned(storage), Some(max), false);
                    rt.new_buffer_object(Some(proto), data)
                }
                Some(_) => return damaged(rt),
            };
            add(r, buffer).into()
        }
        b't' | b'u' => {
            let id = some!(rt, r.int()) as u32;
            let buffer = r
                .transferred
                .iter()
                .find(|t| t.0 == id)
                .and_then(|t| t.1.as_object());
            let buffer = buffer.filter(|b| (tag == b'u') == b.data::<SharedBufferData>().is_some());
            add(r, some!(rt, buffer)).into()
        }
        b'r' => read_error(rt, this, r)?,
        b'\\' => {
            // Its number is taken before it is read.
            let index = r.objects.len();
            r.objects.push(Value::UNDEFINED);
            let key = rt.key("_readHostObject");
            let read = rt.get(this, key)?;
            if !opon_vm::function::is_callable(read) {
                return damaged(rt);
            }
            let object = rt.call(read, this.into(), &[])?;
            if !object.is_object() {
                return rt.throw_type("readHostObject must return an object");
            }
            r.objects[index] = object;
            object
        }
        _ => return damaged(rt),
    })
}

fn wrapped(rt: &mut Runtime, r: Data<Reader>, value: Value) -> Result {
    let object = rt.to_object(value)?;
    Ok(add(r, object).into())
}

/// Keys and values up to a tag. Returns how many.
fn read_properties(
    rt: &mut Runtime,
    this: Object,
    mut r: Data<Reader>,
    o: Object,
    end: u8,
) -> Result<u64> {
    let mut count = 0;
    loop {
        while r.peek() == Some(0) {
            r.at += 1;
        }
        if r.peek() == Some(end) {
            r.at += 1;
            return Ok(count);
        }
        let key = read_value(rt, this, r)?;
        if !key.is_string() && !key.is_number() {
            return damaged(rt);
        }
        let key = rt.to_property_key(key)?;
        let value = read_value(rt, this, r)?;
        rt.create_data(o, key, value)?;
        count += 1;
    }
}

fn read_view(rt: &mut Runtime, mut r: Data<Reader>, buffer: Object) -> Result {
    let tag = some!(rt, r.take(1))[0];
    let offset = some!(rt, r.int()) as usize;
    let length = some!(rt, r.int()) as usize;
    let flags = if r.version >= 14 || r.version == 0 {
        some!(rt, r.int())
    } else {
        0
    };
    let available = typed_array::buffer_bytes(buffer).1;
    if offset > available || length > available - offset {
        return damaged(rt);
    }
    let element = Element::ALL.iter().copied().find(|e| view_tag(*e) == tag);
    let size = element.map_or(1, |e| e.size());
    if !offset.is_multiple_of(size) || !length.is_multiple_of(size) {
        return damaged(rt);
    }
    let fixed = (flags & 1 == 0).then_some(length / size);
    let view = match element {
        Some(element) => {
            let proto = rt.intrinsic(element.prototype());
            rt.new_typed_array(proto, element, buffer, offset, fixed)
        }
        None if tag == b'?' => {
            let proto = rt.intrinsic(Intrinsic::DataViewPrototype);
            rt.new_data_view(proto, buffer, offset, fixed)
        }
        None => return damaged(rt),
    };
    Ok(add(r, view).into())
}

fn read_error(rt: &mut Runtime, this: Object, mut r: Data<Reader>) -> Result {
    let index = r.objects.len();
    r.objects.push(Value::UNDEFINED);
    let mut kind = ErrorKind::Error;
    let mut parts = List::from_slice(rt, &[Value::EMPTY; 3]);
    loop {
        match some!(rt, r.tag()) {
            b'.' => break,
            b'm' => parts[0] = some!(rt, r.any_string(rt)).into(),
            b's' => parts[1] = some!(rt, r.any_string(rt)).into(),
            b'c' => parts[2] = read_value(rt, this, r)?,
            tag => match ERRORS.iter().find(|e| e.0 == tag) {
                Some(found) => kind = found.1,
                None => return damaged(rt),
            },
        }
    }
    let proto = rt.intrinsic(kind.prototype());
    let error = rt.new_error_object(Some(proto));
    for (key, value) in [(rt.names.message, parts[0]), (rt.names.cause, parts[2])] {
        if !value.is_empty() {
            rt.put_own(error, key, value, attr::HIDDEN);
        }
    }
    let mut data = error.data::<ErrorData>().expect("just made");
    data.text = Some(if parts[1].is_empty() {
        Value::UNDEFINED
    } else {
        parts[1]
    });
    r.objects[index] = error.into();
    Ok(error.into())
}
