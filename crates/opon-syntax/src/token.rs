//! Token kinds and the tables indexed by them.

use crate::ast::{BinaryOp, Span};
use crate::names::{KNOWN_COUNT, Name, known};

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum T {
    Eof,
    /// Any identifier, including contextual keywords such as `let`.
    Ident,
    /// A reserved word spelled with an escape: only valid as a property name.
    EscapedKeyword,
    /// `#name`; the token's name excludes the `#`.
    Private,
    Number,
    BigInt,
    String,
    /// A template chunk that ends at `${`.
    TemplateHead,
    /// A template chunk that ends at the closing backquote.
    TemplateTail,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Ellipsis,
    Semi,
    Comma,
    Question,
    QuestionDot,
    Colon,
    Arrow,
    At,
    Bang,
    Tilde,
    PlusPlus,
    MinusMinus,
    // Binary operators.
    Lt,
    Gt,
    Le,
    Ge,
    EqEq,
    Ne,
    EqEqEq,
    NeEq,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    Shl,
    Shr,
    UShr,
    Amp,
    Pipe,
    Caret,
    AmpAmp,
    PipePipe,
    QuestionQuestion,
    // Assignment operators.
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    StarStarEq,
    ShlEq,
    ShrEq,
    UShrEq,
    AmpEq,
    PipeEq,
    CaretEq,
    AmpAmpEq,
    PipePipeEq,
    QuestionQuestionEq,
    // Reserved words. Everything from here on is an identifier name.
    Break,
    Case,
    Catch,
    Class,
    Const,
    Continue,
    Debugger,
    Default,
    Delete,
    Do,
    Else,
    Enum,
    Export,
    Extends,
    False,
    Finally,
    For,
    Function,
    If,
    Import,
    In,
    InstanceOf,
    New,
    Null,
    Return,
    Super,
    Switch,
    This,
    Throw,
    True,
    Try,
    TypeOf,
    Var,
    Void,
    While,
    With,
}

const KIND_COUNT: usize = T::With as usize + 1;

/// Token kinds of the names that every table holds: reserved words map to
/// themselves and the rest to `Ident`.
pub(crate) static KEYWORDS: [T; KNOWN_COUNT] = {
    let mut table = [T::Ident; KNOWN_COUNT];
    let words = [
        (known::break_, T::Break),
        (known::case, T::Case),
        (known::catch, T::Catch),
        (known::class, T::Class),
        (known::const_, T::Const),
        (known::continue_, T::Continue),
        (known::debugger, T::Debugger),
        (known::default, T::Default),
        (known::delete, T::Delete),
        (known::do_, T::Do),
        (known::else_, T::Else),
        (known::enum_, T::Enum),
        (known::export, T::Export),
        (known::extends, T::Extends),
        (known::false_, T::False),
        (known::finally, T::Finally),
        (known::for_, T::For),
        (known::function, T::Function),
        (known::if_, T::If),
        (known::import, T::Import),
        (known::in_, T::In),
        (known::instanceof, T::InstanceOf),
        (known::new, T::New),
        (known::null, T::Null),
        (known::return_, T::Return),
        (known::super_, T::Super),
        (known::switch, T::Switch),
        (known::this, T::This),
        (known::throw, T::Throw),
        (known::true_, T::True),
        (known::try_, T::Try),
        (known::typeof_, T::TypeOf),
        (known::var, T::Var),
        (known::void, T::Void),
        (known::while_, T::While),
        (known::with, T::With),
    ];
    let mut i = 0;
    while i < words.len() {
        table[words[i].0.0 as usize] = words[i].1;
        i += 1;
    }
    table
};

pub(crate) const PREC_COALESCE: u8 = 1;
pub(crate) const PREC_AND: u8 = 3;
pub(crate) const PREC_RELATIONAL: u8 = 8;
pub(crate) const PREC_EXP: u8 = 12;

/// Binary operator precedence; 0 for every other token.
pub(crate) static PRECEDENCE: [u8; KIND_COUNT] = {
    let mut table = [0; KIND_COUNT];
    let rows = [
        (T::QuestionQuestion, PREC_COALESCE),
        (T::PipePipe, 2),
        (T::AmpAmp, PREC_AND),
        (T::Pipe, 4),
        (T::Caret, 5),
        (T::Amp, 6),
        (T::EqEq, 7),
        (T::Ne, 7),
        (T::EqEqEq, 7),
        (T::NeEq, 7),
        (T::Lt, PREC_RELATIONAL),
        (T::Gt, PREC_RELATIONAL),
        (T::Le, PREC_RELATIONAL),
        (T::Ge, PREC_RELATIONAL),
        (T::In, PREC_RELATIONAL),
        (T::InstanceOf, PREC_RELATIONAL),
        (T::Shl, 9),
        (T::Shr, 9),
        (T::UShr, 9),
        (T::Plus, 10),
        (T::Minus, 10),
        (T::Star, 11),
        (T::Slash, 11),
        (T::Percent, 11),
        (T::StarStar, PREC_EXP),
    ];
    let mut i = 0;
    while i < rows.len() {
        table[rows[i].0 as usize] = rows[i].1;
        i += 1;
    }
    table
};

impl T {
    #[inline]
    pub fn precedence(self) -> u8 {
        PRECEDENCE[self as usize]
    }

    /// An `IdentifierName`: identifiers and reserved words alike.
    #[inline]
    pub fn is_name(self) -> bool {
        matches!(self, T::Ident | T::EscapedKeyword) || self as u8 >= T::Break as u8
    }

    #[inline]
    pub fn is_assign(self) -> bool {
        (T::Eq as u8..=T::QuestionQuestionEq as u8).contains(&(self as u8))
    }

    /// The operator of a binary token or of its compound assignment.
    pub fn binary_op(self) -> Option<BinaryOp> {
        Some(match self {
            T::Plus | T::PlusEq => BinaryOp::Add,
            T::Minus | T::MinusEq => BinaryOp::Sub,
            T::Star | T::StarEq => BinaryOp::Mul,
            T::Slash | T::SlashEq => BinaryOp::Div,
            T::Percent | T::PercentEq => BinaryOp::Rem,
            T::StarStar | T::StarStarEq => BinaryOp::Exp,
            T::Shl | T::ShlEq => BinaryOp::Shl,
            T::Shr | T::ShrEq => BinaryOp::Shr,
            T::UShr | T::UShrEq => BinaryOp::UShr,
            T::Amp | T::AmpEq => BinaryOp::BitAnd,
            T::Pipe | T::PipeEq => BinaryOp::BitOr,
            T::Caret | T::CaretEq => BinaryOp::BitXor,
            T::EqEq => BinaryOp::Eq,
            T::Ne => BinaryOp::Ne,
            T::EqEqEq => BinaryOp::StrictEq,
            T::NeEq => BinaryOp::StrictNe,
            T::Lt => BinaryOp::Lt,
            T::Le => BinaryOp::Le,
            T::Gt => BinaryOp::Gt,
            T::Ge => BinaryOp::Ge,
            T::In => BinaryOp::In,
            T::InstanceOf => BinaryOp::InstanceOf,
            _ => return None,
        })
    }
}

/// A line terminator precedes the token.
pub(crate) const NEWLINE: u8 = 1;
/// An identifier that contains an escape.
pub(crate) const ESCAPED: u8 = 2;
/// A legacy octal number, or a string with an escape that strict mode bans.
pub(crate) const LEGACY_OCTAL: u8 = 4;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tok {
    pub kind: T,
    pub flags: u8,
    pub start: u32,
    pub end: u32,
    /// Identifier or string text, or a template chunk's raw text.
    pub name: Name,
    pub number: f64,
}

impl Tok {
    #[inline]
    pub fn newline(self) -> bool {
        self.flags & NEWLINE != 0
    }
    #[inline]
    pub fn escaped(self) -> bool {
        self.flags & ESCAPED != 0
    }
    #[inline]
    pub fn span(self) -> Span {
        Span::new(self.start, self.end)
    }
    /// The contextual keyword `name`, written without escapes.
    #[inline]
    pub fn is(self, name: Name) -> bool {
        self.kind == T::Ident && self.name == name && !self.escaped()
    }
}
