//! Built-in objects. Most programs use few of them, so a realm starts with
//! `Object`, `Function` and `Array`, and makes others when something first asks
//! for them. Everything that needs one goes through [`Runtime::intrinsic`],
//! which has `make` call the right `init` of these modules; so do the
//! properties of the global object, which `init` here defines.
//!
//! An `init` adds its objects to the current realm. It can run at any time, so
//! it must neither read nor change anything that programs can: what it needs of
//! other modules are intrinsics too. It sets its own before it asks for others
//! that may ask for it in turn.
//!
//! # Writing one
//!
//! A method is a `fn(&mut Runtime, &Args) -> Result`. Values may be kept in
//! local variables freely, but not in a `Vec` or `Box` across anything that
//! allocates: use [`List`](crate::List). Data in objects goes through
//! [`NativeData`](crate::object::NativeData), whose `trace` must visit every
//! value. Do not hold a borrow of such data across a call that can run user
//! code. Run tests with `OPON_GC_STRESS=1` to catch mistakes.

pub mod array;
pub mod array_buffer;
pub mod atomics;
mod base64;
pub mod bigint;
pub mod boolean;
mod call_site;
pub mod collections;
pub mod data_view;
pub mod date;
pub mod disposable;
pub mod error;
pub mod function;
pub mod generator;
pub mod global;
#[cfg(feature = "intl")]
pub mod intl;
pub mod iterator;
pub mod json;
pub mod math;
pub mod number;
pub mod object;
pub mod promise;
pub mod reflect;
pub mod regexp;
mod regexp_memo;
mod regexp_symbols;
pub mod shadow_realm;
pub mod string;
pub(crate) mod string_case;
pub mod symbol;
pub mod temporal;
pub mod typed_array;
mod typed_array_bulk;
pub mod weak;

use crate::cell::flag;
use crate::function::NativeFn;
use crate::object::Object;
use crate::props::Descriptor;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::{PropertyKey, Symbol};
use crate::typed_array::Element;
use crate::value::Value;

/// The classes and namespaces on the global object, in their order. `Intl`,
/// if there is one, follows them.
const GLOBALS: [(&str, Intrinsic); 52] = {
    use Intrinsic::*;
    [
        ("Object", ObjectConstructor),
        ("Function", FunctionConstructor),
        ("Error", ErrorConstructor),
        ("TypeError", TypeErrorConstructor),
        ("RangeError", RangeErrorConstructor),
        ("SyntaxError", SyntaxErrorConstructor),
        ("ReferenceError", ReferenceErrorConstructor),
        ("EvalError", EvalErrorConstructor),
        ("URIError", UriErrorConstructor),
        ("InternalError", InternalErrorConstructor),
        ("AggregateError", AggregateErrorConstructor),
        ("SuppressedError", SuppressedErrorConstructor),
        ("Symbol", SymbolConstructor),
        ("Boolean", BooleanConstructor),
        ("Reflect", Reflect),
        ("Proxy", ProxyConstructor),
        ("JSON", Json),
        ("Iterator", IteratorConstructor),
        ("Array", ArrayConstructor),
        ("Map", MapConstructor),
        ("Set", SetConstructor),
        ("WeakMap", WeakMapConstructor),
        ("WeakSet", WeakSetConstructor),
        ("WeakRef", WeakRefConstructor),
        ("FinalizationRegistry", FinalizationRegistryConstructor),
        ("String", StringConstructor),
        ("Number", NumberConstructor),
        ("Math", Math),
        ("BigInt", BigIntConstructor),
        ("RegExp", RegExpConstructor),
        ("Date", DateConstructor),
        ("ArrayBuffer", ArrayBufferConstructor),
        ("SharedArrayBuffer", SharedArrayBufferConstructor),
        ("DataView", DataViewConstructor),
        ("Int8Array", Int8ArrayConstructor),
        ("Uint8Array", Uint8ArrayConstructor),
        ("Uint8ClampedArray", Uint8ClampedArrayConstructor),
        ("Int16Array", Int16ArrayConstructor),
        ("Uint16Array", Uint16ArrayConstructor),
        ("Int32Array", Int32ArrayConstructor),
        ("Uint32Array", Uint32ArrayConstructor),
        ("BigInt64Array", BigInt64ArrayConstructor),
        ("BigUint64Array", BigUint64ArrayConstructor),
        ("Float16Array", Float16ArrayConstructor),
        ("Float32Array", Float32ArrayConstructor),
        ("Float64Array", Float64ArrayConstructor),
        ("Atomics", Atomics),
        ("Promise", PromiseConstructor),
        ("DisposableStack", DisposableStackConstructor),
        ("AsyncDisposableStack", AsyncDisposableStackConstructor),
        ("ShadowRealm", ShadowRealmConstructor),
        ("Temporal", Temporal),
    ]
};

/// Makes what every program needs, and the global object.
pub(crate) fn init(rt: &mut Runtime) {
    let global = rt.realm.global;
    // With some room for what an embedder adds.
    rt.expect_properties(global, GLOBALS.len() + 40);
    global::init(rt);
    object::init(rt);
    function::init(rt);
    array::init(rt);
    rt.define_lazy_intrinsics(global, attr::HIDDEN, &GLOBALS);
    #[cfg(feature = "intl")]
    rt.define_lazy_intrinsics(global, attr::HIDDEN, &[("Intl", Intrinsic::Intl)]);
}

/// Makes an intrinsic of the current realm that is not there yet, and those
/// that belong to it.
pub(crate) fn make(rt: &mut Runtime, which: Intrinsic) {
    use crate::error::ErrorKind;
    use Intrinsic::*;
    match which {
        ObjectPrototype | ObjectConstructor | ObjectToString | FunctionPrototype
        | FunctionConstructor | ThrowTypeError | ArrayPrototype | ArrayConstructor
        | ArrayValues | ArrayToString | Eval | ParseInt | ParseFloat => {
            unreachable!("{which:?} is made with the realm")
        }
        ArrayIteratorPrototype | ArrayIteratorNext => array::iter::init_iterator(rt),
        StringPrototype | StringConstructor => string::init(rt),
        StringIteratorPrototype | StringIteratorNext => string::init_iterator(rt),
        NumberPrototype | NumberConstructor => number::init(rt),
        BooleanPrototype | BooleanConstructor => boolean::init(rt),
        SymbolPrototype | SymbolConstructor => symbol::init(rt),
        BigIntPrototype | BigIntConstructor => bigint::init(rt),
        ErrorPrototype | ErrorConstructor => error::init(rt, ErrorKind::Error),
        TypeErrorPrototype | TypeErrorConstructor => error::init(rt, ErrorKind::Type),
        RangeErrorPrototype | RangeErrorConstructor => error::init(rt, ErrorKind::Range),
        SyntaxErrorPrototype | SyntaxErrorConstructor => error::init(rt, ErrorKind::Syntax),
        ReferenceErrorPrototype | ReferenceErrorConstructor => {
            error::init(rt, ErrorKind::Reference);
        }
        EvalErrorPrototype | EvalErrorConstructor => error::init(rt, ErrorKind::Eval),
        UriErrorPrototype | UriErrorConstructor => error::init(rt, ErrorKind::Uri),
        InternalErrorPrototype | InternalErrorConstructor => error::init(rt, ErrorKind::Internal),
        AggregateErrorPrototype | AggregateErrorConstructor => {
            error::init(rt, ErrorKind::Aggregate);
        }
        SuppressedErrorPrototype | SuppressedErrorConstructor => {
            error::init(rt, ErrorKind::Suppressed);
        }
        IteratorPrototype | IteratorConstructor => iterator::init(rt),
        IteratorHelperPrototype | IteratorHelperNext => iterator::init_helper(rt),
        WrapForValidIteratorPrototype => iterator::init_wrap(rt),
        AsyncIteratorPrototype => iterator::init_async(rt),
        AsyncFromSyncIteratorPrototype => generator::init_from_sync(rt),
        MapPrototype | MapConstructor => collections::init_map(rt),
        SetPrototype | SetConstructor => collections::init_set(rt),
        MapIteratorPrototype | MapIteratorNext => collections::init_map_iterator(rt),
        SetIteratorPrototype | SetIteratorNext => collections::init_set_iterator(rt),
        RegExpPrototype | RegExpConstructor => regexp::init(rt),
        RegExpStringIteratorPrototype | RegExpStringIteratorNext => {
            regexp_symbols::init_iterator(rt);
        }
        GeneratorFunctionPrototype | GeneratorPrototype | GeneratorNext => {
            generator::init_sync(rt);
        }
        AsyncGeneratorFunctionPrototype | AsyncGeneratorPrototype => generator::init_async(rt),
        AsyncFunctionPrototype => generator::init_async_function(rt),
        WeakMapPrototype | WeakMapConstructor => weak::init_map(rt),
        WeakSetPrototype | WeakSetConstructor => weak::init_set(rt),
        WeakRefPrototype | WeakRefConstructor => weak::init_ref(rt),
        FinalizationRegistryPrototype | FinalizationRegistryConstructor => {
            weak::init_registry(rt);
        }
        PromisePrototype | PromiseConstructor | PromiseThen | PromiseResolve => promise::init(rt),
        DatePrototype | DateConstructor => date::init(rt),
        Reflect => reflect::init(rt),
        ProxyConstructor => reflect::init_proxy(rt),
        Json => json::init(rt),
        Math => math::init(rt),
        Atomics => atomics::init(rt),
        ArrayBufferPrototype | ArrayBufferConstructor => array_buffer::init(rt),
        SharedArrayBufferPrototype | SharedArrayBufferConstructor => {
            array_buffer::init_shared(rt);
        }
        DataViewPrototype | DataViewConstructor => data_view::init(rt),
        TypedArrayPrototype | TypedArrayConstructor | TypedArrayLength => typed_array::init(rt),
        Int8ArrayPrototype | Int8ArrayConstructor => {
            typed_array::init_element(rt, Element::Int8);
        }
        Uint8ArrayPrototype | Uint8ArrayConstructor => {
            typed_array::init_element(rt, Element::Uint8);
        }
        Uint8ClampedArrayPrototype | Uint8ClampedArrayConstructor => {
            typed_array::init_element(rt, Element::Uint8Clamped);
        }
        Int16ArrayPrototype | Int16ArrayConstructor => {
            typed_array::init_element(rt, Element::Int16);
        }
        Uint16ArrayPrototype | Uint16ArrayConstructor => {
            typed_array::init_element(rt, Element::Uint16);
        }
        Int32ArrayPrototype | Int32ArrayConstructor => {
            typed_array::init_element(rt, Element::Int32);
        }
        Uint32ArrayPrototype | Uint32ArrayConstructor => {
            typed_array::init_element(rt, Element::Uint32);
        }
        BigInt64ArrayPrototype | BigInt64ArrayConstructor => {
            typed_array::init_element(rt, Element::BigInt64);
        }
        BigUint64ArrayPrototype | BigUint64ArrayConstructor => {
            typed_array::init_element(rt, Element::BigUint64);
        }
        Float16ArrayPrototype | Float16ArrayConstructor => {
            typed_array::init_element(rt, Element::Float16);
        }
        Float32ArrayPrototype | Float32ArrayConstructor => {
            typed_array::init_element(rt, Element::Float32);
        }
        Float64ArrayPrototype | Float64ArrayConstructor => {
            typed_array::init_element(rt, Element::Float64);
        }
        DisposableStackPrototype | DisposableStackConstructor => disposable::init(rt),
        AsyncDisposableStackPrototype | AsyncDisposableStackConstructor => {
            disposable::init_async(rt);
        }
        ShadowRealmPrototype | ShadowRealmConstructor => shadow_realm::init(rt),
        AbstractModuleSourcePrototype => crate::module::init(rt),
        TemporalInstantPrototype
        | TemporalPlainDatePrototype
        | TemporalPlainTimePrototype
        | TemporalPlainDateTimePrototype
        | TemporalZonedDateTimePrototype
        | TemporalDurationPrototype
        | TemporalPlainYearMonthPrototype
        | TemporalPlainMonthDayPrototype
        | Temporal => temporal::init(rt),
        IntlLocalePrototype
        | IntlCollatorPrototype
        | IntlNumberFormatPrototype
        | IntlPluralRulesPrototype
        | IntlDateTimeFormatPrototype
        | IntlRelativeTimeFormatPrototype
        | IntlListFormatPrototype
        | IntlDisplayNamesPrototype
        | IntlDurationFormatPrototype
        | IntlSegmenterPrototype
        | IntlSegmentsPrototype
        | IntlSegmentIteratorPrototype
        | Intl => {
            #[cfg(feature = "intl")]
            intl::init(rt);
        }
    }
}

impl Runtime {
    /// Adds methods: name, `length` and function.
    pub fn define_methods(&mut self, o: Object, methods: &[(&str, u32, NativeFn)]) {
        for &(name, length, f) in methods {
            self.define_method_fn(o, name, length, f, 0);
        }
    }

    /// Adds one method and returns it. `magic` is what `Args::magic` gives.
    pub fn define_method_fn(
        &mut self,
        o: Object,
        name: &str,
        length: u32,
        f: NativeFn,
        magic: i32,
    ) -> Object {
        let key = self.key(name);
        let f = self.new_native_function(key, length, f, magic);
        self.put_own(o, key, f.into(), attr::HIDDEN);
        f
    }

    /// Adds a method under a symbol, named like `[Symbol.iterator]`.
    pub fn define_symbol_method(
        &mut self,
        o: Object,
        symbol: Symbol,
        length: u32,
        f: NativeFn,
        attrs: u8,
    ) -> Object {
        let key = PropertyKey::symbol(symbol);
        let f = self.new_native_function(key, length, f, 0);
        self.put_own(o, key, f.into(), attrs);
        f
    }

    /// Adds an accessor property.
    pub fn define_accessor(
        &mut self,
        o: Object,
        key: PropertyKey,
        get: Option<NativeFn>,
        set: Option<NativeFn>,
        magic: i32,
    ) {
        let mut make = |f: Option<NativeFn>, prefix, length| match f {
            Some(f) => {
                let name = self.function_name(key, Some(prefix));
                self.new_native_function_named(name, length, f, magic)
                    .into()
            }
            None => Value::UNDEFINED,
        };
        let (get, set) = (make(get, "get", 0), make(set, "set", 1));
        let accessor = self.new_accessor(get, set).to_slot();
        self.put_own(o, key, accessor, attr::ACCESSOR | attr::CONFIGURABLE);
    }
    pub fn define_getter(&mut self, o: Object, name: &str, get: NativeFn) {
        let key = self.key(name);
        self.define_accessor(o, key, Some(get), None, 0);
    }

    /// Sets `Symbol.toStringTag`.
    pub fn define_tag(&mut self, o: Object, tag: &str) {
        let key = PropertyKey::symbol(self.symbols.to_string_tag);
        let tag = self.string_value(tag);
        self.put_own(o, key, tag, attr::CONFIGURABLE);
    }

    /// Makes a constructor whose `prototype` is `proto`. It is not put on the
    /// global object.
    pub fn new_constructor(
        &mut self,
        name: &str,
        length: u32,
        f: NativeFn,
        proto: Object,
    ) -> Object {
        self.new_constructor_with_room(name, length, f, proto, None)
    }
    fn new_constructor_with_room(
        &mut self,
        name: &str,
        length: u32,
        f: NativeFn,
        proto: Object,
        room: Option<usize>,
    ) -> Object {
        let key = self.key(name);
        let ctor = self.new_native_function(key, length, f, 0);
        ctor.set_flag(flag::CONSTRUCTOR);
        if let Some(room) = room {
            self.expect_properties(ctor, room + 3);
        }
        self.materialize_function(ctor);
        self.put_own(ctor, self.names.prototype, proto.into(), attr::NONE);
        self.put_own(proto, self.names.constructor, ctor.into(), attr::HIDDEN);
        ctor
    }

    /// Starts a prototype that will get `room` properties.
    fn new_prototype(&mut self, which: Intrinsic, parent: Intrinsic, room: usize) -> Object {
        let parent = self.intrinsic(parent);
        let proto = self.new_object_with_proto(Some(parent));
        self.set_prototype_intrinsic(which, proto, room);
        proto
    }
    /// `new_prototype` for one that is no ordinary object.
    fn set_prototype_intrinsic(&mut self, which: Intrinsic, proto: Object, room: usize) {
        self.expect_properties(proto, room);
        self.realm.set(which, proto);
    }

    /// `new_constructor` for an intrinsic, which will get `room` more
    /// properties.
    fn new_builtin_class(
        &mut self,
        which: Intrinsic,
        name: &str,
        length: u32,
        f: NativeFn,
        proto: Object,
        room: usize,
    ) -> Object {
        let ctor = self.new_constructor_with_room(name, length, f, proto, Some(room));
        self.realm.set(which, ctor);
        ctor
    }

    /// `Construct`-only built-ins start with this.
    pub fn require_new(&mut self, args: &crate::Args, name: &str) -> Result<()> {
        if args.is_construct() {
            return Ok(());
        }
        self.throw_type(&format!("Constructor {name} requires 'new'"))
    }

    /// `SpeciesConstructor`
    pub fn species_constructor(&mut self, o: Object, default: Object) -> Result {
        let ctor = self.get(o, self.names.constructor)?;
        if ctor.is_undefined() {
            return Ok(default.into());
        }
        let Some(ctor) = ctor.as_object() else {
            return self.throw_type("object.constructor is not an object");
        };
        let species = self.get(ctor, PropertyKey::symbol(self.symbols.species))?;
        if species.is_nullish() {
            return Ok(default.into());
        }
        if !crate::function::is_constructor(species) {
            return self.throw_type("object.constructor[Symbol.species] is not a constructor");
        }
        Ok(species)
    }

    /// Defines a non-writable, non-enumerable, non-configurable constant.
    pub fn define_constant(&mut self, o: Object, name: &str, value: Value) {
        let key = self.key(name);
        let done = self.ordinary_define(o, key, &Descriptor::data(value, attr::NONE));
        debug_assert!(done);
    }
}

/// `get [Symbol.species]`: returns `this`.
pub fn species_getter(_: &mut Runtime, args: &crate::Args) -> Result {
    Ok(args.this)
}
