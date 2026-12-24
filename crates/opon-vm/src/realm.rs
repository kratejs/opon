//! Realms: a global object and a set of built-in objects.

use crate::cell::Kind;
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::runtime::Runtime;
use crate::shape::{Shape, Sort};
use crate::value::Value;
use opon_syntax::names::FxHashMap;
use std::ptr::NonNull;

macro_rules! intrinsics {
    ($($(#[$meta:meta])* $name:ident,)*) => {
        /// Built-in objects that the runtime refers to directly. A realm makes
        /// most of them when they are first asked for: `Runtime::intrinsic`.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(usize)]
        pub enum Intrinsic { $($(#[$meta])* $name,)* }
        pub const INTRINSIC_COUNT: usize = [$(Intrinsic::$name),*].len();
        pub(crate) const ALL_INTRINSICS: [Intrinsic; INTRINSIC_COUNT] = [$(Intrinsic::$name),*];
    };
}

intrinsics! {
    ObjectPrototype, FunctionPrototype, ArrayPrototype, StringPrototype, NumberPrototype,
    BooleanPrototype, SymbolPrototype, BigIntPrototype,
    ErrorPrototype, TypeErrorPrototype, RangeErrorPrototype, SyntaxErrorPrototype,
    ReferenceErrorPrototype, EvalErrorPrototype, UriErrorPrototype, InternalErrorPrototype,
    AggregateErrorPrototype, SuppressedErrorPrototype,
    IteratorPrototype, AsyncIteratorPrototype,
    ArrayIteratorPrototype, StringIteratorPrototype,
    MapIteratorPrototype, SetIteratorPrototype, RegExpStringIteratorPrototype,
    IteratorHelperPrototype, WrapForValidIteratorPrototype, AsyncFromSyncIteratorPrototype,
    GeneratorFunctionPrototype, AsyncGeneratorFunctionPrototype, AsyncFunctionPrototype,
    GeneratorPrototype, AsyncGeneratorPrototype,
    MapPrototype, SetPrototype, WeakMapPrototype, WeakSetPrototype, WeakRefPrototype,
    FinalizationRegistryPrototype,
    PromisePrototype, DatePrototype, RegExpPrototype, ProxyConstructor,
    ArrayBufferPrototype, SharedArrayBufferPrototype, DataViewPrototype, TypedArrayPrototype,
    Int8ArrayPrototype, Uint8ArrayPrototype, Uint8ClampedArrayPrototype, Int16ArrayPrototype,
    Uint16ArrayPrototype, Int32ArrayPrototype, Uint32ArrayPrototype, BigInt64ArrayPrototype,
    BigUint64ArrayPrototype, Float16ArrayPrototype, Float32ArrayPrototype, Float64ArrayPrototype,
    DisposableStackPrototype, AsyncDisposableStackPrototype, ShadowRealmPrototype,
    AbstractModuleSourcePrototype,
    ObjectConstructor, FunctionConstructor, ArrayConstructor, PromiseConstructor,
    RegExpConstructor, MapConstructor, SetConstructor, ArrayBufferConstructor,
    SharedArrayBufferConstructor, TypedArrayConstructor, SymbolConstructor,
    Int8ArrayConstructor, Uint8ArrayConstructor, Uint8ClampedArrayConstructor,
    Int16ArrayConstructor, Uint16ArrayConstructor, Int32ArrayConstructor, Uint32ArrayConstructor,
    BigInt64ArrayConstructor, BigUint64ArrayConstructor, Float16ArrayConstructor,
    Float32ArrayConstructor, Float64ArrayConstructor,
    /// `%Array.prototype.values%`
    ArrayValues,
    /// `%Array.prototype.toString%`
    ArrayToString,
    /// `%ArrayIteratorPrototype.next%`
    ArrayIteratorNext,
    IteratorConstructor,
    StringConstructor, NumberConstructor, BooleanConstructor, BigIntConstructor,
    ErrorConstructor, TypeErrorConstructor, RangeErrorConstructor, SyntaxErrorConstructor,
    ReferenceErrorConstructor, EvalErrorConstructor, UriErrorConstructor,
    InternalErrorConstructor, AggregateErrorConstructor, SuppressedErrorConstructor,
    WeakMapConstructor, WeakSetConstructor, WeakRefConstructor, FinalizationRegistryConstructor,
    DateConstructor, DataViewConstructor, DisposableStackConstructor,
    AsyncDisposableStackConstructor, ShadowRealmConstructor,
    Reflect, Json, Math, Atomics, ParseInt, ParseFloat,
    /// `%IteratorHelperPrototype%.next` and so on: iteration takes the values
    /// of these iterators directly.
    IteratorHelperNext, MapIteratorNext, SetIteratorNext, StringIteratorNext, RegExpStringIteratorNext,
    /// `%GeneratorPrototype%.next`
    GeneratorNext,
    /// The getter of `%TypedArray%.prototype.length`.
    TypedArrayLength,
    /// `%Object.prototype.toString%`
    ObjectToString,
    ThrowTypeError, Eval, PromiseThen, PromiseResolve,
    // Temporal and Intl
    TemporalInstantPrototype, TemporalPlainDatePrototype, TemporalPlainTimePrototype,
    TemporalPlainDateTimePrototype, TemporalZonedDateTimePrototype, TemporalDurationPrototype,
    TemporalPlainYearMonthPrototype, TemporalPlainMonthDayPrototype,
    /// `Temporal` itself. Like the prototypes, it is there once it was used.
    Temporal,
    IntlLocalePrototype, IntlCollatorPrototype, IntlNumberFormatPrototype,
    IntlPluralRulesPrototype, IntlDateTimeFormatPrototype, IntlRelativeTimeFormatPrototype,
    IntlListFormatPrototype, IntlDisplayNamesPrototype, IntlDurationFormatPrototype,
    IntlSegmenterPrototype, IntlSegmentsPrototype, IntlSegmentIteratorPrototype,
    /// `Intl` itself, once it was used.
    Intl,
}

pub type Realm = Internal<RealmData>;

/// Where in the data an intrinsic object is.
pub(crate) const fn intrinsic_offset(which: Intrinsic) -> usize {
    std::mem::offset_of!(RealmData, intrinsics) + which as usize * size_of::<Value>()
}

pub struct RealmData {
    pub global: Object,
    /// What scripts declare with `let`, `const` and `class`, as properties. An
    /// uninitialised one is empty; a constant one is not writable.
    pub lexicals: Object,
    /// What `this` is in scripts.
    pub global_this: Value,
    intrinsics: [Value; INTRINSIC_COUNT],
    /// Root shapes of the most common objects.
    pub(crate) object_shape: Shape,
    pub(crate) array_shape: Shape,
    /// Of closures and of built-in functions, both before `materialize_function`.
    pub(crate) function_shape: Shape,
    pub(crate) native_function_shape: Shape,
    /// That of `{ value, done }`.
    pub(crate) iter_result_shape: Shape,
    /// Made on first use.
    pub(crate) promise_shape: Option<Shape>,
    /// Those of finished arguments objects, with `callee` or its thrower.
    pub(crate) arguments_shapes: [Option<Shape>; 2],
    /// The thrower: a pair that never changes, so one does for all of them.
    pub(crate) callee_thrower: Option<crate::object::Accessor>,
    /// Global names declared with `var` or `function`.
    pub(crate) var_names: std::collections::HashSet<crate::symbol::PropertyKey>,
    /// What `RegExp` keeps per realm.
    pub(crate) regexp: crate::builtins::regexp::RealmState,
    /// The state of `Math.random`.
    pub(crate) random: crate::builtins::math::Random,
    /// `Error.stackTraceLimit` and `Error.prepareStackTrace`.
    pub stack_trace_limit: Value,
    pub prepare_stack_trace: Value,
    /// The property `stack` of errors, with `Hooks::stack`.
    pub(crate) stack_accessor: Option<crate::object::Accessor>,
    pub(crate) modules: crate::module::ModuleMap,
    /// The embedder's data for this realm.
    pub host: Option<Box<dyn std::any::Any>>,
    /// Code may not be made from strings.
    pub no_eval: bool,
    /// Its `RealmHandle`, if it has one.
    pub(crate) embed: std::cell::Cell<*const ()>,
    /// Prototypes of the embedder's classes; null for none.
    pub class_prototypes: FxHashMap<std::any::TypeId, Value>,
}

impl NativeData for RealmData {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.global.into());
        marker.value(self.lexicals.into());
        marker.value(self.global_this);
        marker.values(&self.intrinsics);
        self.regexp.trace(marker);
        marker.values(&[self.stack_trace_limit, self.prepare_stack_trace]);
        self.stack_accessor
            .iter()
            .for_each(|a| marker.value(a.to_slot()));
        self.var_names
            .iter()
            .filter_map(|k| k.cell())
            .for_each(|c| marker.mark(c));
        self.modules.trace(marker);
        self.class_prototypes
            .values()
            .for_each(|&v| marker.value(v));
        for shape in [
            self.object_shape,
            self.array_shape,
            self.function_shape,
            self.native_function_shape,
            self.iter_result_shape,
        ] {
            marker.mark(shape.as_cell());
        }
        self.promise_shape
            .iter()
            .for_each(|shape| marker.mark(shape.as_cell()));
        self.arguments_shapes
            .iter()
            .flatten()
            .for_each(|shape| marker.mark(shape.as_cell()));
        self.callee_thrower
            .iter()
            .for_each(|a| marker.value(a.to_slot()));
    }
}

impl RealmData {
    /// A built-in object if something has asked for it already. If not, nothing
    /// can be that object. See `Runtime::intrinsic`.
    #[inline(always)]
    pub fn try_get(&self, which: Intrinsic) -> Option<Object> {
        let value = self.intrinsics[which as usize];
        // SAFETY: only `set` writes here.
        (value != Value::UNDEFINED).then(|| unsafe { Object::from_cell(value.0) })
    }
    pub fn set(&mut self, which: Intrinsic, object: Object) {
        self.intrinsics[which as usize] = object.into();
    }
}

/// A realm that must never be looked at, for before there is one.
pub(crate) fn dangling() -> Realm {
    // SAFETY: a non-null pointer; replaced before any use.
    unsafe { std::mem::transmute::<NonNull<u64>, Realm>(NonNull::dangling()) }
}

/// Whether objects of this kind are made by `new_native`.
pub(crate) const fn has_native_data(kind: Kind) -> bool {
    kind.is_object()
        && !matches!(
            kind,
            Kind::Object
                | Kind::Array
                | Kind::Function
                | Kind::NativeFunction
                | Kind::BoundFunction
        )
}

/// The global object's own data: there is none, but it needs a kind.
pub struct GlobalData;
impl NativeData for GlobalData {
    const KIND: Kind = Kind::Global;
}

impl Runtime {
    /// Makes a realm. It has every built-in object, though most of them are
    /// made when something first touches them.
    pub fn new_realm(&mut self) -> Realm {
        self.enter(|rt| {
            // Half-made realms are not traceable, and this is short.
            rt.gc_off += 1;
            let saved = rt.realm;
            let is_first = rt.all_realms().next().is_none();
            rt.shared.realm_added(is_first);
            let patched = (rt.array_iteration_patched, rt.indexed_prototypes);
            let object_proto = rt.new_object_with_proto(None);
            let object_shape = rt.root_shape(Some(object_proto), crate::object::DEFAULT_INLINE);
            let mut iter_result_shape = rt.root_shape(Some(object_proto), 3);
            for key in [rt.names.value, rt.names.done] {
                iter_result_shape =
                    rt.shape_after_add(iter_result_shape, key, crate::shape::attr::ALL);
            }
            let function_proto =
                rt.new_bare_native_function(Some(object_proto), |_, _| Ok(Value::UNDEFINED));
            let function_shape =
                rt.root_shape_of(Sort::lazy(Kind::Function), Some(function_proto), 0);
            let native_function_shape =
                rt.root_shape_of(Sort::lazy(Kind::NativeFunction), Some(function_proto), 0);
            let array = Sort::of(Kind::Array);
            let array_proto_shape = rt.root_shape_of(array, Some(object_proto), 0);
            let array_proto = rt.new_array_with_shape(array_proto_shape);
            let array_shape = rt.root_shape_of(array, Some(array_proto), 0);
            let global = rt.new_native(Some(object_proto), GlobalData);
            let lexicals = rt.new_object_with_proto(None);
            let mut data = RealmData {
                global,
                lexicals,
                global_this: global.into(),
                intrinsics: [Value::UNDEFINED; INTRINSIC_COUNT],
                object_shape,
                array_shape,
                function_shape,
                native_function_shape,
                iter_result_shape,
                promise_shape: None,
                arguments_shapes: [None; 2],
                callee_thrower: None,
                var_names: Default::default(),
                regexp: Default::default(),
                random: Default::default(),
                modules: Default::default(),
                stack_trace_limit: Value::int(10),
                prepare_stack_trace: Value::UNDEFINED,
                stack_accessor: None,
                host: None,
                no_eval: false,
                embed: std::cell::Cell::new(std::ptr::null()),
                class_prototypes: FxHashMap::default(),
            };
            data.set(Intrinsic::ObjectPrototype, object_proto);
            data.set(Intrinsic::FunctionPrototype, function_proto);
            data.set(Intrinsic::ArrayPrototype, array_proto);
            let realm = rt.new_internal(data);
            rt.realms.push(realm);
            rt.realm = realm;
            crate::function::set_native_realm(function_proto, realm);
            crate::builtins::init(rt);
            // Setting things up is not patching them.
            (rt.array_iteration_patched, rt.indexed_prototypes) = patched;
            if !is_first {
                rt.realm = saved;
            }
            rt.gc_off -= 1;
            realm
        })
    }

    /// Lets the collector free a realm once nothing refers to it.
    pub fn drop_realm(&mut self, realm: Realm) {
        self.shared.realm_lost();
        self.forget_realm(realm);
    }
    fn forget_realm(&mut self, realm: Realm) {
        self.realms.retain(|r| *r != realm);
        if self.realm == realm
            && let Some(&other) = self.realms.first()
        {
            self.realm = other;
        }
    }

    /// As `drop_realm`, for a realm that things in other realms refer to.
    /// Until it is freed, the runtime goes on treating it as one.
    pub fn release_realm(&mut self, realm: Realm) {
        self.forget_realm(realm);
        self.weak_realms.push(realm);
    }

    pub(crate) fn all_realms(&self) -> impl Iterator<Item = &Realm> {
        self.realms.iter().chain(&self.weak_realms)
    }

    pub fn in_realm<T>(&mut self, realm: Realm, f: impl FnOnce(&mut Runtime) -> T) -> T {
        let saved = std::mem::replace(&mut self.realm, realm);
        let result = f(self);
        self.realm = saved;
        result
    }

    /// A built-in object of the current realm, which is made now if this is the
    /// first time that anything asks for it.
    #[inline(always)]
    pub fn intrinsic(&mut self, which: Intrinsic) -> Object {
        self.intrinsic_of(self.realm, which)
    }
    /// `intrinsic` of any realm.
    #[inline(always)]
    pub fn intrinsic_of(&mut self, realm: Realm, which: Intrinsic) -> Object {
        match realm.try_get(which) {
            Some(object) => object,
            None => self.make_intrinsic(realm, which),
        }
    }

    /// Runs no user code, and no property but those of the new objects changes:
    /// whatever caches know about others stays true.
    #[cold]
    #[inline(never)]
    fn make_intrinsic(&mut self, realm: Realm, which: Intrinsic) -> Object {
        // Callers do not expect a collection.
        self.gc_off += 1;
        let (patched, epoch) = (self.array_iteration_patched, self.proto_epoch);
        self.in_realm(realm, |rt| crate::builtins::make(rt, which));
        // Setting things up is not patching them, and no cache knows them yet.
        // `indexed_prototypes` is another matter: an older object that has become
        // a prototype just now can have elements.
        (self.array_iteration_patched, self.proto_epoch) = (patched, epoch);
        self.gc_off -= 1;
        realm.try_get(which).expect("`make` makes it")
    }

    #[inline]
    pub fn new_object(&mut self) -> Object {
        self.new_object_with_shape(self.realm.object_shape)
    }
    #[inline]
    pub fn new_array(&mut self) -> Object {
        self.new_array_with_shape(self.realm.array_shape)
    }
    /// `{ value, done }`
    pub fn iter_result(&mut self, value: Value, done: bool) -> Object {
        self.new_object_with_values(self.realm.iter_result_shape, &[value, done.into()])
    }
}

/// A cache of template objects, by code and index.
pub type TemplateCache = FxHashMap<u32, Value>;
