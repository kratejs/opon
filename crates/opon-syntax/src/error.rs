//! Syntax errors and source positions.

use crate::ast::Span;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Syntax,
    /// An early error thrown as a `ReferenceError`. ES2026 has none left; the
    /// kind exists so that hosts need not change if one returns.
    Reference,
    /// TypeScript that has run-time meaning and so cannot be erased.
    UnsupportedTypeScript,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub message: String,
    pub span: Span,
    pub kind: ErrorKind,
}

impl SyntaxError {
    pub fn position(&self, source: &[u8]) -> LineColumn {
        line_column(source, self.span.start)
    }
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SyntaxError {}

/// A one-based line and a one-based column counted in UTF-16 units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineColumn {
    pub line: u32,
    pub column: u32,
}

/// The position of a byte offset. LF, CR, CRLF, LS and PS end a line.
pub fn line_column(source: &[u8], offset: u32) -> LineColumn {
    let end = (offset as usize).min(source.len());
    let (mut line, mut line_start, mut i) = (1, 0, 0);
    while i < end {
        let length = match source[i] {
            // An offset between CR and LF is still on the first line.
            b'\r' if source.get(i + 1) == Some(&b'\n') => 2,
            b'\n' | b'\r' => 1,
            0xE2 if is_ls_ps(source, i) => 3,
            _ => {
                i += 1;
                continue;
            }
        };
        if i + length > end {
            break;
        }
        i += length;
        line += 1;
        line_start = i;
    }
    let units: usize = source[line_start..end]
        .iter()
        .map(|&b| match b {
            0x80..0xC0 => 0,
            0xF0.. => 2,
            _ => 1,
        })
        .sum();
    LineColumn {
        line,
        column: units as u32 + 1,
    }
}

/// U+2028 or U+2029 starts at `i`.
pub(crate) fn is_ls_ps(source: &[u8], i: usize) -> bool {
    matches!(source.get(i..i + 3), Some([0xE2, 0x80, 0xA8 | 0xA9]))
}
