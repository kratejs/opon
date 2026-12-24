//! The lexer: one token at a time, on demand, over WTF-8 bytes.
//!
//! The grammar decides whether `/` starts a regular expression and whether
//! `}` continues a template, so the parser asks for those with the `rescan_*`
//! methods instead of the lexer guessing.

use crate::ast::Span;
use crate::error::{ErrorKind, SyntaxError, is_ls_ps};
use crate::names::{Name, Names, known, push_code_point};
use crate::token::{ESCAPED, KEYWORDS, LEGACY_OCTAL, NEWLINE, T, Tok};
use unicode_id_start::{is_id_continue, is_id_start};

/// Boxed so that the success path of every parser function stays small.
pub(crate) type Res<V> = Result<V, Box<SyntaxError>>;

#[cold]
#[inline(never)]
pub(crate) fn error<V>(message: impl Into<String>, span: Span) -> Res<V> {
    Err(Box::new(SyntaxError {
        message: message.into(),
        span,
        kind: ErrorKind::Syntax,
    }))
}

const ID_PART: u8 = 1;
const DIGIT: u8 = 2;
/// Ordinary inside a string literal: no quote, backslash or line end.
const PLAIN: u8 = 4;
/// May start white space or a comment.
const TRIVIA: u8 = 8;

static CLASS: [u8; 256] = {
    let mut table = [PLAIN; 256];
    let mut i = 0;
    while i < 128 {
        let b = i as u8;
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            table[i] |= ID_PART;
        }
        if b.is_ascii_digit() {
            table[i] |= DIGIT;
        }
        if matches!(b, b'\t'..=b'\r' | b' ' | b'/' | b'<' | b'-') {
            table[i] |= TRIVIA;
        }
        if matches!(b, b'"' | b'\'' | b'\\' | b'\n' | b'\r' | 0) {
            table[i] &= !PLAIN;
        }
        i += 1;
    }
    while i < 256 {
        table[i] |= TRIVIA;
        i += 1;
    }
    table
};

#[inline]
fn is(b: u8, class: u8) -> bool {
    CLASS[b as usize] & class != 0
}

pub(crate) struct Lexer<'a> {
    pub src: &'a [u8],
    pub names: &'a mut Names,
    pub pos: usize,
    pub tok: Tok,
    /// Where the token before `tok` ended.
    pub prev_end: u32,
    /// The cooked text of a template token, unless an escape is invalid.
    pub cooked: Option<Name>,
    /// `<!--` and `-->` start comments.
    pub html_comments: bool,
}

/// Enough to return to a token. Interned names stay behind, harmlessly.
#[derive(Clone, Copy)]
pub(crate) struct LexerState {
    pos: usize,
    tok: Tok,
    prev_end: u32,
    cooked: Option<Name>,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a [u8], names: &'a mut Names, html_comments: bool) -> Lexer<'a> {
        Lexer {
            src,
            names,
            pos: 0,
            tok: Tok {
                kind: T::Eof,
                flags: 0,
                start: 0,
                end: 0,
                name: known::empty,
                number: 0.0,
            },
            prev_end: 0,
            cooked: None,
            html_comments,
        }
    }

    pub fn save(&self) -> LexerState {
        LexerState {
            pos: self.pos,
            tok: self.tok,
            prev_end: self.prev_end,
            cooked: self.cooked,
        }
    }

    pub fn restore(&mut self, state: LexerState) {
        self.pos = state.pos;
        self.tok = state.tok;
        self.prev_end = state.prev_end;
        self.cooked = state.cooked;
    }

    /// The byte at `i`, or 0 past the end. A real NUL is never valid outside
    /// literals and comments, which compare against the length.
    #[inline]
    fn at(&self, i: usize) -> u8 {
        if i < self.src.len() { self.src[i] } else { 0 }
    }

    /// Decodes the code point at `i` and its length.
    fn code_point(&self, i: usize) -> (u32, usize) {
        let part = |k| self.at(i + k) as u32 & 0x3F;
        match self.at(i) as u32 {
            b @ 0..0x80 => (b, 1),
            b @ 0x80..0xE0 => ((b & 0x1F) << 6 | part(1), 2),
            b @ 0xE0..0xF0 => ((b & 0x0F) << 12 | part(1) << 6 | part(2), 3),
            b => ((b & 7) << 18 | part(1) << 12 | part(2) << 6 | part(3), 4),
        }
    }

    pub fn skip_hashbang(&mut self) {
        if self.src.starts_with(b"#!") {
            self.skip_line();
        }
    }

    fn skip_line(&mut self) {
        while self.pos < self.src.len() {
            match self.src[self.pos] {
                b'\n' | b'\r' => return,
                0xE2 if is_ls_ps(self.src, self.pos) => return,
                _ => self.pos += 1,
            }
        }
    }

    /// Skips white space and comments; true when a line ended on the way.
    #[inline]
    fn skip_trivia(&mut self) -> Res<bool> {
        let mut newline = self.pos == 0;
        loop {
            match self.at(self.pos) {
                b' ' | b'\t' | 0x0B | 0x0C => self.pos += 1,
                b'\n' | b'\r' => {
                    newline = true;
                    self.pos += 1;
                }
                b'/' => match self.at(self.pos + 1) {
                    b'/' => self.skip_line(),
                    b'*' => newline |= self.skip_block_comment()?,
                    _ => return Ok(newline),
                },
                b'<' if self.html_comments && self.src[self.pos..].starts_with(b"<!--") => {
                    self.skip_line();
                }
                b'-' if newline
                    && self.html_comments
                    && self.src[self.pos..].starts_with(b"-->") =>
                {
                    self.skip_line();
                }
                0x80.. => {
                    let (c, length) = self.code_point(self.pos);
                    match c {
                        0x2028 | 0x2029 => newline = true,
                        0xA0 | 0xFEFF | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000 => {}
                        _ => return Ok(newline),
                    }
                    self.pos += length;
                }
                _ => return Ok(newline),
            }
        }
    }

    fn skip_block_comment(&mut self) -> Res<bool> {
        let start = self.pos;
        let mut newline = false;
        let mut i = start + 2;
        while i < self.src.len() {
            match self.src[i] {
                b'*' if self.at(i + 1) == b'/' => {
                    self.pos = i + 2;
                    return Ok(newline);
                }
                b'\n' | b'\r' => newline = true,
                0xE2 if is_ls_ps(self.src, i) => newline = true,
                _ => {}
            }
            i += 1;
        }
        error(
            "Unterminated comment",
            Span::new(start as u32, self.src.len() as u32),
        )
    }

    /// The first byte of the next token and whether a line ends before it.
    pub fn peek_byte(&mut self) -> (u8, bool) {
        let pos = self.pos;
        let newline = self.skip_trivia().unwrap_or(false);
        let byte = self.at(self.pos);
        self.pos = pos;
        (byte, newline)
    }

    /// The next token. A lexical error reads as the end of input here; it is
    /// reported when the parser gets there.
    pub fn peek(&mut self) -> Tok {
        let state = self.save();
        if self.next().is_err() {
            self.tok.kind = T::Eof;
        }
        let tok = self.tok;
        self.restore(state);
        tok
    }

    #[inline]
    pub fn advance(&mut self) -> Res<()> {
        self.prev_end = self.tok.end;
        self.next()
    }

    pub fn next(&mut self) -> Res<()> {
        // One space, or nothing at all, is what precedes most tokens.
        if self.at(self.pos) == b' ' && self.pos != 0 {
            self.pos += 1;
        }
        let newline = (is(self.at(self.pos), TRIVIA) || self.pos == 0) && self.skip_trivia()?;
        self.tok.flags = if newline { NEWLINE } else { 0 };
        let start = self.pos;
        self.tok.start = start as u32;
        let next = self.at(start + 1);
        let (kind, length) = match self.at(start) {
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' => {
                let mut end = start + 1;
                while is(self.at(end), ID_PART) {
                    end += 1;
                }
                if matches!(self.at(end), b'\\' | 0x80..) {
                    return self.identifier_slow(start);
                }
                let name = self.names.intern_wtf8(&self.src[start..end]);
                self.finish_identifier(name, end);
                return Ok(());
            }
            b'0'..=b'9' => return self.number(start),
            b'"' | b'\'' => return self.string(start),
            b'`' => return self.template(start),
            b'.' => match next {
                b'0'..=b'9' => return self.number(start),
                b'.' if self.at(start + 2) == b'.' => (T::Ellipsis, 3),
                _ => (T::Dot, 1),
            },
            b'(' => (T::LParen, 1),
            b')' => (T::RParen, 1),
            b'{' => (T::LBrace, 1),
            b'}' => (T::RBrace, 1),
            b'[' => (T::LBracket, 1),
            b']' => (T::RBracket, 1),
            b';' => (T::Semi, 1),
            b',' => (T::Comma, 1),
            b':' => (T::Colon, 1),
            b'~' => (T::Tilde, 1),
            b'@' => (T::At, 1),
            b'=' => match (next, self.at(start + 2)) {
                (b'=', b'=') => (T::EqEqEq, 3),
                (b'=', _) => (T::EqEq, 2),
                (b'>', _) => (T::Arrow, 2),
                _ => (T::Eq, 1),
            },
            b'!' => match (next, self.at(start + 2)) {
                (b'=', b'=') => (T::NeEq, 3),
                (b'=', _) => (T::Ne, 2),
                _ => (T::Bang, 1),
            },
            b'+' => match next {
                b'+' => (T::PlusPlus, 2),
                b'=' => (T::PlusEq, 2),
                _ => (T::Plus, 1),
            },
            b'-' => match next {
                b'-' => (T::MinusMinus, 2),
                b'=' => (T::MinusEq, 2),
                _ => (T::Minus, 1),
            },
            b'*' => match (next, self.at(start + 2)) {
                (b'*', b'=') => (T::StarStarEq, 3),
                (b'*', _) => (T::StarStar, 2),
                (b'=', _) => (T::StarEq, 2),
                _ => (T::Star, 1),
            },
            b'/' if next == b'=' => (T::SlashEq, 2),
            b'/' => (T::Slash, 1),
            b'%' if next == b'=' => (T::PercentEq, 2),
            b'%' => (T::Percent, 1),
            b'^' if next == b'=' => (T::CaretEq, 2),
            b'^' => (T::Caret, 1),
            b'&' => match (next, self.at(start + 2)) {
                (b'&', b'=') => (T::AmpAmpEq, 3),
                (b'&', _) => (T::AmpAmp, 2),
                (b'=', _) => (T::AmpEq, 2),
                _ => (T::Amp, 1),
            },
            b'|' => match (next, self.at(start + 2)) {
                (b'|', b'=') => (T::PipePipeEq, 3),
                (b'|', _) => (T::PipePipe, 2),
                (b'=', _) => (T::PipeEq, 2),
                _ => (T::Pipe, 1),
            },
            b'?' => match (next, self.at(start + 2)) {
                (b'?', b'=') => (T::QuestionQuestionEq, 3),
                (b'?', _) => (T::QuestionQuestion, 2),
                // `a?.5:b` is a conditional.
                (b'.', d) if !is(d, DIGIT) => (T::QuestionDot, 2),
                _ => (T::Question, 1),
            },
            b'<' => match (next, self.at(start + 2)) {
                (b'<', b'=') => (T::ShlEq, 3),
                (b'<', _) => (T::Shl, 2),
                (b'=', _) => (T::Le, 2),
                _ => (T::Lt, 1),
            },
            b'>' => match (next, self.at(start + 2), self.at(start + 3)) {
                (b'>', b'>', b'=') => (T::UShrEq, 4),
                (b'>', b'>', _) => (T::UShr, 3),
                (b'>', b'=', _) => (T::ShrEq, 3),
                (b'>', _, _) => (T::Shr, 2),
                (b'=', _, _) => (T::Ge, 2),
                _ => (T::Gt, 1),
            },
            b'#' => {
                self.pos += 1;
                if !matches!(self.at(self.pos), b'\\' | 0x80..)
                    && (!is(self.at(self.pos), ID_PART) || is(self.at(self.pos), DIGIT))
                {
                    return error("Invalid or unexpected token", self.here(start, 1));
                }
                self.identifier_slow(start + 1)?;
                self.tok.kind = T::Private;
                self.tok.start = start as u32;
                return Ok(());
            }
            b'\\' | 0x80.. => return self.identifier_slow(start),
            0 if start >= self.src.len() => (T::Eof, 0),
            _ => return error("Invalid or unexpected token", self.here(start, 1)),
        };
        self.tok.kind = kind;
        self.pos = start + length;
        self.tok.end = self.pos as u32;
        Ok(())
    }

    fn here(&self, start: usize, length: usize) -> Span {
        Span::new(
            start as u32,
            (start + length).min(self.src.len()).max(start) as u32,
        )
    }

    /// Replaces a token that starts with `>` or `<` by that one character, as
    /// type argument lists need.
    pub fn split_first(&mut self, kind: T) {
        self.tok.kind = kind;
        self.pos = self.tok.start as usize + 1;
        self.tok.end = self.pos as u32;
    }

    // -- identifiers --------------------------------------------------------

    #[inline]
    fn finish_identifier(&mut self, name: Name, end: usize) {
        self.pos = end;
        self.tok.end = end as u32;
        self.tok.name = name;
        self.tok.kind = match KEYWORDS.get(name.0 as usize) {
            Some(&kind) => kind,
            None => T::Ident,
        };
    }

    /// Identifiers with escapes or non-ASCII characters.
    #[cold]
    fn identifier_slow(&mut self, start: usize) -> Res<()> {
        let mut text = Vec::new();
        let mut i = start;
        let mut escaped = false;
        loop {
            let b = self.at(i);
            let (c, length) = match b {
                b'\\' => {
                    let bad = "Invalid Unicode escape sequence";
                    if self.at(i + 1) != b'u' {
                        return error(bad, self.here(i, 2));
                    }
                    escaped = true;
                    match self.unicode_escape(i + 2) {
                        Some((c, end)) => (c, end - i),
                        None => return error(bad, self.here(i, 2)),
                    }
                }
                0x80.. => self.code_point(i),
                _ if is(b, ID_PART) => (b as u32, 1),
                _ => break,
            };
            let valid = match char::from_u32(c) {
                Some('$' | '_') => true,
                Some(c) if i == start => is_id_start(c),
                Some(c) => is_id_continue(c) || matches!(c, '\u{200C}' | '\u{200D}'),
                None => false,
            };
            if !valid {
                if b == b'\\' || i == start {
                    return error("Invalid or unexpected token", self.here(i, length));
                }
                break;
            }
            push_code_point(&mut text, c);
            i += length;
        }
        let name = self.names.intern_wtf8(&text);
        self.finish_identifier(name, i);
        if escaped {
            self.tok.flags |= ESCAPED;
            if self.tok.kind != T::Ident {
                self.tok.kind = T::EscapedKeyword;
            }
        }
        Ok(())
    }

    /// Reads `XXXX` or `{X...}` at `i`; returns the code point and the end.
    fn unicode_escape(&self, i: usize) -> Option<(u32, usize)> {
        if self.at(i) != b'{' {
            return self.hex_digits(i, 4);
        }
        let (mut c, mut end) = (0, i + 1);
        while let Some(digit) = (self.at(end) as char).to_digit(16) {
            c = c * 16 + digit;
            if c > 0x10FFFF {
                return None;
            }
            end += 1;
        }
        (end > i + 1 && self.at(end) == b'}').then_some((c, end + 1))
    }

    fn hex_digits(&self, i: usize, count: usize) -> Option<(u32, usize)> {
        let mut c = 0;
        for k in 0..count {
            c = c * 16 + (self.at(i + k) as char).to_digit(16)?;
        }
        Some((c, i + count))
    }

    // -- numbers ------------------------------------------------------------

    fn number(&mut self, start: usize) -> Res<()> {
        self.tok.kind = T::Number;
        let radix = match (self.at(start), self.at(start + 1) | 0x20) {
            (b'0', b'x') => 16,
            (b'0', b'o') => 8,
            (b'0', b'b') => 2,
            _ => 10,
        };
        let mut end = start;
        if radix != 10 {
            end = self.digits(start + 2, radix)?;
            if end == start + 2 {
                return error("Invalid or unexpected token", self.here(start, 2));
            }
            if self.at(end) == b'n' {
                self.tok.kind = T::BigInt;
                end += 1;
            } else {
                self.tok.number = radix_value(&self.src[start + 2..end], radix);
            }
        } else if self.at(start) == b'0' && is(self.at(start + 1), DIGIT) {
            // `017`, or the decimal `089`.
            self.tok.flags |= LEGACY_OCTAL;
            while is(self.at(end), DIGIT) {
                end += 1;
            }
            let digits = &self.src[start..end];
            if digits.iter().all(|d| *d < b'8') {
                self.tok.number = radix_value(digits, 8);
            } else {
                end = self.fraction_and_exponent(end)?;
                self.tok.number = decimal_value(&self.src[start..end]);
            }
        } else {
            if self.at(start) != b'.' {
                end = self.digits(start, 10)?;
                if end - start > 1 && self.at(start) == b'0' {
                    return error(
                        "Numeric separator can not be used after leading 0",
                        self.here(start + 1, 1),
                    );
                }
            }
            if self.at(end) == b'n' {
                self.tok.kind = T::BigInt;
                end += 1;
            } else {
                end = self.fraction_and_exponent(end)?;
                self.tok.number = decimal_value(&self.src[start..end]);
            }
        }
        let b = self.at(end);
        if is(b, ID_PART) || b == b'\\' || b >= 0x80 && self.starts_identifier(end) {
            return error("Invalid or unexpected token", self.here(start, end - start));
        }
        self.pos = end;
        self.tok.end = end as u32;
        Ok(())
    }

    fn starts_identifier(&self, i: usize) -> bool {
        char::from_u32(self.code_point(i).0).is_some_and(is_id_start)
    }

    fn fraction_and_exponent(&mut self, mut end: usize) -> Res<usize> {
        if self.at(end) == b'.' {
            end = self.digits(end + 1, 10)?;
        }
        if self.at(end) | 0x20 == b'e' {
            let sign = matches!(self.at(end + 1), b'+' | b'-') as usize;
            let digits = end + 1 + sign;
            end = self.digits(digits, 10)?;
            if end == digits {
                return error("Invalid or unexpected token", self.here(digits, 1));
            }
        }
        Ok(end)
    }

    /// Skips digits and separators, which must stand between two digits.
    fn digits(&self, start: usize, radix: u32) -> Res<usize> {
        let mut i = start;
        let digit = |i: usize| (self.at(i) as char).is_digit(radix);
        loop {
            if digit(i) {
                i += 1;
            } else if self.at(i) == b'_' {
                if i == start || !digit(i - 1) || !digit(i + 1) {
                    return error(
                        "Numeric separators are only allowed between digits",
                        self.here(i, 1),
                    );
                }
                i += 1;
            } else {
                return Ok(i);
            }
        }
    }

    /// The decimal digits of a BigInt token.
    pub fn bigint_digits(&self, tok: Tok) -> Box<str> {
        let text = &self.src[tok.start as usize..tok.end as usize - 1];
        let radix = match text {
            [b'0', b'x' | b'X', ..] => 16,
            [b'0', b'o' | b'O', ..] => 8,
            [b'0', b'b' | b'B', ..] => 2,
            _ => 10,
        };
        if radix == 10 {
            return text
                .iter()
                .filter(|b| **b != b'_')
                .map(|b| *b as char)
                .collect();
        }
        // Little-endian limbs in base 10^9.
        let mut limbs = vec![0u32];
        for digit in text[2..]
            .iter()
            .filter_map(|b| (*b as char).to_digit(radix))
        {
            let mut carry = digit as u64;
            for limb in &mut limbs {
                let value = *limb as u64 * radix as u64 + carry;
                *limb = (value % 1_000_000_000) as u32;
                carry = value / 1_000_000_000;
            }
            if carry != 0 {
                limbs.push(carry as u32);
            }
        }
        let mut out = limbs.pop().unwrap_or(0).to_string();
        for limb in limbs.iter().rev() {
            out.push_str(&format!("{limb:09}"));
        }
        out.into()
    }

    // -- strings and templates ----------------------------------------------

    fn string(&mut self, start: usize) -> Res<()> {
        let quote = self.src[start];
        self.tok.kind = T::String;
        let mut i = start + 1;
        // `text` stays empty until the first escape.
        let mut text = Vec::new();
        let mut copied = i;
        loop {
            while is(self.at(i), PLAIN) {
                i += 1;
            }
            match self.at(i) {
                b if b == quote => break,
                b'\\' => {
                    self.append(&mut text, copied, i);
                    match self.escape(i + 1, &mut text) {
                        Ok(end) => i = end,
                        Err(Escape::Legacy(c)) => {
                            self.tok.flags |= LEGACY_OCTAL;
                            i = self.legacy_escape(i + 1, c, &mut text);
                        }
                        Err(Escape::Invalid(message)) => {
                            return error(message, self.here(i, 2));
                        }
                    }
                    copied = i;
                }
                b'"' | b'\'' => i += 1,
                0 if i < self.src.len() => i += 1,
                _ => {
                    return error("Invalid or unexpected token", self.here(start, i - start));
                }
            }
        }
        self.tok.name = if copied == start + 1 {
            self.names.intern_wtf8(&self.src[copied..i])
        } else {
            self.append(&mut text, copied, i);
            self.names.intern_wtf8(&text)
        };
        self.pos = i + 1;
        self.tok.end = self.pos as u32;
        Ok(())
    }

    /// Copies source text, joining a raw low surrogate to an escaped high one.
    fn append(&self, text: &mut Vec<u8>, from: usize, to: usize) {
        let mut from = from;
        if to - from >= 3 && self.src[from] == 0xED {
            push_code_point(text, self.code_point(from).0);
            from += 3;
        }
        text.extend_from_slice(&self.src[from..to]);
    }

    /// Reads the escape after a backslash at `i - 1`; returns its end.
    fn escape(&self, i: usize, text: &mut Vec<u8>) -> Result<usize, Escape> {
        let c = match self.at(i) {
            b'n' => 0x0A,
            b't' => 0x09,
            b'r' => 0x0D,
            b'b' => 0x08,
            b'v' => 0x0B,
            b'f' => 0x0C,
            b'0' if !is(self.at(i + 1), DIGIT) => 0,
            digit @ b'0'..=b'9' => return Err(Escape::Legacy(digit)),
            b'x' => match self.hex_digits(i + 1, 2) {
                Some((c, end)) => {
                    push_code_point(text, c);
                    return Ok(end);
                }
                None => return Err(Escape::Invalid("Invalid hexadecimal escape sequence")),
            },
            b'u' => match self.unicode_escape(i + 1) {
                Some((c, end)) => {
                    push_code_point(text, c);
                    return Ok(end);
                }
                None => return Err(Escape::Invalid("Invalid Unicode escape sequence")),
            },
            b'\r' if self.at(i + 1) == b'\n' => return Ok(i + 2),
            b'\n' | b'\r' => return Ok(i + 1),
            0 if i >= self.src.len() => {
                return Err(Escape::Invalid("Invalid or unexpected token"));
            }
            _ => {
                let (c, length) = self.code_point(i);
                if !matches!(c, 0x2028 | 0x2029) {
                    push_code_point(text, c);
                }
                return Ok(i + length);
            }
        };
        text.push(c);
        Ok(i + 1)
    }

    /// `\1`..`\377` and the identity escapes `\8` and `\9`.
    fn legacy_escape(&self, i: usize, first: u8, text: &mut Vec<u8>) -> usize {
        if first >= b'8' {
            text.push(first);
            return i + 1;
        }
        let longest = if first <= b'3' { 3 } else { 2 };
        let (mut c, mut end) = (0, i);
        while end < i + longest && matches!(self.at(end), b'0'..=b'7') {
            c = c * 8 + (self.at(end) - b'0') as u32;
            end += 1;
        }
        push_code_point(text, c);
        end
    }

    /// Continues a template at the `}` that is the current token.
    pub fn rescan_template(&mut self) -> Res<()> {
        self.template(self.tok.start as usize)
    }

    /// Lexes a chunk; `start` is the backquote or the `}`.
    fn template(&mut self, start: usize) -> Res<()> {
        let first = start + 1;
        let mut i = first;
        let mut cooked = Vec::new();
        let mut raw = Vec::new();
        // Both differ from the source only after an escape or a CR.
        let (mut cooked_from, mut raw_from) = (first, first);
        let mut valid = true;
        loop {
            match self.at(i) {
                b'`' => {
                    self.tok.kind = T::TemplateTail;
                    self.pos = i + 1;
                    break;
                }
                b'$' if self.at(i + 1) == b'{' => {
                    self.tok.kind = T::TemplateHead;
                    self.pos = i + 2;
                    break;
                }
                b'\\' => {
                    self.append(&mut cooked, cooked_from, i);
                    match self.escape(i + 1, &mut cooked) {
                        Ok(end) if self.at(i + 1) != b'\r' => i = end,
                        // The raw text of a continued line needs its CR below.
                        Ok(end) => {
                            i += 1;
                            raw.extend_from_slice(&self.src[raw_from..i]);
                            raw.push(b'\n');
                            i = end;
                            raw_from = i;
                        }
                        Err(_) if i + 1 >= self.src.len() => i += 1,
                        Err(_) => {
                            valid = false;
                            i += 1 + self.code_point(i + 1).1;
                        }
                    }
                    cooked_from = i;
                }
                b'\r' => {
                    self.append(&mut cooked, cooked_from, i);
                    cooked.push(b'\n');
                    raw.extend_from_slice(&self.src[raw_from..i]);
                    raw.push(b'\n');
                    i += if self.at(i + 1) == b'\n' { 2 } else { 1 };
                    (cooked_from, raw_from) = (i, i);
                }
                0 if i >= self.src.len() => {
                    return error("Unterminated template literal", self.here(start, i - start));
                }
                _ => i += 1,
            }
        }
        self.tok.end = self.pos as u32;
        raw.extend_from_slice(&self.src[raw_from..i]);
        self.tok.name = self.names.intern_wtf8(&raw);
        self.cooked = if !valid {
            None
        } else if cooked_from == first {
            Some(self.tok.name)
        } else {
            self.append(&mut cooked, cooked_from, i);
            Some(self.names.intern_wtf8(&cooked))
        };
        Ok(())
    }

    // -- regular expressions ------------------------------------------------

    /// Reads a regular expression at the current `/` or `/=` token, which
    /// grows to cover it. Returns the pattern and the flags.
    pub fn rescan_regexp(&mut self) -> Res<(Name, Name)> {
        let start = self.tok.start as usize;
        let mut i = start + 1;
        let mut in_class = false;
        loop {
            match self.at(i) {
                b'/' if !in_class => break,
                b'[' => in_class = true,
                b']' => in_class = false,
                b'\\' if self.ends_line(i + 1) => i = self.src.len(),
                b'\\' => i += 1,
                _ => {}
            }
            if self.ends_line(i) {
                return error(
                    "Invalid regular expression: missing /",
                    self.here(start, i - start),
                );
            }
            i += 1;
        }
        let pattern = self.names.intern_wtf8(&self.src[start + 1..i]);
        let flags = i + 1;
        let mut end = flags;
        loop {
            match self.at(end) {
                b'\\' => return error("Invalid regular expression flags", self.here(end, 1)),
                b if is(b, ID_PART) => end += 1,
                0x80.. => {
                    let (c, length) = self.code_point(end);
                    if !char::from_u32(c).is_some_and(is_id_continue) {
                        break;
                    }
                    end += length;
                }
                _ => break,
            }
        }
        let flags = self.names.intern_wtf8(&self.src[flags..end]);
        self.pos = end;
        self.tok.end = end as u32;
        Ok((pattern, flags))
    }

    fn ends_line(&self, i: usize) -> bool {
        i >= self.src.len() || matches!(self.src[i], b'\n' | b'\r') || is_ls_ps(self.src, i)
    }
}

enum Escape {
    Legacy(u8),
    Invalid(&'static str),
}

fn decimal_value(text: &[u8]) -> f64 {
    if text.len() <= 15 && text.iter().all(u8::is_ascii_digit) {
        return text.iter().fold(0u64, |n, d| n * 10 + (d - b'0') as u64) as f64;
    }
    let digits: String = text
        .iter()
        .filter(|b| **b != b'_')
        .map(|b| *b as char)
        .collect();
    // The lexer has checked the syntax, and Rust's grammar accepts all of it.
    digits.parse().unwrap_or(f64::NAN)
}

/// The value of digits in a power-of-two radix, rounded to nearest even.
fn radix_value(digits: &[u8], radix: u32) -> f64 {
    let bits = radix.trailing_zeros();
    let (mut value, mut exponent) = (0u64, 0i32);
    for digit in digits.iter().filter_map(|b| (*b as char).to_digit(radix)) {
        if value >> 58 == 0 {
            value = value << bits | digit as u64;
        } else {
            // Beyond the 53 kept bits only "was anything set" matters.
            exponent = exponent.saturating_add(bits as i32);
            value |= (digit != 0) as u64;
        }
    }
    if exponent > 1100 {
        return f64::INFINITY;
    }
    value as f64 * 2f64.powi(exponent)
}
