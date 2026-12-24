//! Built-in functions that optimized code can call without a frame, as nobody
//! can notice how it is done: with the arguments that are let through they run
//! no JavaScript and change nothing that JavaScript can see but what they are
//! for. If one fails, or gets other arguments, the call is made again in the
//! usual way, which then throws or does what is to be done.

use crate::builtins;
use crate::cell::{Kind, flag};
use crate::function::NativeFn;
use crate::machine::{Address, machine};
use crate::object::Object;
use crate::runtime::Runtime;
use crate::shape::attr;
use crate::value::Value;

/// What a function has to be called with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Simple {
    Any,
    /// `this` and all arguments are primitive, and so is the result, which
    /// depends on nothing else: optimized code calls it once for the same ones.
    Primitives,
    /// All arguments are primitive.
    PrimitiveArguments,
    /// As `Primitives`, but the first argument may be a regular expression that
    /// is as it was made.
    Pattern,
    /// `this` is primitive, and the argument such a regular expression.
    RegExpArgument,
    /// `this` is such a regular expression, and the argument a string.
    RegExpTest,
    /// The same.
    RegExpExec,
    /// `this` is an array without anything unusual about it, and the arguments
    /// are primitive.
    PlainArray,
    /// The same, but what is searched for can be anything.
    Search,
    /// The same as `PlainArray`, with primitive elements.
    Join,
    /// The first argument is an object that has ordinary properties only and no
    /// accessors. The others are primitive.
    PlainObject,
    /// `this` is such an object, and all arguments are primitive.
    PlainThis,
    /// As `PlainObject`, for `Object.hasOwn`, which is asked a lot.
    HasOwn,
    /// As `PlainThis`, for `hasOwnProperty`.
    HasOwnThis,
    /// As `PlainObject`, for `Object.keys`.
    Keys,
    /// As `Primitives`, for `BigInt.asUintN` and `BigInt.asIntN`, which are part
    /// of every calculation with 64 bits.
    AsUintN,
    AsIntN,
}

/// The most arguments that such a call has.
pub const MAX_ARGS: usize = 3;

/// What a native function has to be called with, if it is one of these.
pub fn simple(f: Object) -> Option<Simple> {
    let function = crate::function::native(f).function;
    let all: [&[(NativeFn, Simple)]; 16] = [
        &builtins::string::SIMPLE,
        &builtins::number::SIMPLE,
        &builtins::global::SIMPLE,
        &builtins::bigint::SIMPLE,
        &builtins::boolean::SIMPLE,
        &builtins::array::search::SIMPLE,
        &builtins::array::copy::SIMPLE,
        &builtins::array::SIMPLE,
        &builtins::object::SIMPLE,
        &builtins::reflect::SIMPLE,
        &builtins::collections::SIMPLE,
        &builtins::weak::SIMPLE,
        &builtins::date::SIMPLE,
        &builtins::regexp::SIMPLE,
        &builtins::data_view::SIMPLE,
        &builtins::math::SIMPLE,
    ];
    all.iter()
        .flat_map(|list| list.iter())
        .find(|s| std::ptr::fn_addr_eq(function, s.0))
        .map(|s| s.1)
}

fn is_plain_object(rt: &Runtime, o: Object) -> bool {
    let special = matches!(
        o.kind(),
        Kind::Proxy
            | Kind::CallableProxy
            | Kind::TypedArray
            | Kind::StringObject
            | Kind::ModuleNamespace
            | Kind::Global
            | Kind::Native
    );
    let unusual = flag::LAZY_PROPERTIES | flag::LAZY_FUNCTION;
    !special
        && !o.has_flag(unusual)
        && (!o.has_flag(flag::EXOTIC) || o.is_array_kind())
        && !o.is_sparse()
        && !o
            .shape(rt)
            .entries()
            .iter()
            .any(|e| e.attrs & attr::ACCESSOR != 0)
}

fn is_plain_array(rt: &Runtime, value: Value) -> bool {
    rt.is_plain_array(value).is_some_and(|a| {
        !a.is_sparse() && !rt.indexed_prototypes && builtins::array::makes_default_arrays(rt)
    })
}

/// Whether an ordinary object has a property of its own with this name. `None`
/// if either is anything else, or the name could be an index.
#[inline(always)]
fn has_own_name(rt: &Runtime, o: Value, name: Value) -> Option<bool> {
    let (o, name) = (o.as_object()?, name.as_string()?);
    if !is_ordinary(o) {
        return None;
    }
    let key = rt.known_name(name)?;
    Some(o.shape(rt).lookup(key).is_some())
}
/// Whether all named properties of an object are in its shape.
#[inline(always)]
fn is_ordinary(o: Object) -> bool {
    let unusual = flag::EXOTIC | flag::LAZY_PROPERTIES | flag::LAZY_FUNCTION;
    o.kind() == Kind::Object && !o.has_flag(unusual)
}

/// Calls the function `f`. The arguments end at the first empty one. The answer
/// is empty if that is left to an ordinary call, and then nothing was done.
#[inline(always)]
fn call(rt: &mut Runtime, sort: Simple, f: Value, this: Value, args: [Value; MAX_ARGS]) -> Value {
    // The usual cases of some, without a call. What they leave goes on below.
    match sort {
        Simple::HasOwn => {
            if let Some(found) = has_own_name(rt, args[0], args[1]) {
                return Value::bool(found);
            }
        }
        Simple::HasOwnThis => {
            if let Some(found) = has_own_name(rt, this, args[0]) {
                return Value::bool(found);
            }
        }
        Simple::AsUintN | Simple::AsIntN => {
            let signed = (sort == Simple::AsIntN) as u64;
            let wrapped = crate::bigint::quick_wrap(rt, args[0], args[1], signed);
            if !wrapped.is_empty() {
                return wrapped;
            }
        }
        Simple::Keys => {
            if let Some(o) = args[0].as_object().filter(|&o| is_ordinary(o))
                && let Some(names) = rt.names_by_shape(o)
            {
                return rt.new_array_from(&names).into();
            }
        }
        _ => {}
    }
    let count = args.iter().position(|a| a.is_empty()).unwrap_or(MAX_ARGS);
    if let Simple::RegExpTest | Simple::RegExpExec = sort {
        let f = f.as_object().expect("a native function");
        let realm = crate::function::native(f).realm;
        let wants_result = sort == Simple::RegExpExec;
        if count != 1 {
            return Value::EMPTY;
        }
        return match builtins::regexp::quick(rt, realm, this, args[0], wants_result) {
            Some(result) => or_leave(rt, result),
            None => Value::EMPTY,
        };
    }
    let args = &args[..count];
    let primitive = |v: &Value| !v.is_object();
    let fine = match sort {
        Simple::Any => true,
        // `this` is `BigInt`, which does not matter.
        Simple::AsUintN | Simple::AsIntN => args.iter().all(primitive),
        Simple::Primitives => primitive(&this) && args.iter().all(primitive),
        Simple::PrimitiveArguments => args.iter().all(primitive),
        Simple::Pattern | Simple::RegExpArgument => {
            let first = args.first().copied().unwrap_or(Value::UNDEFINED);
            let fine = if first.is_object() {
                builtins::regexp::pristine(rt, first).is_some()
                    && builtins::regexp::has_pristine_species(rt)
            } else {
                sort == Simple::Pattern
            };
            fine && primitive(&this) && args.iter().skip(1).all(primitive)
        }
        // Dealt with above.
        Simple::RegExpTest | Simple::RegExpExec => false,
        Simple::PlainArray => is_plain_array(rt, this) && args.iter().all(primitive),
        Simple::Search => is_plain_array(rt, this) && args.iter().skip(1).all(primitive),
        Simple::Join => {
            let elements = || {
                this.as_object()
                    .is_some_and(|a| a.elements().iter().all(primitive))
            };
            is_plain_array(rt, this) && args.iter().all(primitive) && elements()
        }
        Simple::PlainObject | Simple::HasOwn | Simple::Keys => {
            let first = args.first().and_then(|a| a.as_object());
            first.is_some_and(|o| is_plain_object(rt, o)) && args[1..].iter().all(primitive)
        }
        Simple::PlainThis | Simple::HasOwnThis => {
            this.as_object().is_some_and(|o| is_plain_object(rt, o)) && args.iter().all(primitive)
        }
    };
    if !fine {
        return Value::EMPTY;
    }
    let f = f.as_object().expect("a native function");
    let result = rt.call_native(f, this, args, Value::UNDEFINED);
    or_leave(rt, result)
}

/// The result, or nothing if there was an exception.
#[inline(always)]
fn or_leave(rt: &mut Runtime, result: crate::runtime::Result) -> Value {
    match result {
        Ok(value) => value,
        Err(_) => {
            rt.take_exception();
            // The ordinary call that follows throws an interrupt again, without
            // asking the handler a second time.
            if std::mem::take(&mut rt.uncatchable) {
                rt.interrupted = true;
                rt.fuel = 1;
            }
            Value::EMPTY
        }
    }
}

macro_rules! leaves {
    ($($name:ident: $sort:ident,)*) => {
        $(#[machine]
        fn $name(
            rt: &mut Runtime,
            f: Value,
            this: Value,
            a: Value,
            b: Value,
            c: Value,
        ) -> Value {
            call(rt, Simple::$sort, f, this, [a, b, c])
        })*
        /// The function for machine code to call, with its name.
        pub fn leaf(sort: Simple) -> (Address, &'static str) {
            match sort {
                $(Simple::$sort => (Address::of6($name), stringify!($name)),)*
            }
        }
    };
}
leaves! {
    call_simple: Any,
    call_with_primitives: Primitives,
    call_on_any: PrimitiveArguments,
    call_with_pattern: Pattern,
    call_with_regexp: RegExpArgument,
    call_regexp_test: RegExpTest,
    call_regexp_exec: RegExpExec,
    call_on_array: PlainArray,
    call_search: Search,
    call_join: Join,
    call_with_object: PlainObject,
    call_on_object: PlainThis,
    call_has_own: HasOwn,
    call_has_own_this: HasOwnThis,
    call_keys: Keys,
    call_as_uint_n: AsUintN,
    call_as_int_n: AsIntN,
}
