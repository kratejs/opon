//! `JSON.parse`.
//!
//! The parser keeps its own stack, so nesting is limited only by memory. It
//! expects an object to look like the last one found in a similar place: as
//! long as that holds, keys are compared with the text and never hashed.

use super::{Unit, is_special};
use crate::convert::same_value;
use crate::error::ErrorKind;
use crate::object::{List, MAX_INLINE, Object};
use crate::runtime::{Result, Runtime};
use crate::shape::{Shape, attr};
use crate::string::{JsString, StringBuilder, Text};
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::cell::OnceCell;

/// What a reviver learns about the source of a value.
struct Node {
    /// The parsed value, as an index into `Records::values`.
    value: u32,
    kind: NodeKind,
}
enum NodeKind {
    Primitive {
        start: u32,
        end: u32,
    },
    Array(Vec<Node>),
    Object(
        Vec<(PropertyKey, Node)>,
        OnceCell<FxHashMap<PropertyKey, usize>>,
    ),
}

/// Text can be nested without limit, so nodes are taken apart in a loop.
impl Drop for Node {
    fn drop(&mut self) {
        fn take(node: &mut Node, to: &mut Vec<Node>) {
            match &mut node.kind {
                NodeKind::Primitive { .. } => {}
                NodeKind::Array(children) => to.append(children),
                NodeKind::Object(entries, _) => to.extend(entries.drain(..).map(|e| e.1)),
            }
        }
        let mut left = Vec::new();
        take(self, &mut left);
        while let Some(mut node) = left.pop() {
            take(&mut node, &mut left);
        }
    }
}

pub(super) struct Records {
    /// Every parsed value, and the keys of `NodeKind::Object`.
    values: List,
    /// Nodes of finished values whose container is not finished.
    nodes: Vec<Node>,
}

pub(super) fn parse(rt: &mut Runtime, source: JsString, records: Option<&mut Records>) -> Result {
    rt.work(source.len())?;
    match source.text() {
        Text::Latin1(text) => Parser {
            text,
            at: 0,
            scratch: Vec::new(),
        }
        .run(rt, records),
        Text::Utf16(text) => Parser {
            text,
            at: 0,
            scratch: Vec::new(),
        }
        .run(rt, records),
    }
}

/// A container whose end has not been seen.
struct Frame {
    is_object: bool,
    /// The container's first value and key in the stacks.
    values: u32,
    keys: u32,
    /// Which of the known shapes to expect here.
    slot: u8,
    /// All keys so far were those of the expected shape, which is the first
    /// thing in `keys`. They are not in `keys` themselves.
    expected: Option<Shape>,
    matched: u32,
    /// No key had an escape, so its text is its source.
    plain: bool,
}

const SHAPES: usize = 64;
/// Objects with more properties are made one property at a time.
const MAX_SHAPED: usize = 256;

struct Parser<'a, U> {
    text: &'a [U],
    at: usize,
    /// For strings with escapes; kept to be used again.
    scratch: Vec<U>,
}

impl<U: Unit> Parser<'_, U> {
    #[inline(always)]
    fn skip_space(&mut self) {
        while let Some(&c) = self.text.get(self.at)
            && c.code() <= 0x20
            && matches!(c.code(), 0x20 | 0x0A | 0x0D | 0x09)
        {
            self.at += 1;
        }
    }
    /// The next unit, or zero, which no valid text holds, at the end.
    #[inline(always)]
    fn peek(&self) -> u32 {
        self.text.get(self.at).map_or(0, |c| c.code())
    }

    fn run(&mut self, rt: &mut Runtime, mut records: Option<&mut Records>) -> Result {
        // Programs parse many short texts, which have few values.
        let room = (self.text.len() / 4).clamp(6, 62);
        let mut values = List::with_capacity(rt, room);
        let mut keys = List::with_capacity(rt, room);
        let mut frames: Vec<Frame> = Vec::new();
        // On the native stack, where the collector sees them.
        let mut shapes: [Option<Shape>; SHAPES] = [None; SHAPES];
        let mut slot = 0;
        'value: loop {
            self.skip_space();
            let start = self.at;
            let c = self.peek();
            let mut value = if c == b'"' as u32 {
                self.at += 1;
                self.string(rt)?.into()
            } else if c == b'{' as u32 || c == b'[' as u32 {
                self.at += 1;
                self.skip_space();
                let is_object = c == b'{' as u32;
                let end = if is_object { b'}' } else { b']' };
                if self.peek() != end as u32 {
                    let mut frame = Frame {
                        is_object,
                        values: values.len() as u32,
                        keys: keys.len() as u32,
                        slot,
                        expected: None,
                        matched: 0,
                        plain: true,
                    };
                    if is_object {
                        if records.is_none()
                            && let Some(shape) = shapes[slot as usize]
                        {
                            frame.expected = Some(shape);
                            keys.push(rt, Value::cell(shape.as_cell()));
                        }
                        slot = self.key(rt, &mut frame, &mut keys)?;
                    }
                    frames.push(frame);
                    continue 'value;
                }
                self.at += 1;
                if let Some(r) = &mut records {
                    let empty = if is_object {
                        NodeKind::Object(Vec::new(), OnceCell::new())
                    } else {
                        NodeKind::Array(Vec::new())
                    };
                    r.nodes.push(Node {
                        value: 0,
                        kind: empty,
                    });
                }
                if is_object {
                    rt.new_object().into()
                } else {
                    rt.new_array().into()
                }
            } else {
                self.scalar(rt, c)?
            };
            if let Some(r) = &mut records {
                let is_container = value.is_object();
                if !is_container {
                    let kind = NodeKind::Primitive {
                        start: start as u32,
                        end: self.at as u32,
                    };
                    r.nodes.push(Node { value: 0, kind });
                }
                r.nodes.last_mut().unwrap().value = r.values.len() as u32;
                r.values.push(rt, value);
            }
            // The value may be the last of any number of containers.
            loop {
                self.skip_space();
                let c = self.peek();
                let Some(frame) = frames.last_mut() else {
                    if self.at < self.text.len() {
                        return self.fail(rt);
                    }
                    return Ok(value);
                };
                values.push(rt, value);
                if c == b',' as u32 {
                    self.at += 1;
                    slot = if frame.is_object {
                        self.skip_space();
                        self.key(rt, frame, &mut keys)?
                    } else {
                        frame.slot
                    };
                    continue 'value;
                }
                if c != if frame.is_object { b'}' } else { b']' } as u32 {
                    return self.fail(rt);
                }
                self.at += 1;
                let frame = frames.pop().expect("there is a last one");
                let first = frame.values as usize;
                if let Some(r) = &mut records {
                    let children = r.nodes.split_off(r.nodes.len() - (values.len() - first));
                    let kind = if frame.is_object {
                        let mut entries = Vec::with_capacity(children.len());
                        for (node, &key) in children.into_iter().zip(&keys[frame.keys as usize..]) {
                            r.values.push(rt, key);
                            entries.push((PropertyKey(key.0), node));
                        }
                        NodeKind::Object(entries, OnceCell::new())
                    } else {
                        NodeKind::Array(children)
                    };
                    r.nodes.push(Node {
                        value: r.values.len() as u32,
                        kind,
                    });
                }
                value = if frame.is_object {
                    let known = &mut shapes[frame.slot as usize];
                    let object = finish_object(rt, &frame, &values[first..], &mut keys, known);
                    keys.truncate(frame.keys as usize);
                    object.into()
                } else {
                    rt.new_array_from(&values[first..]).into()
                };
                values.truncate(first);
                if let Some(r) = &mut records {
                    r.values.push(rt, value);
                }
                rt.check_memory()?;
            }
        }
    }

    /// Reads a key and its colon. Returns where the shapes of objects found
    /// under it are remembered.
    #[inline(always)]
    fn key(&mut self, rt: &mut Runtime, frame: &mut Frame, keys: &mut List) -> Result<u8> {
        if self.peek() != b'"' as u32 {
            return self.fail_key(rt);
        }
        self.at += 1;
        let key = 'key: {
            if let Some(shape) = frame.expected {
                let matched = frame.matched as usize;
                if matched < shape.count() {
                    let key = shape.entries()[matched].key;
                    if self.skip_text(key) {
                        frame.matched += 1;
                        break 'key key;
                    }
                }
                // From here on the keys are written down.
                frame.expected = None;
                for entry in &shape.entries()[..matched] {
                    keys.push(rt, Value(entry.key.0));
                }
            }
            let start = self.at;
            let end = U::find_special(self.text, start);
            let key = if self.text.get(end).is_some_and(|c| c.is(b'"')) {
                self.at = end + 1;
                rt.text_key(U::text(&self.text[start..end]))
            } else {
                frame.plain = false;
                let s = self.string(rt)?;
                rt.string_key(s)
            };
            keys.push(rt, Value(key.0));
            key
        };
        self.skip_space();
        if self.peek() != b':' as u32 {
            return self.fail(rt);
        }
        self.at += 1;
        Ok((key.0 >> 4) as u8 % SHAPES as u8)
    }

    /// Moves past `key` and a quote if they come next.
    #[inline(always)]
    fn skip_text(&mut self, key: PropertyKey) -> bool {
        let Key::String(s) = key.get() else {
            return false;
        };
        let end = self.at + s.len();
        if !self.text.get(end).is_some_and(|c| c.is(b'"'))
            || U::text(&self.text[self.at..end]) != s.text()
        {
            return false;
        }
        self.at = end + 1;
        true
    }

    /// Reads a string whose opening quote has been read.
    #[inline(always)]
    fn string(&mut self, rt: &mut Runtime) -> Result<JsString> {
        let start = self.at;
        let end = U::find_special(self.text, start);
        if self.text.get(end).is_some_and(|c| c.is(b'"')) {
            self.at = end + 1;
            return Ok(rt.new_text(U::text(&self.text[start..end])));
        }
        self.string_with_escapes(rt, start, end)
    }

    /// `from..end` is what comes before the first escape or error.
    #[inline(never)]
    fn string_with_escapes(
        &mut self,
        rt: &mut Runtime,
        from: usize,
        end: usize,
    ) -> Result<JsString> {
        // Collected in units of the source, as long as they can hold it.
        let mut out = std::mem::take(&mut self.scratch);
        out.clear();
        out.extend_from_slice(&self.text[from..end]);
        self.at = end;
        loop {
            // Escapes often come in groups, and few are far apart, so this
            // looks at one unit at a time for a while.
            let mut c = self.peek();
            let mut steps = 0;
            while !is_special(c) && steps < 16 && self.at < self.text.len() {
                out.push(self.text[self.at]);
                self.at += 1;
                steps += 1;
                c = self.peek();
            }
            if steps == 16 {
                let start = self.at;
                self.at = U::find_special(self.text, start);
                out.extend_from_slice(&self.text[start..self.at]);
                c = self.peek();
            }
            if c == b'"' as u32 {
                self.at += 1;
                let s = rt.new_text(U::text(&out));
                self.scratch = out;
                return Ok(s);
            }
            if c != b'\\' as u32 {
                let message = if self.at >= self.text.len() {
                    "Unterminated string in JSON"
                } else {
                    "Bad control character in string literal in JSON"
                };
                return self.fail_at(rt, message);
            }
            let unit = self.escape(rt)?;
            match U::from_code(unit) {
                Some(unit) => out.push(unit),
                None => return self.string_with_wide_escapes(rt, &out, unit),
            }
        }
    }

    /// Goes on with a string in Latin-1 text that turns out to need more.
    #[cold]
    fn string_with_wide_escapes(
        &mut self,
        rt: &mut Runtime,
        done: &[U],
        unit: u16,
    ) -> Result<JsString> {
        let mut out = StringBuilder::new();
        out.push_text(U::text(done));
        out.push_unit(unit);
        loop {
            let start = self.at;
            self.at = U::find_special(self.text, start);
            out.push_text(U::text(&self.text[start..self.at]));
            let c = self.peek();
            if c == b'"' as u32 {
                self.at += 1;
                return Ok(out.finish(rt));
            }
            if self.at >= self.text.len() {
                return self.fail_at(rt, "Unterminated string in JSON");
            }
            if c != b'\\' as u32 {
                return self.fail_at(rt, "Bad control character in string literal in JSON");
            }
            out.push_unit(self.escape(rt)?);
        }
    }

    /// Reads an escape sequence. The backslash comes next.
    #[inline(always)]
    fn escape(&mut self, rt: &mut Runtime) -> Result<u16> {
        self.at += 1;
        let unit = match u8::try_from(self.peek()).unwrap_or(0) {
            c @ (b'"' | b'\\' | b'/') => c as u16,
            b'b' => 8,
            b'f' => 12,
            b'n' => 10,
            b'r' => 13,
            b't' => 9,
            b'u' => {
                let mut unit = 0;
                for _ in 0..4 {
                    self.at += 1;
                    let digit = self.text.get(self.at).map_or(16, |c| c.digit());
                    if digit >= 16 {
                        return self.fail_at(rt, "Bad Unicode escape in JSON");
                    }
                    unit = unit << 4 | digit as u16;
                }
                unit
            }
            _ => return self.fail_at(rt, "Bad escaped character in JSON"),
        };
        self.at += 1;
        Ok(unit)
    }

    /// Reads a number, `true`, `false` or `null`.
    #[inline(always)]
    fn scalar(&mut self, rt: &mut Runtime, c: u32) -> Result {
        if c == b'-' as u32 || c.wrapping_sub(b'0' as u32) < 10 {
            return self.number(rt);
        }
        let (word, value): (&[u8], Value) = match u8::try_from(c).unwrap_or(0) {
            b't' => (b"true", Value::TRUE),
            b'f' => (b"false", Value::FALSE),
            b'n' => (b"null", Value::NULL),
            _ => return self.fail(rt),
        };
        for &b in word {
            if self.peek() != b as u32 {
                return self.fail(rt);
            }
            self.at += 1;
        }
        Ok(value)
    }

    /// Reads digits onto `n`, which wraps when there are too many.
    #[inline(always)]
    fn digits(&mut self, n: &mut u64) -> usize {
        let start = self.at;
        while let Some(c) = self.text.get(self.at) {
            let digit = c.code().wrapping_sub(b'0' as u32);
            if digit > 9 {
                break;
            }
            *n = n.wrapping_mul(10).wrapping_add(digit as u64);
            self.at += 1;
        }
        self.at - start
    }

    #[inline(always)]
    fn number(&mut self, rt: &mut Runtime) -> Result {
        let start = self.at;
        let negative = self.peek() == b'-' as u32;
        self.at += negative as usize;
        let mut n = 0u64;
        let leads_with_zero = self.peek() == b'0' as u32;
        let whole = if leads_with_zero {
            self.at += 1;
            1
        } else {
            self.digits(&mut n)
        };
        if whole == 0 {
            return self.fail_at(rt, "No number after minus sign in JSON");
        }
        let mut fraction = 0;
        if self.peek() == b'.' as u32 {
            self.at += 1;
            fraction = self.digits(&mut n);
            if fraction == 0 {
                return self.fail_at(rt, "Unterminated fractional number in JSON");
            }
        }
        let mut has_exponent = false;
        if self.peek() | 0x20 == b'e' as u32 {
            has_exponent = true;
            self.at += 1;
            if self.peek() == b'+' as u32 || self.peek() == b'-' as u32 {
                self.at += 1;
            }
            if self.digits(&mut 0) == 0 {
                return self.fail_at(rt, "Exponent part is missing a number in JSON");
            }
        }
        if whole + fraction <= 15 && !has_exponent {
            // Both numbers are exact doubles, so the quotient is rounded once.
            const POWERS: [f64; 16] = [
                1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14,
                1e15,
            ];
            let n = n as f64;
            let n = if fraction == 0 {
                n
            } else {
                n / POWERS[fraction]
            };
            return Ok(Value::number(if negative { -n } else { n }));
        }
        let n = opon_num::parse::string_to_number(&self.text[start..self.at]);
        Ok(Value::number(n))
    }

    // --- Errors, in V8's words --------------------------------------------------

    #[cold]
    fn fail<T>(&self, rt: &mut Runtime) -> Result<T> {
        if self.at >= self.text.len() {
            return rt.throw_error(ErrorKind::Syntax, "Unexpected end of JSON input");
        }
        let text = |from: usize, to: usize| U::text(&self.text[from..to]).to_rust_string();
        let (at, len) = (self.at, self.text.len());
        let found = text(at, at + 1);
        const AROUND: usize = 10;
        let source = if len <= 4 * AROUND {
            format!("\"{}\"", text(0, len))
        } else {
            let (from, to) = (at.saturating_sub(AROUND), (at + AROUND).min(len));
            let before = if from > 0 { "..." } else { "" };
            let after = if to < len { "..." } else { "" };
            format!("{before}\"{}\"{after}", text(from, to))
        };
        let message = format!("Unexpected token '{found}', {source} is not valid JSON");
        rt.throw_error(ErrorKind::Syntax, &message)
    }
    #[cold]
    fn fail_key<T>(&self, rt: &mut Runtime) -> Result<T> {
        if self.at >= self.text.len() {
            return self.fail(rt);
        }
        self.fail_at(rt, "Expected double-quoted property name in JSON")
    }
    #[cold]
    fn fail_at<T>(&self, rt: &mut Runtime, what: &str) -> Result<T> {
        let before = &self.text[..self.at.min(self.text.len())];
        let line = before.iter().filter(|c| c.is(b'\n')).count() + 1;
        let column = before.iter().rev().take_while(|c| !c.is(b'\n')).count() + 1;
        let message = format!(
            "{what} at position {} (line {line} column {column})",
            before.len()
        );
        rt.throw_error(ErrorKind::Syntax, &message)
    }
}

fn finish_object(
    rt: &mut Runtime,
    frame: &Frame,
    values: &[Value],
    keys: &mut List,
    known: &mut Option<Shape>,
) -> Object {
    if let Some(shape) = frame.expected {
        if shape.count() == values.len() {
            return rt.new_object_with_values(shape, values);
        }
        for entry in &shape.entries()[..values.len()] {
            keys.push(rt, Value(entry.key.0));
        }
    }
    // Its keys are the last ones. There may be a shape below them.
    let keys = &keys[keys.len() - values.len()..];
    if let Some(shape) = learn_shape(rt, keys) {
        if frame.plain {
            *known = Some(shape);
        }
        return rt.new_object_with_values(shape, values);
    }
    let object = rt.new_object();
    for (&key, &value) in keys.iter().zip(values) {
        // The last of equal keys wins, in the place of the first.
        rt.put_own(object, PropertyKey(key.0), value, attr::ALL);
    }
    object
}

/// The shape of an object with these keys, if they are all names and all
/// different.
fn learn_shape(rt: &mut Runtime, keys: &[Value]) -> Option<Shape> {
    if keys.len() > MAX_SHAPED {
        return None;
    }
    let proto = rt.intrinsic(crate::realm::Intrinsic::ObjectPrototype);
    // As the literals of the compiler do, to share their shapes.
    let mut shape = rt.root_shape(Some(proto), (keys.len() | 1).clamp(3, MAX_INLINE));
    for key in keys {
        let key = PropertyKey(key.0);
        if key.is_index() || shape.lookup(key).is_some() {
            return None;
        }
        shape = rt.shape_after_add(shape, key, attr::ALL);
    }
    Some(shape)
}

// ---------------------------------------------------------------------------
// Revivers

pub(super) fn parse_with_reviver(rt: &mut Runtime, source: JsString, reviver: Value) -> Result {
    let mut records = Records {
        values: List::new(rt),
        nodes: Vec::new(),
    };
    let value = parse(rt, source, Some(&mut records))?;
    let node = records.nodes.pop().expect("one for the whole text");
    let root = rt.new_object();
    rt.add_slot(root, rt.names.empty, value, attr::ALL);
    let revival = Revival {
        source,
        reviver,
        values: records.values,
    };
    let result = revival.internalize(rt, root, rt.names.empty, Some(&node));
    crate::heap::keep_alive(revival.values);
    result
}

struct Revival {
    source: JsString,
    reviver: Value,
    values: List,
}

impl Revival {
    /// `InternalizeJSONProperty`
    fn internalize(
        &self,
        rt: &mut Runtime,
        holder: Object,
        key: PropertyKey,
        node: Option<&Node>,
    ) -> Result {
        rt.check_stack()?;
        let value = rt.get(holder, key)?;
        // What replaced a parsed value has no source.
        let node = node.filter(|n| same_value(self.values[n.value as usize], value));
        let context = rt.new_object();
        if let Some(o) = value.as_object() {
            if rt.is_array(value)? {
                let children = match node.map(|n| &n.kind) {
                    Some(NodeKind::Array(children)) => &children[..],
                    _ => &[],
                };
                for i in 0..rt.length_of(o)? {
                    let key = rt.index_key(i);
                    self.element(rt, o, key, children.get(i as usize))?;
                }
            } else {
                let names = rt.enumerable_own_names(o)?;
                for &name in names.iter() {
                    let key = rt.to_property_key(name)?;
                    self.element(rt, o, key, node.and_then(|n| n.child(key)))?;
                }
            }
        } else if let Some(NodeKind::Primitive { start, end }) = node.map(|n| &n.kind) {
            let text = rt.substring(self.source, *start as usize, *end as usize);
            rt.add_slot(context, rt.names.source, text.into(), attr::ALL);
        }
        let name = key.to_value(rt);
        rt.call(self.reviver, holder.into(), &[name, value, context.into()])
    }

    fn element(
        &self,
        rt: &mut Runtime,
        o: Object,
        key: PropertyKey,
        node: Option<&Node>,
    ) -> Result<()> {
        let value = self.internalize(rt, o, key, node)?;
        if value.is_undefined() {
            rt.delete_property(o, key)?;
        } else {
            rt.create_data_property(o, key, value)?;
        }
        Ok(())
    }
}

impl Node {
    /// The node of the last property with this key.
    fn child(&self, key: PropertyKey) -> Option<&Node> {
        let NodeKind::Object(entries, index) = &self.kind else {
            return None;
        };
        if entries.len() <= 8 {
            return entries.iter().rfind(|e| e.0 == key).map(|e| &e.1);
        }
        let index =
            index.get_or_init(|| entries.iter().enumerate().map(|(i, e)| (e.0, i)).collect());
        index.get(&key).map(|&i| &entries[i].1)
    }
}
