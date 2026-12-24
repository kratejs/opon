//! The syntax tree the parser produces and the emitter consumes.
//!
//! Flags are resolved while parsing: a node already knows whether it ignores
//! case or treats line terminators specially, so modifiers need no node.

use crate::charset::CharSet;

/// A repetition count that means "no limit". No input is this long.
pub const INFINITE: u32 = u32::MAX;

/// Groups `first..end`, the ones inside some node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Groups {
    pub first: u32,
    pub end: u32,
}

impl Groups {
    pub fn is_empty(self) -> bool {
        self.first == self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assertion {
    /// `^` without `m`, `\A`.
    InputStart,
    /// `$` without `m`, `\z`.
    InputEnd,
    /// `\Z`: the end, or before one final line terminator sequence.
    InputEndOrFinalNewline,
    LineStart,
    LineEnd,
    /// `\b` or `\B`; `folding` when word characters include U+017F and U+212A.
    WordBoundary {
        negated: bool,
        folding: bool,
    },
}

#[derive(Clone, Debug)]
pub enum Node {
    Empty,
    /// Matches a character `x` with `x | mask == c`; `mask` has at most one bit.
    Char {
        c: u32,
        mask: u32,
    },
    /// Matches one member.
    Set(CharSet),
    Cat(Vec<Node>),
    Alt(Vec<Node>),
    Capture {
        index: u32,
        body: Box<Node>,
    },
    Repeat {
        min: u32,
        max: u32,
        greedy: bool,
        groups: Groups,
        body: Box<Node>,
    },
    Look {
        behind: bool,
        negated: bool,
        groups: Groups,
        body: Box<Node>,
    },
    /// `target` indexes [`Tree::references`].
    BackReference {
        target: usize,
        ignore_case: bool,
    },
    Assert(Assertion),
}

/// A parsed pattern.
#[derive(Debug)]
pub struct Tree {
    pub root: Node,
    /// Number of groups including group 0.
    pub group_count: u32,
    /// Each name once, in source order, with the groups that bear it.
    pub names: Vec<(Vec<u16>, Vec<u32>)>,
    /// The groups each back reference may refer to.
    pub references: Vec<Vec<u32>>,
}
