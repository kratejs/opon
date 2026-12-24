//! `primordials`: copies of the language's built-in functions, which Node's
//! library uses so that programs cannot get in its way.
//!
//! This is the first half of `internal/per_context/primordials.js`, which
//! takes up a good part of starting. The rest of that file runs as it is, on
//! the object made here.

use opon_vm::cell::Kind;
use opon_vm::function::NativeFn;
use opon_vm::props::{KeyFilter, Property};
use opon_vm::realm::Intrinsic;
use opon_vm::shape::attr;
use opon_vm::symbol::{Key, PropertyKey};
use opon_vm::{Args, Object, Result, Runtime, Value};

/// Those that also get a variant that takes an array of arguments.
const VARARGS: [&str; 10] = [
    "ArrayOf",
    "ArrayPrototypePush",
    "ArrayPrototypeUnshift",
    "MathHypot",
    "MathMax",
    "MathMin",
    "StringFromCharCode",
    "StringFromCodePoint",
    "StringPrototypeConcat",
    "TypedArrayOf",
];

const NAMESPACES: [&str; 5] = ["Atomics", "JSON", "Math", "Proxy", "Reflect"];
const CLASSES: [&str; 38] = [
    "AggregateError",
    "Array",
    "ArrayBuffer",
    "BigInt",
    "BigInt64Array",
    "BigUint64Array",
    "Boolean",
    "DataView",
    "Date",
    "Error",
    "EvalError",
    "FinalizationRegistry",
    "Float32Array",
    "Float64Array",
    "Function",
    "Int16Array",
    "Int32Array",
    "Int8Array",
    "Iterator",
    "Map",
    "Number",
    "Object",
    "RangeError",
    "ReferenceError",
    "RegExp",
    "Set",
    "String",
    "Symbol",
    "SyntaxError",
    "TypeError",
    "URIError",
    "Uint16Array",
    "Uint32Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "WeakMap",
    "WeakRef",
    "WeakSet",
];

/// `f(self, ...args)` for `self.f(...args)`.
fn uncurried(rt: &mut Runtime, args: &Args) -> Result {
    let rest = args.list.get(1..).unwrap_or(&[]);
    rt.call(args.data(0), args.get(0), rest)
}
/// `f(args)` for `self.f(...args)`, with `self` known.
fn applied(rt: &mut Runtime, args: &Args) -> Result {
    let list = rt.list_from_array_like(args.get(0))?;
    rt.call(args.data(0), args.data(1), &list)
}
/// `f(self, args)` for `self.f(...args)`.
fn applied_uncurried(rt: &mut Runtime, args: &Args) -> Result {
    let list = rt.list_from_array_like(args.get(1))?;
    rt.call(args.data(0), args.get(0), &list)
}
/// `f(...args)` for `self.f(...args)`, with `self` known.
fn bound(rt: &mut Runtime, args: &Args) -> Result {
    rt.call(args.data(0), args.data(1), args.list)
}

pub fn uncurry(rt: &mut Runtime, f: Value) -> Value {
    rt.new_native_closure(uncurried, 0, [f, Value::UNDEFINED])
        .into()
}

#[derive(Clone, Copy, PartialEq)]
enum Copy {
    /// Functions as they are.
    Plain,
    /// Functions with their holder as `this`.
    Bound,
    /// Functions that take `this` first.
    Prototype,
}

struct Copier {
    target: Object,
    name: String,
}

impl Copier {
    fn put(&mut self, rt: &mut Runtime, value: Value, attrs: u8) {
        let key = rt.key(&self.name);
        rt.put_own(self.target, key, value, attrs);
    }

    fn copy(&mut self, rt: &mut Runtime, source: Object, prefix: &str, how: Copy) -> Result<()> {
        let keys = rt.own_keys(source, KeyFilter::All)?;
        for &key in keys.iter() {
            let key = rt.to_property_key(key)?;
            let Some(property) = rt.get_own_property(source, key)? else {
                continue;
            };
            self.copy_property(rt, source, prefix, key, property, how);
        }
        Ok(())
    }

    fn copy_property(
        &mut self,
        rt: &mut Runtime,
        source: Object,
        prefix: &str,
        key: PropertyKey,
        property: Property,
        how: Copy,
    ) {
        let new_key = new_key(key);
        if let Some(accessor) = property.accessor() {
            for (what, f) in [("Get", accessor.get()), ("Set", accessor.set())] {
                if !f.is_undefined() {
                    let f = uncurry(rt, f);
                    self.name = format!("{prefix}{what}{new_key}");
                    self.put(rt, f, property.attrs & attr::ENUMERABLE);
                }
            }
            return;
        }
        let value = property.value;
        self.name = format!("{prefix}{new_key}");
        let is_function = opon_vm::function::is_callable(value);
        let copy = match how {
            Copy::Bound if is_function => rt
                .new_native_closure(bound, 0, [value, source.into()])
                .into(),
            Copy::Prototype if is_function => uncurry(rt, value),
            _ => value,
        };
        self.put(rt, copy, property.attrs);
        if VARARGS.contains(&&*self.name) {
            let f: (NativeFn, Value) = match how {
                Copy::Prototype => (applied_uncurried, Value::UNDEFINED),
                _ => (applied, source.into()),
            };
            let f = rt.new_native_closure(f.0, 0, [value, f.1]);
            self.name.push_str("Apply");
            self.put(rt, f.into(), 0);
        }
    }

    fn class(&mut self, rt: &mut Runtime, name: &str, statics: Copy) -> Result<()> {
        let class = rt.get_str(rt.realm.global, name)?;
        self.class_from(rt, name, class, statics)
    }
    fn class_from(
        &mut self,
        rt: &mut Runtime,
        name: &str,
        class: Value,
        statics: Copy,
    ) -> Result<()> {
        self.name = name.to_string();
        self.put(rt, class, attr::ALL);
        let class = class.as_object().expect("constructors are objects");
        self.copy(rt, class, name, statics)?;
        let proto = rt.get(class, rt.names.prototype)?;
        let proto = proto.as_object().expect("they have prototypes");
        self.copy(rt, proto, &format!("{name}Prototype"), Copy::Prototype)
    }
}

/// `SymbolIterator` for `Symbol.iterator`, `Push` for `push`.
fn new_key(key: PropertyKey) -> String {
    let text = match key.get() {
        Key::Symbol(symbol) => {
            let description = symbol.description().as_string().map(|s| s.to_rust_string());
            let description = description.unwrap_or_default();
            return format!(
                "Symbol{}",
                capitalize(description.strip_prefix("Symbol.").unwrap_or(&description))
            );
        }
        Key::String(s) => s.to_rust_string(),
        Key::Index(n) => n.to_string(),
    };
    capitalize(&text)
}
fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or(String::new(), |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Copies the current realm's built-ins.
pub fn new(rt: &mut Runtime) -> Result<Object> {
    let target = rt.new_object();
    let global = rt.realm.global;
    let mut copier = Copier {
        target,
        name: String::new(),
    };
    let uncurry_this: NativeFn = |rt, args| Ok(uncurry(rt, args.get(0)));
    let apply_bind: NativeFn = |rt, args| {
        let f: NativeFn = if args.len() > 1 {
            applied
        } else {
            applied_uncurried
        };
        Ok(rt
            .new_native_closure(f, 0, [args.get(0), args.get(1)])
            .into())
    };
    for (name, f) in [("uncurryThis", uncurry_this), ("applyBind", apply_bind)] {
        copier.name = name.to_string();
        let key = rt.key(name);
        let f = rt.new_native_function(key, 1, f, 0);
        copier.put(rt, f.into(), attr::ALL);
    }
    for name in [
        "Proxy",
        "globalThis",
        "decodeURI",
        "decodeURIComponent",
        "encodeURI",
        "encodeURIComponent",
        "escape",
        "eval",
        "unescape",
    ] {
        let value = rt.get_str(global, name)?;
        copier.name = name.to_string();
        copier.put(rt, value, attr::ALL);
    }
    for name in NAMESPACES {
        let namespace = rt
            .get_str(global, name)?
            .as_object()
            .expect("a namespace object");
        copier.copy(rt, namespace, name, Copy::Plain)?;
    }
    for name in CLASSES {
        copier.class(rt, name, Copy::Plain)?;
    }
    copier.class(rt, "Promise", Copy::Bound)?;
    let typed_array = rt.intrinsic(Intrinsic::TypedArrayConstructor);
    copier.class_from(rt, "TypedArray", typed_array.into(), Copy::Prototype)?;
    for (name, which) in [
        ("ArrayIteratorPrototype", Intrinsic::ArrayIteratorPrototype),
        ("AsyncFunctionPrototype", Intrinsic::AsyncFunctionPrototype),
        (
            "AsyncGeneratorFunctionPrototype",
            Intrinsic::AsyncGeneratorFunctionPrototype,
        ),
        ("AsyncIteratorPrototype", Intrinsic::AsyncIteratorPrototype),
        (
            "GeneratorFunctionPrototype",
            Intrinsic::GeneratorFunctionPrototype,
        ),
        (
            "IteratorHelperPrototype",
            Intrinsic::IteratorHelperPrototype,
        ),
        ("MapIteratorPrototype", Intrinsic::MapIteratorPrototype),
        (
            "RegExpStringIteratorPrototype",
            Intrinsic::RegExpStringIteratorPrototype,
        ),
        ("SetIteratorPrototype", Intrinsic::SetIteratorPrototype),
        (
            "StringIteratorPrototype",
            Intrinsic::StringIteratorPrototype,
        ),
        (
            "WrapForValidIteratorPrototype",
            Intrinsic::WrapForValidIteratorPrototype,
        ),
    ] {
        let proto = rt.intrinsic(which);
        copier.name = name.to_string();
        copier.put(rt, proto.into(), attr::ALL);
        copier.copy(rt, proto, name, Copy::Prototype)?;
    }
    debug_assert!(target.kind() == Kind::Object);
    Ok(target)
}
