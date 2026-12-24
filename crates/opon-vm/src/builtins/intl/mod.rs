//! `Intl`. Locale data and formatting are in the crate `opon-intl`; here are
//! the objects, and the reading of arguments in the order the specification
//! gives.
//!
//! Like `Temporal`, a realm makes `Intl` when something first asks for the
//! global property. Locale data is unpacked when a locale first needs it, and
//! kept per runtime along with recently used formatters.

mod case;
mod collator;
mod date_time_format;
mod display_names;
mod duration_format;
mod list_format;
mod locale;
mod number_format;
mod options;
mod plural_rules;
mod relative_time_format;
mod segmenter;

use crate::function::{Args, NativeFn};
use crate::object::{Data, List, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::symbol::{PropertyKey, Symbol};
use crate::value::Value;
use opon_intl::data::Store;
use opon_intl::parts::Formatted;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) use case::to_locale_case;
pub(crate) use collator::locale_compare;
pub(crate) use date_time_format::{Defaults, date_to_locale_string, temporal_to_locale_string};
pub(crate) use number_format::to_locale_string as number_to_locale_string;

/// Makes `%Intl%` and all in it.
pub(crate) fn init(rt: &mut Runtime) {
    let intl = rt.new_object();
    rt.define_tag(intl, "Intl");
    // %Intl%.[[FallbackSymbol]], where nothing but this module looks.
    let description = rt.intern_str("IntlLegacyConstructedSymbol");
    let symbol = rt.new_symbol(Some(description), 0);
    let key = PropertyKey::symbol(rt.symbols.class_data);
    rt.put_own(intl, key, symbol.into(), attr::NONE);
    rt.define_methods(
        intl,
        &[
            ("getCanonicalLocales", 1, locale::get_canonical_locales),
            ("supportedValuesOf", 1, locale::supported_values_of),
        ],
    );
    locale::init(rt, intl);
    number_format::init(rt, intl);
    plural_rules::init(rt, intl);
    list_format::init(rt, intl);
    relative_time_format::init(rt, intl);
    display_names::init(rt, intl);
    date_time_format::init(rt, intl);
    duration_format::init(rt, intl);
    collator::init(rt, intl);
    segmenter::init(rt, intl);
    rt.realm.set(Intrinsic::Intl, intl);
}

/// What `Intl` keeps per runtime.
#[derive(Default)]
pub struct State {
    pub(crate) store: Store,
    /// Set by the embedder, or found in the environment on first use.
    default_locale: Option<String>,
    /// Canonical forms of locales, what was found for them, and the habits of
    /// their regions.
    canonical: Memo<String>,
    found: Memo<Option<options::Found>>,
    habits: Memo<locale::Habits>,
    dates: Cache<date_time_format::Key, opon_intl::date::DateFormat>,
    /// Those of `localeCompare` without options, by locale argument.
    plain_collators: Memo<Arc<opon_intl::collate::Collator>>,
    collators: Cache<collator::Key, opon_intl::collate::Collator>,
    /// Formats of `toLocaleString` without options, by locale argument. For
    /// dates also by what is shown, and with the zone they are for.
    plain_numbers: Memo<Arc<opon_intl::number::NumberFormat>>,
    plain_dates: Memo<(
        opon_intl::zone_names::TimeZone,
        Arc<opon_intl::date::DateFormat>,
    )>,
    numbers: Cache<number_format::Key, opon_intl::number::NumberFormat>,
}

/// Results by locale. There are few in any program, so it is just emptied
/// should it grow large.
struct Memo<T>(HashMap<String, T>);
impl<T> Default for Memo<T> {
    fn default() -> Self {
        Memo(HashMap::new())
    }
}
impl<T> Memo<T> {
    fn get(&self, key: &str) -> Option<&T> {
        self.0.get(key)
    }
    fn insert(&mut self, key: String, value: T) {
        if self.0.len() >= 1000 {
            self.0.clear();
        }
        self.0.insert(key, value);
    }
}

/// The formatters used last. `toLocaleString` makes a new one each time as far
/// as programs can see, but it is nearly always the same.
struct Cache<K, T>(Vec<(K, Arc<T>)>);
impl<K, T> Default for Cache<K, T> {
    fn default() -> Self {
        Cache(Vec::new())
    }
}
impl<K: PartialEq, T> Cache<K, T> {
    const SIZE: usize = 32;

    fn get(&mut self, key: &K) -> Option<Arc<T>> {
        let i = self.0.iter().position(|(k, _)| k == key)?;
        if i > 0 {
            self.0[..=i].rotate_right(1);
        }
        Some(self.0[0].1.clone())
    }
    fn add(&mut self, key: K, value: T) -> Arc<T> {
        self.0.truncate(Self::SIZE - 1);
        let value = Arc::new(value);
        self.0.insert(0, (key, value.clone()));
        value
    }
}

/// The data of a class of `Intl`.
trait Class: NativeData {
    const NAME: &str;
    const PROTOTYPE: Intrinsic;
}

/// Declares that a type is the data of a class. The type has no `Value`s but
/// those in the named fields.
macro_rules! intl_class {
    ($data:ident, $name:literal, $prototype:ident $(, $field:ident)*) => {
        impl crate::object::NativeData for $data {
            const KIND: crate::cell::Kind = crate::cell::Kind::Native;
            #[allow(unused_variables)]
            fn trace(&self, marker: &mut crate::heap::Marker) {
                $(marker.value(self.$field);)*
            }
        }
        impl super::Class for $data {
            const NAME: &str = $name;
            const PROTOTYPE: crate::realm::Intrinsic = crate::realm::Intrinsic::$prototype;
        }
    };
}
use intl_class;

/// Makes the constructor of a class, its prototype and what all classes have.
fn define_class<T: Class>(
    rt: &mut Runtime,
    intl: Object,
    length: u32,
    constructor: NativeFn,
    methods: &[(&str, u32, NativeFn)],
) -> (Object, Object) {
    let proto = rt.new_object();
    rt.realm.set(T::PROTOTYPE, proto);
    let ctor = rt.new_constructor(T::NAME, length, constructor, proto);
    rt.define_builtin(intl, T::NAME, ctor.into(), attr::HIDDEN);
    rt.define_methods(proto, methods);
    rt.define_tag(proto, &format!("Intl.{}", T::NAME));
    (ctor, proto)
}

/// `RequireInternalSlot(this value, ...)`
fn this<T: Class>(rt: &mut Runtime, args: &Args, method: &str) -> Result<Data<T>> {
    match args.this.as_object().and_then(|o| o.data::<T>()) {
        Some(data) => Ok(data),
        None => throw_receiver::<T, _>(rt, args.this, method),
    }
}

fn throw_receiver<T: Class, R>(rt: &mut Runtime, value: Value, method: &str) -> Result<R> {
    let what = rt.describe(value);
    let name = T::NAME;
    rt.throw_type(&format!(
        "Method Intl.{name}.prototype.{method} called on incompatible receiver {what}"
    ))
}

impl Runtime {
    /// `%Intl%` of the current realm.
    pub fn intl_object(&mut self) -> Object {
        self.intrinsic(Intrinsic::Intl)
    }

    fn intl_fallback_symbol(&mut self) -> Symbol {
        let intl = self.intl_object();
        let key = PropertyKey::symbol(self.symbols.class_data);
        let symbol = self.ordinary_own_property(intl, key);
        let symbol = symbol.and_then(|p| p.value.as_symbol());
        symbol.expect("made with the object")
    }

    /// The locale used when none is asked for.
    pub fn default_locale(&mut self) -> String {
        if self.intl.default_locale.is_none() {
            let locale = locale::from_environment(&mut self.intl.store);
            self.intl.default_locale = Some(locale);
        }
        self.intl.default_locale.clone().unwrap_or_default()
    }

    /// Sets the locale used when none is asked for. Returns whether there is
    /// data for it; if not, nothing changes.
    pub fn set_default_locale(&mut self, locale: &str) -> bool {
        let found = locale::supported(&mut self.intl.store, locale);
        let is_known = found.is_some();
        self.intl.default_locale = found.or(self.intl.default_locale.take());
        self.intl.plain_collators = Memo::default();
        self.intl.plain_numbers = Memo::default();
        self.intl.plain_dates = Memo::default();
        is_known
    }

    /// The `locales` argument if it is one that has no effects when it is
    /// looked at and there are no options: "" for none.
    fn plain_locale(&self, locales: Value, options: Value) -> Option<String> {
        if !options.is_undefined() {
            return None;
        }
        match locales {
            Value::UNDEFINED => Some(String::new()),
            locale => {
                let text = locale.as_string()?.to_rust_string();
                // An empty one is an error.
                (!text.is_empty()).then_some(text)
            }
        }
    }

    /// The prototype for the object a constructor returns.
    fn intl_prototype<T: Class>(&mut self, new_target: Value) -> Result<Object> {
        let Some(new_target) = new_target.as_object() else {
            self.intl_object();
            return Ok(self.intrinsic(T::PROTOTYPE));
        };
        if let Some(proto) = self.get(new_target, self.names.prototype)?.as_object() {
            return Ok(proto);
        }
        let realm = self.function_realm(new_target)?;
        Ok(self.in_realm(realm, |rt| {
            rt.intl_object();
            rt.intrinsic(T::PROTOTYPE)
        }))
    }

    /// The legacy behaviour of `Intl.NumberFormat.call(object)`: puts the new
    /// formatter into `object` if that inherits from the prototype.
    fn chain_intl<T: Class>(&mut self, args: &Args, made: Object) -> Result {
        if args.is_construct() {
            return Ok(made.into());
        }
        let Some(this) = args.this.as_object() else {
            return Ok(made.into());
        };
        if !self.ordinary_has_instance(args.callee.into(), args.this)? {
            return Ok(made.into());
        }
        let symbol = PropertyKey::symbol(self.intl_fallback_symbol());
        let desc = crate::props::Descriptor::data(made.into(), attr::NONE);
        self.define_or_throw(this, symbol, &desc)?;
        Ok(this.into())
    }

    /// `UnwrapNumberFormat` and `UnwrapDateTimeFormat`
    fn unwrap_intl<T: Class>(&mut self, value: Value, method: &str) -> Result<(Object, Data<T>)> {
        if let Some(o) = value.as_object() {
            if let Some(data) = o.data::<T>() {
                return Ok((o, data));
            }
            self.intl_object();
            let ctor = self.intrinsic(T::PROTOTYPE);
            let ctor = self.ordinary_own_property(ctor, self.names.constructor);
            // The intrinsic, even if the property was changed since.
            let intrinsic = self.intl_constructor::<T>();
            let ctor = intrinsic
                .or(ctor.map(|p| p.value))
                .unwrap_or(Value::UNDEFINED);
            if self.ordinary_has_instance(ctor, value)? {
                let symbol = PropertyKey::symbol(self.intl_fallback_symbol());
                let inner = self.get(o, symbol)?;
                if let Some(o) = inner.as_object()
                    && let Some(data) = o.data::<T>()
                {
                    return Ok((o, data));
                }
            }
        }
        throw_receiver::<T, _>(self, value, method)
    }

    /// A constructor as it was made, for those where it matters.
    fn intl_constructor<T: Class>(&mut self) -> Option<Value> {
        let proto = self.intrinsic(T::PROTOTYPE);
        let key = PropertyKey::symbol(self.symbols.class_data);
        self.ordinary_own_property(proto, key).map(|p| p.value)
    }

    /// Remembers a constructor for `intl_constructor`.
    fn keep_intl_constructor(&mut self, ctor: Object, proto: Object) {
        let key = PropertyKey::symbol(self.symbols.class_data);
        self.put_own(proto, key, ctor.into(), attr::NONE);
    }

    /// Adds a property to a result object.
    fn put_result(&mut self, o: Object, name: &str, value: Value) {
        let key = self.key(name);
        self.put_own(o, key, value, attr::ALL);
    }
    fn put_text(&mut self, o: Object, name: &str, value: &str) {
        let value = self.string_value(value);
        self.put_result(o, name, value);
    }

    fn intl_array(&mut self, texts: impl IntoIterator<Item = impl AsRef<str>>) -> Object {
        let mut list = List::new(self);
        for text in texts {
            let text = self.string_value(text.as_ref());
            list.push(self, text);
        }
        list.into_array(self)
    }

    /// What the `formatToParts` methods return. `extra` is a property that all
    /// but literals get.
    fn intl_parts(
        &mut self,
        text: &Formatted,
        with_source: bool,
        extra: Option<(&str, &str)>,
    ) -> Object {
        let mut list = List::new(self);
        for (kind, source, text) in text.parts() {
            let part = self.new_object();
            // Visible to the collector before anything else is allocated.
            list.push(self, part.into());
            self.put_text(part, "type", kind.name());
            self.put_text(part, "value", text);
            if with_source {
                self.put_text(part, "source", source.name());
            }
            if let Some((name, value)) = extra
                && kind != opon_intl::parts::Kind::Literal
            {
                self.put_text(part, name, value);
            }
        }
        list.into_array(self)
    }
}
