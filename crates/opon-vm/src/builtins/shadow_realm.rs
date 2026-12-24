//! `ShadowRealm`: code in a realm of its own, to which only primitives and
//! wrapped functions pass.

use crate::cell::Kind;
use crate::code::Source;
use crate::eval::to_wtf8;
use crate::function::Args;
use crate::heap::Marker;
use crate::object::NativeData;
use crate::realm::{Intrinsic, Realm};
use crate::runtime::{Result, Runtime};
use crate::value::Value;

struct ShadowRealmData {
    realm: Realm,
}
impl NativeData for ShadowRealmData {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.realm.as_cell());
    }
}

pub(crate) fn init(rt: &mut Runtime) {
    let proto = rt.new_prototype(
        Intrinsic::ShadowRealmPrototype,
        Intrinsic::ObjectPrototype,
        4,
    );
    let which = Intrinsic::ShadowRealmConstructor;
    rt.new_builtin_class(which, "ShadowRealm", 0, constructor, proto, 0);
    rt.define_methods(
        proto,
        &[("evaluate", 1, evaluate), ("importValue", 2, import_value)],
    );
    rt.define_tag(proto, "ShadowRealm");
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "ShadowRealm")?;
    let proto = rt.prototype_for(args.new_target, Intrinsic::ShadowRealmPrototype)?;
    let realm = rt.new_realm();
    // The object keeps it alive, and so does every function made in it.
    rt.release_realm(realm);
    Ok(rt.new_native(Some(proto), ShadowRealmData { realm }).into())
}

fn this_realm(rt: &mut Runtime, args: &Args, method: &str) -> Result<Realm> {
    match args
        .this
        .as_object()
        .and_then(|o| o.data::<ShadowRealmData>())
    {
        Some(data) => Ok(data.realm),
        None => rt.throw_type(&format!(
            "ShadowRealm.prototype.{method} requires that 'this' be a ShadowRealm"
        )),
    }
}

/// `PerformShadowRealmEval`
fn evaluate(rt: &mut Runtime, args: &Args) -> Result {
    let realm = this_realm(rt, args, "evaluate")?;
    let Some(source) = args.get(0).as_string() else {
        return rt.throw_type("ShadowRealm.prototype.evaluate expects a string");
    };
    let source = Source::new("<ShadowRealm>", to_wtf8(source));
    // Syntax errors are this realm's.
    let unit = rt.compile_eval(&source)?;
    let result = rt.in_realm(realm, |rt| rt.run_eval(unit, source));
    let value = without_error(rt, result)?;
    wrap(rt, value)
}

/// Replaces an exception from the other realm by a TypeError of this one.
fn without_error(rt: &mut Runtime, result: Result) -> Result {
    match rt.catch(result)? {
        Ok(value) => Ok(value),
        Err(error) => {
            let what = match error.as_object() {
                Some(o) => rt.stack_text(o, None, &[]),
                None => rt.describe(error),
            };
            rt.throw_type(&format!("ShadowRealm: the other realm threw {what}"))
        }
    }
}

/// `GetWrappedValue` for the current realm.
fn wrap(rt: &mut Runtime, value: Value) -> Result {
    let Some(target) = value.as_object() else {
        return Ok(value);
    };
    if !target.is_callable() {
        return rt.throw_type("An object cannot pass between a ShadowRealm and its creator");
    }
    // `WrappedFunctionCreate`
    let wrapped = rt.new_native_closure(call_wrapped, 0, [value, Value::UNDEFINED]);
    rt.materialize_function(wrapped);
    let named = super::function::copy_name_and_length(rt, wrapped, target, "", 0);
    without_error(rt, named.map(|()| wrapped.into()))
}

/// `[[Call]]` of a wrapped function. The current realm is the wrapper's.
fn call_wrapped(rt: &mut Runtime, args: &Args) -> Result {
    let target = args.data(0);
    let realm = rt.function_realm(target.as_object().expect("a function"))?;
    let mut list = crate::object::List::with_capacity(rt, args.len());
    for &value in args.list {
        let value = wrap_for(rt, realm, value)?;
        list.push(rt, value);
    }
    let this = wrap_for(rt, realm, args.this)?;
    let result = rt.call(target, this, &list);
    let value = without_error(rt, result)?;
    wrap(rt, value)
}

/// Wraps a value for another realm. Failing is an error of this one.
fn wrap_for(rt: &mut Runtime, realm: Realm, value: Value) -> Result {
    if !value.is_object() {
        return Ok(value);
    }
    let result = rt.in_realm(realm, |rt| wrap(rt, value));
    without_error(rt, result)
}

/// `ShadowRealm.prototype.importValue`
fn import_value(rt: &mut Runtime, args: &Args) -> Result {
    let realm = this_realm(rt, args, "importValue")?;
    let specifier = rt.to_string(args.get(0))?;
    let Some(name) = args.get(1).as_string() else {
        return rt.throw_type("ShadowRealm.prototype.importValue expects a string as export name");
    };
    // Relative names are resolved against the code that calls this.
    let Some(code) = rt.running_code() else {
        return rt.throw_type("ShadowRealm.prototype.importValue needs a calling script");
    };
    let result = rt.in_realm(realm, |rt| {
        crate::module::import_call(rt, code, specifier.into(), Value::UNDEFINED, 0)
    });
    let inner = without_error(rt, result)?.as_object().expect("a promise");
    let done = rt.new_native_closure(import_done, 1, [name.into(), Value::UNDEFINED]);
    let failed = rt.new_native_closure(import_failed, 1, [Value::UNDEFINED; 2]);
    let constructor = rt.intrinsic(Intrinsic::PromiseConstructor);
    let capability = rt.new_capability(constructor.into())?;
    rt.promise_then(inner, done.into(), failed.into(), Some(capability));
    Ok(capability.promise)
}

/// Takes the wanted export out of the module's namespace.
fn import_done(rt: &mut Runtime, args: &Args) -> Result {
    let exports = args.get(0).as_object().expect("a namespace");
    let key = rt.to_property_key(args.data(0))?;
    if !rt.has_own_property(exports, key)? {
        return rt.throw_type(&format!(
            "The module has no export named '{}'",
            key.display()
        ));
    }
    let value = rt.get(exports, key)?;
    wrap(rt, value)
}
fn import_failed(rt: &mut Runtime, args: &Args) -> Result {
    let error = rt.throw(args.get(0));
    without_error(rt, error)
}
