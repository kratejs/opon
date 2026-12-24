//! The functions of a unit. Programs run only a small part of their code, so
//! most functions stay in serialized form until they are first used, whether
//! they were read from a file or have just been compiled: that takes about a
//! tenth of the memory.

use crate::isa::{ErrorType, Instr, Op};
use crate::serialize::{self, ReadError};
use crate::unit::{CodeFlags, CompiledFunction, Constant, EvalSite};
use opon_syntax::Resume;
use opon_syntax::ast::FnKind;
use opon_syntax::names::Name;
use std::cell::{Cell, OnceCell, UnsafeCell};
use std::sync::Arc;

/// Serialized code, shared by everything in it that is still to be decoded.
#[derive(Clone, Debug)]
pub enum Bytes {
    /// Part of the executable, for example.
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
}
impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Bytes::Static(bytes) => bytes,
            Bytes::Shared(bytes) => bytes,
        }
    }
}

/// A part of `Bytes`.
#[derive(Clone, Debug)]
pub struct Part {
    pub(crate) bytes: Bytes,
    pub(crate) start: usize,
    pub(crate) end: usize,
}
impl std::ops::Deref for Part {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[self.start..self.end]
    }
}

/// What a closure needs to know about its function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    pub name: Option<Name>,
    pub kind: FnKind,
    pub flags: CodeFlags,
    pub param_count: u16,
    pub length: u32,
    pub register_count: u16,
    pub source: (u32, u32),
}

/// What the parts of a function are checked against.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub names: usize,
    pub functions: usize,
    pub source: usize,
}

/// The functions of a unit, the top-level code first.
pub struct Functions {
    first: Chunk,
    /// What was compiled since. Chunks are never dropped or changed, so that
    /// references into them stay good while others are added.
    #[expect(
        clippy::vec_box,
        reason = "chunks stay where they are when `more` grows"
    )]
    more: UnsafeCell<Vec<Box<Chunk>>>,
    count: Cell<u32>,
    /// None for bytes that need no checks.
    limits: Option<Limits>,
}

/// Functions that were compiled or read together.
pub(crate) struct Chunk {
    /// The number of the second function. The first of a later chunk takes the
    /// place, and the number, of a function that had been left out.
    base: u32,
    /// Serialized functions.
    part: Part,
    /// Where each is in `part`; empty for one that was never serialized. For
    /// one that was left out `LATE` and its place in `late`.
    ranges: Box<[(u32, u32)]>,
    /// Whole functions that were never serialized. Of others, what someone
    /// looked up: see `Functions::index`.
    ready: Box<[OnceCell<Box<CompiledFunction>>]>,
    late: Box<[LateFunction]>,
}
const LATE: u32 = u32::MAX;

/// A function that is still to be compiled.
pub(crate) struct LateFunction {
    pub resume: Resume,
    pub head: Head,
    /// The scope around it, in the unit's `Outers`.
    pub outer: Cell<u32>,
    pub context: EvalSite,
    /// It is the constructor of a class with fields.
    pub has_fields: bool,
    /// Levels of nesting in it.
    pub depth: u32,
    done: OnceCell<Compiled>,
}
/// Where a late function is once it is compiled.
enum Compiled {
    /// The first function of a chunk of `more`.
    Chunk(u32),
    /// On its own, as it has no functions inside. Most have none.
    Alone(Alone),
}
struct Alone {
    bytes: Arc<[u8]>,
    /// As in a chunk.
    ready: OnceCell<Box<CompiledFunction>>,
}
impl LateFunction {
    pub fn new(
        resume: Resume,
        head: Head,
        scope: u32,
        context: EvalSite,
        has_fields: bool,
        depth: u32,
    ) -> LateFunction {
        LateFunction {
            resume,
            head,
            outer: Cell::new(scope),
            context,
            has_fields,
            depth,
            done: OnceCell::new(),
        }
    }
}

/// Where a function is kept.
#[derive(Clone, Copy)]
enum Place<'a> {
    In(&'a Chunk, usize),
    Alone(&'a Alone),
}
impl<'a> Place<'a> {
    fn ready(self) -> &'a OnceCell<Box<CompiledFunction>> {
        match self {
            Place::In(chunk, slot) => &chunk.ready[slot],
            Place::Alone(alone) => &alone.ready,
        }
    }
    fn late(self) -> Option<&'a LateFunction> {
        match self {
            Place::In(chunk, slot) if chunk.ranges[slot].0 == LATE => {
                Some(&chunk.late[chunk.ranges[slot].1 as usize])
            }
            _ => None,
        }
    }
    fn part(self) -> Part {
        let (chunk, slot) = match self {
            Place::In(chunk, slot) => (chunk, slot),
            Place::Alone(alone) => {
                return Part {
                    start: 0,
                    end: alone.bytes.len(),
                    bytes: Bytes::Shared(alone.bytes.clone()),
                };
            }
        };
        let (start, end) = chunk.ranges[slot];
        assert!(start != LATE, "a function that was left out is used");
        let part = &chunk.part;
        Part {
            bytes: part.bytes.clone(),
            start: part.start + start as usize,
            end: part.start + end as usize,
        }
    }
}

/// A function that throws when it is called.
#[cold]
fn broken(head: Head, error: &dyn std::fmt::Display) -> CompiledFunction {
    let throw = Instr::a_imm(Op::ThrowError, 0, ErrorType::Syntax as u16, 0);
    CompiledFunction {
        code: vec![throw],
        constants: vec![Constant::Text(error.to_string().into())],
        ..CompiledFunction::with_head(head)
    }
}

impl Functions {
    /// `ends` has the end of each function in `part` and ascends.
    pub(crate) fn encoded(part: Part, ends: &[u32], limits: Option<Limits>) -> Functions {
        let mut start = 0;
        let range = |&end: &u32| (std::mem::replace(&mut start, end), end);
        Functions::new(
            Chunk {
                base: 1,
                part,
                ranges: ends.iter().map(range).collect(),
                ready: ends.iter().map(|_| OnceCell::new()).collect(),
                late: Box::default(),
            },
            limits,
        )
    }
    fn new(first: Chunk, limits: Option<Limits>) -> Functions {
        Functions {
            count: Cell::new(first.ready.len() as u32),
            first,
            more: UnsafeCell::default(),
            limits,
        }
    }

    fn place(&self, i: usize) -> Place<'_> {
        // SAFETY: no reference to the list itself outlives a call of a method,
        // and those that add to it run no other code meanwhile.
        let more = || unsafe { &*self.more.get() };
        let place = if i < self.first.ready.len() {
            Place::In(&self.first, i)
        } else {
            let k = more().partition_point(|chunk| chunk.base as usize <= i) - 1;
            Place::In(&more()[k], i - more()[k].base as usize + 1)
        };
        match place.late().and_then(|late| late.done.get()) {
            Some(Compiled::Chunk(k)) => Place::In(&more()[*k as usize], 0),
            Some(Compiled::Alone(alone)) => Place::Alone(alone),
            None => place,
        }
    }
    /// The function, if it is still to be compiled.
    pub(crate) fn late(&self, i: usize) -> Option<&LateFunction> {
        self.place(i).late()
    }
    /// Whether a function has to be compiled before it can be used. See
    /// `Unit::compile_late`.
    pub fn is_late(&self, i: usize) -> bool {
        self.late(i).is_some()
    }
    /// The late functions of a unit that has just been compiled.
    pub(crate) fn all_late(&self) -> &[LateFunction] {
        &self.first.late
    }
    /// Adds what a late function was compiled to, with the chunk's `base` as the
    /// number of its second function. Returns the late functions inside it.
    pub(crate) fn add(&self, i: usize, chunk: Chunk) -> &[LateFunction] {
        let late = self.late(i).expect("a function that was left out");
        debug_assert_eq!(chunk.base, self.count.get());
        if chunk.ready.len() == 1
            && let Bytes::Shared(bytes) = chunk.part.bytes
        {
            let ready = OnceCell::new();
            let _ = late.done.set(Compiled::Alone(Alone { bytes, ready }));
            return &[];
        }
        self.count
            .set(self.count.get() + chunk.ready.len() as u32 - 1);
        // SAFETY: as `place`; the chunks themselves do not move.
        let more = unsafe { &mut *self.more.get() };
        more.push(Box::new(chunk));
        let _ = late.done.set(Compiled::Chunk(more.len() as u32 - 1));
        &more[more.len() - 1].late
    }

    pub fn len(&self) -> usize {
        self.count.get() as usize
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// What there is to know without decoding the whole function. Of one that
    /// is late, the number of registers and whether it needs its arguments are
    /// not known.
    pub fn head(&self, i: usize) -> Head {
        let place = self.place(i);
        match (place.late(), place.ready().get()) {
            (Some(late), _) => late.head,
            (_, Some(function)) => function.head(),
            _ => self.read_head(place),
        }
    }
    /// All of a function. It is decoded for the occasion if need be, as only
    /// what makes it run and what writes it need everything.
    pub fn whole(&self, i: usize) -> Whole<'_> {
        let place = self.place(i);
        match place.ready().get() {
            Some(function) if !function.code.is_empty() => Whole::Kept(function),
            _ => Whole::Decoded(Box::new(self.decode_any(place))),
        }
    }
    /// Whether a function is sound. One that is not throws when it is called.
    pub fn check(&self, i: usize) -> Result<(), ReadError> {
        let place = self.place(i);
        match place.ready().get() {
            // It has just been compiled.
            Some(function) if !function.code.is_empty() => Ok(()),
            _ => self.decode(place).map(drop),
        }
    }

    /// Gives up on a late function: it throws when it is called.
    pub(crate) fn add_broken(&self, i: usize, message: &str) -> Box<CompiledFunction> {
        let mut builder = Builder::numbered(i as u32, self.count.get());
        let slot = builder.reserve();
        builder.set(slot, broken(self.head(i), &message));
        let function = builder.main.take().expect("just set");
        self.add(i, builder.finish().expect("it is short"));
        function
    }

    fn decode(&self, place: Place) -> Result<CompiledFunction, ReadError> {
        serialize::read_function(place.part(), self.limits.as_ref())
    }
    /// The function, or what takes the place of one that is broken.
    fn decode_any(&self, place: Place) -> CompiledFunction {
        self.decode(place)
            .unwrap_or_else(|error| broken(self.read_head(place), &error))
    }
    fn read_head(&self, place: Place) -> Head {
        let head = serialize::read_head(&place.part(), self.limits.as_ref());
        // Whether the rest is sound turns out when the function is called. So
        // does it that nothing is.
        head.unwrap_or(Head {
            name: None,
            kind: FnKind::Normal,
            flags: CodeFlags {
                strict: true,
                is_async: false,
                is_generator: false,
                is_constructor: false,
                needs_arguments: false,
            },
            param_count: 0,
            length: 0,
            register_count: 0,
            source: (0, 0),
        })
    }
    /// Decodes and keeps what is looked up while a function runs.
    #[cold]
    fn keep<'a>(&self, place: Place<'a>) -> &'a CompiledFunction {
        place.ready().get_or_init(|| {
            let mut function = self.decode_any(place);
            // Whatever runs the function has these in a form of its own.
            function.code = Vec::new();
            function.ic_keys = Vec::new();
            function.literals = Vec::new();
            function.scope_names = Vec::new();
            let is_table = |c: &Constant| matches!(c, Constant::JumpTable { .. });
            if !function.constants.iter().any(is_table) {
                function.constants = Vec::new();
            }
            Box::new(function)
        })
    }
}

/// See `Functions::whole`.
pub enum Whole<'a> {
    Kept(&'a CompiledFunction),
    Decoded(Box<CompiledFunction>),
}
impl std::ops::Deref for Whole<'_> {
    type Target = CompiledFunction;
    fn deref(&self) -> &CompiledFunction {
        match self {
            Whole::Kept(function) => function,
            Whole::Decoded(function) => function,
        }
    }
}
impl Whole<'_> {
    /// Takes the instructions out, or copies them.
    pub fn take_code(&mut self) -> Vec<Instr> {
        match self {
            Whole::Kept(function) => function.code.clone(),
            Whole::Decoded(function) => std::mem::take(&mut function.code),
        }
    }
}

/// A function without its instructions, and perhaps without its inline caches'
/// names, literals, names of scopes, and constants if no jump table is among
/// them: `whole` has everything.
impl std::ops::Index<usize> for Functions {
    type Output = CompiledFunction;
    #[inline]
    fn index(&self, i: usize) -> &CompiledFunction {
        let place = self.place(i);
        match place.ready().get() {
            Some(function) => function,
            None => self.keep(place),
        }
    }
}
impl std::fmt::Debug for Functions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let functions = (0..self.len()).map(|i| self.whole(i));
        f.debug_list().entries(functions).finish()
    }
}
impl std::fmt::Debug for Whole<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}
/// Functions as the compiler makes them.
pub(crate) struct Builder {
    /// The numbers of the first and the second function.
    numbers: (u32, u32),
    bytes: Vec<u8>,
    ranges: Vec<(u32, u32)>,
    ready: Vec<OnceCell<Box<CompiledFunction>>>,
    late: Vec<LateFunction>,
    /// The first function of a later chunk, which is about to run.
    pub main: Option<Box<CompiledFunction>>,
}

/// Units with few functions mostly run all of them, at once: `eval` and the
/// `Function` constructor make such.
const FEW: usize = 6;

/// Lengths of the lists of a `Builder`.
#[derive(Clone, Copy)]
pub(crate) struct Mark(usize, usize, usize);

impl Builder {
    pub fn new() -> Builder {
        Builder::numbered(0, 1)
    }
    /// The first function gets the number `first`, others from `base` on.
    pub fn numbered(first: u32, base: u32) -> Builder {
        Builder {
            numbers: (first, base),
            bytes: Vec::new(),
            ranges: Vec::new(),
            ready: Vec::new(),
            late: Vec::new(),
            main: None,
        }
    }
    /// The number of the function in a slot.
    pub fn number(&self, slot: usize) -> u32 {
        match slot {
            0 => self.numbers.0,
            _ => self.numbers.1 + slot as u32 - 1,
        }
    }
    /// Makes room for a function that is about to be compiled.
    pub fn reserve(&mut self) -> usize {
        self.ranges.push((0, 0));
        self.ready.push(OnceCell::new());
        self.ready.len() - 1
    }
    pub fn set(&mut self, slot: usize, function: CompiledFunction) {
        if self.ready.len() <= FEW && self.numbers.0 == 0 {
            let _ = self.ready[slot].set(Box::new(function));
            return;
        }
        let start = self.bytes.len();
        serialize::put_function(&function, &mut self.bytes);
        self.ranges[slot] = (start as u32, self.bytes.len() as u32);
        if slot == 0 {
            self.main = Some(Box::new(function));
        }
    }
    /// Adds a function to be compiled later and returns its number.
    pub fn push_late(&mut self, function: LateFunction) -> u32 {
        let slot = self.reserve();
        self.ranges[slot] = (LATE, self.late.len() as u32);
        self.late.push(function);
        self.number(slot)
    }
    /// Where the functions after the last one begin, for `forget`.
    pub fn mark(&self) -> Mark {
        Mark(self.ready.len(), self.bytes.len(), self.late.len())
    }
    /// Drops the functions made since.
    pub fn forget(&mut self, mark: Mark) {
        self.ready.truncate(mark.0);
        self.ranges.truncate(mark.0);
        self.bytes.truncate(mark.1);
        self.late.truncate(mark.2);
    }
    /// None if there is too much.
    pub fn finish(self) -> Option<Chunk> {
        if self.bytes.len() >= LATE as usize {
            return None;
        }
        Some(Chunk {
            base: self.numbers.1,
            part: Part {
                start: 0,
                end: self.bytes.len(),
                bytes: match self.bytes.is_empty() {
                    true => Bytes::Static(&[]),
                    false => Bytes::Shared(self.bytes.into()),
                },
            },
            ranges: self.ranges.into(),
            ready: self.ready.into(),
            late: self.late.into(),
        })
    }
}
impl From<Chunk> for Functions {
    fn from(chunk: Chunk) -> Functions {
        Functions::new(chunk, None)
    }
}

/// Which instruction comes from where: `(first instruction, source offset)`,
/// ascending. They are looked at only for errors and by debuggers.
pub struct Positions {
    list: OnceCell<Vec<(u32, u32)>>,
    encoded: Option<Part>,
}
impl Positions {
    pub(crate) fn encoded(part: Part) -> Positions {
        Positions {
            list: OnceCell::new(),
            encoded: Some(part),
        }
    }
}
impl std::ops::Deref for Positions {
    type Target = [(u32, u32)];
    fn deref(&self) -> &[(u32, u32)] {
        self.list.get_or_init(|| {
            let part = self.encoded.as_deref().unwrap_or(&[]);
            serialize::read_positions(part).unwrap_or_default()
        })
    }
}
impl From<Vec<(u32, u32)>> for Positions {
    fn from(list: Vec<(u32, u32)>) -> Positions {
        Positions {
            list: OnceCell::from(list),
            encoded: None,
        }
    }
}
impl std::fmt::Debug for Positions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}
