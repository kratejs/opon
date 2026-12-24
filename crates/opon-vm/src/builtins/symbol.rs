//! `Symbol`.

use crate::function::Args;
use crate::primitive::SymbolData;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::{PropertyKey, Symbol};
use crate::value::Value;

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(Intrinsic::SymbolPrototype, Intrinsic::ObjectPrototype, 6);
    let which = Intrinsic::SymbolConstructor;
    let ctor = rt.new_builtin_class(which, "Symbol", 0, constructor, proto, 17);
    rt.define_methods(ctor, &[("for", 1, symbol_for), ("keyFor", 1, key_for)]);
    for (name, symbol) in rt.symbols.all() {
        rt.define_builtin(ctor, name, symbol.into(), attr::NONE);
    }
    rt.define_methods(
        proto,
        &[("toString", 0, to_string), ("valueOf", 0, value_of)],
    );
    rt.define_getter(proto, "description", description);
    rt.define_tag(proto, "Symbol");
    rt.define_symbol_method(
        proto,
        rt.symbols.to_primitive,
        1,
        value_of,
        attr::CONFIGURABLE,
    );
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    if args.is_construct() {
        return rt.throw_type("Symbol is not a constructor");
    }
    let description = match args.get(0) {
        Value::UNDEFINED => None,
        value => Some(rt.to_string(value)?),
    };
    Ok(rt.new_symbol(description, 0).into())
}

fn this_symbol(rt: &mut Runtime, args: &Args) -> Result<Symbol> {
    let value = match args.this.as_object().and_then(|o| o.data::<SymbolData>()) {
        Some(data) => data.0,
        None => args.this,
    };
    match value.as_symbol() {
        Some(symbol) => Ok(symbol),
        None => {
            let what = rt.describe(args.this);
            rt.throw_type(&format!("{what} is not a symbol"))
        }
    }
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let symbol = this_symbol(rt, args)?;
    let mut out = crate::string::StringBuilder::new();
    out.push_str("Symbol(");
    if let Some(description) = symbol.description().as_string() {
        out.push_text(description.text());
    }
    out.push_str(")");
    Ok(out.finish(rt).into())
}
fn value_of(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_symbol(rt, args)?.into())
}
fn description(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_symbol(rt, args)?.description())
}

fn symbol_for(rt: &mut Runtime, args: &Args) -> Result {
    let key = rt.to_string(args.get(0))?;
    Ok(rt.registered_symbol(key).into())
}

fn key_for(rt: &mut Runtime, args: &Args) -> Result {
    let Some(symbol) = args.get(0).as_symbol() else {
        let what = rt.describe(args.get(0));
        return rt.throw_type(&format!("{what} is not a symbol"));
    };
    debug_assert!(!PropertyKey::symbol(symbol).is_private());
    Ok(if symbol.is_registered() {
        symbol.description()
    } else {
        Value::UNDEFINED
    })
}
