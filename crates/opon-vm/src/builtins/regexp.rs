//! `RegExp`: objects, the constructor, `exec` and the accessors. The methods
//! behind `String.prototype.replace` and its like are in `regexp_symbols`.
//!
//! The specification lets user code watch nearly every step of a match. While
//! nothing has been patched none of that can be seen, and [`pristine`] says so:
//! callers then go straight to [`exec_raw`], which leaves positions in
//! `State::captures` instead of building a result array.

use super::regexp_memo::Memo;
use super::regexp_symbols as symbols;
pub(crate) use super::regexp_symbols::step;
pub use super::regexp_symbols::{match_, match_all, replace, search, split};
use crate::cell::Kind;
use crate::convert::to_boolean;
use crate::error::ErrorKind;
use crate::function::Args;
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::realm::{Intrinsic, Realm};
use crate::runtime::{Result, Runtime};
use crate::shape::{Shape, Sort, attr};
use crate::string::{JsString, StringBuilder, Text};
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_regexp::native::{Code, Compiler, Session};
use opon_regexp::{ExecError, Flags, Input, Limits, Regex, RegexError, Scratch, UNSET};
use opon_syntax::names::FxHashMap;
use std::ops::ControlFlow;

/// A compiled pattern, shared by every RegExp object made from it.
pub struct Compiled {
    regex: Regex,
    pub source: JsString,
    pub flags: Flags,
    /// Group names as property keys, in source order, with their groups.
    names: Box<[(PropertyKey, Box<[u32]>)]>,
    /// Machine code for Latin-1 and for UTF-16.
    code: [Option<Code>; 2],
    /// Of the object with the named groups, once there was one.
    groups_shape: Option<Shape>,
    /// How much has been done without it, or `NEVER`.
    heat: [u32; 2],
}
/// The heat of what cannot be compiled.
const NEVER: u32 = u32::MAX;
impl Compiled {
    /// Groups, not counting the whole match.
    pub fn capture_count(&self) -> usize {
        self.regex.capture_count() - 1
    }
    pub fn has_names(&self) -> bool {
        !self.names.is_empty()
    }
}
impl NativeData for Compiled {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.source.into());
        self.names
            .iter()
            .filter_map(|n| n.0.cell())
            .for_each(|c| marker.mark(c));
        if let Some(shape) = self.groups_shape {
            marker.mark(shape.as_cell());
        }
        let code: usize = self.code.iter().flatten().map(|c| c.size).sum();
        marker.external += self.regex.memory_size() + code;
    }
}

pub struct RegExpData {
    pub compiled: Internal<Compiled>,
    /// `[[Realm]]` of the legacy features proposal.
    realm: Realm,
    /// `[[LegacyFeaturesEnabled]]`: not made by a subclass.
    legacy: bool,
}
// The collector relies on this.
const _: () = assert!(!std::mem::needs_drop::<RegExpData>());
impl NativeData for RegExpData {
    const KIND: Kind = Kind::RegExp;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.compiled.as_cell());
        marker.mark(self.realm.as_cell());
    }
}

/// What `RegExp` keeps per runtime.
#[derive(Default)]
pub struct State {
    scratch: Scratch,
    /// Start and end of each group of the last successful `run`, or `UNSET`.
    pub captures: Vec<u32>,
    /// For `all_matches` to use again.
    positions: Vec<u32>,
    /// Compiled patterns, by the hash of source and flags.
    cache: FxHashMap<u64, Internal<Compiled>>,
    cache_bytes: usize,
    /// The literals evaluated last, by the address of their pattern.
    literals: Literals,
    pub(crate) memo: Memo,
    pub(crate) compiler: Option<Box<dyn Compiler>>,
    /// The heat from which an expression is compiled, less `HOT`.
    threshold: i32,
}

/// Pattern and flags, as the constants of the code they are in, and what they
/// were compiled to.
type Literal = (Value, Value, Internal<Compiled>);
struct Literals([Option<Literal>; 64]);
impl Default for Literals {
    fn default() -> Self {
        Literals([None; 64])
    }
}
/// An expression is compiled when it has looked at so many units, where each
/// run counts for `RUN` more.
const HOT: u32 = 16000;
const RUN: u32 = 32;
impl State {
    /// `hot` is the number of calls that make a function hot.
    pub(crate) fn set_threshold(&mut self, hot: u32) {
        let heat = i32::try_from((hot - 1).saturating_mul(RUN)).unwrap_or(i32::MAX);
        self.threshold = heat.saturating_sub_unsigned(HOT);
    }
    pub(crate) fn trace(&self, marker: &mut Marker) {
        self.cache.values().for_each(|c| marker.mark(c.as_cell()));
        for (pattern, flags, compiled) in self.literals.0.iter().flatten() {
            marker.values(&[*pattern, *flags]);
            marker.mark(compiled.as_cell());
        }
    }
}
/// Memory one match may use to remember alternatives.
const MAX_BACKTRACK: usize = 64 << 20;
const CACHE_ENTRIES: usize = 512;
const CACHE_BYTES: usize = 4 << 20;

/// Properties of `RegExp.prototype` that matching reads, in the order of its
/// first slots.
const WATCHED: usize = 16;

/// What `RegExp` keeps per realm.
#[derive(Default)]
pub struct RealmState {
    /// Of an instance that has nothing yet.
    root_shape: Option<Shape>,
    /// Of an instance that has just its `lastIndex`.
    instance_shape: Option<Shape>,
    /// Of a result of `exec`: an array with `index`, `input` and `groups`.
    result_shape: Option<Shape>,
    /// The id of the prototype's shape when its layout was last checked.
    proto_shape: u32,
    /// Whether that check found the watched properties where they belong.
    layout_intact: bool,
    /// The original values of the watched properties.
    originals: [OrUndefined; WATCHED],
    /// The original accessor `RegExp[Symbol.species]`.
    species: OrUndefined,
    /// The constructor's shape when that was last looked up, and its slot.
    species_place: (u32, usize),
    legacy: Legacy,
}

/// A `Value` whose default is undefined.
#[derive(Clone, Copy)]
struct OrUndefined(Value);
impl Default for OrUndefined {
    fn default() -> Self {
        OrUndefined(Value::UNDEFINED)
    }
}

impl RealmState {
    pub(crate) fn trace(&self, marker: &mut Marker) {
        for shape in [self.root_shape, self.instance_shape, self.result_shape]
            .into_iter()
            .flatten()
        {
            marker.mark(shape.as_cell());
        }
        self.originals.iter().for_each(|v| marker.value(v.0));
        marker.values(&[self.species.0, self.legacy.subject.0, self.legacy.input.0]);
    }
}

/// The last match, for `RegExp.$1` and the other legacy accessors.
#[derive(Default)]
struct Legacy {
    /// A match by a subclass or another realm's RegExp makes them throw.
    invalid: bool,
    /// The string matched against, or undefined before any match.
    subject: OrUndefined,
    /// `RegExp.input`, which can be assigned. Undefined: the subject.
    input: OrUndefined,
    /// The match and its first nine captures, of which there are `count`.
    captures: [(u32, u32); 10],
    count: usize,
    last_paren: (u32, u32),
}

/// See `crate::simple`.
pub(crate) const SIMPLE: [(crate::function::NativeFn, crate::simple::Simple); 2] = {
    use crate::simple::Simple;
    [(test, Simple::RegExpTest), (exec, Simple::RegExpExec)]
};

pub(crate) fn init(rt: &mut Runtime) {
    // The watched properties go into inline slots, one after the other.
    let object_proto = rt.intrinsic(Intrinsic::ObjectPrototype);
    let shape = rt.root_shape(Some(object_proto), crate::object::MAX_INLINE);
    let proto = rt.new_object_with_shape(shape);
    rt.set_prototype_intrinsic(Intrinsic::RegExpPrototype, proto, 21);
    let which = Intrinsic::RegExpConstructor;
    let ctor = rt.new_builtin_class(which, "RegExp", 2, constructor, proto, 23);
    let mut watched = vec![rt.names.constructor, rt.names.exec, rt.names.flags];
    rt.define_methods(proto, &[("exec", 1, exec)]);
    rt.define_getter(proto, "flags", flags_getter);
    for (i, name) in FLAG_NAMES.iter().enumerate() {
        let key = rt.key(name);
        rt.define_accessor(proto, key, Some(flag_getter), None, i as i32);
        watched.push(key);
    }
    for (symbol, length, f) in [
        (
            rt.symbols.match_,
            1,
            symbols::symbol_match as crate::function::NativeFn,
        ),
        (rt.symbols.match_all, 1, symbols::symbol_match_all),
        (rt.symbols.replace, 2, symbols::symbol_replace),
        (rt.symbols.search, 1, symbols::symbol_search),
        (rt.symbols.split, 2, symbols::symbol_split),
    ] {
        rt.define_symbol_method(proto, symbol, length, f, attr::HIDDEN);
        watched.push(PropertyKey::symbol(symbol));
    }
    debug_assert_eq!(watched.len(), WATCHED);
    rt.define_getter(proto, "source", source_getter);
    rt.define_methods(
        proto,
        &[
            ("compile", 2, compile_method),
            ("test", 1, test),
            ("toString", 0, to_string),
        ],
    );

    rt.define_methods(ctor, &[("escape", 1, escape)]);
    let species = PropertyKey::symbol(rt.symbols.species);
    rt.define_accessor(ctor, species, Some(super::species_getter), None, 0);
    define_legacy(rt, ctor);

    let root = rt.root_shape_of(Sort::of(Kind::RegExp), Some(proto), 0);
    let instance = rt.shape_after_add(root, rt.names.last_index, attr::WRITABLE);
    let mut result = rt.realm.array_shape;
    for key in [rt.names.index, rt.names.input, rt.names.groups] {
        result = rt.shape_after_add(result, key, attr::ALL);
    }
    let shape = proto.shape(rt);
    let originals = std::array::from_fn(|slot| OrUndefined(proto.slot(shape, slot)));
    let species = rt
        .ordinary_own_property(ctor, species)
        .expect("defined above")
        .value;
    let state = &mut rt.realm.regexp;
    state.root_shape = Some(root);
    state.instance_shape = Some(instance);
    state.result_shape = Some(result);
    state.originals = originals;
    state.species = OrUndefined(species);
    state.proto_shape = shape.cache_id();
    state.layout_intact = true;
}

// --- Fast path guards ----------------------------------------------------------------

/// `value` as a RegExp of this realm that behaves exactly as built in: only
/// `lastIndex` of its own, writable and a number, and an unmodified prototype.
#[inline]
pub fn pristine(rt: &mut Runtime, value: Value) -> Option<Object> {
    let o = value.as_object()?;
    if o.kind() != Kind::RegExp {
        return None;
    }
    let shape = rt.realm.regexp.instance_shape?;
    (o.shape_id() == shape.id() && o.slot(shape, 0).is_number() && prototype_intact(rt))
        .then_some(o)
}

/// The same if all that matters is that `exec` is the built-in one.
#[inline]
pub fn pristine_for_exec(rt: &mut Runtime, value: Value) -> Option<Object> {
    let o = value.as_object()?;
    if o.kind() != Kind::RegExp {
        return None;
    }
    let shape = rt.realm.regexp.instance_shape?;
    if o.shape_id() != shape.id() || !o.slot(shape, 0).is_number() {
        return None;
    }
    exec_intact(rt).then_some(o)
}

/// Whether `exec` of this realm's `RegExp.prototype` is the built-in one.
#[inline]
fn exec_intact(rt: &mut Runtime) -> bool {
    const EXEC: usize = 1;
    let proto = rt.intrinsic(Intrinsic::RegExpPrototype);
    let state = &rt.realm.regexp;
    if proto.shape_id() != state.proto_shape || !state.layout_intact {
        return prototype_intact(rt);
    }
    // SAFETY: `init` gave the prototype more inline slots than this.
    let exec = unsafe { *(proto.as_ptr().add(1) as *const Value).add(EXEC) };
    exec == state.originals[EXEC].0
}

/// What `test` gives for a new literal of this realm that nobody else gets to
/// see, so that it need not be made. None, with nothing done, if somebody could
/// notice: with `g` or `y`, whose `lastIndex` counts, or if `exec` was changed.
/// The caller has made sure that `test` is the built-in one.
pub fn test_literal(
    rt: &mut Runtime,
    compiled: Internal<Compiled>,
    s: JsString,
) -> Option<Result<bool>> {
    let flags = compiled.flags;
    if flags.global || flags.sticky || !exec_intact(rt) {
        return None;
    }
    let found = run(rt, compiled, s, 0, false);
    if let Ok(true) = found {
        record(rt, s, true);
    }
    Some(found)
}

#[inline]
fn prototype_intact(rt: &mut Runtime) -> bool {
    let proto = rt.intrinsic(Intrinsic::RegExpPrototype);
    if proto.shape_id() != rt.realm.regexp.proto_shape {
        check_layout(rt, proto);
    }
    let state = &rt.realm.regexp;
    // SAFETY: `init` gave the prototype more than `WATCHED` inline slots, and
    // an object keeps the capacity it was made with.
    let slots =
        unsafe { std::slice::from_raw_parts(proto.as_ptr().add(1) as *const Value, WATCHED) };
    // Without a branch per property this is a few vector instructions.
    let difference = slots
        .iter()
        .zip(&state.originals)
        .fold(0, |d, (a, b)| d | (a.0 ^ b.0.0));
    state.layout_intact && difference == 0
}

/// The prototype's shape has changed: that is harmless if the watched
/// properties are where they were, as when a method was added.
#[cold]
fn check_layout(rt: &mut Runtime, proto: Object) {
    let shape = proto.shape(rt);
    let names = &rt.names;
    let symbols = &rt.symbols;
    let mut keys = vec![names.constructor, names.exec, names.flags];
    let entries = shape.entries();
    let first = |n: usize| entries.get(n).map(|e| e.key);
    for s in [
        symbols.match_,
        symbols.match_all,
        symbols.replace,
        symbols.search,
        symbols.split,
    ] {
        keys.push(PropertyKey::symbol(s));
    }
    let intact = (0..3)
        .chain(11..WATCHED)
        .zip(&keys)
        .all(|(n, key)| first(n) == Some(*key));
    let flags: Vec<PropertyKey> = FLAG_NAMES.iter().map(|name| rt.key(name)).collect();
    let intact = intact
        && flags
            .iter()
            .enumerate()
            .all(|(i, key)| first(3 + i) == Some(*key));
    let state = &mut rt.realm.regexp;
    state.layout_intact = intact;
    state.proto_shape = shape.cache_id();
}

/// Whether a RegExp has the flag `g`.
pub fn is_global(o: Object) -> bool {
    o.data::<RegExpData>()
        .is_some_and(|data| data.compiled.flags.global)
}

/// Whether `SpeciesConstructor` of a pristine RegExp gives `RegExp`.
#[inline]
pub fn has_pristine_species(rt: &mut Runtime) -> bool {
    let ctor = rt.intrinsic(Intrinsic::RegExpConstructor);
    let shape = ctor.shape(rt);
    let (known, slot) = rt.realm.regexp.species_place;
    // Shapes can come to life again under an old number, so the accessor itself
    // is compared as well: no other property has it.
    if known == ctor.shape_id() && slot < shape.count() {
        return ctor.slot(shape, slot) == rt.realm.regexp.species.0;
    }
    let key = PropertyKey::symbol(rt.symbols.species);
    let Some((slot, _)) = shape.lookup(key) else {
        return false;
    };
    rt.realm.regexp.species_place = (shape.cache_id(), slot);
    ctor.slot(shape, slot) == rt.realm.regexp.species.0
}

/// `IsRegExp`
pub fn is_regexp(rt: &mut Runtime, value: Value) -> Result<bool> {
    let Some(o) = value.as_object() else {
        return Ok(false);
    };
    let matcher = rt.get(o, PropertyKey::symbol(rt.symbols.match_))?;
    if !matcher.is_undefined() {
        return Ok(to_boolean(matcher));
    }
    Ok(o.kind() == Kind::RegExp)
}

// --- Making ----------------------------------------------------------------------------

fn flag_bits(flags: Flags) -> u8 {
    (0..FLAG_NAMES.len()).fold(0, |bits, i| bits | (has_flag(flags, i) as u8) << i)
}

fn parse_flags(flags: JsString) -> Option<Flags> {
    let text = flags.text();
    let mut units = [0; 8];
    // Longer ones repeat a flag.
    let units = units.get_mut(..text.len())?;
    units
        .iter_mut()
        .zip(text.units())
        .for_each(|(to, unit)| *to = unit);
    Flags::parse(units)
}

fn compiled(rt: &mut Runtime, source: JsString, flags: JsString) -> Result<Internal<Compiled>> {
    let Some(parsed) = parse_flags(flags) else {
        let flags = flags.to_rust_string();
        return rt.throw_syntax(&format!(
            "Invalid flags supplied to RegExp constructor '{flags}'"
        ));
    };
    match compile(rt, source, parsed) {
        Ok(compiled) => Ok(compiled),
        Err(error) => {
            let message = invalid_pattern(source, flags, error);
            rt.throw_syntax(&message)
        }
    }
}

fn invalid_pattern(source: JsString, flags: JsString, error: RegexError) -> String {
    let (source, flags) = (source.to_rust_string(), flags.to_rust_string());
    format!(
        "Invalid regular expression: /{source}/{flags}: {}",
        error.message
    )
}

/// Checks a literal when its program is parsed, and leaves it in the cache for
/// when it is evaluated. Returns the message of the early error.
pub(crate) fn check_literal(rt: &mut Runtime, pattern: &[u16], flags: &[u16]) -> Option<String> {
    let (source, flags) = (rt.new_utf16(pattern), rt.new_utf16(flags));
    let Some(parsed) = parse_flags(flags) else {
        return Some("Invalid regular expression flags".to_string());
    };
    compile(rt, source, parsed)
        .err()
        .map(|error| invalid_pattern(source, flags, error))
}

/// Compiles a pattern or finds it in the cache.
fn compile(
    rt: &mut Runtime,
    source: JsString,
    parsed: Flags,
) -> std::result::Result<Internal<Compiled>, RegexError> {
    let key = (source.hash() as u64) << 8 | flag_bits(parsed) as u64;
    if let Some(&found) = rt.regexp.cache.get(&key)
        && found.flags == parsed
        && found.source.equals(source)
    {
        return Ok(found);
    }
    let regex = opon_regexp::compile(&source.text().to_vec(), parsed)?;
    // The keys are in a `Vec` for a moment, so the collector must wait.
    rt.gc_off += 1;
    let names: Vec<_> = regex
        .group_names()
        .map(|(name, groups)| {
            let name = rt.new_utf16(name);
            (rt.string_key(name), Box::from(groups))
        })
        .collect();
    let bytes = regex.memory_size();
    let data = Compiled {
        regex,
        source,
        flags: parsed,
        names: names.into(),
        code: [None, None],
        groups_shape: None,
        heat: [0; 2],
    };
    let compiled = rt.new_internal(data);
    rt.gc_off -= 1;
    rt.note_external(bytes);
    let state = &mut rt.regexp;
    if state.cache.len() >= CACHE_ENTRIES || state.cache_bytes > CACHE_BYTES {
        state.cache.clear();
        state.cache_bytes = 0;
    }
    state.cache.insert(key, compiled);
    state.cache_bytes += bytes;
    Ok(compiled)
}

/// An instance of this realm's `RegExp` itself.
#[inline]
pub fn new_instance(rt: &mut Runtime, compiled: Internal<Compiled>) -> Object {
    // A literal can be the first use of regular expressions.
    rt.intrinsic(Intrinsic::RegExpPrototype);
    let state = &rt.realm.regexp;
    let (Some(root), Some(shape)) = (state.root_shape, state.instance_shape) else {
        unreachable!("set by `init`");
    };
    let data = RegExpData {
        compiled,
        realm: rt.realm,
        legacy: true,
    };
    rt.new_native_with_slot(root, shape, data, Value::ZERO)
}

fn literal_slot(rt: &Runtime, pattern: Value) -> usize {
    // Cells are 16 bytes apart at least.
    (pattern.0 >> 4 ^ pattern.0 >> 10) as usize % rt.regexp.literals.0.len()
}
/// The value of a literal that has been compiled already. Cannot fail.
#[inline]
pub(crate) fn known_literal(rt: &mut Runtime, pattern: Value, flags: Value) -> Option<Value> {
    let (p, f, compiled) = rt.regexp.literals.0[literal_slot(rt, pattern)]?;
    ((p, f) == (pattern, flags)).then(|| new_instance(rt, compiled).into())
}

/// The value of a literal.
pub(crate) fn literal(rt: &mut Runtime, pattern: Value, flags: Value) -> Result {
    if let Some(known) = known_literal(rt, pattern, flags) {
        return Ok(known);
    }
    let slot = literal_slot(rt, pattern);
    let (source, letters) = (rt.to_string(pattern)?, rt.to_string(flags)?);
    let compiled = compiled(rt, source, letters)?;
    rt.regexp.literals.0[slot] = Some((pattern, flags, compiled));
    Ok(new_instance(rt, compiled).into())
}

/// The text of a pattern or of flags: undefined counts as empty.
fn text_or_empty(rt: &mut Runtime, value: Value) -> Result<JsString> {
    if value.is_undefined() {
        Ok(rt.empty_string())
    } else {
        rt.to_string(value)
    }
}

/// `RegExpCreate`
pub fn create(rt: &mut Runtime, pattern: Value, flags: Value) -> Result<Object> {
    let pattern = text_or_empty(rt, pattern)?;
    let flags = text_or_empty(rt, flags)?;
    let compiled = compiled(rt, pattern, flags)?;
    Ok(new_instance(rt, compiled))
}

fn constructor(rt: &mut Runtime, args: &Args) -> Result {
    let (pattern, flags) = (args.get(0), args.get(1));
    let is_pattern = is_regexp(rt, pattern)?;
    let mut new_target = args.new_target;
    if !args.is_construct() {
        new_target = args.callee.into();
        if is_pattern
            && flags.is_undefined()
            && let Some(o) = pattern.as_object()
            && rt.get(o, rt.names.constructor)? == new_target
        {
            return Ok(pattern);
        }
    }
    let (mut source, mut flags) = (pattern, flags);
    if let Some(data) = pattern.as_object().and_then(|o| o.data::<RegExpData>()) {
        source = data.compiled.source.into();
        if flags.is_undefined() {
            flags = flags_text(rt, data.compiled.flags).into();
        }
    } else if is_pattern && let Some(o) = pattern.as_object() {
        source = rt.get(o, rt.names.source)?;
        if flags.is_undefined() {
            flags = rt.get(o, rt.names.flags)?;
        }
    }
    if new_target == args.callee.into() {
        // Its `prototype` can be neither changed nor observed.
        return Ok(create(rt, source, flags)?.into());
    }
    let proto = rt.prototype_for(new_target, Intrinsic::RegExpPrototype)?;
    let source = text_or_empty(rt, source)?;
    let flags = text_or_empty(rt, flags)?;
    let compiled = compiled(rt, source, flags)?;
    let data = RegExpData {
        compiled,
        realm: rt.realm,
        legacy: false,
    };
    let o = rt.new_native(Some(proto), data);
    rt.add_slot(o, rt.names.last_index, Value::ZERO, attr::WRITABLE);
    Ok(o.into())
}

/// Annex B: `RegExp.prototype.compile`
fn compile_method(rt: &mut Runtime, args: &Args) -> Result {
    let Some((o, mut data)) = this_regexp(args) else {
        return throw_receiver(rt, "compile", args.this);
    };
    if data.realm != rt.realm || !data.legacy {
        return rt.throw_type("RegExp.prototype.compile cannot change this regular expression");
    }
    let (pattern, flags) = (args.get(0), args.get(1));
    if let Some(other) = pattern.as_object().and_then(|o| o.data::<RegExpData>()) {
        if !flags.is_undefined() {
            return rt.throw_type("Invalid regular expression flags");
        }
        data.compiled = other.compiled;
    } else {
        let pattern = text_or_empty(rt, pattern)?;
        let flags = text_or_empty(rt, flags)?;
        let compiled = compiled(rt, pattern, flags)?;
        data.compiled = compiled;
    }
    set_last_index(rt, o, 0)?;
    Ok(o.into())
}

// --- lastIndex ---------------------------------------------------------------------------

/// `lastIndex` is the first property of every RegExp and cannot be deleted,
/// so it is always in slot 0.
#[inline(always)]
pub fn last_index(rt: &Runtime, o: Object) -> Value {
    o.slot(o.shape(rt), 0)
}

#[inline]
pub fn set_last_index(rt: &mut Runtime, o: Object, index: usize) -> Result<()> {
    let shape = o.shape(rt);
    if shape.entries()[0].attrs & attr::WRITABLE == 0 {
        return rt.throw_read_only(o.into(), rt.names.last_index);
    }
    o.set_slot(shape, 0, index.into());
    Ok(())
}

// --- Matching ------------------------------------------------------------------------------

/// Runs the matcher from `from` on. On a match its positions are in
/// `State::captures`.
#[inline]
pub fn run(
    rt: &mut Runtime,
    compiled: Internal<Compiled>,
    s: JsString,
    from: usize,
    sticky: bool,
) -> Result<bool> {
    if rt.interrupted {
        return rt.interrupt();
    }
    let input = match s.text() {
        Text::Latin1(t) => Input::Latin1(t),
        Text::Utf16(t) => Input::Utf16(t),
    };
    let wide = matches!(input, Input::Utf16(_));
    if compiled.code[usize::from(wide)].is_none() {
        warm(rt, compiled, wide, s.len().saturating_sub(from));
    }
    with_limits(rt, |state, limits| {
        let State {
            scratch, captures, ..
        } = state;
        let regex = &compiled.regex;
        if let Some(code) = &compiled.code[usize::from(wide)] {
            let slots = 2 * regex.capture_count();
            if captures.len() != slots {
                captures.resize(slots, UNSET);
            }
            // SAFETY: the code was made for this expression and width, and there
            // is room for all slots.
            return unsafe {
                Session::new(code, regex, input, sticky, scratch, limits)?
                    .next(from, captures.as_mut_ptr())
            };
        }
        let slots = regex.exec_sticky(input, from, sticky, scratch, limits)?;
        if let Some(slots) = slots {
            captures.clear();
            captures.extend_from_slice(slots);
        }
        Ok(slots.is_some())
    })
}

/// Lends the matcher's memory and the limits of a match.
#[inline(always)]
fn with_limits<T>(
    rt: &mut Runtime,
    f: impl FnOnce(&mut State, &mut Limits) -> std::result::Result<T, ExecError>,
) -> Result<T> {
    let Runtime { regexp, hooks, .. } = rt;
    let mut check;
    let mut limits = Limits {
        interrupt: None,
        max_backtrack_bytes: MAX_BACKTRACK,
    };
    if let Some(handler) = &mut hooks.interrupt {
        check = || {
            if handler() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        limits.interrupt = Some(&mut check);
    }
    match f(regexp, &mut limits) {
        Ok(value) => Ok(value),
        Err(error) => fail(rt, error),
    }
}

/// The matches that `match` with `g` finds, by their slots: from the start of
/// the string, each behind the one before. `lastIndex` is left alone, and
/// `record_last` is for the caller to do. Give the memory back with `recycle`.
pub fn all_matches(
    rt: &mut Runtime,
    compiled: Internal<Compiled>,
    s: JsString,
    sticky: bool,
) -> Result<Vec<u32>> {
    if rt.interrupted {
        return rt.interrupt();
    }
    // Slots to find between two looks at the memory.
    const PORTION: usize = 1 << 18;
    let text = s.text();
    let wide = matches!(text, Text::Utf16(_));
    let mut found = std::mem::take(&mut rt.regexp.positions);
    found.clear();
    let mut noted = 0;
    let mut from = Some(0);
    let result = loop {
        let Some(at) = from.filter(|&at| at <= text.len()) else {
            break Ok(());
        };
        let step = if let Some(code) = &compiled.code[usize::from(wide)] {
            let input = match text {
                Text::Latin1(t) => Input::Latin1(t),
                Text::Utf16(t) => Input::Utf16(t),
            };
            let most = found.len() + PORTION;
            with_limits(rt, |state, limits| {
                // SAFETY: the code was made for this expression and width.
                let session = unsafe {
                    Session::new(
                        code,
                        &compiled.regex,
                        input,
                        sticky,
                        &mut state.scratch,
                        limits,
                    )
                };
                session?.all(at, &mut found, most)
            })
        } else {
            run(rt, compiled, s, at, sticky).map(|matched| {
                matched.then(|| {
                    let m = &rt.regexp.captures;
                    found.extend_from_slice(m);
                    let end = m[1] as usize;
                    if m[0] != m[1] {
                        end
                    } else if compiled.flags.full_unicode() && end < text.len() {
                        end + text.code_point_at(end).1
                    } else {
                        end + 1
                    }
                })
            })
        };
        from = match step {
            Ok(next) => next,
            Err(error) => break Err(error),
        };
        if let Err(error) = rt.tick() {
            break Err(error);
        }
        let bytes = found.capacity() * 4;
        if bytes > noted + PORTION {
            rt.note_external(bytes - noted);
            noted = bytes;
            if let Err(error) = rt.check_memory() {
                break Err(error);
            }
        }
    };
    rt.forget_external(noted);
    result?;
    Ok(found)
}

/// `record_match` for the last of all matches.
pub fn record_last(
    rt: &mut Runtime,
    o: Object,
    compiled: Internal<Compiled>,
    s: JsString,
    found: &[u32],
) {
    let slots = 2 * compiled.regex.capture_count();
    if let Some(last) = found.len().checked_sub(slots) {
        rt.regexp.captures.clear();
        rt.regexp.captures.extend_from_slice(&found[last..]);
        record_match(rt, o, s);
    }
}

/// Keeps the memory of `all_matches` for the next time.
pub fn recycle(rt: &mut Runtime, positions: Vec<u32>) {
    if positions.capacity() <= 1 << 14 {
        rt.regexp.positions = positions;
    }
}

/// Counts a run of the interpreter over `units`, or makes machine code when
/// there have been enough.
fn warm(rt: &mut Runtime, mut compiled: Internal<Compiled>, wide: bool, units: usize) {
    let index = usize::from(wide);
    let heat = compiled.heat[index];
    let state = &mut rt.regexp;
    if heat == NEVER {
        return;
    }
    let units = u32::try_from(units).unwrap_or(NEVER);
    let heat = heat
        .saturating_add(units)
        .saturating_add(RUN)
        .min(NEVER - 1);
    compiled.heat[index] = heat;
    if heat < HOT.saturating_add_signed(state.threshold) {
        return;
    }
    let Some(compiler) = &mut state.compiler else {
        return;
    };
    let code = compiler.compile(&compiled.regex, wide);
    match &code {
        Some(code) => rt.note_external(code.size),
        None => compiled.heat[index] = NEVER,
    }
    compiled.code[index] = code;
}

#[cold]
fn fail<T>(rt: &mut Runtime, error: ExecError) -> Result<T> {
    match error {
        ExecError::Interrupted => rt.interrupt(),
        _ => rt.throw_error(ErrorKind::Internal, &error.to_string()),
    }
}

/// `RegExpBuiltinExec` without its result array. When it matched, returns the
/// pattern used, with the positions in `State::captures`.
#[inline]
pub fn exec_raw(rt: &mut Runtime, o: Object, s: JsString) -> Result<Option<Internal<Compiled>>> {
    let index = last_index(rt, o);
    let index = rt.to_length(index)?;
    // Converting the index may have recompiled the object.
    let data = o.data::<RegExpData>().expect("checked by the callers");
    let compiled = data.compiled;
    let flags = compiled.flags;
    let uses_index = flags.global || flags.sticky;
    let from = if uses_index { index } else { 0 };
    if from > s.len() as u64 || !run(rt, compiled, s, from as usize, flags.sticky)? {
        if uses_index {
            set_last_index(rt, o, 0)?;
        }
        return Ok(None);
    }
    if uses_index {
        let end = rt.regexp.captures[1] as usize;
        set_last_index(rt, o, end)?;
    }
    record_match(rt, o, s);
    Ok(Some(compiled))
}

/// Remembers the match in `State::captures` for the legacy accessors.
#[inline]
pub fn record_match(rt: &mut Runtime, o: Object, s: JsString) {
    let data = o.data::<RegExpData>().expect("checked by the callers");
    if data.realm == rt.realm {
        record(rt, s, data.legacy);
    }
}

/// The same for an expression of this realm; `legacy` if no subclass made it.
#[inline]
fn record(rt: &mut Runtime, s: JsString, is_legacy: bool) {
    let captures = &rt.regexp.captures;
    let legacy = &mut rt.realm.regexp.legacy;
    legacy.invalid = !is_legacy;
    legacy.subject.0 = s.into();
    legacy.input.0 = Value::UNDEFINED;
    let groups = captures.len() / 2;
    let pair = |i: usize| (captures[2 * i], captures[2 * i + 1]);
    legacy.count = groups.min(legacy.captures.len());
    for (i, slot) in legacy.captures[..legacy.count].iter_mut().enumerate() {
        *slot = pair(i);
    }
    legacy.last_paren = if groups > 1 {
        pair(groups - 1)
    } else {
        (UNSET, UNSET)
    };
}

/// Capture `i` of the last `run` as a value.
pub fn capture(rt: &mut Runtime, s: JsString, i: usize) -> Value {
    let (start, end) = (rt.regexp.captures[2 * i], rt.regexp.captures[2 * i + 1]);
    capture_in(rt, s, &[start, end], 0)
}

/// Capture `i` of the match with these slots as a value.
#[inline]
pub fn capture_in(rt: &mut Runtime, s: JsString, slots: &[u32], i: usize) -> Value {
    let (start, end) = (slots[2 * i], slots[2 * i + 1]);
    if start == UNSET {
        return Value::UNDEFINED;
    }
    rt.substring(s, start as usize, end as usize).into()
}

/// The object with the named groups of a match, whose value for a group is
/// `value(group)`. None without names.
pub fn groups_object(
    rt: &mut Runtime,
    mut compiled: Internal<Compiled>,
    slots: &[u32],
    mut value: impl FnMut(&mut Runtime, usize) -> Value,
) -> Option<Object> {
    if compiled.names.is_empty() {
        return None;
    }
    let mut value_of = |rt: &mut Runtime, numbers: &[u32]| {
        // At most one group of a name takes part in a match.
        let set = |&&n: &&u32| slots[2 * n as usize] != UNSET;
        match numbers.iter().find(set) {
            Some(&n) => value(rt, n as usize),
            None => Value::UNDEFINED,
        }
    };
    // On the stack the collector finds them.
    let mut few = [Value::UNDEFINED; 8];
    let count = compiled.names.len();
    if count <= few.len() {
        for (to, (_, numbers)) in few.iter_mut().zip(&compiled.names) {
            *to = value_of(rt, numbers);
        }
        let shape = match compiled.groups_shape {
            Some(shape) => shape,
            None => {
                let mut shape = rt.root_shape(None, count);
                for (key, _) in &compiled.names {
                    shape = rt.shape_after_add(shape, *key, attr::ALL);
                }
                compiled.groups_shape = Some(shape);
                shape
            }
        };
        return Some(rt.new_object_with_values(shape, &few[..count]));
    }
    let groups = rt.new_object_with_proto(None);
    for (key, numbers) in &compiled.names {
        let value = value_of(rt, numbers);
        rt.add_slot(groups, *key, value, attr::ALL);
    }
    Some(groups)
}

/// The array `exec` returns for the match in `State::captures`.
pub fn result_array(rt: &mut Runtime, compiled: Internal<Compiled>, s: JsString) -> Object {
    // Borrowed while the runtime is needed for other things.
    let slots = std::mem::take(&mut rt.regexp.captures);
    let result = result_of(rt, compiled, s, &slots);
    rt.regexp.captures = slots;
    result
}

fn result_of(rt: &mut Runtime, compiled: Internal<Compiled>, s: JsString, slots: &[u32]) -> Object {
    let count = slots.len() / 2;
    rt.intrinsic(Intrinsic::RegExpPrototype);
    let shape = rt.realm.regexp.result_shape.expect("set by `init`");
    // On the stack the collector finds them.
    let mut few = [Value::UNDEFINED; 8];
    let result = if count <= few.len() {
        rt.substrings(s, slots, &mut few[..count]);
        let groups = groups_object(rt, compiled, slots, |_, n| few[n]);
        let groups = groups.map_or(Value::UNDEFINED, Value::from);
        let properties = [slots[0].into(), s.into(), groups];
        rt.new_array_with_properties(&few[..count], shape, &properties)
    } else {
        let result = rt.new_array();
        rt.reserve_elements(result, count);
        for i in 0..count {
            let value = capture_in(rt, s, slots, i);
            rt.push_element(result, value);
        }
        result.set_array_length(count as u32);
        let groups = groups_object(rt, compiled, slots, |rt, n| capture_in(rt, s, slots, n));
        rt.reserve_slots(result, 0, 3);
        result.set_shape(shape);
        result.set_slot(shape, 0, slots[0].into());
        result.set_slot(shape, 1, s.into());
        result.set_slot(shape, 2, groups.map_or(Value::UNDEFINED, Value::from));
        result
    };
    if compiled.flags.has_indices {
        let pair = |rt: &mut Runtime, i: usize| -> Value {
            let (start, end) = (slots[2 * i], slots[2 * i + 1]);
            if start == UNSET {
                return Value::UNDEFINED;
            }
            rt.new_array_from(&[start.into(), end.into()]).into()
        };
        let indices = rt.new_array();
        for i in 0..count {
            let value = pair(rt, i);
            rt.push_element(indices, value);
        }
        indices.set_array_length(count as u32);
        let groups = groups_object(rt, compiled, slots, pair).map_or(Value::UNDEFINED, Value::from);
        rt.add_slot(indices, rt.names.groups, groups, attr::ALL);
        rt.add_slot(result, rt.names.indices, indices.into(), attr::ALL);
    }
    result
}

/// `RegExpBuiltinExec`: the result array or null.
fn builtin_exec(rt: &mut Runtime, o: Object, s: JsString) -> Result {
    Ok(match exec_raw(rt, o, s)? {
        Some(compiled) => result_array(rt, compiled, s).into(),
        None => Value::NULL,
    })
}

/// `RegExpExec`: null or an object.
pub fn regexp_exec(rt: &mut Runtime, o: Object, s: JsString) -> Result {
    if pristine_for_exec(rt, o.into()).is_some() {
        return builtin_exec(rt, o, s);
    }
    let method = rt.get(o, rt.names.exec)?;
    if crate::function::is_callable(method) {
        let is_builtin = method
            .as_object()
            .is_some_and(|f| Value::from(f) == rt.realm.regexp.originals[1].0);
        if is_builtin && o.kind() == Kind::RegExp {
            return builtin_exec(rt, o, s);
        }
        let result = rt.call(method, o.into(), &[s.into()])?;
        if !result.is_object() && !result.is_null() {
            return rt.throw_type("object null is not a function");
        }
        return Ok(result);
    }
    if o.kind() != Kind::RegExp {
        return throw_receiver(rt, "exec", o.into());
    }
    builtin_exec(rt, o, s)
}

fn this_regexp(args: &Args) -> Option<(Object, crate::object::Data<RegExpData>)> {
    let o = args.this.as_object()?;
    Some((o, o.data::<RegExpData>()?))
}

#[cold]
pub fn throw_receiver<T>(rt: &mut Runtime, method: &str, this: Value) -> Result<T> {
    let what = rt.describe(this);
    rt.throw_type(&format!(
        "Method RegExp.prototype.{method} called on incompatible receiver {what}"
    ))
}

fn exec(rt: &mut Runtime, args: &Args) -> Result {
    let Some((o, _)) = this_regexp(args) else {
        return throw_receiver(rt, "exec", args.this);
    };
    let s = rt.to_string(args.get(0))?;
    builtin_exec(rt, o, s)
}

/// `test` and `exec` for calls without a frame, if `o` and `s` are as these are
/// made for. `realm` is that of the function.
#[inline(always)]
pub(crate) fn quick(
    rt: &mut Runtime,
    realm: Realm,
    o: Value,
    s: Value,
    wants_result: bool,
) -> Option<Result> {
    if realm != rt.realm {
        return None;
    }
    let s = s.as_string()?;
    let o = pristine_for_exec(rt, o)?;
    if wants_result {
        return Some(builtin_exec(rt, o, s));
    }
    Some(exec_raw(rt, o, s).map(|m| m.is_some().into()))
}

fn test(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.this.as_object() else {
        return throw_receiver(rt, "test", args.this);
    };
    let s = rt.to_string(args.get(0))?;
    if pristine_for_exec(rt, o.into()).is_some() {
        return Ok(exec_raw(rt, o, s)?.is_some().into());
    }
    Ok((!regexp_exec(rt, o, s)?.is_null()).into())
}

// --- Accessors ---------------------------------------------------------------------------------

/// In the order of the letters in `flags`.
const FLAG_NAMES: [&str; 8] = [
    "hasIndices",
    "global",
    "ignoreCase",
    "multiline",
    "dotAll",
    "unicode",
    "unicodeSets",
    "sticky",
];
const FLAG_LETTERS: &[u8; 8] = b"dgimsuvy";

fn has_flag(flags: Flags, i: usize) -> bool {
    match i {
        0 => flags.has_indices,
        1 => flags.global,
        2 => flags.ignore_case,
        3 => flags.multiline,
        4 => flags.dot_all,
        5 => flags.unicode,
        6 => flags.unicode_sets,
        _ => flags.sticky,
    }
}

pub(crate) fn flags_text(rt: &mut Runtime, flags: Flags) -> JsString {
    let mut text = [0; 8];
    let mut len = 0;
    for (i, &letter) in FLAG_LETTERS.iter().enumerate() {
        if has_flag(flags, i) {
            text[len] = letter;
            len += 1;
        }
    }
    rt.new_latin1(&text[..len])
}

fn flags_getter(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.this.as_object() else {
        return rt.throw_type("RegExp.prototype.flags getter called on non-object");
    };
    if pristine(rt, args.this).is_some()
        && let Some(data) = o.data::<RegExpData>()
    {
        return Ok(flags_text(rt, data.compiled.flags).into());
    }
    let mut b = StringBuilder::new();
    for (name, &letter) in FLAG_NAMES.iter().zip(FLAG_LETTERS) {
        if to_boolean(rt.get_str(o, name)?) {
            b.push_unit(letter as u16);
        }
    }
    Ok(b.finish(rt).into())
}

/// `get RegExp.prototype.global` and the others.
fn flag_getter(rt: &mut Runtime, args: &Args) -> Result {
    let i = args.magic() as usize;
    if let Some((_, data)) = this_regexp(args) {
        return Ok(has_flag(data.compiled.flags, i).into());
    }
    if args.this == rt.intrinsic(Intrinsic::RegExpPrototype).into() {
        return Ok(Value::UNDEFINED);
    }
    let name = FLAG_NAMES[i];
    rt.throw_type(&format!(
        "RegExp.prototype.{name} getter called on non-RegExp object"
    ))
}

fn source_getter(rt: &mut Runtime, args: &Args) -> Result {
    if let Some((_, data)) = this_regexp(args) {
        let source = data.compiled.source;
        return Ok(escape_source(rt, source).into());
    }
    if args.this == rt.intrinsic(Intrinsic::RegExpPrototype).into() {
        return Ok(rt.new_latin1(b"(?:)").into());
    }
    rt.throw_type("RegExp.prototype.source getter called on non-RegExp object")
}

/// `EscapeRegExpPattern`: the pattern as it would be written in a literal.
fn escape_source(rt: &mut Runtime, source: JsString) -> JsString {
    if source.is_empty() {
        return rt.new_latin1(b"(?:)");
    }
    let text = source.text();
    let is_special = |u: u16| matches!(u, 0x2F | 0x0A | 0x0D | 0x2028 | 0x2029);
    if !text.units().any(is_special) {
        return source;
    }
    let mut b = StringBuilder::new();
    let (mut in_class, mut escaped) = (false, false);
    for unit in text.units() {
        let terminator = match unit {
            0x0A => "n",
            0x0D => "r",
            0x2028 => "u2028",
            0x2029 => "u2029",
            _ => "",
        };
        if !terminator.is_empty() {
            // After a backslash that one serves.
            if !escaped {
                b.push_str("\\");
            }
            b.push_str(terminator);
            escaped = false;
            continue;
        }
        if escaped {
            escaped = false;
        } else {
            match unit {
                0x5C => escaped = true,
                0x5B => in_class = true,
                0x5D => in_class = false,
                0x2F if !in_class => b.push_str("\\"),
                _ => {}
            }
        }
        b.push_unit(unit);
    }
    b.finish(rt)
}

fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.this.as_object() else {
        return throw_receiver(rt, "toString", args.this);
    };
    let source = rt.get(o, rt.names.source)?;
    let source = rt.to_string(source)?;
    let flags = rt.get(o, rt.names.flags)?;
    let flags = rt.to_string(flags)?;
    let slash = Text::Latin1(b"/");
    Ok(rt
        .concat_texts(&[slash, source.text(), slash, flags.text()])?
        .into())
}

// --- RegExp.escape -------------------------------------------------------------------------------

fn escape(rt: &mut Runtime, args: &Args) -> Result {
    let Some(s) = args.get(0).as_string() else {
        return rt.throw_type("RegExp.escape requires a string argument");
    };
    let mut b = StringBuilder::new();
    for c in s.text().code_points() {
        let ascii = u8::try_from(c).ok().filter(u8::is_ascii);
        if b.is_empty() && ascii.is_some_and(|c| c.is_ascii_alphanumeric()) {
            // It could continue an escape in front, such as `\0` or `\c`.
            b.push_str(&format!("\\x{c:02x}"));
            continue;
        }
        match ascii {
            Some(b'^' | b'$' | b'\\' | b'.' | b'*' | b'+' | b'?' | b'(' | b')') => {
                b.push_str("\\");
                b.push_code_point(c);
            }
            Some(b'[' | b']' | b'{' | b'}' | b'|' | b'/') => {
                b.push_str("\\");
                b.push_code_point(c);
            }
            Some(b'\t') => b.push_str("\\t"),
            Some(b'\n') => b.push_str("\\n"),
            Some(0x0B) => b.push_str("\\v"),
            Some(0x0C) => b.push_str("\\f"),
            Some(b'\r') => b.push_str("\\r"),
            _ if ascii.is_some_and(|c| b",-=<>#&!%:;@~'`\"".contains(&c))
                || opon_num::parse::is_white_space(c)
                || (0xD800..0xE000).contains(&c) =>
            {
                let text = if c < 0x100 {
                    format!("\\x{c:02x}")
                } else {
                    format!("\\u{c:04x}")
                };
                b.push_str(&text);
            }
            _ => b.push_code_point(c),
        }
    }
    Ok(b.finish_checked(rt)?.into())
}

// --- Legacy static accessors ------------------------------------------------------------------------

const LAST_MATCH: i32 = 0;
// 1 to 9 are `$1` to `$9`.
const INPUT: i32 = 10;
const LAST_PAREN: i32 = 11;
const LEFT_CONTEXT: i32 = 12;
const RIGHT_CONTEXT: i32 = 13;

fn define_legacy(rt: &mut Runtime, ctor: Object) {
    for n in 1..=9 {
        let key = rt.key(&format!("${n}"));
        rt.define_accessor(ctor, key, Some(legacy_getter), None, n);
    }
    for (name, alias, which) in [
        ("input", "$_", INPUT),
        ("lastMatch", "$&", LAST_MATCH),
        ("lastParen", "$+", LAST_PAREN),
        ("leftContext", "$`", LEFT_CONTEXT),
        ("rightContext", "$'", RIGHT_CONTEXT),
    ] {
        let set = (which == INPUT).then_some(legacy_setter as crate::function::NativeFn);
        for name in [name, alias] {
            let key = rt.key(name);
            rt.define_accessor(ctor, key, Some(legacy_getter), set, which);
        }
    }
}

fn require_constructor(rt: &mut Runtime, args: &Args) -> Result<()> {
    if args.this == rt.intrinsic(Intrinsic::RegExpConstructor).into() {
        return Ok(());
    }
    rt.throw_type("Legacy RegExp properties are only available on RegExp itself")
}

fn legacy_getter(rt: &mut Runtime, args: &Args) -> Result {
    require_constructor(rt, args)?;
    let legacy = &rt.realm.regexp.legacy;
    let which = args.magic();
    if which == INPUT && !legacy.input.0.is_undefined() {
        return Ok(legacy.input.0);
    }
    if legacy.invalid {
        return rt.throw_type("The last match was not made by a plain RegExp of this realm");
    }
    let Some(s) = legacy.subject.0.as_string() else {
        return Ok(rt.empty_string().into());
    };
    let whole = legacy.captures[0];
    let (start, end) = match which {
        INPUT => return Ok(s.into()),
        LAST_PAREN => legacy.last_paren,
        LEFT_CONTEXT => (0, whole.0),
        RIGHT_CONTEXT => (whole.1, s.len() as u32),
        n if n as usize >= legacy.count => (UNSET, UNSET),
        n => legacy.captures[n as usize],
    };
    if start == UNSET {
        return Ok(rt.empty_string().into());
    }
    Ok(rt.substring(s, start as usize, end as usize).into())
}

fn legacy_setter(rt: &mut Runtime, args: &Args) -> Result {
    require_constructor(rt, args)?;
    let value = rt.to_string(args.get(0))?;
    rt.realm.regexp.legacy.input.0 = value.into();
    Ok(Value::UNDEFINED)
}
