//! The bytecode.
//!
//! A program is a list of [`Op`]s run from index 0 with a position in the
//! input (or from [`Program::entry`], when a scan has checked what is before). An op either continues with the next one, jumps, or *fails*, which
//! resumes the most recent entry of the backtrack stack; with an empty stack
//! the attempt at this start is over.
//!
//! State besides the position is one array of registers: the capture slots
//! (start and end of each group, [`UNSET`] if it did not take part) and then
//! loop counters and saved positions. A register write is undone on
//! backtracking.
//!
//! Three kinds of entries go on the stack: *choices* (an op and a position),
//! *register values* to restore, and *loops*, which stand for all remaining
//! ways to leave a single-character loop. That one entry replaces one choice
//! per character.
//!
//! "Unit" means one input element: a Latin-1 byte or a UTF-16 unit. In Unicode
//! mode positions never lie inside a surrogate pair, and ops whose class
//! contains surrogates or supplementary characters are marked *wide*: they
//! consume a code point. All others consume one unit. In Latin-1 input the
//! two are the same.
//!
//! Ops with `back` run inside lookbehind, where matching goes from right to
//! left: they test what precedes the position and move it down.
//!
//! A [`Filter`] is a necessary condition on the unit that follows (or with
//! `back` precedes) the position, computed from everything an op can lead to.
//! It lets [`Op::Choose`] and the loops avoid most stack traffic.

use crate::ast::Assertion;
use crate::class::{Class, Filter};
use crate::simd::{Buckets, Probe};

/// A capture slot of a group that did not take part in the match.
pub const UNSET: u32 = u32::MAX;

/// How [`Op::Loop`] picks the number of iterations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopKind {
    /// The most, and never fewer: the loop's class and what follows exclude
    /// each other, so no other exit could succeed.
    Possessive,
    /// The most first.
    Greedy,
    /// The fewest first.
    Lazy,
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    /// The whole pattern matched; the position is the end.
    Match,
    Fail,

    /// One unit `x` with `x | mask == value`.
    Unit {
        value: u16,
        mask: u16,
    },
    /// `len` units equal to those at `at` in the literal pool, all below 256.
    Literal {
        at: u32,
        len: u32,
    },
    /// The same with units above 255: never matches Latin-1 input.
    LiteralUtf16 {
        at: u32,
        len: u32,
    },
    /// `len` pairs of value and mask from the pool, compared as in `Unit`.
    LiteralMasked {
        at: u32,
        len: u32,
        back: bool,
    },
    /// One unit in a class.
    Set {
        class: u16,
    },
    /// Exactly `count` units in a class.
    SetRun {
        class: u16,
        count: u32,
    },
    /// One character in a class, for the less common combinations.
    SetAny {
        class: u16,
        wide: bool,
        back: bool,
    },

    /// Between `min` and `max` units in a class, forwards. `filter` applies
    /// to what follows the loop.
    LoopPossessive {
        class: u16,
        min: u32,
        max: u32,
    },
    LoopGreedy {
        class: u16,
        filter: u16,
        min: u32,
        max: u32,
    },
    LoopLazy {
        class: u16,
        filter: u16,
        min: u32,
        max: u32,
    },
    /// The same for wide classes and backwards.
    Loop {
        shape: LoopShape,
        class: u16,
        filter: u16,
        min: u32,
        max: u32,
    },

    Jump {
        to: u32,
    },
    /// Continues at `first`; on failure at `second`.
    Split {
        first: u32,
        second: u32,
    },
    /// `Split`, but an alternative is dropped if its filter rejects the next
    /// unit. The filters are at `filter` and `filter + 1`.
    Choose {
        first: u32,
        second: u32,
        filter: u16,
        back: bool,
    },

    /// Stores the position in a register.
    Save {
        register: u32,
    },
    /// Sets registers `from..to` to `UNSET`: groups are reset at the start of
    /// each iteration of a loop around them.
    Clear {
        from: u32,
        to: u32,
    },
    /// Fails if the position is the one in the register: iterations of a loop
    /// that match nothing are not allowed.
    Progress {
        register: u32,
    },
    /// Sets the counter of a [`Counter`] loop to zero.
    CounterInit {
        counter: u16,
    },
    /// Head of a counted loop: chooses between another iteration (`body`) and
    /// leaving (`exit`).
    CounterLoop {
        counter: u16,
    },
    /// Counts an iteration and enters the body.
    CounterEnter {
        counter: u16,
    },
    /// Like `Progress`, once the minimum has been reached.
    CounterProgress {
        counter: u16,
    },

    /// Starts a positive lookaround that ends at a `LookEnd` with the same
    /// register pair, which hold the stack height and the position. `after`
    /// is the op behind it.
    Look {
        register: u32,
        after: u32,
        behind: bool,
    },
    /// The lookaround matched: drops its choices, restores the position. With
    /// `captures`, register entries survive, since later failures must still
    /// undo the groups set inside.
    LookEnd {
        register: u32,
        captures: bool,
    },
    /// Starts a negative lookaround; on failure of its body continues at
    /// `after`.
    LookNot {
        register: u32,
        after: u32,
        behind: bool,
    },
    /// The body of a negative lookaround matched: undoes all of it and fails.
    LookNotEnd {
        register: u32,
    },

    /// The text of the group in list `target` that took part, if any.
    BackReference {
        target: u16,
        ignore_case: bool,
        back: bool,
    },
    Assert(Assertion),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopShape {
    pub kind: LoopKind,
    pub wide: bool,
    pub back: bool,
}

/// A counted loop around a general body.
#[derive(Clone, Copy, Debug)]
pub struct Counter {
    pub register: u32,
    pub min: u32,
    pub max: u32,
    pub greedy: bool,
    /// Holds the position at the start of the iteration; `UNSET` if the body
    /// cannot match the empty string.
    pub position: u32,
    pub body: u32,
    pub exit: u32,
}

/// Where a match can start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Anywhere,
    /// Only at position 0.
    Input,
    /// Only at 0 or after a line terminator.
    Line,
    /// Only at a word character that follows none (`\b\w`).
    Word,
}

/// Finds candidate starts without running the program.
#[derive(Clone, Debug)]
pub enum Prefilter {
    None,
    /// Two units at fixed offsets.
    Pair(Probe, Probe),
    Buckets(Box<Buckets>),
}

#[derive(Debug)]
pub struct Program {
    pub ops: Box<[Op]>,
    pub classes: Box<[Class]>,
    pub filters: Box<[Filter]>,
    pub units: Box<[u16]>,
    /// `units` truncated to bytes, for `Literal` on Latin-1 input.
    pub bytes: Box<[u8]>,
    pub counters: Box<[Counter]>,
    pub references: Box<[Box<[u32]>]>,
    pub register_count: usize,
    pub slot_count: usize,
    pub unicode: bool,
    pub start: Start,
    /// The op to begin with at a position the scan for `start` found. Sticky
    /// matching always begins at 0.
    pub entry: usize,
    /// What the scan for `start` steps over: for `Line` everything but line
    /// terminators, for `Word` word characters and the rest.
    pub start_classes: Box<[Class]>,
    pub first: Filter,
    pub prefilter: Prefilter,
    /// How far before the start the text lies that `prefilter` finds: the
    /// length of a leading lookbehind.
    pub prefilter_shift: usize,
    /// A unit that occurs in every match.
    pub required: Option<Probe>,
    /// Every way into the program starts with an unbounded loop over this
    /// class (and whether it is wide), and nothing depends on where it started. Then a
    /// failed attempt rules out all starts within the same run.
    pub leading_loop: Option<(u16, bool)>,
}

impl Program {
    pub fn heap_size(&self) -> usize {
        size_of_val(&self.ops[..])
            + size_of_val(&self.classes[..])
            + self.classes.iter().map(Class::heap_size).sum::<usize>()
            + self
                .start_classes
                .iter()
                .map(|c| size_of_val(c) + c.heap_size())
                .sum::<usize>()
            + size_of_val(&self.filters[..])
            + size_of_val(&self.units[..])
            + self.bytes.len()
            + size_of_val(&self.counters[..])
            + size_of_val(&self.references[..])
            + self
                .references
                .iter()
                .map(|r| size_of_val(&r[..]))
                .sum::<usize>()
            + if matches!(self.prefilter, Prefilter::Buckets(_)) {
                size_of::<Buckets>()
            } else {
                0
            }
    }
}
