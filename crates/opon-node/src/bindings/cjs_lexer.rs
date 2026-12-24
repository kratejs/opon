//! `cjs_lexer`: guesses the names a CommonJS module exports from its text, as
//! the package cjs-module-lexer does, for `import { name } from './cjs'`. It
//! looks for the patterns that people and compilers write and runs nothing.

use crate::support::{Binding, methods, push};
use opon_vm::{Args, Result, Runtime, Value};
use std::collections::HashMap;

pub static BINDING: Binding = Binding {
    name: "cjs_lexer",
    init: |rt, target| {
        methods(rt, target, &[("parse", parse)]);
        Ok(())
    },
};

/// Returns a set of names and a list of specifiers whose names count too.
fn parse(rt: &mut Runtime, args: &Args) -> Result {
    let Some(source) = args.get(0).as_string() else {
        return rt.throw_type("source must be a string");
    };
    let (names, reexports) = scan(&crate::compile::text_of(source));
    let list = |rt: &mut Runtime, items: Vec<String>| {
        let array = rt.new_array();
        for item in items {
            let item = rt.string_value(&item);
            push(rt, array, item);
        }
        Value::from(array)
    };
    let names = list(rt, names);
    let names = crate::support::construct_global(rt, "SafeSet", &[names])?;
    let reexports = list(rt, reexports);
    Ok(rt.new_array_from(&[names.into(), reexports]).into())
}

#[derive(Clone, Debug, PartialEq)]
enum Token<'a> {
    Word(&'a str),
    Text(String),
    /// Numbers, templates and regular expressions, which mean nothing here.
    Other,
    Mark(u8),
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\') || b >= 0x80
}

struct Lexer<'a> {
    text: &'a [u8],
    at: usize,
    out: Vec<Token<'a>>,
}
impl<'a> Lexer<'a> {
    fn run(&mut self) {
        while self.at < self.text.len() {
            self.step();
        }
    }
    fn skip_until(&mut self, stop: impl Fn(&[u8], usize) -> bool) {
        while self.at < self.text.len() && !stop(self.text, self.at) {
            self.at += 1;
        }
    }
    /// Whether a slash begins a regular expression after what came before.
    fn may_be_regexp(&self) -> bool {
        match self.out.last() {
            None => true,
            Some(Token::Mark(b)) => !matches!(b, b')' | b']' | b'}'),
            Some(Token::Word(word)) => matches!(
                *word,
                "return"
                    | "typeof"
                    | "case"
                    | "in"
                    | "of"
                    | "delete"
                    | "void"
                    | "throw"
                    | "new"
                    | "do"
                    | "else"
                    | "instanceof"
                    | "yield"
                    | "await"
            ),
            Some(_) => false,
        }
    }
    fn regexp(&mut self) {
        let mut in_class = false;
        self.at += 1;
        while let Some(&b) = self.text.get(self.at) {
            self.at += 1;
            match b {
                b'\\' => self.at += 1,
                b'[' => in_class = true,
                b']' => in_class = false,
                b'/' if !in_class => break,
                b'\n' => break,
                _ => {}
            }
        }
        self.skip_until(|t, i| !is_word(t[i]));
        self.out.push(Token::Other);
    }
    fn string(&mut self, quote: u8) {
        self.at += 1;
        let start = self.at;
        while let Some(&b) = self.text.get(self.at) {
            if b == quote || b == b'\n' {
                break;
            }
            self.at += 1 + (b == b'\\') as usize;
        }
        let end = self.at.min(self.text.len());
        self.at += 1;
        self.out
            .push(match unescape(&self.text[start.min(end)..end]) {
                Some(text) => Token::Text(text),
                None => Token::Other,
            });
    }
    fn template(&mut self) {
        self.at += 1;
        self.out.push(Token::Other);
        while let Some(&b) = self.text.get(self.at) {
            self.at += 1;
            match b {
                b'\\' => self.at += 1,
                b'`' => return,
                b'$' if self.text.get(self.at) == Some(&b'{') => {
                    // The code inside, up to its closing brace.
                    let mut depth = 0;
                    self.at += 1;
                    let mut inner = Lexer {
                        text: self.text,
                        at: self.at,
                        out: Vec::new(),
                    };
                    while inner.at < inner.text.len() {
                        let b = inner.text[inner.at];
                        if b == b'}' && depth == 0 {
                            break;
                        }
                        depth += (b == b'{') as i32 - (b == b'}') as i32;
                        inner.step();
                    }
                    self.at = inner.at + 1;
                    self.out.extend(inner.out);
                }
                _ => {}
            }
        }
    }
    /// One token or what is between two.
    fn step(&mut self) {
        let b = self.text[self.at];
        let next = self.text.get(self.at + 1);
        match b {
            b'"' | b'\'' => self.string(b),
            b'`' => self.template(),
            b'/' if next == Some(&b'/') => self.skip_until(|t, i| matches!(t[i], b'\n' | b'\r')),
            b'/' if next == Some(&b'*') => {
                self.at += 2;
                self.skip_until(|t, i| t[i..].starts_with(b"*/"));
                self.at += 2;
            }
            b'/' if self.may_be_regexp() => self.regexp(),
            b if is_word(b) => {
                let start = self.at;
                self.skip_until(|t, i| !is_word(t[i]));
                let word = std::str::from_utf8(&self.text[start..self.at]).unwrap_or("");
                self.out.push(if b.is_ascii_digit() {
                    Token::Other
                } else {
                    Token::Word(word)
                });
            }
            b => {
                self.at += 1;
                if !b.is_ascii_whitespace() {
                    self.out.push(Token::Mark(b));
                }
            }
        }
    }
}

/// The value of a string literal. `None` for lone surrogates and the like.
fn unescape(text: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(text).ok()?;
    if !text.contains('\\') {
        return Some(text.to_string());
    }
    let mut units: Vec<u16> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            continue;
        }
        let next = chars.next()?;
        let code = |chars: &mut dyn Iterator<Item = char>, count: usize| {
            u32::from_str_radix(&chars.take(count).collect::<String>(), 16).ok()
        };
        match next {
            'n' => units.push(10),
            't' => units.push(9),
            'r' => units.push(13),
            'b' => units.push(8),
            'f' => units.push(12),
            'v' => units.push(11),
            '0' => units.push(0),
            'x' => units.push(code(&mut chars, 2)? as u16),
            'u' if chars.peek() == Some(&'{') => {
                chars.next();
                let digits: String = chars.by_ref().take_while(|c| *c != '}').collect();
                let c = char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?;
                units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            }
            'u' => units.push(code(&mut chars, 4)? as u16),
            '\n' => {}
            c => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
        }
    }
    String::from_utf16(&units).ok()
}

struct Finder<'a> {
    tokens: Vec<Token<'a>>,
    names: Vec<String>,
    reexports: Vec<String>,
    /// Variables that hold what `require` returned, for Babel's loops.
    required: HashMap<&'a str, String>,
}

/// The names and re-exported specifiers of a module.
pub fn scan(text: &[u8]) -> (Vec<String>, Vec<String>) {
    let text = if text.starts_with(b"#!") {
        &text[text.iter().position(|b| *b == b'\n').unwrap_or(text.len())..]
    } else {
        text
    };
    let mut lexer = Lexer {
        text,
        at: 0,
        out: Vec::new(),
    };
    lexer.run();
    let mut finder = Finder {
        tokens: lexer.out,
        names: Vec::new(),
        reexports: Vec::new(),
        required: HashMap::new(),
    };
    for at in 0..finder.tokens.len() {
        finder.look(at);
    }
    (finder.names, finder.reexports)
}

impl<'a> Finder<'a> {
    fn is(&self, at: usize, mark: u8) -> bool {
        self.tokens.get(at) == Some(&Token::Mark(mark))
    }
    fn word(&self, at: usize) -> Option<&'a str> {
        match self.tokens.get(at) {
            Some(Token::Word(word)) => Some(word),
            _ => None,
        }
    }
    fn text(&self, at: usize) -> Option<&str> {
        match self.tokens.get(at) {
            Some(Token::Text(text)) => Some(text),
            _ => None,
        }
    }
    fn add(&mut self, name: &str) {
        if !self.names.iter().any(|n| n == name) {
            self.names.push(name.to_string());
        }
    }
    fn add_reexport(&mut self, specifier: String) {
        if !self.reexports.contains(&specifier) {
            self.reexports.push(specifier);
        }
    }

    /// `exports` or `module.exports` at `at`; returns what follows.
    fn exports(&self, at: usize) -> Option<usize> {
        match self.word(at)? {
            "exports" => Some(at + 1),
            "module" if self.is(at + 1, b'.') && self.word(at + 2) == Some("exports") => {
                Some(at + 3)
            }
            _ => None,
        }
    }
    /// `require('x')` at `at`, also inside of a helper's call.
    fn require(&self, at: usize) -> Option<(String, usize)> {
        if self.word(at)? == "require" && self.is(at + 1, b'(') && self.is(at + 3, b')') {
            return Some((self.text(at + 2)?.to_string(), at + 4));
        }
        None
    }

    fn look(&mut self, at: usize) {
        // Not a property of something else, but `...` is no such thing.
        let after_dot = at > 0 && self.is(at - 1, b'.') && !(at > 1 && self.is(at - 2, b'.'));
        let Some(word) = self.word(at) else { return };
        match word {
            "exports" | "module" if !after_dot => {
                if let Some(next) = self.exports(at) {
                    self.assignment(next, word == "module");
                }
            }
            "Object" if !after_dot && self.is(at + 1, b'.') => match self.word(at + 2) {
                Some("defineProperty") => self.define_property(at + 3),
                Some("keys") => self.babel_loop(at + 3),
                _ => {}
            },
            // TypeScript: `__exportStar(require('x'), exports)`, `__export(..)`.
            "__exportStar" | "__export" if self.is(at + 1, b'(') => {
                if let Some((specifier, _)) = self.require(at + 2) {
                    self.add_reexport(specifier);
                }
            }
            "var" | "let" | "const" => {
                let Some(name) = self.word(at + 1).filter(|_| self.is(at + 2, b'=')) else {
                    return;
                };
                // `_interopRequireWildcard(require('x'))` counts as well.
                let value = match self.word(at + 3) {
                    Some(f) if f != "require" && self.is(at + 4, b'(') => at + 5,
                    _ => at + 3,
                };
                if let Some((specifier, _)) = self.require(value) {
                    self.required.insert(name, specifier);
                }
            }
            _ => {}
        }
    }

    /// After `exports` or `module.exports`.
    fn assignment(&mut self, at: usize, is_module: bool) {
        let is_assign = |f: &Self, at| f.is(at, b'=') && !f.is(at + 1, b'=');
        if self.is(at, b'.') {
            if let Some(name) = self.word(at + 1)
                && is_assign(self, at + 2)
            {
                self.add(name);
            }
        } else if self.is(at, b'[') && self.is(at + 2, b']') {
            if let Some(name) = self.text(at + 1).map(str::to_string)
                && is_assign(self, at + 3)
            {
                self.add(&name);
            }
        } else if is_module && is_assign(self, at) {
            // What it was before no longer counts.
            self.reexports.clear();
            if self.is(at + 1, b'{') {
                self.literal(at + 2);
            } else if let Some((specifier, _)) = self.require(at + 1) {
                self.add_reexport(specifier);
            }
        }
    }

    /// The properties of an object literal, as long as they are simple.
    fn literal(&mut self, mut at: usize) {
        loop {
            if self.is(at, b'.') && self.is(at + 1, b'.') && self.is(at + 2, b'.') {
                at += 3;
                if let Some((specifier, next)) = self.require(at) {
                    self.add_reexport(specifier);
                    at = next;
                } else if self.word(at).is_some() {
                    at += 1;
                } else {
                    return;
                }
            } else {
                let (name, is_word) = match self.tokens.get(at) {
                    Some(Token::Word(word)) => (word.to_string(), true),
                    Some(Token::Text(text)) => (text.clone(), false),
                    _ => return,
                };
                at += 1;
                if self.is(at, b':') {
                    self.add(&name);
                    at += 1;
                    // Anything but a name or a literal ends the search.
                    if self.is(at, b'-') {
                        at += 1;
                    }
                    if self.word(at).is_none() {
                        return;
                    }
                    at += 1;
                } else if is_word && (self.is(at, b',') || self.is(at, b'}')) {
                    self.add(&name);
                } else {
                    return;
                }
            }
            if !self.is(at, b',') {
                return;
            }
            at += 1;
        }
    }

    /// `(exports, 'name', { enumerable: true, get: function () { return x.y; } })`
    /// or with `value`.
    fn define_property(&mut self, at: usize) {
        if !self.is(at, b'(') {
            return;
        }
        let Some(at) = self.exports(at + 1).filter(|at| self.is(*at, b',')) else {
            return;
        };
        let Some(name) = self.text(at + 1).map(str::to_string) else {
            return;
        };
        if !self.is(at + 2, b',') || !self.is(at + 3, b'{') {
            return;
        }
        let mut at = at + 4;
        if self.word(at) == Some("enumerable") && self.is(at + 1, b':') {
            let is_true = self.word(at + 2) == Some("true")
                || self.is(at + 2, b'!') && self.tokens.get(at + 3) == Some(&Token::Other);
            if !is_true {
                return;
            }
            at += if self.is(at + 2, b'!') { 5 } else { 4 };
        }
        match self.word(at) {
            Some("value") if self.is(at + 1, b':') => self.add(&name),
            Some("get") => {
                // `get() {`, `get: function () {`, `get: () => x`
                at += 1;
                if self.is(at, b':') {
                    at += 1;
                    if self.word(at) == Some("function") {
                        at += 1;
                        if self.word(at).is_some() {
                            at += 1;
                        }
                    }
                }
                if !self.is(at, b'(') || !self.is(at + 1, b')') {
                    return;
                }
                at += 2;
                if self.is(at, b'=') && self.is(at + 1, b'>') {
                    at += 2;
                }
                if self.is(at, b'{') {
                    if self.word(at + 1) != Some("return") {
                        return;
                    }
                    at += 2;
                }
                // The value must be a name or a property of one.
                if self.word(at).is_some() {
                    self.add(&name);
                }
            }
            _ => {}
        }
    }

    /// `(_x).forEach(function (k) { ... exports[k] = _x[k]; })`
    fn babel_loop(&mut self, at: usize) {
        if !self.is(at, b'(') || !self.is(at + 2, b')') || !self.is(at + 3, b'.') {
            return;
        }
        let Some(name) = self.word(at + 1) else {
            return;
        };
        if self.word(at + 4) != Some("forEach") || self.word(at + 6) != Some("function") {
            return;
        }
        let Some(key) = self.word(at + 8) else { return };
        let Some(specifier) = self.required.get(name).cloned() else {
            return;
        };
        let end = (at + 140).min(self.tokens.len());
        let copies = (at + 9..end).any(|i| {
            self.exports(i).is_some_and(|next| {
                self.is(next, b'[') && self.word(next + 1) == Some(key) && self.is(next + 3, b'=')
                    || self.is(next, b',') && self.word(next + 1) == Some(key)
            })
        });
        if copies {
            self.add_reexport(specifier);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_what_people_write() {
        let check = |text: &str, names: &[&str], reexports: &[&str]| {
            let found = super::scan(text.as_bytes());
            assert_eq!(found.0, names, "{text}");
            assert_eq!(found.1, reexports, "{text}");
        };
        check(
            "exports.a = 1; exports['b-c'] = 2; x.exports.d = 3; exports.e == 4",
            &["a", "b-c"],
            &[],
        );
        check(
            "module.exports = { a, b, 'c': d, e: f, g: function() {}, h }",
            &["a", "b", "c", "e", "g"],
            &[],
        );
        check(
            "module.exports = require('./x'); module.exports = { ...require('y'), z }",
            &["z"],
            &["y"],
        );
        check(
            "Object.defineProperty(exports, '__esModule', { value: true });\
             Object.defineProperty(exports, 'q', { enumerable: true, get: function () { return a.q; } });",
            &["__esModule", "q"],
            &[],
        );
        check(
            "__exportStar(require('./x'), exports); tslib.__exportStar(require(\"y\"), exports)",
            &[],
            &["./x", "y"],
        );
        check(
            "var _x = require('./x');\nObject.keys(_x).forEach(function (key) { if (key === 'default') return; \
             Object.defineProperty(exports, key, { enumerable: true, get: function () { return _x[key]; } }); });",
            &[],
            &["./x"],
        );
        check(
            "const r = /exports.a = 1/; // exports.b = 1\n`${exports.c = 1}`; exports.d = 'x\\'y'",
            &["c", "d"],
            &[],
        );
        check("0 && (module.exports = { a, b })", &["a", "b"], &[]);
    }
}
