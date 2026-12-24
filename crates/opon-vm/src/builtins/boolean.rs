//! `Boolean`.

use crate::convert::to_boolean;
use crate::function::Args;
use crate::primitive::BooleanData;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::value::Value;

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 1] = {
    use crate::simple::Simple;
    [(constructor, Simple::Any)]
};

pub(crate) fn init(rt: &mut Runtime) {
    // The prototype is itself a Boolean object.
    let parent = rt.intrinsic(Intrinsic::ObjectPrototype);
    let proto = rt.new_native(Some(parent), BooleanData(Value::FALSE));
    rt.set_prototype_intrinsic(Intrinsic::BooleanPrototype, proto, 3);
    let which = Intrinsic::BooleanConstructor;
    rt.new_builtin_class(which, "Boolean", 1, constructor, proto, 0);
    rt.define_methods(
        proto,
        &[("toString", 0, to_string), ("valueOf", 0, value_of)],
    );
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    let value = Value::bool(to_boolean(args.get(0)));
    if !args.is_construct() {
        return Ok(value);
    }
    let proto = rt.prototype_for(args.new_target, Intrinsic::BooleanPrototype)?;
    Ok(rt.new_wrapper(value, proto).into())
}

fn this_boolean(rt: &mut Runtime, args: &Args, method: &str) -> Result {
    if args.this.is_bool() {
        return Ok(args.this);
    }
    match args.this.as_object().and_then(|o| o.data::<BooleanData>()) {
        Some(data) => Ok(data.0),
        None => rt.throw_type(&format!(
            "Boolean.prototype.{method} requires that 'this' be a Boolean"
        )),
    }
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let value = this_boolean(rt, args, "toString")?;
    Ok(rt.to_string(value)?.into())
}
fn value_of(rt: &mut Runtime, args: &Args) -> Result {
    this_boolean(rt, args, "valueOf")
}
