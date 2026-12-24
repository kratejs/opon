use core::marker::PhantomData;

use crate::{Context, Result, Runtime, util::Sealed};
#[cfg(feature = "futures")]
use crate::{context::AsyncContext, runtime::AsyncRuntime};
use opon_vm::{self as vm, Args, Value, shape::attr};

/// A set of intrinsics, as bits.
#[derive(Clone, Copy)]
pub struct Intrinsics(u32);

/// A set of built-in objects that a context can have.
pub trait Intrinsic: Sealed {
    #[doc(hidden)]
    const SET: Intrinsics;
}

/// Used for building a [`Context`](struct.Context.html) with a specific set of intrinsics
pub struct ContextBuilder<I>(PhantomData<I>);

macro_rules! intrinsic_impls {
    (@builtin: $($(#[$meta:meta])* $name:ident $bit:literal,)*) => {
        $(
            $(#[$meta])*
            pub struct $name;
            impl crate::util::Sealed for $name { }

            impl Intrinsic for $name {
                const SET: Intrinsics = Intrinsics(1 << $bit);
            }
        )*
    };

    (@tuple: $($($name:ident)*,)*) => {
        $(
            impl<$($name,)*> crate::util::Sealed for ($($name,)*) { }

            impl<$($name,)*> Intrinsic for ($($name,)*)
            where
                $($name: Intrinsic,)*
            {
                const SET: Intrinsics = Intrinsics(0 $(| $name::SET.0)*);
            }
        )*
    }
}

/// A marker types for intrinsic
///
/// The base objects (`Object`, `Function`, `Array`, the errors, ...) are always there. A context
/// without `Eval` refuses to run code from strings that JavaScript passes to `eval` or `Function`;
/// [`Ctx::eval`](crate::Ctx::eval) works in any case.
pub mod intrinsic {
    use super::{Intrinsic, Intrinsics};

    intrinsic_impls! {
        @builtin:
        /// Add Date object support
        Date 0,
        /// Add evaluation support
        Eval 1,
        /// Add RegExp compiler
        RegExpCompiler 2,
        /// Add RegExp object support
        RegExp 3,
        /// Add JSON parse and stringify
        Json 4,
        /// Add Proxy object support
        Proxy 5,
        /// Add MapSet object support
        MapSet 6,
        /// Add Typed Arrays support
        TypedArrays 7,
        /// Add Promise object support
        Promise 8,
        /// Add Performance support
        Performance 9,
        /// Add WeakRef support
        WeakRef 10,
        /// Add DOMException
        DOMException 11,
        /// Add Temporal
        Temporal 12,
        /// Add Intl
        Intl 13,
        /// Add ShadowRealm
        ShadowRealm 14,
    }

    /// Add none intrinsics
    pub type None = ();

    /// Add all intrinsics
    pub type All = (
        Date,
        Eval,
        RegExpCompiler,
        RegExp,
        Json,
        Proxy,
        MapSet,
        TypedArrays,
        Promise,
        Performance,
        WeakRef,
        DOMException,
        Temporal,
        Intl,
        ShadowRealm,
    );
}

intrinsic_impls! {
    @tuple:
    ,
    A,
    A B,
    A B C,
    A B C D,
    A B C D E,
    A B C D E F,
    A B C D E F G,
    A B C D E F G H,
    A B C D E F G H I,
    A B C D E F G H I J,
    A B C D E F G H I J K,
    A B C D E F G H I J K L,
    A B C D E F G H I J K L M,
    A B C D E F G H I J K L M N,
    A B C D E F G H I J K L M N O,
    A B C D E F G H I J K L M N O P,
    A B C D E F G H I J K L M N O P R,
}

impl Default for ContextBuilder<()> {
    fn default() -> Self {
        ContextBuilder(PhantomData)
    }
}

impl<I: Intrinsic> ContextBuilder<I> {
    pub fn with<J: Intrinsic>(self) -> ContextBuilder<(I, J)> {
        ContextBuilder(PhantomData)
    }

    pub fn build(self, runtime: &Runtime) -> Result<Context> {
        Context::custom::<I>(runtime)
    }

    #[cfg(feature = "futures")]
    pub async fn build_async(self, runtime: &AsyncRuntime) -> Result<AsyncContext> {
        AsyncContext::custom::<I>(runtime).await
    }
}

/// The globals of each intrinsic, by its bit.
const GLOBALS: &[&[&str]] = &[
    &["Date"],
    &["eval"],
    &[],
    &["RegExp"],
    &["JSON"],
    &["Proxy"],
    &["Map", "Set", "WeakMap", "WeakSet"],
    &[
        "ArrayBuffer",
        "SharedArrayBuffer",
        "DataView",
        "Atomics",
        "Int8Array",
        "Uint8Array",
        "Uint8ClampedArray",
        "Int16Array",
        "Uint16Array",
        "Int32Array",
        "Uint32Array",
        "BigInt64Array",
        "BigUint64Array",
        "Float16Array",
        "Float32Array",
        "Float64Array",
    ],
    &["Promise", "queueMicrotask"],
    &["performance"],
    &["WeakRef", "FinalizationRegistry"],
    &["DOMException"],
    &["Temporal"],
    &["Intl"],
    &["ShadowRealm"],
];
const EVAL: u32 = 1 << 1;
const PROMISE: u32 = 1 << 8;
const PERFORMANCE: u32 = 1 << 9;
const DOM_EXCEPTION: u32 = 1 << 11;

/// Gives a new realm, which has everything the engine has, what was asked for.
pub(crate) fn set_up(rt: &mut vm::Runtime, set: Intrinsics) {
    let global = rt.realm.global;
    if set.0 & PROMISE != 0 {
        rt.define_method_fn(global, "queueMicrotask", 1, queue_microtask, 0);
    }
    if set.0 & PERFORMANCE != 0 {
        add_performance(rt, global);
    }
    if set.0 & DOM_EXCEPTION != 0 {
        rt.define_lazy(global, "DOMException", attr::HIDDEN, dom_exception);
    }
    for (bit, names) in GLOBALS.iter().enumerate() {
        if set.0 & 1 << bit == 0 {
            for name in *names {
                let key = rt.key(name);
                // The property is configurable and there are no traps to fail.
                let _ = rt.delete_property(global, key);
            }
        }
    }
    #[cfg(feature = "std")]
    crate::std_modules::init(rt);
    let mut realm = rt.realm;
    realm.no_eval = set.0 & EVAL == 0;
}

fn queue_microtask(rt: &mut vm::Runtime, args: &Args) -> vm::Result {
    let function = args.get(0);
    if !vm::function::is_callable(function) {
        return rt.throw_type("queueMicrotask needs a function");
    }
    let realm = rt.realm;
    rt.enqueue(vm::promise::Job::Call {
        function,
        args: Vec::new(),
        realm,
    });
    Ok(Value::UNDEFINED)
}

/// Names with a legacy code, and what the constant for it is called.
const DOM_ERRORS: [(&str, &str); 25] = [
    ("IndexSizeError", "INDEX_SIZE_ERR"),
    ("DOMStringSizeError", "DOMSTRING_SIZE_ERR"),
    ("HierarchyRequestError", "HIERARCHY_REQUEST_ERR"),
    ("WrongDocumentError", "WRONG_DOCUMENT_ERR"),
    ("InvalidCharacterError", "INVALID_CHARACTER_ERR"),
    ("NoDataAllowedError", "NO_DATA_ALLOWED_ERR"),
    ("NoModificationAllowedError", "NO_MODIFICATION_ALLOWED_ERR"),
    ("NotFoundError", "NOT_FOUND_ERR"),
    ("NotSupportedError", "NOT_SUPPORTED_ERR"),
    ("InUseAttributeError", "INUSE_ATTRIBUTE_ERR"),
    ("InvalidStateError", "INVALID_STATE_ERR"),
    ("SyntaxError", "SYNTAX_ERR"),
    ("InvalidModificationError", "INVALID_MODIFICATION_ERR"),
    ("NamespaceError", "NAMESPACE_ERR"),
    ("InvalidAccessError", "INVALID_ACCESS_ERR"),
    ("ValidationError", "VALIDATION_ERR"),
    ("TypeMismatchError", "TYPE_MISMATCH_ERR"),
    ("SecurityError", "SECURITY_ERR"),
    ("NetworkError", "NETWORK_ERR"),
    ("AbortError", "ABORT_ERR"),
    ("URLMismatchError", "URL_MISMATCH_ERR"),
    ("QuotaExceededError", "QUOTA_EXCEEDED_ERR"),
    ("TimeoutError", "TIMEOUT_ERR"),
    ("InvalidNodeTypeError", "INVALID_NODE_TYPE_ERR"),
    ("DataCloneError", "DATA_CLONE_ERR"),
];

/// `new DOMException(message, name)`
fn new_dom_exception(rt: &mut vm::Runtime, args: &Args) -> vm::Result {
    rt.require_new(args, "DOMException")?;
    let text = |rt: &mut vm::Runtime, i, default: &str| match args.get(i) {
        Value::UNDEFINED => Ok(rt.new_string(default)),
        value => rt.to_string(value),
    };
    let (message, name) = (text(rt, 0, "")?, text(rt, 1, "Error")?);
    let target = args
        .new_target
        .as_object()
        .expect("checked by `require_new`");
    let proto = rt.get(target, rt.names.prototype)?.as_object();
    let error = rt.new_error_object(proto);
    let code = DOM_ERRORS
        .iter()
        .position(|e| name == *e.0)
        .map_or(0, |i| i as i32 + 1);
    rt.put_own(error, rt.names.message, message.into(), attr::CONFIGURABLE);
    rt.put_own(error, rt.names.name, name.into(), attr::CONFIGURABLE);
    rt.define_builtin(error, "code", Value::int(code), attr::CONFIGURABLE);
    Ok(error.into())
}

fn dom_exception(rt: &mut vm::Runtime) -> Value {
    let parent = rt.intrinsic(vm::realm::Intrinsic::ErrorPrototype);
    let proto = rt.new_object_with_proto(Some(parent));
    let class = rt.new_constructor("DOMException", 0, new_dom_exception, proto);
    rt.define_tag(proto, "DOMException");
    for (i, (_, constant)) in DOM_ERRORS.iter().enumerate() {
        for o in [class, proto] {
            rt.define_builtin(o, constant, Value::int(i as i32 + 1), attr::ENUMERABLE);
        }
    }
    class.into()
}

/// `performance.now` and `performance.timeOrigin`
fn add_performance(rt: &mut vm::Runtime, global: vm::Object) {
    use std::time::{Instant, SystemTime, UNIX_EPOCH};
    let start = Instant::now();
    let origin = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let performance = rt.new_object();
    let now = move |_: &mut vm::Runtime, _: &Args| -> vm::Result {
        Ok(Value::double(start.elapsed().as_secs_f64() * 1000.0))
    };
    let now = crate::function::new_raw_function(rt, "now", 0, now);
    rt.define_builtin(performance, "now", now.into(), attr::HIDDEN);
    rt.define_builtin(
        performance,
        "timeOrigin",
        Value::double(origin.as_secs_f64() * 1000.0),
        attr::ENUMERABLE,
    );
    rt.define_builtin(global, "performance", performance.into(), attr::HIDDEN);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_intrinsinces() {
        let rt = crate::Runtime::new().unwrap();
        let ctx = Context::builder()
            .with::<intrinsic::All>()
            .build(&rt)
            .unwrap();
        let result: usize = ctx.with(|ctx| ctx.eval("1+1")).unwrap();
        assert_eq!(result, 2);
    }
}
