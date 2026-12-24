//! Values as text for people, as Node's `util.inspect` shows them.
//!
//! The rules for what goes on one line are Node's, function by function; see
//! `lib/internal/util/inspect.js` there. Getters are not called.

use opon_vm::cell::Kind;
use opon_vm::error::ErrorData;
use opon_vm::function::is_callable;
use opon_vm::object::Object;
use opon_vm::promise::{PromiseData, PromiseState};
use opon_vm::props::{KeyFilter, Property};
use opon_vm::symbol::{Key, PropertyKey};
use opon_vm::typed_array::{self, TypedArrayData};
use opon_vm::{JsString, List, Result, Runtime, Value};

#[derive(Clone, Copy)]
pub struct InspectOptions {
    pub depth: usize,
    pub colors: bool,
    pub show_hidden: bool,
    pub break_length: usize,
    /// Let objects say how they are shown: `Symbol.for('nodejs.util.inspect.custom')`.
    pub custom: bool,
}
impl Default for InspectOptions {
    fn default() -> InspectOptions {
        InspectOptions {
            depth: 2,
            colors: false,
            show_hidden: false,
            break_length: 80,
            custom: true,
        }
    }
}

/// Whether the environment has nothing against colours.
pub fn allows_colors() -> bool {
    let is_set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    !is_set("NO_COLOR") && std::env::var_os("TERM").is_none_or(|t| t != "dumb")
}

const MAX_ITEMS: usize = 100;
const MAX_STRING: usize = 10_000;
const COMPACT: usize = 3;

#[derive(Clone, Copy)]
pub enum Style {
    Number,
    Boolean,
    String,
    Symbol,
    Undefined,
    Null,
    Special,
    Date,
    RegExp,
    Module,
}
impl Style {
    fn codes(self) -> (u8, u8) {
        match self {
            Style::Number | Style::Boolean => (33, 39),
            Style::String | Style::Symbol => (32, 39),
            Style::Undefined => (90, 39),
            Style::Null => (1, 22),
            Style::Special => (36, 39),
            Style::Date => (35, 39),
            Style::RegExp => (31, 39),
            Style::Module => (4, 24),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Extras {
    Object,
    Array,
}

struct Context<'a> {
    options: &'a InspectOptions,
    indentation: usize,
    /// Level of the object formatted last.
    current_depth: usize,
    /// Objects around the current one. They are on the native stack too, in
    /// the frames that format them.
    seen: Vec<Object>,
    /// Those that something inside refers back to.
    circular: Vec<Object>,
}

/// A value as text. Never throws: what fails is left out.
pub fn inspect(rt: &mut Runtime, value: Value, options: &InspectOptions) -> String {
    let mut cx = Context {
        options,
        indentation: 0,
        current_depth: 0,
        seen: Vec::new(),
        circular: Vec::new(),
    };
    match cx.value(rt, value, 0) {
        Ok(text) => text,
        Err(_) if rt.is_uncatchable() => String::new(),
        Err(_) => {
            rt.take_exception();
            "[object that cannot be shown]".into()
        }
    }
}

/// Length in UTF-16 units, without colours.
fn visible_length(text: &str) -> usize {
    if !text.contains('\x1b') {
        return if text.is_ascii() {
            text.len()
        } else {
            text.encode_utf16().count()
        };
    }
    let mut length = 0;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // `ESC [ ... m`
            chars.by_ref().take_while(|&c| c != 'm').for_each(drop);
        } else {
            length += c.len_utf16();
        }
    }
    length
}

fn is_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A string in quotes. Which ones depends on what is inside.
pub fn quote(text: JsString) -> String {
    let units: Vec<u16> = text.text().to_vec();
    quote_units(&units)
}
fn quote_units(units: &[u16]) -> String {
    let has = |c: char| units.contains(&(c as u16));
    let quote = match () {
        _ if !has('\'') => '\'',
        _ if !has('"') => '"',
        _ if !has('`') && !units.windows(2).any(|w| w == [b'$' as u16, b'{' as u16]) => '`',
        _ => '\'',
    };
    let mut out = String::with_capacity(units.len() + 2);
    out.push(quote);
    for c in char::decode_utf16(units.iter().copied()) {
        match c {
            Err(lone) => out.push_str(&format!("\\u{:x}", lone.unpaired_surrogate())),
            Ok('\n') => out.push_str("\\n"),
            Ok('\t') => out.push_str("\\t"),
            Ok('\r') => out.push_str("\\r"),
            Ok('\x08') => out.push_str("\\b"),
            Ok('\x0C') => out.push_str("\\f"),
            Ok('\x0B') => out.push_str("\\v"),
            Ok('\\') => out.push_str("\\\\"),
            Ok(c) if c == quote => {
                out.push('\\');
                out.push(c);
            }
            Ok(c) if c < ' ' || ('\x7F'..='\u{9F}').contains(&c) => {
                out.push_str(&format!("\\x{:02X}", c as u32));
            }
            Ok(c) => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `prefix` in front of the brace: the class, its size and its tag.
fn prefix(constructor: Option<&str>, tag: &str, fallback: &str, size: &str) -> String {
    match constructor {
        None if !tag.is_empty() && fallback != tag => {
            format!("[{fallback}{size}: null prototype] [{tag}] ")
        }
        None => format!("[{fallback}{size}: null prototype] "),
        Some(name) if !tag.is_empty() && name != tag => format!("{name}{size} [{tag}] "),
        Some(name) => format!("{name}{size} "),
    }
}

/// An own property, without running code for it.
fn peek_own(rt: &mut Runtime, o: Object, key: PropertyKey) -> Option<Property> {
    if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) {
        return None;
    }
    match rt.get_own_property(o, key) {
        Ok(property) => property,
        Err(_) => {
            rt.take_exception();
            None
        }
    }
}

/// A property on the prototype chain, if it is no accessor.
fn peek(rt: &mut Runtime, o: Object, key: PropertyKey) -> Option<Value> {
    let mut next = Some(o);
    while let Some(o) = next {
        if let Some(p) = peek_own(rt, o, key) {
            return p.accessor().is_none().then_some(p.value);
        }
        next = prototype_of(rt, o);
    }
    None
}

fn prototype_of(rt: &mut Runtime, o: Object) -> Option<Object> {
    if matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) {
        return None;
    }
    rt.get_prototype_of(o).ok().flatten()
}

/// The name of the class an object belongs to: that of the first constructor
/// on its prototype chain. `None` without one.
fn constructor_name(rt: &mut Runtime, o: Object) -> Option<String> {
    let mut next = Some(o);
    let key = rt.names.constructor;
    while let Some(object) = next {
        if let Some(p) = peek_own(rt, object, key)
            && p.accessor().is_none()
            && is_callable(p.value)
            && let Some(name) = function_name(rt, p.value.as_object()?)
            && !name.is_empty()
            // A prototype is no instance of its own class.
            && (object != o || is_instance(rt, o, p.value.as_object()?))
        {
            return Some(name);
        }
        next = prototype_of(rt, object);
    }
    // Objects that inherit from one without a prototype.
    let proto = prototype_of(rt, o)?;
    let options = InspectOptions {
        depth: 0,
        custom: false,
        ..InspectOptions::default()
    };
    Some(format!("Object <{}>", inspect(rt, proto.into(), &options)))
}

fn is_instance(rt: &mut Runtime, o: Object, constructor: Object) -> bool {
    let key = rt.names.prototype;
    let Some(proto) = peek_own(rt, constructor, key).and_then(|p| p.value.as_object()) else {
        return false;
    };
    let mut next = prototype_of(rt, o);
    while let Some(o) = next {
        if o == proto {
            return true;
        }
        next = prototype_of(rt, o);
    }
    false
}

fn function_name(rt: &mut Runtime, f: Object) -> Option<String> {
    let key = rt.names.name;
    let name = peek_own(rt, f, key).filter(|p| p.accessor().is_none())?;
    name.value.as_string().map(|s| s.to_rust_string())
}

impl Context<'_> {
    fn style(&self, text: impl AsRef<str>, style: Style) -> String {
        let text = text.as_ref();
        if !self.options.colors {
            return text.to_string();
        }
        let (on, off) = style.codes();
        format!("\x1b[{on}m{text}\x1b[{off}m")
    }

    fn number(&self, rt: &mut Runtime, value: Value) -> String {
        let n = value.as_number();
        let text = if n == 0.0 && n.is_sign_negative() {
            "-0".into()
        } else {
            rt.number_to_string(value).to_rust_string()
        };
        self.style(text, Style::Number)
    }

    fn primitive(&self, rt: &mut Runtime, value: Value) -> String {
        match value {
            Value::UNDEFINED | Value::EMPTY => return self.style("undefined", Style::Undefined),
            Value::NULL => return self.style("null", Style::Null),
            _ if value.is_bool() => {
                return self.style(
                    if value.as_bool() { "true" } else { "false" },
                    Style::Boolean,
                );
            }
            _ if value.is_number() => return self.number(rt, value),
            _ => {}
        }
        if let Some(symbol) = value.as_symbol() {
            return self.style(symbol_text(symbol), Style::Symbol);
        }
        if value.is_bigint() {
            let digits = opon_vm::bigint::to_string(rt, value, 10);
            let digits = digits.map(|s| s.to_rust_string()).unwrap_or_default();
            return self.style(digits + "n", Style::Number);
        }
        self.string(value.as_string().expect("nothing else is left"))
    }

    fn string(&self, s: JsString) -> String {
        let mut units = s.text().to_vec();
        let mut trailer = String::new();
        if units.len() > MAX_STRING {
            let more = units.len() - MAX_STRING;
            units.truncate(MAX_STRING);
            trailer = format!(
                "... {more} more character{}",
                if more > 1 { "s" } else { "" }
            );
        }
        // Long ones with several lines are shown line by line.
        if units.len() > 16
            && units.len() as isize
                > self.options.break_length as isize - self.indentation as isize - 4
        {
            let lines: Vec<String> = units
                .split_inclusive(|&u| u == b'\n' as u16)
                .map(|line| self.style(quote_units(line), Style::String))
                .collect();
            return lines.join(&format!(" +\n{}", " ".repeat(self.indentation + 2))) + &trailer;
        }
        self.style(quote_units(&units), Style::String) + &trailer
    }

    /// `level` is how deep the value is.
    fn value(&mut self, rt: &mut Runtime, value: Value, level: usize) -> Result<String> {
        let Some(mut o) = value.as_object() else {
            return Ok(self.primitive(rt, value));
        };
        rt.check_stack()?;
        // Proxies are looked through, without asking their handlers.
        while matches!(o.kind(), Kind::Proxy | Kind::CallableProxy) {
            match opon_vm::proxy::target(o) {
                Some(target) => o = target,
                None => return Ok(self.style("<Revoked Proxy>", Style::Special)),
            }
        }
        if self.options.custom
            && let Some(text) = self.custom(rt, value, o, level)?
        {
            return Ok(text);
        }
        if self.seen.contains(&o) {
            let index = match self.circular.iter().position(|&c| c == o) {
                Some(index) => index,
                None => {
                    self.circular.push(o);
                    self.circular.len() - 1
                }
            };
            return Ok(self.style(format!("[Circular *{}]", index + 1), Style::Special));
        }
        self.object(rt, o, level)
    }

    /// What the object's own method for this says.
    fn custom(
        &mut self,
        rt: &mut Runtime,
        value: Value,
        o: Object,
        level: usize,
    ) -> Result<Option<String>> {
        let name = rt.new_string("nodejs.util.inspect.custom");
        let symbol = rt.registered_symbol(name);
        let Some(method) = peek(rt, o, PropertyKey::symbol(symbol)).filter(|&m| is_callable(m))
        else {
            return Ok(None);
        };
        let options = rt.new_object();
        let depth = match self.options.depth {
            usize::MAX => Value::number(f64::INFINITY),
            depth => Value::number(depth as f64 - level as f64),
        };
        let stylize = rt.key("stylize");
        let stylize_f = rt.new_native_function(
            stylize,
            2,
            |rt, args| Ok(rt.to_string(args.get(0))?.into()),
            0,
        );
        let attrs = opon_vm::shape::attr::ALL;
        rt.define_builtin(options, "depth", depth, attrs);
        rt.define_builtin(options, "colors", self.options.colors.into(), attrs);
        rt.define_builtin(
            options,
            "showHidden",
            self.options.show_hidden.into(),
            attrs,
        );
        rt.define_builtin(
            options,
            "breakLength",
            self.options.break_length.into(),
            attrs,
        );
        rt.define_builtin(options, "compact", COMPACT.into(), attrs);
        rt.define_builtin(options, "stylize", stylize_f.into(), attrs);
        let inspect = inspect_function(rt);
        let shown = rt.call(method, value, &[depth, options.into(), inspect.into()])?;
        if shown == value {
            return Ok(None);
        }
        let Some(text) = shown.as_string() else {
            return self.value(rt, shown, level).map(Some);
        };
        let indent = format!("\n{}", " ".repeat(self.indentation));
        Ok(Some(text.to_rust_string().replace('\n', &indent)))
    }

    fn tag(&self, rt: &mut Runtime, o: Object, constructor: Option<&str>) -> String {
        let key = PropertyKey::symbol(rt.symbols.to_string_tag);
        // An own one is shown as a property.
        if peek_own(rt, o, key).is_some_and(|p| p.is_enumerable() || self.options.show_hidden) {
            return String::new();
        }
        let tag = match o.kind() {
            // Its getter is harmless, and says the same as this.
            Kind::TypedArray => return String::new(),
            _ => peek(rt, o, key)
                .and_then(|t| t.as_string())
                .map(|s| s.to_rust_string()),
        };
        tag.filter(|t| Some(&**t) != constructor)
            .unwrap_or_default()
    }

    /// Own keys to show, as values: those of elements are left out where
    /// `skip_indices` says that they are shown otherwise.
    fn keys(&self, rt: &mut Runtime, o: Object, skip_indices: bool) -> Result<List> {
        let all = rt.own_keys(o, KeyFilter::All)?;
        let mut out = List::new(rt);
        for &key in all.iter() {
            let property_key = rt.to_property_key(key)?;
            if skip_indices && property_key.is_index() {
                continue;
            }
            let is_visible = self.options.show_hidden
                || peek_own(rt, o, property_key).is_some_and(|p| p.is_enumerable());
            if is_visible {
                out.push(rt, key);
            }
        }
        Ok(out)
    }

    fn object(&mut self, rt: &mut Runtime, o: Object, level: usize) -> Result<String> {
        let constructor = constructor_name(rt, o);
        let constructor = constructor.as_deref();
        let tag = self.tag(rt, o, constructor);
        let kind = o.kind();
        let skip_indices = matches!(kind, Kind::Array | Kind::TypedArray | Kind::StringObject);
        let mut keys = self.keys(rt, o, skip_indices)?;
        let mut base = String::new();
        let mut open = String::from("{");
        let mut close = "}";
        let mut extras = Extras::Object;
        let no_keys = keys.is_empty();
        match kind {
            Kind::Array => {
                let length = o.array_length();
                if constructor != Some("Array") || !tag.is_empty() {
                    open = prefix(constructor, &tag, "Array", &format!("({length})"));
                } else {
                    open.clear();
                }
                open.push('[');
                (close, extras) = ("]", Extras::Array);
                if length == 0 && no_keys {
                    return Ok(open + "]");
                }
            }
            Kind::Set | Kind::Map => {
                let entries =
                    opon_vm::builtins::collections::contents(rt, o).expect("the kind says so");
                let (fallback, per) = if kind == Kind::Set {
                    ("Set", 1)
                } else {
                    ("Map", 2)
                };
                let size = entries.len() / per;
                open = prefix(constructor, &tag, fallback, &format!("({size})")) + "{";
                if size == 0 && no_keys {
                    return Ok(open + "}");
                }
            }
            Kind::TypedArray => {
                let length = typed_array::length(o).unwrap_or(0);
                let fallback = o
                    .data::<TypedArrayData>()
                    .expect("the kind says so")
                    .element
                    .name();
                open = prefix(constructor, &tag, fallback, &format!("({length})")) + "[";
                (close, extras) = ("]", Extras::Array);
                if length == 0 && no_keys {
                    return Ok(open + "]");
                }
            }
            Kind::Arguments => {
                open = "[Arguments] {".into();
                if no_keys {
                    return Ok(open + "}");
                }
            }
            _ if o.is_callable() => {
                base = self.function_base(rt, o, constructor, &tag);
                if no_keys {
                    return Ok(self.style(base, Style::Special));
                }
            }
            Kind::RegExp => {
                base = regexp_text(rt, o)?;
                let prefix = prefix(constructor, &tag, "RegExp", "");
                if prefix != "RegExp " {
                    base = prefix + &base;
                }
                if no_keys {
                    return Ok(self.style(base, Style::RegExp));
                }
            }
            Kind::Date => {
                base = date_text(rt, o);
                let prefix = prefix(constructor, &tag, "Date", "");
                if prefix != "Date " {
                    base = prefix + &base;
                }
                if no_keys {
                    return Ok(self.style(base, Style::Date));
                }
            }
            Kind::Error => {
                base = self.error(rt, o, constructor, &mut keys)?;
                if keys.is_empty() {
                    return Ok(base);
                }
            }
            Kind::Boolean
            | Kind::Number
            | Kind::StringObject
            | Kind::SymbolObject
            | Kind::BigIntObject => {
                base = self.boxed(rt, o, constructor, &tag);
                if no_keys {
                    return Ok(base);
                }
            }
            Kind::ModuleNamespace => open = "[Module: null prototype] {".into(),
            Kind::Iterator => {
                let name = match &*tag {
                    "Map Iterator" | "Set Iterator" => {
                        let is_pairs =
                            opon_vm::builtins::collections::remaining(rt, o).is_some_and(|r| r.1);
                        Some(if is_pairs {
                            tag.replace("Iterator", "Entries")
                        } else {
                            tag.clone()
                        })
                    }
                    _ => None,
                };
                if let Some(name) = name {
                    open = format!("[{name}] {{");
                } else if no_keys {
                    return Ok(prefix(constructor, &tag, "Object", "") + "{}");
                } else {
                    open = prefix(constructor, &tag, "Object", "") + "{";
                }
            }
            Kind::ArrayBuffer | Kind::SharedArrayBuffer => {
                let name = if kind == Kind::ArrayBuffer {
                    "ArrayBuffer"
                } else {
                    "SharedArrayBuffer"
                };
                open = prefix(constructor, &tag, name, "") + "{";
            }
            Kind::Native if web_entries(self, o, 0).is_some() => {
                open = prefix(constructor, &tag, "Object", "") + "{";
                if no_keys && web_entries(self, o, 0).is_some_and(|e| e.is_empty()) {
                    return Ok(open + "}");
                }
            }
            Kind::DataView | Kind::Promise | Kind::WeakSet | Kind::WeakMap => {
                let name = match kind {
                    Kind::DataView => "DataView",
                    Kind::Promise => "Promise",
                    Kind::WeakSet => "WeakSet",
                    _ => "WeakMap",
                };
                open = prefix(constructor, &tag, name, "") + "{";
            }
            _ => {
                if constructor != Some("Object") || !tag.is_empty() {
                    open = prefix(constructor, &tag, "Object", "") + "{";
                }
                if no_keys {
                    return Ok(open + "}");
                }
            }
        }
        if level > self.options.depth {
            let name = prefix(
                constructor,
                &tag,
                if kind == Kind::Array {
                    "Array"
                } else {
                    "Object"
                },
                "",
            );
            let name = name.trim_end();
            let name = if name.starts_with('[') {
                name.to_string()
            } else {
                format!("[{name}]")
            };
            return Ok(self.style(name, Style::Special));
        }
        let level = level + 1;
        self.seen.push(o);
        self.current_depth = level;
        let mut output = Vec::new();
        let result = self.contents(rt, o, level, &mut output).and_then(|()| {
            for &key in keys.iter() {
                let key = rt.to_property_key(key)?;
                let text = self.property(rt, o, level, key, extras)?;
                output.push(text);
            }
            Ok(())
        });
        self.seen.pop();
        result?;
        if let Some(index) = self.circular.iter().position(|&c| c == o) {
            let reference = self.style(format!("<ref *{}>", index + 1), Style::Special);
            base = if base.is_empty() {
                reference
            } else {
                format!("{reference} {base}")
            };
        }
        let is_numeric = match kind {
            Kind::Array => o.elements().iter().all(|v| v.is_number() || v.is_bigint()),
            _ => kind == Kind::TypedArray,
        };
        Ok(self.join(output, &base, &open, close, extras, level, is_numeric, o))
    }

    /// What an object has besides its properties.
    fn contents(
        &mut self,
        rt: &mut Runtime,
        o: Object,
        level: usize,
        out: &mut Vec<String>,
    ) -> Result<()> {
        match o.kind() {
            Kind::Array => {
                let length = o.array_length() as usize;
                let mut i = 0;
                let mut shown = 0;
                while i < length && shown < MAX_ITEMS {
                    shown += 1;
                    let key = PropertyKey::index(i as u32);
                    if peek_own(rt, o, key).is_some() {
                        let text = self.property(rt, o, level, key, Extras::Array)?;
                        out.push(text);
                        i += 1;
                        continue;
                    }
                    // Sparse arrays can have very long holes.
                    let end = match o.is_sparse() {
                        true => rt
                            .element_keys(o)
                            .into_iter()
                            .map(|k| k as usize)
                            .find(|&k| k > i),
                        false => (i + 1..o.elements().len()).find(|&j| o.dense(j as u32).is_some()),
                    };
                    let end = end.unwrap_or(length).min(length);
                    let count = end - i;
                    let s = if count > 1 { "s" } else { "" };
                    out.push(self.style(format!("<{count} empty item{s}>"), Style::Undefined));
                    i = end;
                }
                push_more(out, length - i);
            }
            Kind::TypedArray => {
                let length = typed_array::length(o).unwrap_or(0);
                for i in 0..length.min(MAX_ITEMS) {
                    let value = rt.get_index(o, i as u64)?;
                    out.push(self.primitive(rt, value));
                }
                push_more(out, length.saturating_sub(MAX_ITEMS));
            }
            kind @ (Kind::Set | Kind::Map) => {
                let entries =
                    opon_vm::builtins::collections::contents(rt, o).expect("the kind says so");
                self.indentation += 2;
                let per = if kind == Kind::Set { 1 } else { 2 };
                for entry in entries.chunks(per).take(MAX_ITEMS) {
                    let mut text = self.value(rt, entry[0], level)?;
                    if let Some(&value) = entry.get(1) {
                        text = format!("{text} => {}", self.value(rt, value, level)?);
                    }
                    out.push(text);
                }
                push_more(out, (entries.len() / per).saturating_sub(MAX_ITEMS));
                self.indentation -= 2;
            }
            Kind::Iterator => {
                if let Some((entries, is_pairs)) = opon_vm::builtins::collections::remaining(rt, o)
                {
                    self.indentation += 2;
                    let per = if is_pairs { 2 } else { 1 };
                    for entry in entries.chunks(per).take(MAX_ITEMS) {
                        let mut text = self.value(rt, entry[0], level)?;
                        if is_pairs {
                            text = format!("[ {text}, {} ]", self.value(rt, entry[1], level)?);
                        }
                        out.push(text);
                    }
                    push_more(out, (entries.len() / per).saturating_sub(MAX_ITEMS));
                    self.indentation -= 2;
                }
            }
            Kind::ArrayBuffer | Kind::SharedArrayBuffer => {
                let (ptr, len, detached) = typed_array::buffer_bytes(o);
                if detached {
                    out.push(self.style("(detached)", Style::Special));
                } else {
                    // SAFETY: the buffer's bytes; nothing runs meanwhile.
                    let bytes = unsafe { crate::host::slice(ptr, len.min(50)) };
                    let mut text = bytes
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    if len > 50 {
                        let more = len - 50;
                        text +=
                            &format!(" ... {more} more byte{}", if more > 1 { "s" } else { "" });
                    }
                    let name = self.style("Uint8Contents", Style::Special);
                    out.push(format!("[{name}]: <{text}>"));
                }
                out.push(format!("[byteLength]: {}", self.number(rt, len.into())));
            }
            Kind::DataView => {
                let view = typed_array::data_view(o).expect("the kind says so");
                let (length, offset, buffer) =
                    (view.current_length().unwrap_or(0), view.offset, view.buffer);
                out.push(format!("[byteLength]: {}", self.number(rt, length.into())));
                out.push(format!("[byteOffset]: {}", self.number(rt, offset.into())));
                self.indentation += 2;
                let buffer = self.value(rt, buffer.into(), level)?;
                self.indentation -= 2;
                out.push(format!("[buffer]: {buffer}"));
            }
            Kind::Promise => {
                let data = o.data::<PromiseData>().expect("the kind says so");
                if data.state == PromiseState::Pending {
                    out.push(self.style("<pending>", Style::Special));
                } else {
                    let (state, value) = (data.state, data.value);
                    self.indentation += 2;
                    let text = self.value(rt, value, level)?;
                    self.indentation -= 2;
                    out.push(match state {
                        PromiseState::Rejected => {
                            format!("{} {text}", self.style("<rejected>", Style::Special))
                        }
                        _ => text,
                    });
                }
            }
            Kind::Native => out.extend(web_entries(self, o, level).into_iter().flatten()),
            Kind::WeakSet | Kind::WeakMap => {
                out.push(self.style("<items unknown>", Style::Special));
            }
            _ => {}
        }
        Ok(())
    }

    fn property(
        &mut self,
        rt: &mut Runtime,
        o: Object,
        level: usize,
        key: PropertyKey,
        extras: Extras,
    ) -> Result<String> {
        let is_uninitialised = o.kind() == Kind::ModuleNamespace;
        let property = match rt.get_own_property(o, key) {
            Ok(Some(property)) => property,
            Ok(None) => return Ok(String::new()),
            Err(throw) => {
                if !is_uninitialised || rt.is_uncatchable() {
                    return Err(throw);
                }
                rt.take_exception();
                let text = self.style("<uninitialized>", Style::Special);
                return Ok(format!("{}: {text}", self.key(key, true)));
            }
        };
        let text = match property.accessor() {
            Some(accessor) => {
                let text = match (accessor.get().is_undefined(), accessor.set().is_undefined()) {
                    (false, false) => "[Getter/Setter]",
                    (false, true) => "[Getter]",
                    (true, false) => "[Setter]",
                    (true, true) => "undefined",
                };
                self.style(
                    text,
                    if text == "undefined" {
                        Style::Undefined
                    } else {
                        Style::Special
                    },
                )
            }
            None => {
                self.indentation += 2;
                let text = self.value(rt, property.value, level);
                self.indentation -= 2;
                text?
            }
        };
        if extras == Extras::Array && key.is_index() {
            return Ok(text);
        }
        Ok(format!(
            "{}: {text}",
            self.key(key, property.is_enumerable())
        ))
    }

    fn key(&self, key: PropertyKey, is_enumerable: bool) -> String {
        let text = match key.get() {
            Key::Symbol(symbol) => self.style(symbol_text(symbol), Style::Symbol),
            Key::Index(n) => self.style(format!("'{n}'"), Style::String),
            Key::String(s) => {
                let text = s.to_rust_string();
                if text == "__proto__" {
                    return "['__proto__']".into();
                }
                if !is_enumerable {
                    return format!("[{text}]");
                }
                if is_identifier(&text) {
                    text
                } else {
                    self.style(quote(s), Style::String)
                }
            }
        };
        if is_enumerable {
            text
        } else {
            format!("[{text}]")
        }
    }

    fn function_base(
        &self,
        rt: &mut Runtime,
        f: Object,
        constructor: Option<&str>,
        tag: &str,
    ) -> String {
        let name = function_name(rt, f).filter(|n| !n.is_empty());
        let (mut kind, mut is_class) = ("Function", false);
        if f.kind() == Kind::Function {
            let code = opon_vm::function::js(f).code;
            is_class = f.has_flag(opon_vm::cell::flag::CLASS);
            kind = match (code.flags.is_async, code.flags.is_generator) {
                (true, true) => "AsyncGeneratorFunction",
                (true, false) => "AsyncFunction",
                (false, true) => "GeneratorFunction",
                _ => "Function",
            };
        }
        if is_class {
            let mut base = match &name {
                Some(name) => format!("[class {name}"),
                None => "[class (anonymous)".into(),
            };
            if let Some(name) = constructor.filter(|c| *c != "Function") {
                base += &format!(" [{name}]");
            }
            if !tag.is_empty() && constructor != Some(tag) {
                base += &format!(" [{tag}]");
            }
            if constructor.is_none() {
                base += " extends [null prototype]";
            } else if let Some(parent) = prototype_of(rt, f)
                && let Some(parent) = function_name(rt, parent).filter(|n| !n.is_empty())
            {
                base += &format!(" extends {parent}");
            }
            return base + "]";
        }
        let mut base = format!("[{kind}");
        if constructor.is_none() {
            base += " (null prototype)";
        }
        match name {
            Some(name) => base += &format!(": {name}]"),
            None => base += " (anonymous)]",
        }
        if let Some(constructor) = constructor
            && constructor != kind
            && constructor != "Function"
        {
            base += &format!(" {constructor}");
        }
        if !tag.is_empty() && constructor != Some(tag) && tag != kind {
            base += &format!(" [{tag}]");
        }
        base
    }

    fn boxed(&self, rt: &mut Runtime, o: Object, constructor: Option<&str>, tag: &str) -> String {
        let (name, style) = match o.kind() {
            Kind::Boolean => ("Boolean", Style::Boolean),
            Kind::Number => ("Number", Style::Number),
            Kind::StringObject => ("String", Style::String),
            Kind::BigIntObject => ("BigInt", Style::Number),
            _ => ("Symbol", Style::Symbol),
        };
        let mut base = format!("[{name}");
        match constructor {
            None => base += " (null prototype)",
            Some(c) if c != name => base += &format!(" ({c})"),
            _ => {}
        }
        let value = rt.primitive_value(o);
        let plain = InspectOptions {
            colors: false,
            ..*self.options
        };
        let cx = Context {
            options: &plain,
            indentation: self.indentation,
            current_depth: 0,
            seen: Vec::new(),
            circular: Vec::new(),
        };
        base += &format!(": {}]", cx.primitive(rt, value));
        if !tag.is_empty() && constructor != Some(tag) {
            base += &format!(" [{tag}]");
        }
        self.style(base, style)
    }

    /// The stack, or the message in brackets if there is none. Takes keys out
    /// that say the same, and adds the hidden ones that say more.
    fn error(
        &mut self,
        rt: &mut Runtime,
        o: Object,
        constructor: Option<&str>,
        keys: &mut List,
    ) -> Result<String> {
        let stack = match peek_own(rt, o, rt.names.stack) {
            Some(own) => own.value.as_string().map(|s| s.to_rust_string()),
            None => rt.error_stack(o).as_string().map(|s| s.to_rust_string()),
        };
        let message = peek(rt, o, rt.names.message).and_then(|m| m.as_string());
        let message = message.map(|m| m.to_rust_string()).unwrap_or_default();
        let name = peek(rt, o, rt.names.name).and_then(|m| m.as_string());
        let name = name.map_or("Error".into(), |n| n.to_rust_string());
        let mut stack = stack
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| match &*message {
                "" => name.clone(),
                message => format!("{name}: {message}"),
            });
        let mut kept = List::new(rt);
        for &key in keys.iter() {
            let property_key = rt.to_property_key(key)?;
            let is_known =
                [rt.names.name, rt.names.message, rt.names.stack].contains(&property_key);
            let value = peek_own(rt, o, property_key).and_then(|p| p.value.as_string());
            if !(is_known && value.is_some_and(|v| stack.contains(&v.to_rust_string()))) {
                kept.push(rt, key);
            }
        }
        for key in [rt.names.cause, rt.names.errors] {
            let is_there = kept.iter().any(|&k| rt.to_property_key(k) == Ok(key));
            if !is_there && peek_own(rt, o, key).is_some() {
                let key = key.to_value(rt);
                kept.push(rt, key);
            }
        }
        *keys = kept;
        // The class says more than the name it inherited.
        if let Some(class) = constructor
            && name != class
            && !stack.split('\n').next().unwrap_or("").contains(class)
            && let Some(rest) = stack.strip_prefix(&*name)
        {
            stack = match name.ends_with("Error") && class.ends_with("Error") || name == "Error" {
                true => format!("{class}{rest}"),
                false => format!("{class} [{name}]{rest}"),
            };
        }
        if !stack.contains("\n    at") {
            stack = format!("[{stack}]");
        }
        if self.indentation > 0 {
            stack = stack.replace('\n', &format!("\n{}", " ".repeat(self.indentation)));
        }
        Ok(stack)
    }

    // --- Layout -----------------------------------------------------------------------

    /// `reduceToSingleString`: one line if everything is short, else one entry
    /// on each, or several in columns.
    #[allow(clippy::too_many_arguments)]
    fn join(
        &self,
        mut output: Vec<String>,
        base: &str,
        open: &str,
        close: &str,
        extras: Extras,
        level: usize,
        is_numeric: bool,
        o: Object,
    ) -> String {
        let base = if base.is_empty() {
            String::new()
        } else {
            format!("{base} ")
        };
        let entries = output.len();
        if extras == Extras::Array && entries > 6 {
            let has_more = match o.kind() {
                Kind::Array => o.array_length() as usize > MAX_ITEMS,
                _ => typed_array::length(o).unwrap_or(0) > MAX_ITEMS,
            };
            output = self.group(output, is_numeric, has_more);
        }
        if self.current_depth - level < COMPACT && entries == output.len() {
            let start = output.len()
                + self.indentation
                + open.len()
                + visible_length(&base).saturating_sub(1)
                + 10;
            let total: usize = output.iter().map(|o| visible_length(o)).sum();
            let fits = total + output.len() + start <= self.options.break_length;
            if fits && !base.contains('\n') && !output.iter().any(|o| o.contains('\n')) {
                return format!("{base}{open} {} {close}", output.join(", "));
            }
        }
        let indent = format!("\n{}", " ".repeat(self.indentation));
        format!(
            "{base}{open}{indent}  {}{indent}{close}",
            output.join(&format!(",{indent}  "))
        )
    }

    /// `groupArrayElements`: puts many short entries in columns.
    fn group(&self, output: Vec<String>, is_numeric: bool, has_more: bool) -> Vec<String> {
        let count = output.len() - has_more as usize;
        let lengths: Vec<usize> = output[..count].iter().map(|o| visible_length(o)).collect();
        const SEPARATOR: usize = 2;
        let total: usize = lengths.iter().map(|l| l + SEPARATOR).sum();
        let longest = lengths.iter().copied().max().unwrap_or(0);
        let widest = longest + SEPARATOR;
        let fits = widest * 3 + self.indentation < self.options.break_length;
        if !fits || !(total as f64 / widest as f64 > 5.0 || longest <= 6) {
            return output;
        }
        let bias = (widest as f64 - total as f64 / output.len() as f64).sqrt();
        let biased = (widest as f64 - 3.0 - bias).max(1.0);
        let columns = ((2.5 * biased * count as f64).sqrt() / biased + 0.5).floor() as usize;
        let columns = columns
            .min((self.options.break_length - self.indentation) / widest)
            .min(COMPACT * 4)
            .min(15);
        if columns <= 1 {
            return output;
        }
        let widths: Vec<usize> = (0..columns)
            .map(|c| lengths.iter().skip(c).step_by(columns).max().unwrap_or(&0) + SEPARATOR)
            .collect();
        let mut rows = Vec::new();
        for start in (0..count).step_by(columns) {
            let end = (start + columns).min(count);
            let mut row = String::new();
            for i in start..end {
                let is_last = i + 1 == end;
                let text = if is_last {
                    output[i].clone()
                } else {
                    format!("{}, ", output[i])
                };
                let length = lengths[i] + if is_last { 0 } else { SEPARATOR };
                let width = widths[i - start] - if is_last { SEPARATOR } else { 0 };
                let padding = " ".repeat(width.saturating_sub(length));
                if is_numeric {
                    row = row + &padding + &text;
                } else if is_last {
                    row += &text;
                } else {
                    row = row + &text + &padding;
                }
            }
            rows.push(row);
        }
        rows.extend(output.into_iter().skip(count));
        rows
    }
}

/// What `URL` and `URLSearchParams` objects show. `None` for others.
fn web_entries(cx: &Context, o: Object, level: usize) -> Option<Vec<String>> {
    use crate::url_class::{params_pairs, url_parts};
    let quoted = |text: &str| {
        let units: Vec<u16> = text.encode_utf16().collect();
        cx.style(quote_units(&units), Style::String)
    };
    let pairs = |pairs: Vec<(String, String)>| -> Vec<String> {
        pairs
            .iter()
            .map(|(n, v)| format!("{} => {}", quoted(n), quoted(v)))
            .collect()
    };
    if let Some(list) = params_pairs(o) {
        return Some(pairs(list));
    }
    let mut out = Vec::new();
    for (name, text) in url_parts(o)? {
        let shown = if name == "searchParams" {
            match pairs(crate::url::parse_form(&text)) {
                list if list.is_empty() => "URLSearchParams {}".into(),
                _ if level > cx.options.depth => cx.style("[URLSearchParams]", Style::Special),
                list => format!("URLSearchParams {{ {} }}", list.join(", ")),
            }
        } else {
            quoted(&text)
        };
        out.push(format!("{name}: {shown}"));
    }
    Some(out)
}

fn push_more(out: &mut Vec<String>, count: usize) {
    if count > 0 {
        out.push(format!(
            "... {count} more item{}",
            if count > 1 { "s" } else { "" }
        ));
    }
}

fn symbol_text(symbol: opon_vm::Symbol) -> String {
    let description = symbol.description().as_string();
    format!(
        "Symbol({})",
        description.map(|d| d.to_rust_string()).unwrap_or_default()
    )
}

fn regexp_text(rt: &mut Runtime, o: Object) -> Result<String> {
    let method = rt.names.to_string;
    let proto = rt.intrinsic(opon_vm::realm::Intrinsic::RegExpPrototype);
    let to_string = rt.get(proto, method)?;
    let text = rt.call(to_string, o.into(), &[])?;
    Ok(rt.to_string(text)?.to_rust_string())
}

fn date_text(rt: &mut Runtime, o: Object) -> String {
    let time = o
        .data::<opon_vm::builtins::date::DateData>()
        .expect("the caller checked")
        .time;
    if time.is_nan() {
        return "Invalid Date".into();
    }
    let proto = rt.intrinsic(opon_vm::realm::Intrinsic::DatePrototype);
    let text = rt
        .get_str(proto, "toISOString")
        .and_then(|f| rt.call(f, o.into(), &[]));
    match text {
        Ok(text) => text
            .as_string()
            .map(|s| s.to_rust_string())
            .unwrap_or_default(),
        Err(_) => {
            rt.take_exception();
            "Invalid Date".into()
        }
    }
}

/// Whether an object is an error, which knows its own stack.
pub fn is_error(o: Object) -> bool {
    o.data::<ErrorData>().is_some()
}

/// `inspect(value, options)` for code that shows itself.
fn inspect_function(rt: &mut Runtime) -> Object {
    let key = rt.key("inspect");
    rt.new_native_function(key, 2, inspect_native, 0)
}

fn inspect_native(rt: &mut Runtime, args: &opon_vm::Args) -> Result {
    let options = read_options(rt, args.get(1), InspectOptions::default())?;
    let text = inspect(rt, args.get(0), &options);
    Ok(rt.string_value(&text))
}

/// Options as `util.inspect` and `console.dir` take them.
pub fn read_options(
    rt: &mut Runtime,
    value: Value,
    defaults: InspectOptions,
) -> Result<InspectOptions> {
    use crate::host::{bool_option, option};
    let mut options = defaults;
    if !value.is_object() {
        return Ok(options);
    }
    options.colors = bool_option(rt, value, "colors", options.colors)?;
    options.show_hidden = bool_option(rt, value, "showHidden", options.show_hidden)?;
    options.custom = bool_option(rt, value, "customInspect", options.custom)?;
    let count = |n: f64| {
        if n >= usize::MAX as f64 {
            usize::MAX
        } else {
            n.max(0.0) as usize
        }
    };
    if let Some(depth) = option(rt, value, "depth")? {
        options.depth = if depth.is_null() {
            usize::MAX
        } else {
            count(rt.to_number(depth)?)
        };
    }
    if let Some(length) = option(rt, value, "breakLength")? {
        options.break_length = count(rt.to_number(length)?).min(1 << 30);
    }
    Ok(options)
}

/// `util.format`: `%s` and so on in the first argument, then the others.
pub fn format(rt: &mut Runtime, args: &[Value], options: &InspectOptions) -> Result<String> {
    let mut out = String::new();
    let mut rest = args;
    if let Some(template) = args.first().and_then(|a| a.as_string()) {
        let text = template.to_rust_string();
        rest = &args[1..];
        if rest.is_empty() || !text.contains('%') {
            out = text;
        } else {
            out = substitute(rt, &text, &mut rest, options)?;
        }
        if !rest.is_empty() {
            out.push(' ');
        }
    }
    for (i, &value) in rest.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        match value.as_string() {
            Some(s) => out.push_str(&s.to_rust_string()),
            None => out.push_str(&inspect(rt, value, options)),
        }
    }
    Ok(out)
}

fn substitute(
    rt: &mut Runtime,
    text: &str,
    args: &mut &[Value],
    options: &InspectOptions,
) -> Result<String> {
    let mut out = String::new();
    let mut parts = text.split('%');
    out.push_str(parts.next().unwrap_or(""));
    while let Some(part) = parts.next() {
        let Some(c) = part.chars().next() else {
            // `%%`, or a sign at the very end.
            out.push('%');
            match parts.next() {
                Some(next) => out.push_str(next),
                None => break,
            }
            continue;
        };
        let known = "sdifjoOc".contains(c);
        let (Some((&value, others)), true) = (args.split_first(), known) else {
            out.push('%');
            out.push_str(part);
            continue;
        };
        *args = others;
        let plain = InspectOptions {
            depth: 0,
            colors: false,
            ..*options
        };
        match c {
            's' => match value.as_object() {
                Some(o) if !is_error(o) && !o.is_callable() && !has_own_text(rt, o) => {
                    out.push_str(&inspect(rt, value, &plain))
                }
                _ if value.is_bigint() || value.is_number() || value.is_symbol() => {
                    out.push_str(&inspect(rt, value, &plain));
                }
                _ => out.push_str(&rt.to_string(value)?.to_rust_string()),
            },
            'd' | 'i' | 'f' => {
                if value.is_bigint() && c != 'f' {
                    out.push_str(&inspect(rt, value, &plain));
                } else if value.is_symbol() || value.is_object() && c == 'd' {
                    out.push_str("NaN");
                } else {
                    let n = if c == 'd' {
                        Value::number(rt.to_number(value)?)
                    } else {
                        let global = rt.realm.global;
                        let f =
                            rt.get_str(global, if c == 'i' { "parseInt" } else { "parseFloat" })?;
                        rt.call(f, Value::UNDEFINED, &[value])?
                    };
                    out.push_str(&inspect(rt, n, &plain));
                }
            }
            'j' => {
                let global = rt.realm.global;
                let json = rt.get_str(global, "JSON")?;
                let stringify = rt.key("stringify");
                let text = rt.invoke(json, stringify, &[value]);
                match rt.catch(text)? {
                    Ok(text) if text.is_string() => {
                        out.push_str(&rt.to_string(text)?.to_rust_string());
                    }
                    Ok(_) => out.push_str("undefined"),
                    Err(_) => out.push_str("[Circular]"),
                }
            }
            'o' => {
                let options = InspectOptions {
                    show_hidden: true,
                    depth: 4,
                    ..*options
                };
                out.push_str(&inspect(rt, value, &options));
            }
            'O' => out.push_str(&inspect(rt, value, options)),
            // CSS, which has no meaning here.
            _ => {}
        }
        out.push_str(&part[1..]);
    }
    Ok(out)
}

/// Whether an object has a `toString` that is not built in.
fn has_own_text(rt: &mut Runtime, o: Object) -> bool {
    let key = rt.names.to_string;
    peek(rt, o, key)
        .and_then(|f| f.as_object())
        .is_some_and(|f| f.kind() == Kind::Function)
}
