//! Functions whose bodies are compiled when they are first called.
//!
//! The parser reads all of a program, as early errors have to come at once. But
//! with `ParseOptions::defer` it keeps the trees of most function bodies only
//! until it knows which outer variables they use, which is all that the code
//! around them has to know. When such a function is called, `parse_late` reads it
//! again. Bodies inside it that were left out as well are not read again even
//! then, so that no body is parsed more than twice.

use crate::ast::{FnFlags, Function};
use crate::names::{Name, Names};
use crate::parser::Resume;
use std::sync::Arc;

/// An outer variable that a function mentions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Escape {
    pub name: Name,
    /// The first source offset it is mentioned at, by its declaring function.
    pub first: u32,
    pub assigned: bool,
}

/// What a function means to the code around it.
#[derive(Debug, Default)]
pub struct Escapes {
    pub names: Box<[Escape]>,
    /// Has something inside that finds variables by name while it runs.
    pub dynamic: bool,
}

impl Escapes {
    /// To share. Many functions mention nothing around them.
    pub(crate) fn shared(self) -> Arc<Escapes> {
        static NONE: std::sync::OnceLock<Arc<Escapes>> = std::sync::OnceLock::new();
        if self.names.is_empty() && !self.dynamic {
            return NONE.get_or_init(Default::default).clone();
        }
        Arc::new(self)
    }
}

/// Finds the variables that escape. The flag says that the function is an
/// expression, whose name is a variable of its own.
pub type FindEscapes = fn(&Function, bool, &mut Names) -> Escapes;

/// What takes the place of a body in the tree.
#[derive(Clone, Debug)]
pub struct Late {
    pub escapes: Arc<Escapes>,
    pub resume: Resume,
    /// Levels of nesting in it, for `with_stack_for`.
    pub depth: u32,
    /// The parameters are gone, too.
    pub param_count: u16,
}

/// A body that was left out.
#[derive(Clone, Debug)]
pub struct Body {
    pub start: u32,
    pub(crate) end: u32,
    pub(crate) strict: bool,
    pub(crate) flags: FnFlags,
    pub(crate) escapes: Arc<Escapes>,
    pub(crate) depth: u32,
}

/// Programs shorter than this are compiled at once, as are bodies shorter than
/// `SHORT_BODY`: looking at them twice costs more than it saves.
const SHORT_PROGRAM: usize = 32 << 10;
const SHORT_BODY: usize = 48;

/// For tests, in builds that check assertions: `OPON_LATE=1` leaves out every
/// body there is.
fn leaves_out_all() -> bool {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(debug_assertions) && *ALL.get_or_init(|| std::env::var_os("OPON_LATE").is_some())
}
pub(crate) fn is_long_program(length: usize) -> bool {
    length >= SHORT_PROGRAM || leaves_out_all()
}
/// `text` is the program up to the function, and `length` that of its body.
pub(crate) fn can_wait(text: &[u8], length: u32) -> bool {
    if leaves_out_all() {
        return true;
    }
    // `(function` and `!function` mostly are called at once. This is a guess.
    let is_called = || matches!(text.trim_ascii_end().last(), Some(b'(' | b'!'));
    length as usize >= SHORT_BODY && !is_called()
}

pub(crate) fn find(bodies: &[Body], start: u32) -> Option<&Body> {
    let i = bodies
        .binary_search_by_key(&start, |body| body.start)
        .ok()?;
    Some(&bodies[i])
}
