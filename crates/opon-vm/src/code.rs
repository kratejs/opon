//! Compiled code as the interpreter runs it: constants made into values,
//! inline caches, and links to the realm.

use crate::cell::{Kind, flag};
use crate::heap::Marker;
use crate::object::{Internal, NativeData, Object};
use crate::realm::{Intrinsic, Realm};
use crate::runtime::{Result, Runtime};
use crate::shape::{Shape, attr};
use crate::string::{JsString, Text};
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_bytecode::functions::{Head, Part, Whole};
use opon_bytecode::isa::{Instr, Op};
use opon_bytecode::lines::Lines;
use opon_bytecode::unit::*;
pub use opon_syntax::ast::FnKind;
use opon_syntax::names::{KNOWN_COUNT, Name};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Something made when it is first looked at.
struct Late<T> {
    value: std::cell::OnceCell<T>,
    load: Option<Box<dyn Fn() -> T>>,
}
impl<T> Late<T> {
    fn now(value: T) -> Late<T> {
        Late {
            value: std::cell::OnceCell::from(value),
            load: None,
        }
    }
    fn later(load: impl Fn() -> T + 'static) -> Late<T> {
        Late {
            value: std::cell::OnceCell::new(),
            load: Some(Box::new(load)),
        }
    }
}

/// Source text, WTF-8. That of precompiled code may be fetched only when
/// something looks at it.
pub struct SourceText(Late<Vec<u8>>);
impl std::ops::Deref for SourceText {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        let load = &self.0.load;
        self.0
            .value
            .get_or_init(|| load.as_ref().map_or_else(Vec::new, |load| load()))
    }
}
impl std::fmt::Debug for SourceText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.value.fmt(f)
    }
}
/// `Lines` that came without the text, if any did.
struct SourceLines(Late<Lines>);
impl std::fmt::Debug for SourceLines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.value.fmt(f)
    }
}

/// The text code was compiled from.
#[derive(Debug)]
pub struct Source {
    pub name: String,
    pub text: SourceText,
    /// How many bytes at the start are not in the file: the head of a function
    /// put around it. Positions leave them out.
    prefix: u32,
    /// Lines and, on the first line, columns that come before the text in what
    /// it is a part of.
    pub offset: (i32, i32),
    /// Made from the text on first use, unless they came without it.
    lines: SourceLines,
}

impl Source {
    pub fn new(name: impl Into<String>, text: impl Into<Vec<u8>>) -> Rc<Source> {
        Source::with_prefix(name, text, 0)
    }
    /// A source whose first `prefix` bytes, on the first line, were added to
    /// what the file has.
    pub fn with_prefix(
        name: impl Into<String>,
        text: impl Into<Vec<u8>>,
        prefix: u32,
    ) -> Rc<Source> {
        let text = SourceText(Late::now(text.into()));
        Source::from_parts(name.into(), text, prefix)
    }
    /// As `with_prefix`, for a text that `load` provides when it is needed:
    /// for stack traces and `Function.prototype.toString`.
    pub fn lazy(
        name: impl Into<String>,
        prefix: u32,
        load: impl Fn() -> Vec<u8> + 'static,
    ) -> Rc<Source> {
        let text = SourceText(Late::later(load));
        Source::from_parts(name.into(), text, prefix)
    }
    /// The source of code read from bytecode.
    pub fn of_program(name: String, text: Part, lines: Option<Part>) -> Rc<Source> {
        let mut source = Source::lazy(name, 0, move || text.to_vec());
        if let Some(lines) = lines {
            Rc::get_mut(&mut source).expect("just made").lines =
                SourceLines(Late::later(move || Lines::read(&lines)));
        }
        source
    }
    fn from_parts(name: String, text: SourceText, prefix: u32) -> Rc<Source> {
        Rc::new(Source {
            name,
            text,
            prefix,
            offset: (0, 0),
            lines: SourceLines(Late {
                value: std::cell::OnceCell::new(),
                load: None,
            }),
        })
    }
    /// As `with_prefix`, for a text that is a part of something: positions
    /// count from there.
    pub fn with_offset(
        name: impl Into<String>,
        text: impl Into<Vec<u8>>,
        prefix: u32,
        offset: (i32, i32),
    ) -> Rc<Source> {
        let mut source = Source::with_prefix(name, text, prefix);
        Rc::get_mut(&mut source).expect("just made").offset = offset;
        source
    }
    fn lines(&self) -> &Lines {
        let Late { value, load } = &self.lines.0;
        value.get_or_init(|| match load {
            Some(load) => load(),
            None => Lines::of(&self.text),
        })
    }
    /// The text of a line, counted from one, without its end.
    pub fn line(&self, line: u32) -> Option<&[u8]> {
        let line = u32::try_from(line as i32 - self.offset.0).ok()?;
        let line = line.checked_sub(1)? as usize;
        let lines = self.lines();
        let start = lines.start(line)?;
        let start = if line == 0 { self.prefix } else { start };
        let end = lines
            .start(line + 1)
            .map_or(self.text.len(), |end| end as usize);
        Some(self.text.get(start as usize..end)?.trim_ascii_end())
    }
    /// One-based line and column of a byte offset.
    pub fn position(&self, offset: u32) -> (u32, u32) {
        let lines = self.lines();
        let line = lines.line(offset);
        let (start, before) = match line {
            0 => (self.prefix, self.offset.1),
            _ => (lines.start(line).unwrap_or(0), 0),
        };
        let column = lines.units(start, offset) as i32 + before;
        (
            (line as i32 + 1 + self.offset.0) as u32,
            (column + 1) as u32,
        )
    }
}

/// A compiled unit loaded into a realm.
pub struct LoadedUnit {
    pub unit: Unit,
    pub source: Rc<Source>,
    /// Property keys of the unit's names, made on first use.
    keys: RefCell<Vec<PropertyKey>>,
    /// Code of the unit's functions, made on first use.
    functions: RefCell<Vec<Option<Internal<Code>>>>,
    /// What `import()` and `import.meta` in this code refer to: a module
    /// record or undefined.
    pub referrer: Cell<Value>,
    /// The collection that last visited what this refers to.
    traced: Cell<usize>,
}

/// How an inline cache reads or writes. Offsets are in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum IcKind {
    Empty,
    /// In the object itself, at `offset`.
    Inline,
    /// In the object's slots cell, at `offset`.
    Slots,
    /// In `holder`, a prototype, while the epoch has not changed.
    HolderInline,
    HolderSlots,
    /// An accessor in `holder`, found through `offset` as a slot number.
    Getter,
    /// For writes: the same, whose setter is called.
    Setter,
    /// There is no such property.
    Absent,
    /// The `length` of an array.
    ArrayLength,
    /// Adds the property: the shape becomes `new_shape`.
    AddInline,
    AddSlots,
    /// A lexical global; `holder` is the realm's lexicals.
    Lexical,
}

/// An inline cache. Compiled code relies on this layout.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Ic {
    pub shape: u32,
    pub offset: u32,
    pub epoch: u32,
    pub kind: IcKind,
    /// Times this cache was refilled. Many means the site is megamorphic.
    pub misses: u8,
    pub holder: Value,
    pub new_shape: u32,
    /// Shapes that have come by here, a bit for each number modulo 32. Baseline
    /// code that finds a property in the shared table still lets the cache see
    /// each once: the optimizer goes by what caches know.
    pub seen: u32,
    pub key: PropertyKey,
    /// What the cache held before, for places that see a few shapes in turn.
    /// Made on the second shape and freed with the code.
    pub others: Option<std::ptr::NonNull<OtherIcs>>,
}

/// Former contents of an inline cache.
#[derive(Default)]
pub struct OtherIcs(pub Vec<Ic>);

/// Shapes a cache remembers besides the last one.
pub const MAX_OTHERS: usize = 3;

/// The shape a literal's objects get, once known.
pub struct LiteralIc {
    pub keys: Box<[PropertyKey]>,
    pub shape: Option<Shape>,
}

/// Code of one function. Compiled code relies on some offsets, which it takes
/// with `offset_of!`.
///
/// Most functions are never called. So what it takes to run one is made when it
/// is entered for the first time, by `Runtime::fill_code`; until then the lists
/// up to `templates` are empty. Code always has instructions, once it is filled.
pub struct Code {
    pub instructions: Box<[Instr]>,
    pub constants: Box<[Value]>,
    pub ics: Box<[Ic]>,
    pub literals: Box<[LiteralIc]>,
    /// What closures are made of: indexes in the unit.
    pub functions: Box<[u32]>,
    pub register_count: u32,
    pub param_count: u32,
    pub flags: CodeFlags,
    /// Some of a sloppy function is strict; see `is_strict`.
    pub has_strict_parts: bool,
    pub kind: FnKind,
    /// Object flags a closure starts with.
    pub function_flags: u16,
    /// The prototype of closures, unless `%Function.prototype%`.
    pub prototype: Option<Intrinsic>,
    pub length: u32,
    /// See `Runtime::code_name`.
    name: Option<Name>,
    pub realm: Realm,
    pub unit: Rc<LoadedUnit>,
    /// Index in the unit.
    pub index: u32,
    pub scope_infos: Box<[Value]>,
    pub templates: Vec<Value>,
    /// Calls and backward jumps, for deciding what to compile.
    pub heat: u32,
    /// The number of parameters, if compiled code may push the frame without
    /// looking at anything else but the realm; else `u32::MAX`.
    pub plain_params: u32,
    /// Machine code, or null. See `native`.
    pub native: *const u8,
    /// Offset of each instruction's machine code from `native`.
    pub native_entries: Box<[u32]>,
    /// Likewise where a callee returns to, by the index of the call.
    pub native_returns: Box<[(u32, u32)]>,
    /// Where compiled code calls this: machine code for the first instruction,
    /// or a stub that finds out what to do. Null without a JIT.
    pub entry: *const u8,
    /// Compiling failed; do not try again.
    pub no_jit: bool,
    /// What the JIT keeps for this code, such as its memory.
    pub jit: Option<Box<dyn crate::native::JitData>>,
    /// Copies of built-ins made for this callback, or what this is a copy of.
    pub links: Option<Box<crate::hosted::Links>>,
}

/// What a call site has called so far, for the JIT. It is kept in the extra
/// word of the instruction, above the opcode; cells are 16-byte aligned, which
/// leaves room for a tag.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Callees {
    None,
    /// Always this function.
    One(Object),
    /// Different closures of this code. If that is a copy of a built-in, its
    /// native function with closures of the callback that the copy is for.
    Closures(Internal<Code>),
    Many,
}

impl Callees {
    #[inline]
    pub fn read(extra: Instr) -> Callees {
        let word = extra.0 >> 8;
        let cell = Value(word & !15);
        match word & 15 {
            // SAFETY: `encode` wrote it, and the collector clears dead ones.
            1 => Callees::One(unsafe { Object::from_cell(cell.0) }),
            2 => Internal::from_value(cell).map_or(Callees::None, Callees::Closures),
            3 => Callees::Many,
            _ => Callees::None,
        }
    }
    #[inline(always)]
    pub(crate) fn encode(self) -> Instr {
        let word = match self {
            Callees::None => 0,
            Callees::One(f) => f.addr() | 1,
            Callees::Closures(code) => code.to_value().0 | 2,
            Callees::Many => 3,
        };
        Instr(Op::Extra as u64 | word << 8)
    }
    /// Records a call in the extra word at `extra`.
    ///
    /// # Safety
    /// `extra` points at the word after a call instruction of live code.
    #[inline(always)]
    pub unsafe fn note(extra: *const Instr, f: Object) {
        // SAFETY: feedback lives in the code; nothing holds a reference to it.
        unsafe {
            if *extra != Callees::One(f).encode() {
                Callees::note_other(extra as *mut Instr, f);
            }
        }
    }
    /// `note` for a function of `code`, which often is another closure of it
    /// each time.
    ///
    /// # Safety
    /// As `note`.
    #[inline(always)]
    pub(crate) unsafe fn note_function(extra: *const Instr, f: Object, code: Internal<Code>) {
        // SAFETY: as `note`.
        unsafe {
            let known = *extra;
            if known != Callees::One(f).encode()
                && known != Callees::Closures(code).encode()
                && known != Callees::Many.encode()
            {
                Callees::note_other(extra as *mut Instr, f);
            }
        }
    }
    #[inline(never)]
    unsafe fn note_other(extra: *mut Instr, f: Object) {
        let code = |f: Object| (f.kind() == Kind::Function).then(|| crate::function::js(f).code);
        // SAFETY: as `note`.
        unsafe {
            let new = match Callees::read(*extra) {
                Callees::None => Callees::One(f),
                Callees::One(old) if code(old).is_some() && code(old) == code(f) => {
                    Callees::Closures(code(f).unwrap())
                }
                Callees::Closures(old) if code(f) == Some(old) => return,
                Callees::Closures(old) if old.host().is_some_and(|h| h.native == f) => return,
                _ => Callees::Many,
            };
            *extra = new.encode();
        }
    }
    /// Records that the call just noted went to a copy of its callee, for one
    /// callback; see `hosted`.
    ///
    /// # Safety
    /// As `note`.
    #[inline]
    pub(crate) unsafe fn note_copy(extra: *const Instr, copy: Internal<Code>) {
        // SAFETY: as `note`.
        unsafe {
            let new = match Callees::read(*extra) {
                Callees::Closures(old) if old == copy => return,
                Callees::One(_) => Callees::Closures(copy),
                _ => Callees::Many,
            };
            *(extra as *mut Instr) = new.encode();
        }
    }
}

/// Names of a heap scope that can be searched.
pub struct ScopeInfo {
    pub names: Vec<(PropertyKey, BindingKind)>,
    pub is_var_scope: bool,
    pub params_only: bool,
    /// Variables a sloppy direct eval added, as properties of an object.
    pub added: Option<Object>,
}
impl NativeData for ScopeInfo {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.names
            .iter()
            .filter_map(|n| n.0.cell())
            .for_each(|c| marker.mark(c));
        marker.value(Value::from(self.added));
    }
}

impl Drop for Code {
    fn drop(&mut self) {
        for others in self.ics.iter().filter_map(|ic| ic.others) {
            // SAFETY: made by `remember`, and nothing uses the code any more.
            drop(unsafe { Box::from_raw(others.as_ptr()) });
        }
    }
}

impl NativeData for Code {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&self.constants);
        for ic in &self.ics {
            if let Some(cell) = ic.key.cell() {
                marker.mark(cell);
            }
        }
        for literal in &self.literals {
            literal
                .keys
                .iter()
                .filter_map(|k| k.cell())
                .for_each(|c| marker.mark(c));
        }
        marker.mark(self.realm.as_cell());
        marker.values(&self.scope_infos);
        marker.values(&self.templates);
        // All functions of a file share this, so once is enough.
        if self.unit.traced.replace(marker.round) != marker.round {
            self.unit.trace(marker);
        }
        if let Some(jit) = &self.jit {
            jit.trace(marker);
        }
        if let Some(links) = &self.links {
            links.trace(marker);
        }
        // Caches are cleaned after marking.
        let this = self as *const Code as usize - 16;
        marker
            .weak
            .push(std::ptr::NonNull::new(this as *mut crate::cell::Cell).unwrap());
        marker.external +=
            self.instructions.len() * 8 + self.ics.len() * size_of::<Ic>() + size_of::<Code>();
    }
}

/// Drops inline caches that mention something dead. Everything live has been
/// marked and nothing has been freed.
pub(crate) fn clear_dead_caches(rt: &Runtime, marker: &Marker) {
    for &cell in &marker.weak {
        // SAFETY: marked, so alive.
        if unsafe { cell.as_ref() }.kind != Kind::Internal {
            continue;
        }
        let Some(mut code) = Internal::<Code>::from_value(Value::cell(cell)) else {
            continue;
        };
        for ic in code.ics.iter_mut() {
            ic.clean(|ic| {
                let dead = |id: u32| rt.shapes.is_dead(id);
                let holder_dead = ic.holder.as_cell().is_some_and(|c| !marker.is_marked(c));
                dead(ic.shape) || dead(ic.new_shape) || holder_dead
            });
        }
        for literal in code.literals.iter_mut() {
            if literal
                .shape
                .is_some_and(|s| !marker.is_marked(s.as_cell()))
            {
                literal.shape = None;
            }
        }
        for i in 0..code.instructions.len() {
            if matches!(code.instructions[i].op(), Op::Call | Op::New | Op::TailCall) {
                let dead = match Callees::read(code.instructions[i + 1]) {
                    Callees::One(f) => !marker.is_marked(f.as_cell()),
                    Callees::Closures(c) => !marker.is_marked(c.as_cell()),
                    _ => false,
                };
                if dead {
                    code.instructions[i + 1] = Callees::None.encode();
                }
            }
        }
    }
}

impl Ic {
    pub(crate) fn new(key: PropertyKey) -> Ic {
        Ic {
            shape: 0,
            offset: 0,
            epoch: 0,
            kind: IcKind::Empty,
            misses: 0,
            holder: Value::EMPTY,
            new_shape: 0,
            seen: 0,
            key,
            others: None,
        }
    }
    pub fn clear(&mut self) {
        *self = Ic {
            misses: self.misses,
            others: self.others,
            ..Ic::new(self.key)
        };
    }
    /// Refills after which more shapes have been seen than a cache holds. See
    /// `Runtime::fill`, which counts them.
    pub const MANY: u8 = MAX_OTHERS as u8 + 5;
    /// The former contents that are still good.
    pub fn others(&self) -> &[Ic] {
        // SAFETY: made by `remember` and freed with the code, whose caches are
        // not changed while anyone looks at them.
        self.others
            .map_or(&[], |others| unsafe { &(*others.as_ptr()).0 })
    }
    /// The former contents for a shape.
    #[inline]
    pub fn other(&self, shape: u32) -> Option<Ic> {
        self.others().iter().find(|ic| ic.shape == shape).copied()
    }
    /// Keeps what the cache holds before it learns about another shape.
    /// Returns whether there was room.
    pub(crate) fn remember(&mut self, next: u32) -> bool {
        if self.kind == IcKind::Empty || self.shape == next {
            return true;
        }
        let others = self.others.get_or_insert_with(|| {
            // SAFETY: a box is not null.
            unsafe { std::ptr::NonNull::new_unchecked(Box::into_raw(Box::default())) }
        });
        // SAFETY: as `others`.
        let list = unsafe { &mut (*others.as_ptr()).0 };
        list.retain(|ic| ic.shape != self.shape && ic.shape != next);
        if list.len() >= MAX_OTHERS {
            return false;
        }
        list.push(Ic {
            others: None,
            ..*self
        });
        true
    }
    /// Forgets what mentions something dead.
    fn clean(&mut self, dead: impl Fn(&Ic) -> bool) {
        let mut removed = 0u8;
        if let Some(others) = self.others {
            // SAFETY: as `others`.
            let list = unsafe { &mut (*others.as_ptr()).0 };
            let before = list.len();
            list.retain(|ic| !dead(ic));
            removed = removed.saturating_add((before - list.len()) as u8);
            self.seen = 0;
        }
        if dead(self) {
            self.clear();
            removed = removed.saturating_add(1);
        }
        // GC-cleared entries are not polymorphism; don't let repeated
        // collections push a monomorphic or low-polymorphic site over `MANY`.
        if removed > 0 && self.misses < crate::access::MAX_MISSES {
            // Keep at least 1 so `opt::access::unseen` knows this site has run.
            self.misses = self.misses.saturating_sub(removed).max(1);
        }
    }
}

impl LoadedUnit {
    fn trace(&self, marker: &mut Marker) {
        for f in self.functions.borrow().iter().flatten() {
            marker.mark(f.as_cell());
        }
        let keys = self.keys.borrow();
        keys.iter()
            .filter_map(|k| k.cell())
            .for_each(|c| marker.mark(c));
        marker.value(self.referrer.get());
    }
    pub fn key(&self, rt: &mut Runtime, name: Name) -> PropertyKey {
        // The names that every table has take no room in `keys` if the unit does
        // without them as well.
        let place = match self.unit.names {
            NameTable::Added(_) => (name.0 as usize).checked_sub(KNOWN_COUNT),
            _ => Some(name.0 as usize),
        };
        let known = place.and_then(|place| self.keys.borrow().get(place).copied());
        if let Some(known) = known.filter(|&k| k != PropertyKey::NONE) {
            return known;
        }
        let text = self.unit.names.get(name);
        let key = if text.is_ascii() {
            rt.text_key(Text::Latin1(&text))
        } else {
            let units = opon_syntax::names::wtf8_to_utf16(&text);
            let s = rt.new_utf16(&units);
            rt.string_key(s)
        };
        let Some(place) = place else {
            return key;
        };
        let mut keys = self.keys.borrow_mut();
        if keys.len() <= place {
            // Short code uses few names, and code compiled later brings more.
            let room = (place + 1).next_power_of_two();
            keys.resize(room.min(self.unit.names.len()), PropertyKey::NONE);
        }
        keys[place] = key;
        key
    }
    pub fn string(&self, rt: &mut Runtime, name: Name) -> Value {
        let key = self.key(rt, name);
        let value = key.to_value(rt);
        // Constants are compared often, and interned strings compare fast.
        rt.intern(value.as_string().expect("names are strings"))
            .into()
    }
}

/// See `Code::plain_params`.
fn plain_params(head: &Head) -> u32 {
    let is_class = matches!(
        head.kind,
        FnKind::ClassConstructor | FnKind::DerivedConstructor
    );
    if head.flags.needs_arguments || head.flags.is_async || is_class {
        u32::MAX
    } else {
        head.param_count as u32
    }
}

impl Runtime {
    /// Loads a unit into the current realm and returns its top-level code.
    pub fn load_unit(&mut self, unit: Unit, source: Rc<Source>, referrer: Value) -> Internal<Code> {
        let loaded = Rc::new(LoadedUnit {
            keys: RefCell::default(),
            functions: RefCell::default(),
            unit,
            source,
            referrer: Cell::new(referrer),
            traced: Cell::new(0),
        });
        self.code_of(&loaded, 0)
    }

    /// The code of a unit's function, made the first time it is needed.
    pub fn code_of(&mut self, unit: &Rc<LoadedUnit>, index: u32) -> Internal<Code> {
        if let Some(&Some(code)) = unit.functions.borrow().get(index as usize) {
            return code;
        }
        let code = self.make_code(unit, index);
        let mut functions = unit.functions.borrow_mut();
        if functions.len() <= index as usize {
            let room = (index as usize + 1).next_power_of_two();
            functions.resize(room.min(unit.unit.functions.len()), None);
        }
        functions[index as usize] = Some(code);
        code
    }

    /// New code for a unit's function, with caches of its own.
    pub(crate) fn make_code(&mut self, unit: &Rc<LoadedUnit>, index: u32) -> Internal<Code> {
        let head = unit.unit.functions.head(index as usize);
        // How to call it turns out when it is compiled.
        let is_late = unit.unit.functions.is_late(index as usize);
        let is_class = matches!(
            head.kind,
            FnKind::ClassConstructor | FnKind::DerivedConstructor
        );
        let flags = head.flags;
        self.new_internal(Code {
            instructions: Box::default(),
            constants: Box::default(),
            ics: Box::default(),
            literals: Box::default(),
            functions: Box::default(),
            register_count: head.register_count as u32,
            param_count: head.param_count as u32,
            flags,
            has_strict_parts: false,
            kind: head.kind,
            function_flags: if flags.is_constructor {
                flag::CONSTRUCTOR
            } else {
                0
            } | if is_class { flag::CLASS } else { 0 },
            prototype: match (flags.is_async, flags.is_generator) {
                (false, false) => None,
                (true, false) => Some(Intrinsic::AsyncFunctionPrototype),
                (false, true) => Some(Intrinsic::GeneratorFunctionPrototype),
                (true, true) => Some(Intrinsic::AsyncGeneratorFunctionPrototype),
            },
            length: head.length,
            name: head.name,
            realm: self.realm,
            unit: unit.clone(),
            index,
            scope_infos: Box::default(),
            templates: Vec::new(),
            heat: 0,
            plain_params: if is_late {
                u32::MAX
            } else {
                plain_params(&head)
            },
            native: std::ptr::null(),
            native_entries: Box::default(),
            native_returns: Box::default(),
            entry: self.stubs.cold,
            no_jit: false,
            jit: None,
            links: None,
        })
    }

    /// Gives code what it takes to run it, unless it has that. This may change
    /// everything about it but its name, `length` and kind. Fails only if there
    /// is too little native stack.
    #[inline(always)]
    pub(crate) fn ready_code(&mut self, code: Internal<Code>) -> Result<()> {
        if code.instructions.is_empty() {
            return self.fill_code(code);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn fill_code(&mut self, mut code: Internal<Code>) -> Result<()> {
        let unit = code.unit.clone();
        let index = code.index as usize;
        let mut f = if unit.unit.functions.is_late(index) {
            let stack = self.stack_left();
            let Some(f) = unit.unit.compile_late(index, &unit.source.text, stack) else {
                return self.stack_overflow();
            };
            let head = f.head();
            code.flags = head.flags;
            code.register_count = head.register_count as u32;
            code.param_count = head.param_count as u32;
            code.plain_params = plain_params(&head);
            Whole::Decoded(f)
        } else {
            unit.unit.functions.whole(index)
        };
        // Nothing keeps the constants alive until the code has them.
        self.gc_off += 1;
        let instructions = f.take_code();
        let constants = f
            .constants
            .iter()
            .map(|c| self.constant(&unit, c))
            .collect();
        let ics = f
            .ic_keys
            .iter()
            .map(|&n| Ic::new(unit.key(self, n)))
            .collect();
        let literals = f
            .literals
            .iter()
            .map(|keys| LiteralIc {
                keys: keys.iter().map(|&n| unit.key(self, n)).collect(),
                shape: None,
            })
            .collect();
        let scope_infos = f
            .scope_names
            .iter()
            .map(|s| {
                let names = s
                    .names
                    .iter()
                    .map(|&(n, k)| (unit.key(self, n), k))
                    .collect();
                let info = ScopeInfo {
                    names,
                    is_var_scope: s.is_var_scope,
                    params_only: s.params_only,
                    added: None,
                };
                self.new_internal(info).to_value()
            })
            .collect();
        code.constants = constants;
        code.ics = ics;
        code.literals = literals;
        code.functions = f.functions.as_slice().into();
        code.scope_infos = scope_infos;
        code.has_strict_parts = !f.strict_parts.is_empty();
        code.instructions = instructions.into();
        self.gc_off -= 1;
        Ok(())
    }

    /// The name of a function: a string.
    pub fn code_name(&mut self, code: Internal<Code>) -> JsString {
        match code.name {
            Some(name) => {
                let name = code.unit.string(self, name);
                name.as_string().expect("names are strings")
            }
            None => self.empty_string(),
        }
    }

    fn constant(&mut self, unit: &Rc<LoadedUnit>, constant: &Constant) -> Value {
        match constant {
            Constant::Number(n) => Value::number(*n),
            Constant::String(name) => unit.string(self, *name),
            Constant::BigInt(digits) => {
                let s = self.new_latin1(digits.as_bytes());
                crate::bigint::parse(self, s).expect("checked by the parser")
            }
            Constant::Array(items) => {
                let values: Vec<Value> = items.iter().map(|c| self.constant(unit, c)).collect();
                self.new_array_from(&values).into()
            }
            Constant::Undefined => Value::UNDEFINED,
            Constant::Null => Value::NULL,
            Constant::Bool(b) => Value::bool(*b),
            Constant::Text(text) => self.new_string(text).into(),
            // The interpreter reads tables from the unit.
            Constant::JumpTable { .. } => Value::EMPTY,
        }
    }

    /// The template object of a tagged template: one per place in the code.
    pub(crate) fn template_object(&mut self, mut code: Internal<Code>, index: usize) -> Value {
        if let Some(&value) = code.templates.get(index)
            && !value.is_empty()
        {
            return value;
        }
        let unit = code.unit.clone();
        let strings = &unit.unit.functions[code.index as usize].templates[index];
        let (cooked, raw) = (self.new_array(), self.new_array());
        for (c, r) in strings.cooked.iter().zip(&strings.raw) {
            let c = c.map_or(Value::UNDEFINED, |c| unit.string(self, c));
            self.push_element(cooked, c);
            let r = unit.string(self, *r);
            self.push_element(raw, r);
        }
        self.add_slot(cooked, self.names.raw, raw.into(), attr::NONE);
        for array in [raw, cooked] {
            array.set_array_length(strings.raw.len() as u32);
            array.set_flag(flag::NON_EXTENSIBLE | flag::ELEMENTS_READONLY | flag::LENGTH_READONLY);
        }
        if code.templates.len() <= index {
            code.templates.resize(index + 1, Value::EMPTY);
        }
        code.templates[index] = cooked.into();
        cooked.into()
    }
}

impl Code {
    /// Whether the function is still to be compiled, so that how many registers
    /// it needs and whether it looks at its arguments are not known.
    pub fn is_late(&self) -> bool {
        let functions = &self.unit.unit.functions;
        self.instructions.is_empty() && functions.is_late(self.index as usize)
    }
    /// The name, for messages.
    pub fn name_text(&self) -> String {
        self.name.map_or(String::new(), |name| {
            String::from_utf8_lossy(&self.unit.unit.names.get(name)).into_owned()
        })
    }
    /// The range of the source text that the function is.
    pub fn source_range(&self) -> (u32, u32) {
        self.unit.unit.functions.head(self.index as usize).source
    }
    pub fn function(&self) -> &CompiledFunction {
        &self.unit.unit.functions[self.index as usize]
    }
    /// Whether this is the code of a whole script or module.
    pub fn is_top_level(&self) -> bool {
        self.index == 0
    }
    /// Whether the instruction before `pc` is strict code.
    #[inline]
    pub fn is_strict(&self, pc: *const Instr) -> bool {
        self.flags.strict || self.has_strict_parts && self.in_strict_part(pc)
    }
    #[cold]
    fn in_strict_part(&self, pc: *const Instr) -> bool {
        let i = (pc as usize - self.instructions.as_ptr() as usize) / size_of::<Instr>();
        let i = i as u32 - 1;
        self.function()
            .strict_parts
            .iter()
            .any(|p| p.0 <= i && i < p.1)
    }
    /// Line and column of an instruction.
    pub fn position(&self, pc: usize) -> (u32, u32) {
        self.unit.source.position(self.offset(pc))
    }
    /// Where in the source text an instruction comes from.
    pub fn offset(&self, pc: usize) -> u32 {
        let positions = &self.function().positions;
        let i = positions.partition_point(|p| p.0 as usize <= pc);
        i.checked_sub(1).map_or(0, |i| positions[i].1)
    }
    /// The function's source text, unless its bytecode came without.
    pub fn source_text(&self, rt: &mut Runtime) -> Option<Value> {
        let (start, end) = self.source_range();
        let text = self.unit.source.text.get(start as usize..end as usize)?;
        if text.is_ascii() {
            return Some(rt.new_latin1(text).into());
        }
        let units = opon_syntax::names::wtf8_to_utf16(text);
        Some(rt.new_utf16(&units).into())
    }
}
