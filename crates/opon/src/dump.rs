//! Values as text, for debugging. Runs no JavaScript code and changes
//! nothing.

use opon_vm::{
    Object, PropertyKey, Runtime, Value,
    cell::Kind,
    promise::{PromiseData, PromiseState},
    shape::attr,
    symbol::Key,
    typed_array::TypedArrayData,
};
use std::fmt::Write;

/// Longer strings and lists are cut off.
const MAX_ITEMS: usize = 100;

struct Dump<'a> {
    rt: &'a mut Runtime,
    out: String,
    /// Objects being written, which a cycle leads back to.
    path: Vec<Object>,
    depth: usize,
}

pub(crate) fn dump(rt: &mut Runtime, value: Value, depth: usize) -> String {
    let mut dump = Dump {
        rt,
        out: String::new(),
        path: Vec::new(),
        depth,
    };
    dump.value(value);
    dump.out
}

impl Dump<'_> {
    fn value(&mut self, value: Value) {
        let done = if let Some(s) = value.as_string() {
            let text: String = s.to_rust_string().chars().take(MAX_ITEMS * 10).collect();
            write!(self.out, "{text:?}")
        } else if value.is_bigint() {
            let digits = opon_vm::bigint::to_string(self.rt, value, 10);
            let digits = digits.map_or_else(|_| "?".into(), |s| s.to_rust_string());
            self.rt.catch_any();
            write!(self.out, "{digits}n")
        } else if let Some(symbol) = value.as_symbol() {
            write!(self.out, "{}", PropertyKey::symbol(symbol).display())
        } else if value.is_number() {
            let text = self.rt.number_to_string(value).to_rust_string();
            let sign = if value.is_double() && value.as_double().to_bits() == 1 << 63 {
                "-"
            } else {
                ""
            };
            write!(self.out, "{sign}{text}")
        } else if let Some(o) = value.as_object() {
            self.object(o);
            Ok(())
        } else {
            write!(self.out, "{value:?}")
        };
        done.expect("strings can be written to");
    }

    fn object(&mut self, o: Object) {
        if self.path.contains(&o) {
            self.out.push_str("[Circular]");
            return;
        }
        if self.path.len() >= self.depth {
            self.out
                .push_str(if o.is_array_kind() { "[...]" } else { "{...}" });
            return;
        }
        self.path.push(o);
        if let Some(name) = self.label(o) {
            self.out.push_str(&name);
            self.out.push(' ');
        }
        let is_array = o.is_array_kind();
        self.out.push(if is_array { '[' } else { '{' });
        let mut count = 0;
        let mut separate = |out: &mut String| {
            out.push_str(if count == 0 { " " } else { ", " });
            count += 1;
            count <= MAX_ITEMS
        };
        let mut cut = false;
        for i in self.rt.element_keys(o) {
            if !separate(&mut self.out) {
                cut = true;
                break;
            }
            let Some((value, attrs)) = o.element(i) else {
                continue;
            };
            if !is_array {
                let _ = write!(self.out, "{i}: ");
            }
            self.slot(value, attrs);
        }
        let shape = o.shape(self.rt);
        for (slot, entry) in shape.entries().iter().enumerate() {
            if entry.key == PropertyKey::NONE {
                continue;
            }
            if cut || !separate(&mut self.out) {
                cut = true;
                break;
            }
            let _ = match entry.key.get() {
                Key::Symbol(_) => write!(self.out, "[{}]: ", entry.key.display()),
                _ => write!(self.out, "{}: ", entry.key.display()),
            };
            self.slot(o.slot(shape, slot), entry.attrs);
        }
        if cut {
            self.out.push_str("...");
        }
        self.out.push_str(if count > 0 { " " } else { "" });
        self.out.push(if is_array { ']' } else { '}' });
        self.path.pop();
    }

    fn slot(&mut self, value: Value, attrs: u8) {
        if attrs & attr::ACCESSOR != 0 {
            self.out.push_str("[Accessor]");
        } else {
            self.value(value);
        }
    }

    /// What kind of object it is, if that is not plain to see.
    fn label(&mut self, o: Object) -> Option<String> {
        Some(match o.kind() {
            Kind::Object | Kind::Array => return None,
            Kind::Promise => {
                let data = o.data::<PromiseData>()?;
                let (state, value) = (data.state, data.value);
                let mark = std::mem::take(&mut self.out);
                self.value(value);
                let text = std::mem::replace(&mut self.out, mark);
                match state {
                    PromiseState::Pending => "Promise(pending)".into(),
                    PromiseState::Fulfilled => format!("Promise(fulfilled: {text})"),
                    PromiseState::Rejected => format!("Promise(rejected: {text})"),
                }
            }
            Kind::TypedArray => {
                let element = o.data::<TypedArrayData>()?.element;
                let length = opon_vm::typed_array::length(o).unwrap_or(0);
                format!("{}Array({length})", element.name())
            }
            Kind::Native => "Native".into(),
            kind => format!("{kind:?}"),
        })
    }
}
