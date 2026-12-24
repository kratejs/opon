//! Compiled code as bytes, and back.
//!
//! ```text
//!   "OPBC"  version: u16  fingerprint: u32  length: u32  checksum: u64  payload
//! ```
//!
//! The fingerprint is a hash of what defines the instruction set and this
//! format, so that code written by another version of the engine is refused.
//! Integers are little-endian where their size is fixed; all others are
//! variable-length.
//!
//! The payload is that of the whole unit, the length of each function, and the
//! functions. Those are decoded when they are first used, so that loading a
//! large program costs little more than the part of it that runs.
//!
//! Reading compares the checksum of everything, so damaged data is an error at
//! once. Each function is checked when it is decoded: every index and register
//! has to be in range, and jumps have to go to instructions. That fails only
//! for data that somebody made with a right checksum, and then the function
//! throws when it is called. What is not proved is the order of instructions,
//! such as that a register holds a scope when an instruction takes one from
//! there. The interpreter relies on that, so bytes from elsewhere must not be
//! run even if they pass.

use crate::functions::{Bytes, Functions, Head, Limits, Part, Positions};
use crate::isa::{ErrorType, Instr, OP_COUNT, Op, RuntimeFn};
use crate::lines::Lines;
use crate::unit::*;
use opon_syntax::ast::{FnKind, ImportName, ImportPhase};
use opon_syntax::names::{Name, NameList};

const MAGIC: &[u8; 4] = b"OPBC";
/// Raise this when the format changes.
pub const VERSION: u16 = 4;
const HEADER: usize = 4 + 2 + 4 + 4 + 8;

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Leave out the source text.
    pub strip_source: bool,
    /// Leave out where in the source instructions come from.
    pub strip_positions: bool,
}

/// What `write` was given.
#[derive(Debug)]
pub struct Program {
    pub unit: Unit,
    pub name: String,
    pub source: Part,
    /// The lines of the source, if it was left out but positions were not. See
    /// `Lines::read`.
    pub lines: Option<Part>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// No bytecode at all.
    NotBytecode,
    /// Written by another version of the engine.
    Version,
    /// Damaged or cut off.
    Corrupt,
    /// Whole, but not what the compiler makes.
    Invalid(&'static str),
}
impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ReadError::NotBytecode => "The data is not bytecode",
            ReadError::Version => "The bytecode was written by another version",
            ReadError::Corrupt => "The bytecode is damaged",
            ReadError::Invalid(what) => return write!(f, "The bytecode is invalid: {what}"),
        })
    }
}
impl std::error::Error for ReadError {}
type Result<T> = std::result::Result<T, ReadError>;

const FNV_START: u64 = 0xCBF2_9CE4_8422_2325;
const fn fnv(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        // Some systems change the ends of lines.
        if bytes[i] != b'\r' {
            hash = (hash ^ bytes[i] as u64).wrapping_mul(0x100_0000_01B3);
        }
        i += 1;
    }
    hash
}

/// A hash of the files that say what instructions mean and how they are
/// written. Bytecode is a cache: refusing it once too often does no harm, but
/// running it with other operands than it was made for would.
#[allow(long_running_const_eval)]
const FINGERPRINT: u32 = {
    let hash = fnv(FNV_START, include_bytes!("isa.rs"));
    let hash = fnv(hash, include_bytes!("unit.rs"));
    let hash = fnv(hash, include_bytes!("serialize.rs"));
    (hash ^ hash >> 32) as u32
};

/// A hash of the payload. Four words at a time go into sums of their own. Each
/// step can be undone, so no change of a single word goes unnoticed.
fn checksum(bytes: &[u8]) -> u64 {
    let step = |hash: u64, word: u64| {
        (hash ^ word)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .rotate_left(29)
    };
    let (words, rest) = bytes.as_chunks::<8>();
    let (blocks, words) = words.as_chunks::<4>();
    let mut sums = [1, 2, 3, 4].map(|lane| FNV_START ^ lane);
    for block in blocks {
        for (sum, word) in sums.iter_mut().zip(block) {
            *sum = step(*sum, u64::from_le_bytes(*word));
        }
    }
    let hash = sums.into_iter().fold(FNV_START, step);
    let hash = words
        .iter()
        .fold(hash, |hash, word| step(hash, u64::from_le_bytes(*word)));
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    step(step(hash, u64::from_le_bytes(last)), bytes.len() as u64)
}

pub fn write(unit: &Unit, name: &str, source: &[u8], options: &Options) -> Vec<u8> {
    unit.complete(source);
    let mut w = Writer {
        out: vec![0; HEADER],
        strip_positions: options.strip_positions,
    };
    w.bytes(name.as_bytes());
    w.bytes(if options.strip_source { &[] } else { source });
    let has_lines = options.strip_source && !options.strip_positions;
    has_lines.put(&mut w);
    if has_lines {
        w.part(|w| Lines::of(source).put(w));
    }
    put_unit(unit, &mut w);
    let mut out = w.out;
    seal(&mut out);
    out
}

/// Writes the header that belongs to a payload. Tests forge data with it.
#[doc(hidden)]
pub fn seal(out: &mut [u8]) {
    let length = u32::try_from(out.len() - HEADER).expect("code is not that long");
    let checksum = checksum(&out[HEADER..]);
    out[..4].copy_from_slice(MAGIC);
    out[4..6].copy_from_slice(&VERSION.to_le_bytes());
    out[6..10].copy_from_slice(&FINGERPRINT.to_le_bytes());
    out[10..14].copy_from_slice(&length.to_le_bytes());
    out[14..22].copy_from_slice(&checksum.to_le_bytes());
}

/// Reads what `write` made. Keeps a copy of the bytes.
pub fn read(bytes: &[u8]) -> Result<Program> {
    check_whole(bytes)?;
    read_program(Bytes::Shared(bytes.into()), true)
}
/// As `read`, without a copy.
pub fn read_static(bytes: &'static [u8]) -> Result<Program> {
    check_whole(bytes)?;
    read_program(Bytes::Static(bytes), true)
}
/// As `read_static`, without looking whether the bytes are damaged or make
/// sense.
///
/// # Safety
/// `bytes` were made by `write` of this very build, and nothing has changed
/// them: they are part of the executable, say.
pub unsafe fn read_unchecked(bytes: &'static [u8]) -> Result<Program> {
    if bytes.len() < HEADER {
        return Err(ReadError::NotBytecode);
    }
    read_program(Bytes::Static(bytes), false)
}

/// Whether these are the bytes that `write` of this version made.
fn check_whole(bytes: &[u8]) -> Result<()> {
    if bytes.len() < HEADER || &bytes[..4] != MAGIC {
        return Err(ReadError::NotBytecode);
    }
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
    if bytes[4..6] != VERSION.to_le_bytes() || word(6) != FINGERPRINT {
        return Err(ReadError::Version);
    }
    let payload = &bytes[HEADER..];
    let expected = u64::from_le_bytes(bytes[14..22].try_into().expect("eight bytes"));
    if payload.len() != word(10) as usize || checksum(payload) != expected {
        return Err(ReadError::Corrupt);
    }
    Ok(())
}

fn read_program(bytes: Bytes, check: bool) -> Result<Program> {
    let mut r = Reader {
        rest: &bytes[HEADER..],
    };
    let name = String::from_utf8(r.bytes()?.to_vec()).map_err(|_| ReadError::Corrupt)?;
    // The part of all bytes that was just read.
    let part = |r: &Reader, length: usize| {
        let end = bytes.len() - r.rest.len();
        Part {
            bytes: bytes.clone(),
            start: end - length,
            end,
        }
    };
    let length = r.bytes()?.len();
    let source = part(&r, length);
    let lines = if bool::get(&mut r)? {
        let length = r.bytes()?.len();
        Some(part(&r, length))
    } else {
        None
    };
    let names = get_names(&mut r)?;
    let module = Wire::get(&mut r)?;
    let (strict, is_eval) = Wire::get(&mut r)?;
    let ends = get_ends(&mut r)?;
    let length = ends.last().map_or(0, |&end| end as usize);
    if length != r.rest.len() {
        return Err(ReadError::Corrupt);
    }
    r.take(length)?;
    let limits = check.then_some(Limits {
        names: names.len(),
        functions: ends.len(),
        source: length_or_any(source.len()),
    });
    let unit = Unit {
        functions: Functions::encoded(part(&r, length), &ends, limits),
        names: NameTable::Fixed(names),
        module,
        strict,
        is_eval,
        late: None,
    };
    ensure(!unit.functions.is_empty(), "no code")?;
    if let Some(limits) = &limits {
        // The first runs in any case.
        unit.functions.check(0)?;
        if let Some(module) = &unit.module {
            Checker { limits }.module(module, unit.functions[0].functions.len())?;
        }
    }
    Ok(Program {
        unit,
        name,
        source,
        lines,
    })
}

/// Without the source, any range of it will do.
fn length_or_any(length: usize) -> usize {
    if length == 0 { usize::MAX } else { length }
}

/// Decodes one function. `None` for `limits` means that the bytes are known to
/// be sound.
pub(crate) fn read_function(part: Part, limits: Option<&Limits>) -> Result<CompiledFunction> {
    let mut r = Reader { rest: &part };
    let mut function = CompiledFunction::get(&mut r)?;
    let start = part.end - r.rest.len();
    function.positions = Positions::encoded(Part { start, ..part });
    if let Some(limits) = limits {
        Checker { limits }.code(&function)?;
    }
    Ok(function)
}
/// Decodes the beginning of a function.
pub(crate) fn read_head(bytes: &[u8], limits: Option<&Limits>) -> Result<Head> {
    let head = Head::get(&mut Reader { rest: bytes })?;
    if let Some(limits) = limits {
        Checker { limits }.head(&head)?;
    }
    Ok(head)
}

impl Lines {
    /// Those of a `Program`. Lines that make no sense are none.
    pub fn read(part: &[u8]) -> Lines {
        Lines::get(&mut Reader { rest: part }).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Bytes

struct Writer {
    out: Vec<u8>,
    strip_positions: bool,
}
impl Writer {
    fn int(&mut self, mut n: u64) {
        while n >= 0x80 {
            self.out.push(n as u8 | 0x80);
            n >>= 7;
        }
        self.out.push(n as u8);
    }
    fn bytes(&mut self, bytes: &[u8]) {
        self.int(bytes.len() as u64);
        self.out.extend_from_slice(bytes);
    }
    /// What `write` writes, with its length in front.
    fn part(&mut self, write: impl FnOnce(&mut Writer)) {
        let out = std::mem::take(&mut self.out);
        write(self);
        let part = std::mem::replace(&mut self.out, out);
        self.bytes(&part);
    }
}

struct Reader<'a> {
    rest: &'a [u8],
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(n).ok_or(ReadError::Corrupt)?;
        self.rest = rest;
        Ok(taken)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    #[inline]
    fn int(&mut self) -> Result<u64> {
        match self.rest {
            [byte @ ..0x80, rest @ ..] => {
                self.rest = rest;
                Ok(*byte as u64)
            }
            _ => self.long_int(),
        }
    }
    fn long_int(&mut self) -> Result<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            n |= ((byte & 0x7F) as u64) << shift;
            if byte < 0x80 {
                return Ok(n);
            }
        }
        Err(ReadError::Corrupt)
    }
    /// The length of a list. Its items take a byte at least, which keeps a
    /// wrong number from allocating a lot.
    fn count(&mut self) -> Result<usize> {
        let n = self.int()?;
        if n > self.rest.len() as u64 {
            Err(ReadError::Corrupt)
        } else {
            Ok(n as usize)
        }
    }
    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.count()?;
        self.take(n)
    }
    /// `n` things that `item` reads.
    fn list<T>(&mut self, n: usize, item: impl Fn(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        // A wrong number must not allocate a lot, as items are larger in memory.
        let mut list = Vec::with_capacity(n.min(1 << 14));
        for _ in 0..n {
            list.push(item(self)?);
        }
        Ok(list)
    }
}

trait Wire: Sized {
    fn put(&self, w: &mut Writer);
    fn get(r: &mut Reader) -> Result<Self>;
}

impl Wire for u32 {
    fn put(&self, w: &mut Writer) {
        w.int(*self as u64);
    }
    fn get(r: &mut Reader) -> Result<Self> {
        r.int()?.try_into().map_err(|_| ReadError::Corrupt)
    }
}
/// As distances, which take a byte each, mostly.
impl Wire for Lines {
    fn put(&self, w: &mut Writer) {
        w.int(self.starts.len() as u64);
        let mut last = 0;
        for &start in &self.starts {
            (start - last).put(w);
            last = start;
        }
        w.int(self.wide.len() as u64);
        let mut last = (0, 0);
        for &(end, more) in &self.wide {
            (end - last.0).put(w);
            (more - last.1).put(w);
            last = (end, more);
        }
    }
    fn get(r: &mut Reader) -> Result<Self> {
        let next = |r: &mut Reader, last: &mut u32| {
            *last = last.checked_add(u32::get(r)?).ok_or(ReadError::Corrupt)?;
            Ok(*last)
        };
        let mut last = 0;
        let starts = (0..r.count()?)
            .map(|_| next(r, &mut last))
            .collect::<Result<_>>()?;
        let mut last = (0, 0);
        let wide = (0..r.count()?)
            .map(|_| {
                let before = last;
                let item = (next(r, &mut last.0)?, next(r, &mut last.1)?);
                // No character takes more bytes than it has.
                let is_sound = item.1 - before.1 <= item.0 - before.0;
                is_sound.then_some(item).ok_or(ReadError::Corrupt)
            })
            .collect::<Result<_>>()?;
        Ok(Lines { starts, wide })
    }
}
impl Wire for u16 {
    fn put(&self, w: &mut Writer) {
        w.int(*self as u64);
    }
    fn get(r: &mut Reader) -> Result<Self> {
        r.int()?.try_into().map_err(|_| ReadError::Corrupt)
    }
}
impl Wire for i32 {
    fn put(&self, w: &mut Writer) {
        w.int(((self << 1) ^ (self >> 31)) as u32 as u64);
    }
    fn get(r: &mut Reader) -> Result<Self> {
        let n = u32::get(r)?;
        Ok((n >> 1) as i32 ^ -((n & 1) as i32))
    }
}
impl Wire for bool {
    fn put(&self, w: &mut Writer) {
        w.out.push(*self as u8);
    }
    fn get(r: &mut Reader) -> Result<Self> {
        match r.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ReadError::Corrupt),
        }
    }
}
impl Wire for f64 {
    fn put(&self, w: &mut Writer) {
        w.out.extend_from_slice(&self.to_bits().to_le_bytes());
    }
    fn get(r: &mut Reader) -> Result<Self> {
        let bits = u64::from_le_bytes(r.take(8)?.try_into().expect("eight bytes"));
        Ok(f64::from_bits(bits))
    }
}
impl Wire for Name {
    fn put(&self, w: &mut Writer) {
        self.0.put(w);
    }
    fn get(r: &mut Reader) -> Result<Self> {
        u32::get(r).map(Name)
    }
}
/// Most operands are small, so that most bytes of an instruction are zero: a
/// byte says which are not, and they follow.
impl Wire for Instr {
    fn put(&self, w: &mut Writer) {
        // What the interpreter noted in it is not part of the code.
        let word = if notes_feedback(self.op()) {
            self.0 & !0xFF00
        } else {
            self.0
        };
        // Every byte is stored, and the place for the next one moves only
        // after those that count: there is nothing to guess for a processor.
        let mut packed = [0; 9];
        let mut length = 1;
        for (i, byte) in word.to_le_bytes().into_iter().enumerate() {
            packed[length] = byte;
            length += (byte != 0) as usize;
            packed[0] |= ((byte != 0) as u8) << i;
        }
        let end = w.out.len() + length;
        w.out.extend_from_slice(&packed);
        w.out.truncate(end);
    }
    #[inline]
    fn get(r: &mut Reader) -> Result<Self> {
        let mut present;
        let mut word = 0;
        if let Some((&[mask, ref bytes @ ..], _)) = r.rest.split_first_chunk::<9>() {
            present = mask;
            let mut bytes = u64::from_le_bytes(*bytes);
            r.rest = &r.rest[1 + mask.count_ones() as usize..];
            while present != 0 {
                word |= (bytes & 0xFF) << (present.trailing_zeros() * 8);
                bytes >>= 8;
                present &= present - 1;
            }
        } else {
            present = r.byte()?;
            for &byte in r.take(present.count_ones() as usize)? {
                word |= (byte as u64) << (present.trailing_zeros() * 8);
                present &= present - 1;
            }
        }
        if word as u8 as usize >= OP_COUNT {
            return Err(ReadError::Invalid("an unknown instruction"));
        }
        Ok(Instr(word))
    }
}
/// Whether `x` is type feedback.
fn notes_feedback(op: Op) -> bool {
    use Op::*;
    matches!(
        op,
        Add | Sub
            | Mul
            | Div
            | Mod
            | Exp
            | BitAnd
            | BitOr
            | BitXor
            | Shl
            | Shr
            | UShr
            | AddI
            | SubI
            | MulI
            | BitAndI
            | BitOrI
            | ShlI
            | ShrI
            | UShrI
            | Neg
            | BitNot
            | Inc
            | Dec
            | Eq
            | Ne
            | StrictEq
            | StrictNe
            | Lt
            | Le
            | Gt
            | Ge
            | GetIndex
            | PutIndex
            | GetIndexMethod
    ) || op.jumps_by_c() && !matches!(op, IterNext | IterUnwrap | IterReturn | ForInNext)
}

/// Reads the lengths of things that follow, as where each ends.
fn get_ends(r: &mut Reader) -> Result<Box<[u32]>> {
    let n = r.count()?;
    let mut ends = Vec::with_capacity(n);
    let mut end = 0u32;
    for _ in 0..n {
        end = end.checked_add(u32::get(r)?).ok_or(ReadError::Corrupt)?;
        ends.push(end);
    }
    Ok(ends.into())
}

fn get_names(r: &mut Reader) -> Result<NameList> {
    let ends = get_ends(r)?;
    let text = r.take(ends.last().map_or(0, |&end| end as usize))?;
    Ok(NameList::from_parts(text.into(), ends))
}
fn put_names(names: &NameTable, w: &mut Writer) {
    let all = || names.iter();
    w.int(names.len() as u64);
    all().for_each(|name| w.int(name.len() as u64));
    all().for_each(|name| w.out.extend_from_slice(&name));
}
/// Read by `read_program`.
fn put_unit(unit: &Unit, w: &mut Writer) {
    let Unit {
        functions,
        names,
        module,
        strict,
        is_eval,
        late: _,
    } = unit;
    put_names(names, w);
    module.put(w);
    (*strict, *is_eval).put(w);
    let mut all = Writer {
        out: Vec::new(),
        strip_positions: w.strip_positions,
    };
    w.int(functions.len() as u64);
    for i in 0..functions.len() {
        let start = all.out.len();
        put_function_in(&functions.whole(i), &mut all);
        w.int((all.out.len() - start) as u64);
    }
    w.out.extend_from_slice(&all.out);
}
impl Wire for Box<str> {
    fn put(&self, w: &mut Writer) {
        w.bytes(self.as_bytes());
    }
    fn get(r: &mut Reader) -> Result<Self> {
        std::str::from_utf8(r.bytes()?)
            .map(Into::into)
            .map_err(|_| ReadError::Corrupt)
    }
}
impl<T: Wire> Wire for Vec<T> {
    fn put(&self, w: &mut Writer) {
        w.int(self.len() as u64);
        self.iter().for_each(|item| item.put(w));
    }
    fn get(r: &mut Reader) -> Result<Self> {
        let n = r.count()?;
        r.list(n, T::get)
    }
}
impl<T: Wire> Wire for Option<T> {
    fn put(&self, w: &mut Writer) {
        self.is_some().put(w);
        if let Some(value) = self {
            value.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self> {
        if bool::get(r)? {
            T::get(r).map(Some)
        } else {
            Ok(None)
        }
    }
}
macro_rules! tuples {
    ($(($($t:ident $i:tt)*))*) => {$(
        impl<$($t: Wire),*> Wire for ($($t,)*) {
            fn put(&self, w: &mut Writer) {
                $(self.$i.put(w);)*
            }
            fn get(r: &mut Reader) -> Result<Self> {
                Ok(($($t::get(r)?,)*))
            }
        }
    )*};
}
tuples! { (A 0 B 1) (A 0 B 1 C 2) }

/// Fields are listed so that a new one does not compile until it is here.
macro_rules! structs {
    ($($name:ident { $($field:ident),* $(,)? })*) => {$(
        impl Wire for $name {
            fn put(&self, w: &mut Writer) {
                let $name { $($field),* } = self;
                $($field.put(w);)*
            }
            fn get(r: &mut Reader) -> Result<Self> {
                Ok($name { $($field: Wire::get(r)?),* })
            }
        }
    )*};
}
structs! {
    CodeFlags { strict, is_async, is_generator, is_constructor, needs_arguments }
    Handler { start, end, target }
    TemplateStrings { cooked, raw }
    ScopeNames { names, is_var_scope, params_only }
    EvalSite {
        scope, in_function, in_method, in_derived_constructor, in_class_field_init, in_parameters,
        strict,
    }
    Declarations { lexical, functions, vars, annex_b }
    ModuleRecord {
        requests, imports, local_exports, indirect_exports, star_exports, has_top_level_await,
        scope, functions,
    }
    Request { specifier, attributes, phase }
    Import { request, import, slot, position }
}

/// Each as its distance from the one before, which is small.
fn put_positions(positions: &[(u32, u32)], w: &mut Writer) {
    w.int(positions.len() as u64);
    let mut last = (0, 0);
    for &(at, offset) in positions {
        (at - last.0).put(w);
        (offset.wrapping_sub(last.1) as i32).put(w);
        last = (at, offset);
    }
}
pub(crate) fn read_positions(bytes: &[u8]) -> Result<Vec<(u32, u32)>> {
    let r = &mut Reader { rest: bytes };
    let n = r.count()?;
    let mut last = (0u32, 0u32);
    let mut list = Vec::with_capacity(n.min(1 << 14));
    for _ in 0..n {
        last.0 = last.0.checked_add(u32::get(r)?).ok_or(ReadError::Corrupt)?;
        last.1 = last.1.wrapping_add_signed(i32::get(r)?);
        list.push(last);
    }
    Ok(list)
}

impl Wire for Head {
    fn put(&self, w: &mut Writer) {
        let Head {
            name,
            kind,
            flags,
            param_count,
            length,
            register_count,
            source: (start, end),
        } = *self;
        name.put(w);
        kind.put(w);
        flags.put(w);
        param_count.put(w);
        length.put(w);
        register_count.put(w);
        start.put(w);
        (end - start).put(w);
    }
    fn get(r: &mut Reader) -> Result<Self> {
        Ok(Head {
            name: Wire::get(r)?,
            kind: Wire::get(r)?,
            flags: Wire::get(r)?,
            param_count: Wire::get(r)?,
            length: Wire::get(r)?,
            register_count: Wire::get(r)?,
            source: {
                let start = u32::get(r)?;
                let end = start.checked_add(u32::get(r)?);
                (start, end.ok_or(ReadError::Corrupt)?)
            },
        })
    }
}

/// Writes a function. Its head comes first, and
/// last what is hardly ever needed.
fn put_function_in(function: &CompiledFunction, w: &mut Writer) {
    let CompiledFunction {
        name: _,
        kind: _,
        flags: _,
        param_count: _,
        length: _,
        register_count: _,
        code,
        constants,
        ic_keys,
        literals,
        functions,
        handlers,
        positions,
        templates,
        scope_names,
        eval_sites,
        mapped_params,
        this_place,
        strict_parts,
        declarations,
        source: _,
    } = function;
    function.head().put(w);
    w.int(code.len() as u64);
    code.iter().for_each(|i| i.put(w));
    constants.put(w);
    ic_keys.put(w);
    this_place.put(w);
    // Few functions have any of these. In the order of `get`.
    let present = [
        !literals.is_empty(),
        !functions.is_empty(),
        !handlers.is_empty(),
        !templates.is_empty(),
        !scope_names.is_empty(),
        !eval_sites.is_empty(),
        !mapped_params.is_empty(),
        !strict_parts.is_empty(),
        declarations.is_some(),
    ];
    w.int(
        present
            .iter()
            .rev()
            .fold(0, |mask, &p| mask << 1 | p as u64),
    );
    let [l, f, h, t, n, e, m, s, d] = present;
    l.then(|| literals.put(w));
    f.then(|| functions.put(w));
    h.then(|| handlers.put(w));
    t.then(|| templates.put(w));
    n.then(|| scope_names.put(w));
    e.then(|| eval_sites.put(w));
    m.then(|| mapped_params.put(w));
    s.then(|| strict_parts.put(w));
    d.then(|| declarations.put(w));
    put_positions(if w.strip_positions { &[] } else { positions }, w);
}

/// Appends a function, for `read_function`.
pub(crate) fn put_function(function: &CompiledFunction, out: &mut Vec<u8>) {
    let mut w = Writer {
        out: std::mem::take(out),
        strip_positions: false,
    };
    put_function_in(function, &mut w);
    *out = w.out;
}

impl CompiledFunction {
    /// All but the positions, which are the rest.
    fn get(r: &mut Reader) -> Result<Self> {
        let head = Head::get(r)?;
        let code = Wire::get(r)?;
        let constants = Wire::get(r)?;
        let ic_keys = Wire::get(r)?;
        let this_place = Wire::get(r)?;
        let mut present = r.int()?;
        /// The next of the lists, if it is there.
        fn rare<T: Wire + Default>(r: &mut Reader, present: &mut u64) -> Result<T> {
            let is_present = *present & 1 != 0;
            *present >>= 1;
            if is_present {
                T::get(r)
            } else {
                Ok(T::default())
            }
        }
        let function = CompiledFunction {
            code,
            constants,
            ic_keys,
            this_place,
            literals: rare(r, &mut present)?,
            functions: rare(r, &mut present)?,
            handlers: rare(r, &mut present)?,
            templates: rare(r, &mut present)?,
            scope_names: rare(r, &mut present)?,
            eval_sites: rare(r, &mut present)?,
            mapped_params: rare(r, &mut present)?,
            strict_parts: rare(r, &mut present)?,
            declarations: rare(r, &mut present)?,
            ..CompiledFunction::with_head(head)
        };
        if present != 0 {
            return Err(ReadError::Corrupt);
        }
        Ok(function)
    }
}

/// Enums without data, as their place in the list.
macro_rules! enums {
    ($($name:ident { $($variant:ident),* $(,)? })*) => {$(
        impl Wire for $name {
            fn put(&self, w: &mut Writer) {
                // The match does not compile when a variant is missing.
                match self { $($name::$variant => {})* }
                const ALL: &[$name] = &[$($name::$variant),*];
                let at = ALL.iter().position(|v| v == self).expect("all variants are listed");
                w.out.push(at as u8);
            }
            fn get(r: &mut Reader) -> Result<Self> {
                const ALL: &[$name] = &[$($name::$variant),*];
                ALL.get(r.byte()? as usize).copied().ok_or(ReadError::Corrupt)
            }
        }
    )*};
}
enums! {
    FnKind { Normal, Arrow, Method, Getter, Setter, ClassConstructor, DerivedConstructor }
    BindingKind {
        Var, Let, Const, Class, Function, Param, FunctionName, Import, CatchParam, PrivateName,
    }
    ImportPhase { Evaluation, Defer, Source }
}

impl Wire for ImportName {
    fn put(&self, w: &mut Writer) {
        match self {
            ImportName::Named(name) => {
                w.out.push(0);
                name.put(w);
            }
            ImportName::Namespace => w.out.push(1),
            ImportName::Source => w.out.push(2),
        }
    }
    fn get(r: &mut Reader) -> Result<Self> {
        Ok(match r.byte()? {
            0 => ImportName::Named(Name::get(r)?),
            1 => ImportName::Namespace,
            2 => ImportName::Source,
            _ => return Err(ReadError::Corrupt),
        })
    }
}
impl Wire for ThisPlace {
    fn put(&self, w: &mut Writer) {
        match self {
            ThisPlace::None => w.out.push(0),
            ThisPlace::Register(reg) => {
                w.out.push(1);
                reg.put(w);
            }
            ThisPlace::Scope(reg, slot) => {
                w.out.push(2);
                (*reg, *slot).put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self> {
        Ok(match r.byte()? {
            0 => ThisPlace::None,
            1 => ThisPlace::Register(Wire::get(r)?),
            2 => ThisPlace::Scope(Wire::get(r)?, Wire::get(r)?),
            _ => return Err(ReadError::Corrupt),
        })
    }
}
impl Wire for Constant {
    fn put(&self, w: &mut Writer) {
        match self {
            Constant::Number(n) => {
                w.out.push(0);
                n.put(w);
            }
            Constant::String(name) => {
                w.out.push(1);
                name.put(w);
            }
            Constant::BigInt(digits) => {
                w.out.push(2);
                digits.put(w);
            }
            Constant::Array(items) => {
                w.out.push(3);
                items.put(w);
            }
            Constant::Undefined => w.out.push(4),
            Constant::Null => w.out.push(5),
            Constant::Bool(b) => w.out.push(6 + *b as u8),
            Constant::JumpTable { min, offsets } => {
                w.out.push(8);
                min.put(w);
                offsets.put(w);
            }
            Constant::Text(text) => {
                w.out.push(9);
                text.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self> {
        Ok(match r.byte()? {
            0 => Constant::Number(Wire::get(r)?),
            1 => Constant::String(Wire::get(r)?),
            2 => Constant::BigInt(Wire::get(r)?),
            3 => {
                // Arrays are flat, which also bounds the recursion.
                let items: Vec<Constant> = {
                    let n = r.count()?;
                    let mut items = Vec::with_capacity(n);
                    for _ in 0..n {
                        if matches!(r.rest.first(), Some(3 | 8)) {
                            return Err(ReadError::Invalid("a nested constant"));
                        }
                        items.push(Constant::get(r)?);
                    }
                    items
                };
                Constant::Array(items)
            }
            4 => Constant::Undefined,
            5 => Constant::Null,
            6 => Constant::Bool(false),
            7 => Constant::Bool(true),
            8 => Constant::JumpTable {
                min: Wire::get(r)?,
                offsets: Wire::get(r)?,
            },
            9 => Constant::Text(Wire::get(r)?),
            _ => return Err(ReadError::Corrupt),
        })
    }
}

// ---------------------------------------------------------------------------
// Checks

struct Checker<'a> {
    limits: &'a Limits,
}

fn ensure(ok: bool, what: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(ReadError::Invalid(what))
    }
}

impl Checker<'_> {
    fn name(&self, name: Name) -> Result<()> {
        ensure((name.0 as usize) < self.limits.names, "a name")
    }
    fn names<'b>(&self, names: impl IntoIterator<Item = &'b Name>) -> Result<()> {
        names.into_iter().try_for_each(|&n| self.name(n))
    }
    fn function(&self, index: u32) -> Result<()> {
        ensure((index as usize) < self.limits.functions, "a function")
    }

    /// `functions` is how many the top-level code makes closures of.
    fn module(&self, m: &ModuleRecord, functions: usize) -> Result<()> {
        let requests = m.requests.len() as u32;
        let slots = m.scope.names.len() as u32;
        self.names(m.scope.names.iter().map(|n| &n.0))?;
        for request in &m.requests {
            self.name(request.specifier)?;
            request
                .attributes
                .iter()
                .try_for_each(|(k, v)| self.names([k, v]))?;
        }
        let import_name = |import: ImportName| match import {
            ImportName::Named(name) => self.name(name),
            _ => Ok(()),
        };
        for import in &m.imports {
            ensure(
                import.request < requests && (import.slot < slots || import.slot == u32::MAX),
                "an import",
            )?;
            import_name(import.import)?;
        }
        for &(name, slot) in &m.local_exports {
            self.name(name)?;
            ensure(slot < slots, "an export")?;
        }
        for &(request, import, name) in &m.indirect_exports {
            ensure(request < requests, "an export")?;
            import_name(import)?;
            self.name(name)?;
        }
        ensure(m.star_exports.iter().all(|&r| r < requests), "an export")?;
        for &(slot, function) in &m.functions {
            ensure(slot < slots, "a function's slot")?;
            ensure((function as usize) < functions, "a function")?;
        }
        Ok(())
    }

    fn head(&self, head: &Head) -> Result<()> {
        self.names(&head.name)?;
        ensure(
            head.param_count <= head.register_count,
            "more parameters than registers",
        )?;
        let (start, end) = head.source;
        ensure(
            start <= end && end as usize <= self.limits.source,
            "a source range",
        )
    }

    fn code(&self, f: &CompiledFunction) -> Result<()> {
        self.head(&f.head())?;
        self.names(&f.ic_keys)?;
        self.names(f.literals.iter().flatten())?;
        f.functions.iter().try_for_each(|&i| self.function(i))?;
        for constant in &f.constants {
            self.constant(constant)?;
        }
        for t in &f.templates {
            ensure(t.cooked.len() == t.raw.len(), "a template")?;
            self.names(t.cooked.iter().flatten().chain(&t.raw))?;
        }
        self.names(
            f.scope_names
                .iter()
                .flat_map(|s| s.names.iter().map(|n| &n.0)),
        )?;
        let register = |r: u16| ensure(r < f.register_count, "a register");
        f.eval_sites
            .iter()
            .try_for_each(|site| register(site.scope))?;
        match f.this_place {
            ThisPlace::None => {}
            ThisPlace::Register(r) | ThisPlace::Scope(r, _) => register(r)?,
        }
        if let Some(d) = &f.declarations {
            self.names(
                d.vars
                    .iter()
                    .chain(&d.annex_b)
                    .chain(d.lexical.iter().map(|l| &l.0)),
            )?;
            for &(name, index) in &d.functions {
                self.name(name)?;
                ensure((index as usize) < f.functions.len(), "a function")?;
            }
        }
        self.instructions(f)
    }

    fn constant(&self, constant: &Constant) -> Result<()> {
        match constant {
            Constant::String(name) => self.name(*name),
            Constant::Array(items) => items.iter().try_for_each(|c| self.constant(c)),
            Constant::BigInt(text) => {
                let digits = text.strip_prefix('-').unwrap_or(text);
                let is_number = digits.bytes().all(|b| b.is_ascii_digit());
                ensure(!digits.is_empty() && is_number, "a BigInt")
            }
            _ => Ok(()),
        }
    }

    fn instructions(&self, f: &CompiledFunction) -> Result<()> {
        let len = f.code.len();
        ensure(len > 0 && len < i32::MAX as usize, "no instructions")?;
        // Where an instruction starts, as opposed to an extra word.
        let mut starts = vec![false; len];
        let mut at = 0;
        let mut last = Op::Extra;
        while at < len {
            last = f.code[at].op();
            starts[at] = true;
            at += 1;
            if last.has_extra() {
                ensure(
                    at < len && f.code[at].op() == Op::Extra,
                    "an extra word is missing",
                )?;
                at += 1;
            }
        }
        // Execution must not run past the end.
        use Op::*;
        ensure(
            matches!(
                last,
                Ret | RetUndefined | Throw | ThrowError | Jmp | TailCall
            ),
            "the code does not end",
        )?;
        let is_start = |at: usize| at < len && starts[at];
        let target = |at: usize, offset: i32| {
            let to = at as i64 + 1 + offset as i64;
            ensure(to >= 0 && is_start(to as usize), "a jump")
        };
        for h in &f.handlers {
            let ordered = h.start <= h.end && h.end as usize <= len;
            ensure(
                ordered && is_start(h.target as usize),
                "an exception handler",
            )?;
        }
        for (at, &i) in f.code.iter().enumerate().filter(|(at, _)| starts[*at]) {
            if i.op().jumps_by_imm() {
                target(at, i.imm())?;
            } else if i.op().jumps_by_c() {
                target(at, i.c_signed())?;
            } else if i.op() == Switch {
                let Some(Constant::JumpTable { offsets, .. }) = f.constants.get(i.imm() as usize)
                else {
                    return Err(ReadError::Invalid("a jump table"));
                };
                offsets
                    .iter()
                    .filter(|&&o| o != 0)
                    .try_for_each(|&o| target(at, o))?;
            }
            let extra = f.code.get(at + 1).copied().unwrap_or(Instr::extra(0));
            self.operands(f, i, extra)?;
        }
        Ok(())
    }

    /// Registers and indexes of one instruction.
    fn operands(&self, f: &CompiledFunction, i: Instr, extra: Instr) -> Result<()> {
        use Op::*;
        let registers = f.register_count as usize;
        let regs = |from: usize, count: usize| ensure(from + count <= registers, "a register");
        let index = |i: usize, len: usize| ensure(i < len, "an index");
        let constant = |i: usize| index(i, f.constants.len());
        let (a, b, c, x) = (i.a(), i.b(), i.c(), i.x() as usize);
        match i.op() {
            Extra => return Err(ReadError::Invalid("an extra word")),
            LoadInt | LoadThis | CoerceThis | LoadCallee | LoadScope | LoadHome | LoadNewTarget
            | LoadRest | Jmp | RetUndefined | InitialYield | Debugger => {
                if !matches!(i.op(), Jmp | RetUndefined | Debugger) {
                    regs(a, 1)?;
                }
            }
            LoadConst | CopyArray | CheckInit => {
                regs(a, 1)?;
                constant(i.imm() as usize)?;
            }
            LoadSpecial => {
                regs(a, x + 1)?;
                ensure(matches!(i.imm(), 0 | 2 | 6 | 7 | 0x0A), "a special value")?;
            }
            LoadArguments => {
                regs(a, 1)?;
                ensure(x <= 2, "a kind of arguments object")?;
                if x == 1 {
                    regs(b, 1)?;
                }
            }
            JTrue | JFalse | JNullish | JNotNullish | JUndefined | JNotUndefined | Switch
            | CheckThis | CheckThisUnset | Ret | Throw | Catch | IterDone | IterClose => {
                regs(
                    a,
                    if matches!(i.op(), IterDone | IterClose) {
                        3
                    } else {
                        1
                    },
                )?;
            }
            JLt | JLe | JGt | JGe | JNotLt | JNotLe | JNotGt | JNotGe | JEq | JNe | JStrictEq
            | JStrictNe => {
                regs(a, 1)?;
                regs(b, 1)?;
            }
            JLtI | JLeI | JGtI | JGeI | JNotLtI | JNotLeI | JNotGtI | JNotGeI | JStrictEqI
            | JStrictNeI => regs(a, 1)?,
            Mov | LoadSuperConstructor | AddI | SubI | MulI | BitAndI | BitOrI | ShlI | ShrI
            | UShrI | Neg | BitNot | Inc | Dec | ToNumber | ToNumeric | Not | Typeof | ToString
            | ToObject | CopyScope | GetScoped | PutScoped | ScopeUp | SetProto | ArrayPush
            | ArraySpread | SetHome | SetName | Await | IterUnwrap => {
                regs(a, 1)?;
                regs(b, 1)?;
            }
            Add | Sub | Mul | Div | Mod | Exp | BitAnd | BitOr | BitXor | Shl | Shr | UShr | Eq
            | Ne | StrictEq | StrictNe | Lt | Le | Gt | Ge | In | InstanceOf | ToKey | GetIndex
            | PutIndex | DefineIndex | DefineMethod | Delete | HasPrivate | WithScope => {
                regs(a, 1)?;
                regs(b, 1)?;
                regs(c, 1)?;
            }
            GetPrivate | PutPrivate | DefinePrivate => {
                regs(a, 1)?;
                regs(b, 1)?;
                regs(c, 1)?;
                index(extra.imm() as u32 as usize, f.ic_keys.len())?;
            }
            GetIndexMethod => {
                regs(a, 2)?;
                regs(b, 1)?;
                regs(c, 1)?;
            }
            GetSuper | PutSuper => {
                regs(a, 1)?;
                regs(b, 2)?;
                regs(c, 1)?;
            }
            Concat | NewArray => {
                regs(a, 1)?;
                regs(b, c)?;
            }
            NewScope => {
                regs(a, 1)?;
                regs(b, 1)?;
                let names = extra.imm() as u32;
                ensure(
                    names == u32::MAX || (names as usize) < f.scope_names.len(),
                    "scope names",
                )?;
            }
            GetScopedCheck | GetImport => {
                regs(a, 1)?;
                regs(b, 1)?;
                constant(extra.imm() as usize)?;
            }
            GetGlobal | GetGlobalOrUndefined | PutGlobal | InitGlobal => {
                regs(a, 1)?;
                index(i.index(), f.ic_keys.len())?;
            }
            GetProp | PutProp | DefineProp | GetMethod => {
                regs(a, if i.op() == GetMethod { 2 } else { 1 })?;
                regs(b, 1)?;
                index(i.index(), f.ic_keys.len())?;
            }
            GetDynamic
            | GetDynamicOrUndefined
            | GetDynamicCallee
            | ResolveDynamic
            | PutResolved
            | GetResolved
            | DeleteDynamic => {
                regs(a, if i.op() == GetDynamicCallee { 2 } else { 1 })?;
                regs(b, 1)?;
                ensure(
                    matches!(f.constants.get(i.index()), Some(Constant::String(_))),
                    "a variable's name",
                )?;
            }
            NewObject => regs(a, 1)?,
            NewObjectLiteral => {
                regs(a, 1)?;
                index(i.index(), f.literals.len())?;
                regs(b, f.literals[i.index()].len())?;
            }
            NewClosure | NewClass => {
                regs(a, if i.op() == NewClass { 3 } else { 1 })?;
                regs(b, 1)?;
                index(i.index(), f.functions.len())?;
            }
            Call | TailCall | New | CallEval => {
                regs(a, 1)?;
                regs(b, c + 2)?;
                if i.op() == CallEval {
                    index(extra.imm() as usize, f.eval_sites.len())?;
                }
            }
            CallSpread | NewSpread => {
                regs(a, 1)?;
                regs(b, 3)?;
            }
            SuperCall => {
                regs(a, 1)?;
                regs(b, if x == 1 { 3 } else { c + 2 })?;
            }
            ThrowError => {
                ensure(a <= ErrorType::Reference as usize, "an error type")?;
                constant(i.imm() as usize)?;
            }
            GetIterator => {
                regs(a, 3)?;
                regs(b, 1)?;
            }
            IterNext | IterCall | IterReturn => {
                regs(a, 1)?;
                regs(b, 3)?;
            }
            ForInStart => {
                regs(a, 2)?;
                regs(b, 1)?;
            }
            ForInNext => {
                regs(a, 1)?;
                regs(b, 2)?;
            }
            Yield => {
                regs(a, 2)?;
                regs(b, 1)?;
            }
            IterResume => {
                regs(a, 1)?;
                regs(b, 3)?;
                regs(c, 2)?;
            }
            Runtime => {
                regs(a, 1)?;
                regs(b, c)?;
                ensure(
                    x <= RuntimeFn::AsyncGeneratorReturn as usize,
                    "a runtime function",
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::{UnitKind, compile};
    use opon_syntax::ast::SourceKind;
    use opon_syntax::names::Names;
    use opon_syntax::{ParseOptions, parse_wtf8};

    const SOURCE: &str = r#"
        import d, { x as y } from "a" with { type: "json" };
        import * as ns from "b";
        export { z } from "c"; export * from "d"; export default class A extends d {
            #p = 1n; static s = `t${y}`; constructor(...r) { super(...r); }
            get g() { return this.#p; } *gen() { yield* [1, 2, "three", null]; }
        }
        export let q = 1.5, big = 123456789012345678901234567890n;
        function f(a, b = 2) {
            switch (a) { case 1: return 1; case 2: return 2; case 3: return 3; case 4: return 4;
                case 5: return 5; case 6: return 6; default: throw new Error(`no ${a}`); }
        }
        export async function g() {
            try { for await (const x of ns.list) f(x); } catch ({ message }) { q = message; }
            finally { q ??= /re/g.exec("x")?.[0]; }
            for (const k in { a: 1, b: 2 }) if (k !== "a" && q < 3) continue; else break;
            return { a: 1, b: [1, 2, 3], ...ns, [q]: -q, f: () => arguments.length };
        }
        await g();
    "#;

    fn unit(source: &str, kind: SourceKind) -> Unit {
        let mut names = Names::new();
        let options = ParseOptions {
            kind,
            ..ParseOptions::default()
        };
        let program = parse_wtf8(source.as_bytes(), &mut names, &options).expect("valid code");
        let kind = if kind == SourceKind::Module {
            UnitKind::Module
        } else {
            UnitKind::Script
        };
        compile(&program, &mut names, kind).expect("small code")
    }

    #[test]
    fn round_trip() {
        for (source, kind) in [
            (SOURCE, SourceKind::Module),
            (
                "var a = 1; with (a) { b = eval('a') } function f(a) { arguments[0] = a }",
                SourceKind::Script,
            ),
            ("", SourceKind::Script),
        ] {
            let unit = unit(source, kind);
            let bytes = write(&unit, "name.js", source.as_bytes(), &Options::default());
            let program = read(&bytes).expect("what was written can be read");
            assert_eq!(format!("{:?}", program.unit), format!("{unit:?}"));
            assert_eq!(
                (&*program.name, &*program.source),
                ("name.js", source.as_bytes())
            );
            (0..program.unit.functions.len())
                .for_each(|i| assert_eq!(program.unit.functions.check(i), Ok(())));
            assert_eq!(
                write(
                    &program.unit,
                    "name.js",
                    source.as_bytes(),
                    &Options::default()
                ),
                bytes
            );
        }
    }

    #[test]
    fn stripping() {
        let unit = unit(SOURCE, SourceKind::Module);
        let all = write(&unit, "", SOURCE.as_bytes(), &Options::default());
        let options = Options {
            strip_source: true,
            strip_positions: true,
        };
        let stripped = write(&unit, "", SOURCE.as_bytes(), &options);
        assert!(stripped.len() + SOURCE.len() < all.len());
        let program = read(&stripped).unwrap();
        assert!(program.source.is_empty() && program.unit.functions[0].positions.is_empty());
    }

    #[test]
    fn damage_is_found() {
        let unit = unit(SOURCE, SourceKind::Module);
        let bytes = write(&unit, "m", SOURCE.as_bytes(), &Options::default());
        for n in 0..bytes.len() {
            assert!(read(&bytes[..n]).is_err(), "cut off at {n}");
        }
        for at in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[at] ^= 1 << (at % 8);
            assert!(read(&bad).is_err(), "changed at {at}");
        }
        assert_eq!(read(b"").unwrap_err(), ReadError::NotBytecode);
        let mut old = bytes.clone();
        old[4] = 99;
        assert_eq!(read(&old).unwrap_err(), ReadError::Version);
    }

    /// Uses all that is decoded late. Returns whether a function is broken.
    fn look_at_all(program: &Program) -> u32 {
        let functions = &program.unit.functions;
        let mut is_broken = false;
        for i in 0..functions.len() {
            let head = functions.head(i);
            let whole = functions.whole(i);
            let function = &functions[i];
            // What takes the place of a broken one is sound itself.
            assert!(!whole.code.is_empty() && head.param_count <= head.register_count);
            assert_eq!(function.head(), head);
            is_broken |= functions.check(i).is_err();
            let _ = function.positions.len();
        }
        program.lines.iter().for_each(|lines| {
            Lines::read(lines).line(u32::MAX);
        });
        is_broken as u32
    }

    /// Every byte of a function, changed on its own.
    #[test]
    fn forged_functions() {
        let unit = unit(
            "function f(a, b) { try { return a.b + [1, 'x'].length } catch { return `${b}` } }",
            SourceKind::Script,
        );
        let options = Options {
            strip_source: true,
            ..Options::default()
        };
        let bytes = write(&unit, "m", b"", &options);
        for at in HEADER..bytes.len() {
            for change in 1..=255 {
                let mut bad = bytes.clone();
                bad[at] ^= change;
                seal(&mut bad);
                if let Ok(program) = read(&bad) {
                    look_at_all(&program);
                }
            }
        }
    }

    /// Forged data with a right checksum must not make the reader panic.
    #[test]
    fn forgeries_do_not_panic() {
        let unit = unit(SOURCE, SourceKind::Module);
        let bytes = write(&unit, "m", b"", &Options::default());
        let mut seed = 1u64;
        let (mut refused, mut late) = (0, 0);
        for _ in 0..4000 {
            let mut bad = bytes.clone();
            for _ in 0..1 + seed as usize % 3 {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let at = HEADER + (seed >> 33) as usize % (bad.len() - HEADER);
                bad[at] = (seed >> 20) as u8;
            }
            seal(&mut bad);
            match read(&bad) {
                Err(_) => refused += 1,
                Ok(program) => late += look_at_all(&program),
            }
        }
        assert!(refused > 1000 && late > 1000, "{refused} {late}");
    }
}
