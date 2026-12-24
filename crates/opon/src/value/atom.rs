//! Atoms: property keys.

use crate::{Ctx, Result, String, Value};
use alloc::string::String as StdString;
use core::hash::Hash;
use opon_vm::{self as vm, PropertyKey, string::Text, symbol::Key};

mod predefined;
pub use predefined::PredefinedAtom;

/// An atom is a property key: an interned string, a symbol or an array index.
#[derive(Clone)]
#[repr(transparent)]
pub struct Atom<'js>(
    /// Holds a key, which looks like a value: an index is an int, though one
    /// that covers all 32 bits, and a string is an interned one.
    Value<'js>,
);

impl core::fmt::Debug for Atom<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Atom").field(&self.key().display()).finish()
    }
}

impl<'js> PartialEq for Atom<'js> {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl<'js> Eq for Atom<'js> {}

impl<'js> Hash for Atom<'js> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.key().0)
    }
}

impl<'js> Atom<'js> {
    #[inline(always)]
    pub(crate) fn from_key(ctx: Ctx<'js>, key: PropertyKey) -> Self {
        Atom(Value::from_js_value(ctx, vm::Value(key.0)))
    }
    #[inline(always)]
    pub(crate) fn key(&self) -> PropertyKey {
        PropertyKey(self.0.as_js_value().0)
    }
    /// For tracing.
    pub(crate) fn as_handle(&self) -> &Value<'js> {
        &self.0
    }

    /// Returns the [`Ctx`] object associated with this atom.
    pub fn ctx(&self) -> &Ctx<'js> {
        self.0.ctx()
    }

    /// Create a atom from a JavaScript value.
    pub fn from_value(ctx: Ctx<'js>, val: &Value<'js>) -> Result<Atom<'js>> {
        let key = ctx.run(|rt| rt.to_property_key(val.as_js_value()))?;
        Ok(Atom::from_key(ctx, key))
    }

    /// Create a atom from a `u32`
    pub fn from_u32(ctx: Ctx<'js>, val: u32) -> Result<Atom<'js>> {
        let key = ctx.rt().index_key(val as u64);
        Ok(Atom::from_key(ctx, key))
    }

    /// Create a atom from an `i32` via value
    pub fn from_i32(ctx: Ctx<'js>, val: i32) -> Result<Atom<'js>> {
        Atom::from_value(ctx.clone(), &Value::new_int(ctx, val))
    }

    /// Create a atom from a `bool` via value
    pub fn from_bool(ctx: Ctx<'js>, val: bool) -> Result<Atom<'js>> {
        Atom::from_value(ctx.clone(), &Value::new_bool(ctx, val))
    }

    /// Create a atom from a `f64` via value
    pub fn from_f64(ctx: Ctx<'js>, val: f64) -> Result<Atom<'js>> {
        Atom::from_value(ctx.clone(), &Value::new_float(ctx, val))
    }

    /// Create a atom from a Rust string
    #[inline]
    pub fn from_str(ctx: Ctx<'js>, name: &str) -> Result<Atom<'js>> {
        let key = Self::key_of_str(&ctx, name);
        Ok(Atom::from_key(ctx, key))
    }
    #[inline]
    pub(crate) fn key_of_str(ctx: &Ctx<'js>, name: &str) -> PropertyKey {
        let rt = ctx.rt();
        if name.is_ascii() {
            rt.text_key(Text::Latin1(name.as_bytes()))
        } else {
            rt.key(name)
        }
    }

    /// Creates an atom from a predefined atom.
    pub fn from_predefined(ctx: Ctx<'js>, predefined: PredefinedAtom) -> Atom<'js> {
        let key = predefined.key(ctx.rt());
        Atom::from_key(ctx, key)
    }

    /// The number, if the atom is an array index.
    pub fn as_index(&self) -> Option<u32> {
        self.key().as_index()
    }

    /// Whether the atom is a symbol.
    pub fn is_symbol(&self) -> bool {
        self.key().is_symbol()
    }

    /// Convert the atom to a Rust string.
    pub fn to_string(&self) -> Result<StdString> {
        self.to_js_string()?.to_string()
    }

    /// Convert the atom to a Rust string, replacing what is no valid Unicode.
    pub fn to_string_lossy(&self) -> Result<StdString> {
        self.to_js_string()?.to_string_lossy()
    }

    /// Convert the atom to a JavaScript string. For a symbol that is its
    /// description.
    pub fn to_js_string(&self) -> Result<String<'js>> {
        let rt = self.ctx().rt();
        let string = match self.key().get() {
            Key::Symbol(symbol) => symbol
                .description()
                .as_string()
                .unwrap_or(rt.empty_string()),
            Key::String(string) => string,
            Key::Index(n) => rt.index_string(n),
        };
        Ok(String::from_js_value(self.ctx().clone(), string))
    }

    /// Convert the atom to a JavaScript value: a string or a symbol.
    pub fn to_value(&self) -> Result<Value<'js>> {
        let value = self.key().to_value(self.ctx().rt());
        Ok(Value::from_js_value(self.ctx().clone(), value))
    }
}

#[cfg(test)]
mod test {
    use crate::*;
    #[test]
    fn to_string() {
        test_with(|ctx| {
            for text in ["", "hello", "hello\0😀"] {
                let atom = Atom::from_str(ctx.clone(), text).unwrap();
                assert_eq!(atom.to_string().unwrap(), text);
            }
            let atom = Atom::from_u32(ctx.clone(), 123).unwrap();
            assert_eq!(atom.to_string().unwrap(), "123");

            for source in [r#""\ud800""#, r#""\udfff""#] {
                let value: Value = ctx.eval(source).unwrap();
                let atom = Atom::from_value(ctx.clone(), &value).unwrap();
                assert!(matches!(atom.to_string(), Err(Error::Utf8(_))));
            }
        });
    }

    #[test]
    fn to_string_lossy() {
        test_with(|ctx| {
            for text in ["", "hello", "hello\0😀"] {
                let atom = Atom::from_str(ctx.clone(), text).unwrap();
                assert_eq!(atom.to_string_lossy().unwrap(), text);
            }
            let atom = Atom::from_u32(ctx.clone(), 123).unwrap();
            assert_eq!(atom.to_string_lossy().unwrap(), "123");

            for source in [r#""\ud800""#, r#""\udfff""#] {
                let value: Value = ctx.eval(source).unwrap();
                let atom = Atom::from_value(ctx.clone(), &value).unwrap();
                assert_eq!(atom.to_string_lossy().unwrap(), "\u{FFFD}");
            }
        });
    }

    #[test]
    fn to_value() {
        test_with(|ctx| {
            let local_symbol = Symbol::new(ctx.clone()).unwrap();
            for (atom, expected) in [
                (
                    Atom::from_bool(ctx.clone(), false).unwrap(),
                    String::from_str(ctx.clone(), "false").unwrap().into(),
                ),
                (
                    Atom::from_u32(ctx.clone(), 123).unwrap(),
                    String::from_str(ctx.clone(), "123").unwrap().into(),
                ),
                (
                    Atom::from_f64(ctx.clone(), 123.4).unwrap(),
                    String::from_str(ctx.clone(), "123.4").unwrap().into(),
                ),
                (
                    Atom::from_predefined(ctx.clone(), atom::PredefinedAtom::New),
                    String::from_str(ctx.clone(), "new").unwrap().into(),
                ),
                (
                    Atom::from_predefined(ctx.clone(), atom::PredefinedAtom::SymbolToStringTag),
                    ctx.eval("Symbol.toStringTag").unwrap(),
                ),
                (
                    Atom::from_value(ctx.clone(), &local_symbol).unwrap(),
                    local_symbol.into(),
                ),
            ] {
                let to_value = atom.to_value().unwrap();
                assert!(
                    to_value.strict_eq(&expected),
                    "{to_value:?} != {expected:?}",
                );
            }
        });
    }
}
