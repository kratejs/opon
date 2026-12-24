//! `types`: what kind of object a value is.

use crate::support::{Binding, methods};
use opon_vm::builtins::collections;
use opon_vm::cell::Kind;
use opon_vm::error::ErrorData;
use opon_vm::function::{NativeFn, js};
use opon_vm::{Args, Object, Result, Runtime, Value};

pub static BINDING: Binding = Binding {
    name: "types",
    init,
};

macro_rules! kinds {
    ($($name:literal => $kind:pat),* $(,)?) => {
        &[$(($name, |_, args| Ok(matches!(args.get(0).kind(), Some($kind)).into()))),*]
    };
}
/// Those that a look at the cell's kind decides.
const KINDS: &[(&str, NativeFn)] = kinds! {
    "isArgumentsObject" => Kind::Arguments,
    "isArrayBuffer" => Kind::ArrayBuffer,
    "isBigIntObject" => Kind::BigIntObject,
    "isBooleanObject" => Kind::Boolean,
    "isDate" => Kind::Date,
    "isGeneratorObject" => Kind::Generator | Kind::AsyncGenerator,
    "isMap" => Kind::Map,
    "isModuleNamespaceObject" => Kind::ModuleNamespace,
    "isNumberObject" => Kind::Number,
    "isPromise" => Kind::Promise,
    "isProxy" => Kind::Proxy | Kind::CallableProxy,
    "isRegExp" => Kind::RegExp,
    "isSet" => Kind::Set,
    "isSharedArrayBuffer" => Kind::SharedArrayBuffer,
    "isStringObject" => Kind::StringObject,
    "isSymbolObject" => Kind::SymbolObject,
    "isWeakMap" => Kind::WeakMap,
    "isWeakSet" => Kind::WeakSet,
    "isAnyArrayBuffer" => Kind::ArrayBuffer | Kind::SharedArrayBuffer,
    "isBoxedPrimitive" => Kind::Boolean | Kind::Number | Kind::StringObject | Kind::SymbolObject
        | Kind::BigIntObject,
};

/// An opaque pointer of an add-on, which `util.types.isExternal` recognises.
pub struct External(pub usize);
impl opon_vm::object::NativeData for External {
    const KIND: Kind = Kind::Native;
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(rt, target, KINDS);
    methods(
        rt,
        target,
        &[
            ("isExternal", |_, args| {
                Ok(args
                    .get(0)
                    .as_object()
                    .is_some_and(|o| o.data::<External>().is_some())
                    .into())
            }),
            ("isNativeError", |_, args| {
                Ok(args
                    .get(0)
                    .as_object()
                    .is_some_and(|o| o.data::<ErrorData>().is_some())
                    .into())
            }),
            ("isAsyncFunction", |_, args| {
                Ok(flags(args, |is_async, _| is_async))
            }),
            ("isGeneratorFunction", |_, args| {
                Ok(flags(args, |_, is_generator| is_generator))
            }),
            ("isMapIterator", |_, args| Ok(is_iterator(args, true))),
            ("isSetIterator", |_, args| Ok(is_iterator(args, false))),
        ],
    );
    Ok(())
}

fn flags(args: &Args, f: fn(bool, bool) -> bool) -> Value {
    match args
        .get(0)
        .as_object()
        .filter(|o| o.kind() == Kind::Function)
    {
        Some(o) => {
            let flags = js(o).code.flags;
            f(flags.is_async, flags.is_generator).into()
        }
        None => false.into(),
    }
}

fn is_iterator(args: &Args, of_map: bool) -> Value {
    let Some(o) = args
        .get(0)
        .as_object()
        .filter(|o| o.kind() == Kind::Iterator)
    else {
        return false.into();
    };
    (collections::iterated_kind(o) == Some(if of_map { Kind::Map } else { Kind::Set })).into()
}
