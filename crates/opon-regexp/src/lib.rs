//! ECMAScript regular expression compiler and matcher, with its Unicode tables.
//!
//! [`compile`] turns a pattern into a [`Regex`]: `parser` builds a syntax
//! tree, `emit` turns it into the bytecode described in `program`, and `exec`
//! interprets that with an explicit backtrack stack. Before the interpreter
//! runs, a vectorised scan (`simd`, set up by `prefix`) skips positions where
//! no match can start.
//!
//! Input is Latin-1 (`&[u8]`) or UTF-16 (`&[u16]`); one [`Regex`] serves both.

mod ast;
mod charset;
mod class;
mod emit;
mod exec;
mod hash;
#[doc(hidden)]
pub mod native;
mod parser;
mod prefix;
mod program;
mod simd;
pub mod unicode;

use std::fmt;
use std::ops::ControlFlow;
use std::sync::Arc;

pub use exec::Scratch;
pub use program::UNSET;

/// The flags of a regular expression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Flags {
    /// `d`; for the caller.
    pub has_indices: bool,
    /// `g`; for the caller.
    pub global: bool,
    /// `i`
    pub ignore_case: bool,
    /// `m`
    pub multiline: bool,
    /// `s`
    pub dot_all: bool,
    /// `u`
    pub unicode: bool,
    /// `v`
    pub unicode_sets: bool,
    /// `y`
    pub sticky: bool,
}

impl Flags {
    /// Parses a flags string. Unknown and repeated flags are errors, and so
    /// is `u` together with `v`.
    pub fn parse(text: &[u16]) -> Option<Flags> {
        let mut flags = Flags::default();
        for &unit in text {
            let flag = match u8::try_from(unit).ok()? {
                b'd' => &mut flags.has_indices,
                b'g' => &mut flags.global,
                b'i' => &mut flags.ignore_case,
                b'm' => &mut flags.multiline,
                b's' => &mut flags.dot_all,
                b'u' => &mut flags.unicode,
                b'v' => &mut flags.unicode_sets,
                b'y' => &mut flags.sticky,
                _ => return None,
            };
            if std::mem::replace(flag, true) {
                return None;
            }
        }
        (!(flags.unicode && flags.unicode_sets)).then_some(flags)
    }

    /// Whether the pattern works on code points, as with `u` or `v`. Callers
    /// advance `lastIndex` by a whole code point in that case.
    pub fn full_unicode(self) -> bool {
        self.unicode || self.unicode_sets
    }
}

/// A syntax error in a pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegexError {
    /// The reason in V8's words, to go after `Invalid regular expression: /…/: `.
    pub message: &'static str,
    /// Where in the pattern, in units.
    pub offset: usize,
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for RegexError {}

/// Why a match was given up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecError {
    /// The interrupt callback asked for it.
    Interrupted,
    /// The backtrack stack reached [`Limits::max_backtrack_bytes`].
    BacktrackLimit,
    /// Positions must fit 32 bits.
    InputTooLong,
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ExecError::Interrupted => "interrupted",
            ExecError::BacktrackLimit => "regular expression backtrack stack overflow",
            ExecError::InputTooLong => "input too long",
        })
    }
}

impl std::error::Error for ExecError {}

/// Bounds on one call of [`Regex::exec`].
pub struct Limits<'a> {
    /// Called every few thousand steps; `Break` abandons the match.
    pub interrupt: Option<&'a mut dyn FnMut() -> ControlFlow<()>>,
    /// Cap on the memory of the backtrack stack.
    pub max_backtrack_bytes: usize,
}

impl Default for Limits<'_> {
    fn default() -> Self {
        Limits {
            interrupt: None,
            max_backtrack_bytes: 64 << 20,
        }
    }
}

/// Text to match against.
#[derive(Clone, Copy, Debug)]
pub enum Input<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

impl<'a> From<&'a [u8]> for Input<'a> {
    fn from(s: &'a [u8]) -> Self {
        Input::Latin1(s)
    }
}

impl<'a> From<&'a [u16]> for Input<'a> {
    fn from(s: &'a [u16]) -> Self {
        Input::Utf16(s)
    }
}

/// A group name and the groups that bear it.
type Name = (Box<[u16]>, Box<[u32]>);

#[derive(Debug)]
struct Inner {
    program: program::Program,
    names: Box<[Name]>,
    flags: Flags,
}

/// A compiled regular expression. Clones share the program.
#[derive(Clone, Debug)]
pub struct Regex(Arc<Inner>);

/// Compiles a pattern given in UTF-16.
pub fn compile(pattern: &[u16], flags: Flags) -> Result<Regex, RegexError> {
    let tree = parser::parse(pattern, flags)?;
    let program = emit::emit(&tree, flags.full_unicode())?;
    let names = tree
        .names
        .into_iter()
        .map(|(name, groups)| (name.into(), groups.into()));
    Ok(Regex(Arc::new(Inner {
        program,
        names: names.collect(),
        flags,
    })))
}

impl Regex {
    /// The bytecode, for a compiler to machine code.
    #[doc(hidden)]
    #[inline]
    pub fn program(&self) -> &program::Program {
        &self.0.program
    }

    pub fn flags(&self) -> Flags {
        self.0.flags
    }

    /// Number of capturing groups, including group 0, the whole match.
    #[inline]
    pub fn capture_count(&self) -> usize {
        self.0.program.slot_count / 2
    }

    /// Group names in source order, each with the groups that bear it. At
    /// most one group of a name takes part in a match.
    pub fn group_names(&self) -> impl ExactSizeIterator<Item = (&[u16], &[u32])> {
        self.0
            .names
            .iter()
            .map(|(name, groups)| (&name[..], &groups[..]))
    }

    /// Bytes this regular expression occupies, not counted per clone.
    pub fn memory_size(&self) -> usize {
        let names = &self.0.names;
        size_of::<Inner>()
            + self.0.program.heap_size()
            + size_of_val(&names[..])
            + names
                .iter()
                .map(|(n, g)| size_of_val(&n[..]) + size_of_val(&g[..]))
                .sum::<usize>()
    }

    /// Finds the first match that starts at `last_index` or later, or with
    /// the flag `y` only one that starts there.
    ///
    /// On a match, returns the start and end of each group as consecutive
    /// slots, both [`UNSET`] for a group that did not take part. In Unicode
    /// mode a `last_index` inside a surrogate pair means the start of the
    /// pair, as the specification says, so a match may start before it.
    pub fn exec<'s, 'i>(
        &self,
        input: impl Into<Input<'i>>,
        last_index: usize,
        scratch: &'s mut Scratch,
        limits: &mut Limits<'_>,
    ) -> Result<Option<&'s [u32]>, ExecError> {
        self.exec_sticky(input, last_index, self.0.flags.sticky, scratch, limits)
    }

    /// `exec` with the stickiness given by the caller, for `split` and others
    /// that would have to compile the pattern again with or without `y`.
    pub fn exec_sticky<'s, 'i>(
        &self,
        input: impl Into<Input<'i>>,
        last_index: usize,
        sticky: bool,
        scratch: &'s mut Scratch,
        limits: &mut Limits<'_>,
    ) -> Result<Option<&'s [u32]>, ExecError> {
        let program = &self.0.program;
        let found = match input.into() {
            Input::Latin1(s) => exec::search(program, s, last_index, sticky, scratch, limits)?,
            Input::Utf16(s) => exec::search(program, s, last_index, sticky, scratch, limits)?,
        };
        Ok(found.then(|| exec::slots(program, scratch)))
    }

    /// The bytecode in readable form, for debugging.
    pub fn disassemble(&self) -> String {
        format!("{:#?}", self.0.program)
    }
}
