use alloc::vec::Vec;

use crate::{Atom, Ctx, Result, Value};

/// Rust representation of a JavaScript symbol.
#[derive(Debug, Clone, PartialEq, Hash)]
#[repr(transparent)]
pub struct Symbol<'js>(pub(crate) Value<'js>);

impl<'js> Symbol<'js> {
    fn new_inner(
        ctx: Ctx<'js>,
        description: Option<impl Into<Vec<u8>>>,
        is_global: bool,
    ) -> Result<Self> {
        let description = match description {
            Some(d) => Some(crate::StdString::from_utf8(d.into())?),
            None => None,
        };
        let symbol = ctx.in_realm(|rt| {
            let description = description.map(|d| rt.new_string(&d));
            match description {
                Some(key) if is_global => rt.symbol_for(key),
                _ => rt.new_symbol(description, 0),
            }
        });
        Ok(Symbol::from_js_value(ctx, symbol))
    }

    /// Create a new unique local symbol without a description (equivalent to `Symbol()`).
    pub fn new(ctx: Ctx<'js>) -> Result<Self> {
        Self::new_inner(ctx, None::<&str>, false)
    }

    /// Create a new unique local symbol with a description (equivalent to `Symbol(description)`).
    pub fn with_description(ctx: Ctx<'js>, description: impl Into<Vec<u8>>) -> Result<Self> {
        Self::new_inner(ctx, Some(description), false)
    }

    /// Create or retrieve a global symbol for the given key (equivalent to `Symbol.for(key)`).
    pub fn new_global(ctx: Ctx<'js>, description: impl Into<Vec<u8>>) -> Result<Self> {
        Self::new_inner(ctx, Some(description), true)
    }

    /// Get the symbol description
    pub fn description(&self) -> Result<Value<'js>> {
        let symbol = self.as_js_value().as_symbol().expect("a symbol");
        Ok(Value::from_js_value(
            self.ctx().clone(),
            symbol.description(),
        ))
    }

    /// Convert a symbol into a atom.
    pub fn as_atom(&self) -> Atom<'js> {
        Atom::from_value(self.0.ctx().clone(), &self.0)
            .expect("symbols should always convert to atoms")
    }
}

macro_rules! impl_symbols {
    ($($(#[$m:meta])? $fn_name:ident => $const_name:ident)*) => {
        impl<'js> Symbol<'js> {
            $(
            $(#[$m])*
            pub fn $fn_name(ctx: Ctx<'js>) -> Self {
                let symbol = ctx.rt().symbols.$const_name;
                Symbol::from_js_value(ctx, symbol)
            }
            )*
        }
    };
}

impl_symbols! {
    /// returns the symbol for `toPrimitive`
    to_primitive => to_primitive
    /// returns the symbol for `iterator`
    iterator => iterator
    /// returns the symbol for `match`
    r#match => match_
    /// returns the symbol for `matchAll`
    match_all => match_all
    /// returns the symbol for `replace`
    replace => replace
    /// returns the symbol for `search`
    search => search
    /// returns the symbol for `split`
    split => split
    /// returns the symbol for `hasInstance`
    has_instance => has_instance
    /// returns the symbol for `species`
    species => species
    /// returns the symbol for `unscopables`
    unscopables => unscopables
    /// returns the symbol for `asyncIterator`
    async_iterator => async_iterator
}

#[cfg(test)]
mod test {
    use crate::*;

    #[test]
    fn description() {
        test_with(|ctx| {
            let s: Symbol<'_> = ctx.eval("Symbol('foo bar baz')").unwrap();
            assert_eq!(
                s.description()
                    .unwrap()
                    .into_string()
                    .unwrap()
                    .to_string()
                    .unwrap(),
                "foo bar baz"
            );

            let s: Symbol<'_> = ctx.eval("Symbol()").unwrap();
            assert!(s.description().unwrap().is_undefined());
        });
    }

    #[test]
    fn new_without_description() {
        test_with(|ctx| {
            let s = Symbol::new(ctx).unwrap();
            assert!(s.description().unwrap().is_undefined());
        });
    }

    #[test]
    fn new_with_description() {
        test_with(|ctx| {
            let s = Symbol::with_description(ctx, "test").unwrap();
            assert_eq!(
                s.description()
                    .unwrap()
                    .into_string()
                    .unwrap()
                    .to_string()
                    .unwrap(),
                "test"
            );
        });
    }

    #[test]
    fn new_unique() {
        test_with(|ctx| {
            let a = Symbol::with_description(ctx.clone(), "same").unwrap();
            let b = Symbol::with_description(ctx, "same").unwrap();
            assert_ne!(a, b);
        });
    }

    #[test]
    fn new_global() {
        test_with(|ctx| {
            let a = Symbol::new_global(ctx.clone(), "shared").unwrap();
            let b = Symbol::new_global(ctx.clone(), "shared").unwrap();
            assert_eq!(a, b);

            // Should also match Symbol.for() from JS
            let c: Symbol<'_> = ctx.eval("Symbol.for('shared')").unwrap();
            assert_eq!(a, c);
        });
    }
}
