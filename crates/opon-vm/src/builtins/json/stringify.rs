//! `JSON.stringify`.
//!
//! Plain objects and arrays are written straight from their slots. What that
//! needs to know about a shape (that nothing on the way has a `toJSON`, and
//! the quoted names) is worked out once and kept.

use super::{RawJson, Unit};
use crate::cell::{Kind, flag};
use crate::function::{Args, is_callable};
use crate::object::{List, Object, empty_elements};
use crate::runtime::{Result, Runtime};
use crate::shape::{Shape, attr};
use crate::string::{JsString, MAX_LENGTH, Text};
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;
use opon_num::format::NumberBuffer;

pub(crate) fn stringify(rt: &mut Runtime, args: &Args) -> Result {
    let (replacer, space) = (args.get(1), args.get(2));
    let mut writer = Writer {
        out: Buffer::default(),
        number: NumberBuffer::new(),
        replacer: Value::UNDEFINED,
        names: None,
        gap: rt.empty_string(),
        stack: List::new(rt),
        shapes: [ShapeInfo::default(); SHAPES],
        properties: Vec::new(),
        quoted: Vec::new(),
        generation: 0,
        collections: rt.heap.collections,
        array_epoch: None,
    };
    if is_callable(replacer) {
        writer.replacer = replacer;
    } else if let Some(list) = replacer.as_object()
        && rt.is_array(replacer)?
    {
        writer.names = Some(property_list(rt, list)?);
    }
    writer.gap = gap(rt, space)?;

    let value = args.get(0);
    let mut holder = Value::UNDEFINED;
    if !writer.replacer.is_undefined() {
        let o = rt.new_object();
        rt.add_slot(o, rt.names.empty, value, attr::ALL);
        holder = o.into();
    }
    if !writer.property(rt, value, rt.names.empty, holder)? {
        return Ok(Value::UNDEFINED);
    }
    writer.check_length(rt)?;
    rt.work(writer.out.len())?;
    crate::heap::keep_alive(writer.gap);
    Ok(match writer.out {
        Buffer {
            is_wide: false,
            narrow,
            ..
        } => rt.new_latin1(&narrow),
        Buffer { wide, .. } => rt.new_utf16(&wide),
    }
    .into())
}

/// The property names an array as replacer lets through, without duplicates.
fn property_list(rt: &mut Runtime, list: Object) -> Result<List> {
    let mut names = List::new(rt);
    let mut seen = std::collections::HashSet::new();
    for i in 0..rt.length_of(list)? {
        let item = rt.get_index(list, i)?;
        let is_name = item.is_string()
            || item.is_number()
            || item
                .as_object()
                .is_some_and(|o| matches!(o.kind(), Kind::Number | Kind::StringObject));
        if is_name {
            let name = rt.to_string(item)?;
            // Interned, so that the list keeps the key in the set alive.
            let name = rt.intern(name);
            if seen.insert(name) {
                names.push(rt, name.into());
            }
        }
    }
    Ok(names)
}

/// The indentation: at most ten units.
fn gap(rt: &mut Runtime, space: Value) -> Result<JsString> {
    let space = match space.as_object().map(Object::kind) {
        Some(Kind::Number) => rt.to_number(space)?.into(),
        Some(Kind::StringObject) => rt.to_string(space)?.into(),
        _ => space,
    };
    if space.is_number() {
        let n = rt.to_integer(space)?.clamp(0.0, 10.0) as usize;
        return Ok(rt.new_latin1(&b"          "[..n]));
    }
    Ok(match space.as_string() {
        Some(s) => rt.substring(s, 0, s.len().min(10)),
        None => rt.empty_string(),
    })
}

/// The text so far, in Latin-1 until something needs more.
#[derive(Default)]
struct Buffer {
    narrow: Vec<u8>,
    wide: Vec<u16>,
    is_wide: bool,
}

impl Buffer {
    #[inline(always)]
    fn len(&self) -> usize {
        if self.is_wide {
            self.wide.len()
        } else {
            self.narrow.len()
        }
    }
    #[inline(always)]
    fn truncate(&mut self, len: usize) {
        if self.is_wide {
            self.wide.truncate(len)
        } else {
            self.narrow.truncate(len)
        }
    }
    #[inline(always)]
    fn byte(&mut self, b: u8) {
        if self.is_wide {
            self.wide.push(b as u16)
        } else {
            self.narrow.push(b)
        }
    }
    #[inline(always)]
    fn bytes(&mut self, bytes: &[u8]) {
        if self.is_wide {
            self.wide.extend(bytes.iter().map(|&b| b as u16));
        } else {
            self.narrow.extend_from_slice(bytes);
        }
    }
    #[cold]
    fn widen(&mut self) {
        if !self.is_wide {
            self.wide.reserve(self.narrow.len() * 2);
            self.wide.extend(self.narrow.iter().map(|&b| b as u16));
            self.narrow = Vec::new();
            self.is_wide = true;
        }
    }
    fn text(&mut self, text: Text) {
        match text {
            Text::Latin1(t) => self.bytes(t),
            Text::Utf16(t) => {
                self.widen();
                self.wide.extend_from_slice(t);
            }
        }
    }

    /// `QuoteJSONString`
    #[inline]
    fn quote(&mut self, text: Text) {
        self.byte(b'"');
        match text {
            Text::Latin1(t) => {
                if !self.is_wide {
                    self.narrow.reserve(t.len() + 2);
                }
                let mut start = 0;
                loop {
                    let end = u8::find_special(t, start);
                    self.bytes(&t[start..end]);
                    if end == t.len() {
                        break;
                    }
                    start = self.escape_some(t, end);
                }
            }
            Text::Utf16(t) => self.quote_wide(t),
        }
        self.byte(b'"');
    }

    fn quote_wide(&mut self, t: &[u16]) {
        self.widen();
        for (i, &unit) in t.iter().enumerate() {
            let is_lone = match unit {
                0xD800..0xDC00 => !matches!(t.get(i + 1), Some(0xDC00..0xE000)),
                0xDC00..0xE000 => i == 0 || !matches!(t[i - 1], 0xD800..0xDC00),
                _ => false,
            };
            if is_lone || super::is_special(unit as u32) {
                self.escape(unit);
            } else {
                self.wide.push(unit);
            }
        }
    }

    /// Writes text from a character that needs an escape up to a stretch
    /// without any. Returns where it stopped.
    fn escape_some(&mut self, t: &[u8], from: usize) -> usize {
        const STEP: usize = 16;
        let mut at = from;
        for chunk in t[from..].chunks(STEP) {
            let mut out = [0; 6 * STEP];
            let mut len = 0;
            for &c in chunk {
                let escape = ESCAPES[c as usize];
                if escape == 0 {
                    out[len] = c;
                    len += 1;
                } else if escape == b'u' {
                    out[len..len + 6].copy_from_slice(&unicode_escape(c as u16));
                    len += 6;
                } else {
                    out[len] = b'\\';
                    out[len + 1] = escape;
                    len += 2;
                }
            }
            self.bytes(&out[..len]);
            at += chunk.len();
            if len == chunk.len() {
                break;
            }
        }
        at
    }

    fn escape(&mut self, unit: u16) {
        match u8::try_from(unit).map_or(b'u', |c| ESCAPES[c as usize]) {
            b'u' => self.bytes(&unicode_escape(unit)),
            letter => self.bytes(&[b'\\', letter]),
        }
    }
}

/// What follows the backslash of a character's escape: zero for those that
/// need none and `u` for those without a short one.
const ESCAPES: [u8; 256] = {
    let mut table = [0; 256];
    let mut c = 0;
    while c < 0x20 {
        table[c] = b'u';
        c += 1;
    }
    table[0x08] = b'b';
    table[0x09] = b't';
    table[0x0A] = b'n';
    table[0x0C] = b'f';
    table[0x0D] = b'r';
    table[b'"' as usize] = b'"';
    table[b'\\' as usize] = b'\\';
    table
};

fn unicode_escape(unit: u16) -> [u8; 6] {
    let digit = |shift: u32| b"0123456789abcdef"[(unit >> shift & 15) as usize];
    [b'\\', b'u', digit(12), digit(8), digit(4), digit(0)]
}

const SHAPES: usize = 64;
/// When more than this is remembered, everything is forgotten.
const MAX_QUOTED: usize = 1 << 16;

/// What is known of a shape whose objects can be written directly.
#[derive(Clone, Copy, Default)]
struct ShapeInfo {
    /// Zero is no shape.
    id: u32,
    epoch: u32,
    /// Its part of `Writer::properties`.
    first: u32,
    count: u32,
    is_simple: bool,
}
#[derive(Clone, Copy)]
struct Property {
    slot: u32,
    /// Where the quoted name with its colon is.
    start: u32,
    end: u32,
}

struct Writer {
    out: Buffer,
    number: NumberBuffer,
    /// A function or undefined.
    replacer: Value,
    /// The property names to write, when an array was given.
    names: Option<List>,
    gap: JsString,
    /// The objects being written, outermost first.
    stack: List,

    shapes: [ShapeInfo; SHAPES],
    properties: Vec<Property>,
    quoted: Vec<u8>,
    /// Changes when the three fields above are cleared.
    generation: u32,
    /// Collections seen: after one, shape ids may mean something else.
    collections: u64,
    /// The prototype epoch in which arrays were found to have no `toJSON`.
    array_epoch: Option<u32>,
}

impl Writer {
    /// `SerializeJSONProperty`, for a value already read from `holder`.
    /// Returns false, having written nothing, when it is to be left out.
    #[inline]
    fn property(
        &mut self,
        rt: &mut Runtime,
        value: Value,
        key: PropertyKey,
        holder: Value,
    ) -> Result<bool> {
        if self.replacer.is_undefined() {
            if value.is_int() {
                self.out
                    .bytes(self.number.format_i32(value.as_int()).as_bytes());
                return Ok(true);
            }
            if let Some(s) = value.as_string() {
                self.out.quote(s.text());
                return Ok(true);
            }
        }
        self.property_slow(rt, value, key, holder)
    }

    fn property_slow(
        &mut self,
        rt: &mut Runtime,
        value: Value,
        key: PropertyKey,
        holder: Value,
    ) -> Result<bool> {
        let mut value = value;
        // Whether the object can be written from its slots.
        let mut simple = None;
        if let Some(o) = value.as_object() {
            simple = self.simple_shape(rt, o);
        }
        if simple.is_none() && (value.is_object() || value.is_bigint()) {
            let to_json = rt.get_v(value, rt.names.to_json)?;
            if is_callable(to_json) {
                let name = key.to_value(rt);
                value = rt.call(to_json, value, &[name])?;
            }
        }
        if !self.replacer.is_undefined() {
            let name = key.to_value(rt);
            value = rt.call(self.replacer, holder, &[name, value])?;
            simple = None;
        }
        if let Some(o) = value.as_object() {
            match o.kind() {
                Kind::Object | Kind::Array => {}
                Kind::Number => value = rt.to_number(value)?.into(),
                Kind::StringObject => value = rt.to_string(value)?.into(),
                Kind::Boolean | Kind::BigIntObject => value = rt.primitive_value(o),
                Kind::Native if o.data::<RawJson>().is_some() => {
                    let raw = rt.get_str(o, "rawJSON")?;
                    let raw = raw.as_string().expect("the object is frozen");
                    self.out.text(raw.text());
                    return Ok(true);
                }
                _ => {}
            }
        }
        if value.is_number() {
            let n = value.as_number();
            let text = if n.is_finite() {
                self.number.format(n)
            } else {
                "null"
            };
            self.out.bytes(text.as_bytes());
            return Ok(true);
        }
        match value {
            Value::NULL => self.out.bytes(b"null"),
            Value::TRUE => self.out.bytes(b"true"),
            Value::FALSE => self.out.bytes(b"false"),
            Value::UNDEFINED => return Ok(false),
            _ => {
                if let Some(s) = value.as_string() {
                    self.out.quote(s.text());
                    return Ok(true);
                }
                if value.is_bigint() {
                    return rt.throw_type("Do not know how to serialize a BigInt");
                }
                let Some(o) = value.as_object().filter(|o| !o.is_callable()) else {
                    return Ok(false);
                };
                self.enter(rt, o)?;
                match simple {
                    Some(Simple::Object(shape)) => self.simple_object(rt, o, shape)?,
                    Some(Simple::Array) => self.array(rt, o)?,
                    None if rt.is_array(value)? => self.array(rt, o)?,
                    None => {
                        let names = match self.names {
                            Some(names) => names,
                            None => rt.enumerable_own_names(o)?,
                        };
                        self.out.byte(b'{');
                        let is_empty = self.named_properties(rt, o, &names, true)?;
                        self.end(is_empty, b'}');
                    }
                }
                self.stack.pop();
                self.check_length(rt)?;
            }
        }
        Ok(true)
    }

    fn enter(&mut self, rt: &mut Runtime, o: Object) -> Result<()> {
        rt.check_stack()?;
        if self.stack.contains(&o.into()) {
            return rt.throw_type("Converting circular structure to JSON");
        }
        self.stack.push(rt, o.into());
        Ok(())
    }

    #[inline]
    fn check_length(&self, rt: &mut Runtime) -> Result<()> {
        if self.out.len() > MAX_LENGTH {
            return rt.throw_range("Invalid string length");
        }
        Ok(())
    }

    /// Starts a new line, if there is an indentation.
    #[inline(always)]
    fn new_line(&mut self, depth: usize) {
        if !self.gap.is_empty() {
            self.out.byte(b'\n');
            for _ in 0..depth {
                self.out.text(self.gap.text());
            }
        }
    }
    #[inline(always)]
    fn end(&mut self, is_empty: bool, bracket: u8) {
        if !is_empty {
            self.new_line(self.stack.len() - 1);
        }
        self.out.byte(bracket);
    }

    fn array(&mut self, rt: &mut Runtime, o: Object) -> Result<()> {
        self.out.byte(b'[');
        let length = rt.length_of(o)?;
        for i in 0..length {
            if i > 0 {
                self.out.byte(b',');
            }
            self.new_line(self.stack.len());
            let dense = if o.is_array_kind() {
                o.dense(i as u32)
            } else {
                None
            };
            if dense.is_none() {
                // Array-like objects can claim any length.
                rt.tick()?;
            }
            let value = match dense {
                Some(value) => value,
                None => rt.get_index(o, i)?,
            };
            // Lengths past the index range only come from proxies.
            let key = if i < PropertyKey::INDEX_END as u64 {
                PropertyKey::index(i as u32)
            } else {
                rt.index_key(i)
            };
            if !self.property(rt, value, key, o.into())? {
                self.out.bytes(b"null");
            }
            if self.out.len() > MAX_LENGTH {
                self.check_length(rt)?;
            }
        }
        self.end(length == 0, b']');
        Ok(())
    }

    /// Writes the properties called `names`. Returns whether the object is
    /// still empty.
    fn named_properties(
        &mut self,
        rt: &mut Runtime,
        o: Object,
        names: &[Value],
        is_empty: bool,
    ) -> Result<bool> {
        let mut is_empty = is_empty;
        for &name in names {
            let key = rt.to_property_key(name)?;
            let value = rt.get(o, key)?;
            let before = self.out.len();
            if !is_empty {
                self.out.byte(b',');
            }
            self.new_line(self.stack.len());
            self.out
                .quote(name.as_string().expect("names are strings").text());
            self.out.byte(b':');
            if !self.gap.is_empty() {
                self.out.byte(b' ');
            }
            if self.property(rt, value, key, o.into())? {
                is_empty = false;
            } else {
                self.out.truncate(before);
            }
        }
        Ok(is_empty)
    }

    // --- Plain objects ----------------------------------------------------------

    /// Whether user code cannot see how the object is written, up to the
    /// values it holds.
    #[inline]
    fn simple_shape(&mut self, rt: &mut Runtime, o: Object) -> Option<Simple> {
        if self.collections != rt.heap.collections {
            self.collections = rt.heap.collections;
            self.forget();
        }
        let shape = o.shape(rt);
        match o.kind() {
            Kind::Object if self.names.is_none() && o.elements_ptr() == empty_elements() => self
                .info(rt, shape)
                .is_simple
                .then_some(Simple::Object(shape)),
            Kind::Array if shape == rt.realm.array_shape => {
                if self.array_epoch != Some(rt.proto_epoch) {
                    if has_to_json(rt, shape) {
                        return None;
                    }
                    self.array_epoch = Some(rt.proto_epoch);
                }
                Some(Simple::Array)
            }
            _ => None,
        }
    }

    fn forget(&mut self) {
        self.shapes = [ShapeInfo::default(); SHAPES];
        self.properties.clear();
        self.quoted.clear();
        self.generation += 1;
    }

    #[inline(always)]
    fn info(&mut self, rt: &Runtime, shape: Shape) -> ShapeInfo {
        let info = self.shapes[shape.id() as usize % SHAPES];
        if info.id == shape.id() && info.epoch == rt.proto_epoch {
            return info;
        }
        self.learn(rt, shape)
    }

    #[inline(never)]
    fn learn(&mut self, rt: &Runtime, shape: Shape) -> ShapeInfo {
        if self.quoted.len() > MAX_QUOTED {
            self.forget();
        }
        let first = self.properties.len();
        let mut is_simple = !shape.is_dictionary() && !has_to_json(rt, shape);
        if is_simple {
            for (slot, entry) in shape.entries().iter().enumerate() {
                let Key::String(name) = entry.key.get() else {
                    continue;
                };
                if entry.attrs & attr::ENUMERABLE == 0 {
                    continue;
                }
                let start = self.quoted.len() as u32;
                let mut quoted = Buffer::default();
                quoted.quote(name.text());
                quoted.byte(b':');
                if entry.attrs & attr::ACCESSOR != 0 || quoted.is_wide {
                    is_simple = false;
                    break;
                }
                self.quoted.extend(quoted.narrow);
                let end = self.quoted.len() as u32;
                self.properties.push(Property {
                    slot: slot as u32,
                    start,
                    end,
                });
            }
        }
        let count = self.properties.len() - first;
        let info = ShapeInfo {
            id: shape.id(),
            epoch: rt.proto_epoch,
            first: first as u32,
            count: count as u32,
            is_simple,
        };
        self.shapes[shape.id() as usize % SHAPES] = info;
        info
    }

    fn simple_object(&mut self, rt: &mut Runtime, o: Object, shape: Shape) -> Result<()> {
        self.out.byte(b'{');
        let mut info = self.info(rt, shape);
        let mut generation = self.generation;
        let mut is_empty = true;
        for i in 0..info.count as usize {
            // Writing a value may have run user code, which may have changed
            // this object, or filled the memory for shapes.
            if o.shape_id() != shape.id() {
                return self.changed_object(rt, o, shape, i, is_empty);
            }
            if generation != self.generation {
                info = self.info(rt, shape);
                generation = self.generation;
                if !info.is_simple {
                    return self.changed_object(rt, o, shape, i, is_empty);
                }
            }
            let property = self.properties[info.first as usize + i];
            let value = o.slot(shape, property.slot as usize);
            let before = self.out.len();
            if !is_empty {
                self.out.byte(b',');
            }
            self.new_line(self.stack.len());
            let name = &self.quoted[property.start as usize..property.end as usize];
            self.out.bytes(name);
            if !self.gap.is_empty() {
                self.out.byte(b' ');
            }
            let key = shape.entries()[property.slot as usize].key;
            if self.property(rt, value, key, o.into())? {
                is_empty = false;
            } else {
                self.out.truncate(before);
            }
        }
        self.end(is_empty, b'}');
        crate::heap::keep_alive(shape);
        Ok(())
    }

    /// Goes on, from the `done`-th property, with an object that is not what
    /// it was. The names are still those it had in the beginning.
    #[cold]
    fn changed_object(
        &mut self,
        rt: &mut Runtime,
        o: Object,
        shape: Shape,
        done: usize,
        is_empty: bool,
    ) -> Result<()> {
        let mut names = List::new(rt);
        for i in 0..shape.count() {
            let entry = shape.entries()[i];
            if let Key::String(name) = entry.key.get()
                && entry.attrs & attr::ENUMERABLE != 0
            {
                names.push(rt, name.into());
            }
        }
        let is_empty = self.named_properties(rt, o, &names[done..], is_empty)?;
        self.end(is_empty, b'}');
        crate::heap::keep_alive(names);
        Ok(())
    }
}

enum Simple {
    Object(Shape),
    Array,
}

/// Whether objects of this shape may have a `toJSON`, as far as can be told
/// without running user code. The answer holds for one prototype epoch.
fn has_to_json(rt: &Runtime, shape: Shape) -> bool {
    let mut shape = shape;
    loop {
        if shape.lookup(rt.names.to_json).is_some() {
            return true;
        }
        let Some(proto) = shape.proto() else {
            return false;
        };
        // An array's own exotic property is only `length`.
        if proto.has_flag(flag::EXOTIC) && proto.kind() != Kind::Array {
            return true;
        }
        shape = proto.shape(rt);
    }
}
