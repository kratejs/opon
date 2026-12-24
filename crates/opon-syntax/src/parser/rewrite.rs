//! TypeScript to JavaScript as text, for `strip_types`.
//!
//! While the parser reads, it notes what to leave out and what to write
//! instead. Nothing moves to another line, and in the plain mode, where types
//! only become spaces, nothing moves at all.

use super::{ParseOptions, Parser, run};
use crate::ast::*;
use crate::error::SyntaxError;
use crate::lexer::Res;
use crate::names::{Name, Names};
use crate::token::T;

/// What `strip_types` writes differently from the source.
#[derive(Default)]
pub(super) struct Edits {
    /// Nothing is noted for a parser whose tree is wanted.
    pub on: bool,
    /// Where types and the like are. Ranges may overlap.
    erased: Vec<(u32, u32)>,
    /// Erased ranges, by their starts, without which what comes before and
    /// after would be one statement.
    semicolons: Vec<u32>,
    changes: Vec<Change>,
    /// After the brace of the class being read.
    pub class_start: u32,
    /// The last `export`, and where what it exports begins.
    pub export: (u32, u32),
    /// The namespace being read.
    pub namespace: Option<String>,
}
struct Change {
    start: u32,
    end: u32,
    text: String,
}
/// How much there was at some time.
#[derive(Clone, Copy)]
pub(super) struct Mark(usize, usize, usize);

impl Edits {
    pub fn mark(&self) -> Mark {
        Mark(self.erased.len(), self.semicolons.len(), self.changes.len())
    }
    pub fn truncate(&mut self, to: Mark) {
        self.erased.truncate(to.0);
        self.semicolons.truncate(to.1);
        self.changes.truncate(to.2);
    }
}

/// JavaScript made of TypeScript.
pub struct Stripped {
    pub code: String,
    /// The `mappings` of a source map. Empty if every place is where it was.
    pub mappings: String,
}

/// Makes JavaScript of TypeScript. What has no meaning at run time becomes
/// spaces. With `options.transform_types`, enums, namespaces, parameter
/// properties, `import x = ...` and `export = ...` are translated; without,
/// they are errors.
pub fn strip_types(source: &str, options: &ParseOptions) -> Result<Stripped, SyntaxError> {
    let options = ParseOptions {
        typescript: true,
        ..options.clone()
    };
    let is_moved = options.transform_types;
    let mut names = Names::new();
    let edits = run(
        source.as_bytes(),
        &mut names,
        &options,
        &[],
        |p: &mut Parser<'_>| {
            p.text.on = true;
            p.program()?;
            Ok(std::mem::take(&mut p.text))
        },
    )?;
    Ok(write(source, edits, is_moved))
}

fn count_lines(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count()
}

/// Spaces as wide as `c`, in UTF-8 as well as in UTF-16.
fn blank(out: &mut String, c: char) {
    out.push_str(match (c, c.len_utf8()) {
        ('\n' | '\r' | '\u{2028}' | '\u{2029}', _) => return out.push(c),
        (_, 1) => " ",
        (_, 2) => "\u{a0}",
        (_, 3) => "\u{2002}",
        _ => " \u{feff}",
    });
}

fn write(source: &str, edits: Edits, is_moved: bool) -> Stripped {
    let Edits {
        mut erased,
        mut semicolons,
        mut changes,
        ..
    } = edits;
    erased.sort_unstable();
    semicolons.sort_unstable();
    // Stable: what is added at one place stays in the order of its adding.
    changes.sort_by_key(|c| c.start);
    let mut out = String::with_capacity(source.len());
    let mut map = Mappings::default();
    let (mut changes, mut erased) = (
        changes.into_iter().peekable(),
        erased.into_iter().peekable(),
    );
    let (mut at, mut erased_to) = (0, 0);
    loop {
        while let Some(change) = changes.next_if(|c| c.start as usize <= at) {
            // One inside of another is gone with it.
            if (change.start as usize) < at {
                continue;
            }
            out.push_str(&change.text);
            let end = change.end as usize;
            let lines = count_lines(&source[at..end]).saturating_sub(count_lines(&change.text));
            (0..lines).for_each(|_| out.push('\n'));
            at = end;
        }
        if at >= source.len() {
            break;
        }
        while let Some((_, end)) = erased.next_if(|e| e.0 as usize <= at) {
            erased_to = erased_to.max(end as usize);
        }
        if is_moved {
            map.add(source, &out, at);
        }
        let next_change = changes.peek().map_or(source.len(), |c| c.start as usize);
        if at < erased_to {
            let end = erased_to.min(next_change);
            let mut rest = source[at..end].chars();
            if semicolons.binary_search(&(at as u32)).is_ok()
                && !matches!(out.trim_end().chars().next_back(), None | Some(';' | '{'))
            {
                rest.next();
                out.push(';');
            }
            rest.for_each(|c| blank(&mut out, c));
            at = end;
        } else {
            let next = erased
                .peek()
                .map_or(source.len(), |e| e.0 as usize)
                .min(next_change);
            out.push_str(&source[at..next]);
            at = next;
        }
    }
    if is_moved {
        map.add(source, &out, source.len());
    }
    Stripped {
        code: out,
        mappings: map.text,
    }
}

/// Writes the mappings of a source map. Lines are the same on both sides.
#[derive(Default)]
struct Mappings {
    text: String,
    /// What was seen last: bytes of the source and of the result, and the
    /// columns there in UTF-16 units.
    seen: [usize; 2],
    columns: [usize; 2],
    line: usize,
    /// The last segment: line and column of the source.
    last: (usize, usize),
    /// Column of the last segment on this line of the result.
    last_column: usize,
    has_segment: bool,
}
impl Mappings {
    /// Notes that `from` in the source is at the end of `out`.
    fn add(&mut self, source: &str, out: &str, from: usize) {
        let texts = [&source[self.seen[0]..from], &out[self.seen[1]..]];
        // What is copied has the same lines, each of which gets a segment.
        let lines = count_lines(texts[0]);
        for _ in 0..lines {
            self.text.push(';');
            self.line += 1;
            self.last_column = 0;
            self.has_segment = false;
            self.columns = [0, 0];
            self.segment();
        }
        for (column, text) in self.columns.iter_mut().zip(texts) {
            *column += text
                .rsplit('\n')
                .next()
                .unwrap_or("")
                .encode_utf16()
                .count();
        }
        self.seen = [from, out.len()];
        if from < source.len() {
            self.segment();
        }
    }
    fn segment(&mut self) {
        let [source, result] = self.columns;
        if self.has_segment {
            // Shifted by the same amount: it says nothing new.
            if self.last_column == result
                || result as i64 - self.last_column as i64 == source as i64 - self.last.1 as i64
            {
                return;
            }
            self.text.push(',');
        }
        self.number(result as i64 - self.last_column as i64);
        self.number(0);
        self.number(self.line as i64 - self.last.0 as i64);
        self.number(source as i64 - self.last.1 as i64);
        self.last = (self.line, source);
        self.last_column = result;
        self.has_segment = true;
    }
    /// A base64 VLQ.
    fn number(&mut self, n: i64) {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut rest = n.unsigned_abs() << 1 | u64::from(n < 0);
        loop {
            let digit = rest & 31;
            rest >>= 5;
            self.text
                .push(DIGITS[(digit | u64::from(rest > 0) << 5) as usize].into());
            if rest == 0 {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// What the parser notes

impl Parser<'_> {
    /// Whether what cannot be erased is translated here, and not in the tree.
    pub(super) fn rewrites(&self) -> bool {
        self.text.on && self.transform_types && !self.ambient
    }

    /// Notes that what was read from `start` on has no meaning at run time.
    #[inline]
    pub(super) fn erase(&mut self, start: u32) {
        if self.text.on && self.lx.prev_end > start {
            self.text.erased.push((start, self.lx.prev_end));
        }
    }
    /// The same for a whole statement or member of a class.
    pub(super) fn erase_statement(&mut self, start: u32) {
        self.erase(start);
        let continues = matches!(
            self.kind(),
            T::LParen
                | T::LBracket
                | T::TemplateHead
                | T::TemplateTail
                | T::Plus
                | T::Minus
                | T::Slash
                | T::SlashEq
                | T::Star
        );
        if self.text.on && continues {
            self.text.semicolons.push(start);
        }
    }
    /// The same for `as T`, which ends the statement where the operand would
    /// be called.
    pub(super) fn erase_as(&mut self, start: u32) {
        self.erase(start);
        let tok = self.tok();
        let continues = matches!(
            tok.kind,
            T::LParen | T::LBracket | T::TemplateHead | T::TemplateTail
        );
        if self.text.on && continues && tok.newline() {
            self.text.semicolons.push(start);
        }
    }
    /// `bump` for a token that is only TypeScript.
    pub(super) fn bump_erased(&mut self) -> Res<()> {
        let start = self.start();
        self.bump()?;
        self.erase(start);
        Ok(())
    }

    fn change(&mut self, start: u32, end: u32, text: impl Into<String>) {
        self.text.changes.push(Change {
            start,
            end,
            text: text.into(),
        });
    }
    /// Adds text after the last token.
    fn append(&mut self, text: impl Into<String>) {
        let at = self.lx.prev_end;
        self.change(at, at, text);
    }
    fn slice(&self, start: u32, end: u32) -> &str {
        std::str::from_utf8(&self.lx.src[start as usize..end as usize]).unwrap_or("")
    }
    fn has_newline(&self, start: u32, end: u32) -> bool {
        count_lines(self.slice(start, end)) > 0
    }

    /// The type parameters of an arrow function, from `start` to the
    /// parenthesis here, are erased. Without them there may be no line break
    /// between `async` or `return` and the parenthesis.
    pub(super) fn join_arrow_head(&mut self, start: u32) {
        let paren = self.start();
        if self.text.on && self.has_newline(start, paren) {
            self.change(start, start + 1, "(");
            self.change(paren, paren + 1, " ");
        }
    }
    /// The same for the return type, from after the parenthesis that ends at
    /// `end` to the arrow here.
    pub(super) fn join_arrow_tail(&mut self, end: u32) {
        if self.text.on && self.has_newline(end, self.lx.prev_end) {
            self.change(end - 1, end, " ");
            self.append(")");
        }
    }

    /// `<T>x`, from `start` to here, becomes `(x)`: without the parentheses an
    /// object could turn into a block.
    pub(super) fn rewrite_assertion(&mut self, start: u32) {
        if self.rewrites() {
            self.change(start, start + 1, "(");
            self.append(")");
        }
    }

    /// `import x = ...`: it becomes `const x = ...`.
    pub(super) fn rewrite_import_equals(&mut self, start: u32) {
        self.change(start, start + "import".len() as u32, "const ");
    }
    /// `export =`, which begins at `start` and has just been read.
    pub(super) fn rewrite_export_equals(&mut self, start: u32) {
        let end = self.lx.prev_end;
        self.change(start, end, "module.exports =");
    }

    /// Writes the assignments of parameter properties into the constructor,
    /// whose body begins at `body_start`, and declares the fields.
    pub(super) fn rewrite_param_properties(
        &mut self,
        properties: &[(Name, Span)],
        body: &[Stmt],
        body_start: u32,
    ) {
        if !self.rewrites() {
            return;
        }
        let names: Vec<String> = properties
            .iter()
            .map(|p| self.lx.names.display(p.0).to_string())
            .collect();
        let fields: String = names.iter().map(|name| format!(" {name};")).collect();
        let class_start = self.text.class_start;
        self.change(class_start, class_start, fields);
        let assignments: String = names
            .iter()
            .map(|name| format!(" this.{name} = {name};"))
            .collect();
        // The same place as in the tree.
        let at = super::function::param_properties_at(body);
        match at.checked_sub(1).map(|i| body[i].span.end) {
            Some(end) => self.change(end, end, format!(";{assignments}")),
            None => self.change(body_start + 1, body_start + 1, assignments),
        }
    }

    // -- enums ------------------------------------------------------------------

    /// Whether the declaration at `start` has an `export`. In a namespace, or
    /// if `is_repeated`, that word goes: a module exports a name once.
    fn take_export(&mut self, start: u32, is_repeated: bool) -> bool {
        let (export, next) = self.text.export;
        let is_exported = next == start && next > export;
        if is_exported && (is_repeated || self.text.namespace.is_some()) {
            self.change(export, export + "export".len() as u32, "      ");
        }
        is_exported
    }

    /// The head of an enum, from `start` to after its brace.
    pub(super) fn rewrite_enum_head(&mut self, start: u32, name: &str, is_repeated: bool) -> bool {
        let is_exported = self.take_export(start, is_repeated);
        let end = self.lx.prev_end;
        // The word `var` begins a statement of its own; a parenthesis may not.
        let binding = if is_repeated {
            ";("
        } else {
            &format!("var {name} = /*#__PURE__*/ ")
        };
        self.change(start, end, format!("{binding}function({name}) {{"));
        is_exported
    }
    /// The last brace, which has just been read.
    pub(super) fn rewrite_enum_end(&mut self, name: &str, is_repeated: bool, is_exported: bool) {
        let end = self.lx.prev_end;
        let close = if is_repeated {
            format!("}})({name});")
        } else {
            format!("return {name};}}({name} || {{}});")
        };
        let export = match &self.text.namespace {
            Some(namespace) if is_exported => format!(" {namespace}.{name} = {name};"),
            _ => String::new(),
        };
        self.change(end - 1, end, close + &export);
    }

    // -- namespaces -------------------------------------------------------------

    /// `namespace A.B { ... }` with something in it, from `start`, before the
    /// brace.
    pub(super) fn rewrite_namespace(&mut self, start: u32, path: &[Name]) -> Res<()> {
        let names: Vec<String> = path
            .iter()
            .map(|&n| self.lx.names.display(n).to_string())
            .collect();
        let is_repeated = self.scopes.declares(path[0]);
        let is_exported = self.take_export(start, is_repeated);
        if !is_repeated {
            self.declare(path[0], super::scope::DeclKind::Var, start)?;
        }
        self.expect(T::LBrace)?;
        let mut head = String::new();
        for (i, name) in names.iter().enumerate() {
            if i > 0 || !is_repeated {
                head.push_str(&format!("var {name}"));
            }
            head.push_str("; ");
            head.push_str(&format!("(function({name}) {{ "));
        }
        let end = self.lx.prev_end;
        self.change(start, end, head);
        let outer = self.text.namespace.replace(names[names.len() - 1].clone());
        self.scopes.push(true);
        while !self.at(T::RBrace) {
            if self.at(T::Export) {
                self.namespace_export()?;
            } else {
                self.statement(super::stmt::Position::Top)?;
            }
        }
        self.pop_scope()?;
        self.bump()?;
        self.text.namespace = outer;
        let mut close = String::new();
        for (i, name) in names.iter().enumerate().rev() {
            // Where the object is kept: in the namespace around, or here.
            let holder = match i.checked_sub(1) {
                Some(i) => Some(&names[i]),
                None => self.text.namespace.as_ref().filter(|_| is_exported),
            };
            close.push_str(&match holder {
                Some(holder) => {
                    format!("}})({name} = {holder}.{name} || ({holder}.{name} = {{}}));")
                }
                None => format!("}})({name} || ({name} = {{}}));"),
            });
        }
        let end = self.lx.prev_end;
        self.change(end - 1, end, close);
        Ok(())
    }

    /// `export` in a namespace: what it declares stays, and is put on the
    /// namespace too.
    fn namespace_export(&mut self) -> Res<()> {
        let start = self.start();
        self.bump()?;
        let declaration = self.start();
        self.text.export = (start, declaration);
        if self.at(T::Import) {
            let name = self.lx.peek().name;
            self.change(start, start + "export".len() as u32, "      ");
            self.import(super::stmt::Position::Top)?;
            let name = self.lx.names.display(name).to_string();
            return self.export_to_namespace(&[(name, false)]);
        }
        let stmt = self.statement(super::stmt::Position::Top)?;
        let mut names = Vec::new();
        match &stmt.kind {
            // Types only.
            StmtKind::Empty => {
                self.erase_statement(start);
                return Ok(());
            }
            // Both have done it.
            StmtKind::TsEnum(_) | StmtKind::Block(_) => return Ok(()),
            StmtKind::Var(decl) => {
                let changes = matches!(decl.kind, VarKind::Var | VarKind::Let);
                for (name, _) in Self::names_of(decl) {
                    names.push((self.lx.names.display(name).to_string(), changes));
                }
            }
            StmtKind::Function(function) => {
                names.extend(
                    function
                        .name
                        .map(|n| (self.lx.names.display(n).to_string(), false)),
                );
            }
            StmtKind::Class(class) => {
                names.extend(
                    class
                        .name
                        .map(|n| (self.lx.names.display(n).to_string(), false)),
                );
            }
            _ => return self.unexpected(),
        }
        self.change(start, start + "export".len() as u32, "      ");
        self.export_to_namespace(&names)
    }

    /// `names` come with whether the variable may change later.
    fn export_to_namespace(&mut self, names: &[(String, bool)]) -> Res<()> {
        let Some(namespace) = self.text.namespace.clone() else {
            return Ok(());
        };
        let mut text = String::from(";");
        for (name, changes) in names {
            if *changes {
                // One variable, whichever way it is changed.
                let value = if name == "value" { "v" } else { "value" };
                text.push_str(&format!(
                    " Object.defineProperty({namespace}, \"{name}\", {{ enumerable: true, \
                     configurable: true, get() {{ return {name}; }}, \
                     set({value}) {{ {name} = {value}; }} }});"
                ));
            } else {
                text.push_str(&format!(" {namespace}.{name} = {name};"));
            }
        }
        self.append(text);
        Ok(())
    }
}

/// Writes the members of an enum, one after the other.
pub(super) struct EnumWriter {
    name: String,
    /// The member before, as text in quotes, and its value if that is known.
    previous: Option<(String, Option<f64>)>,
}
impl EnumWriter {
    pub fn new(name: &str) -> EnumWriter {
        EnumWriter {
            name: name.to_string(),
            previous: None,
        }
    }

    /// A member whose name is from `start` to `key_end`, with its value at
    /// `init`. The comma after it has been read.
    pub fn member(
        &mut self,
        p: &mut Parser<'_>,
        (start, key_end): (u32, u32),
        can_be_variable: bool,
        init: Option<(&Expr, u32)>,
    ) {
        let name = &self.name;
        let source = p.slice(start, key_end).to_string();
        let source = source.trim_start_matches('[').trim_end_matches(']').trim();
        let key = if source.starts_with(['"', '\'', '`']) {
            source.to_string()
        } else {
            format!("\"{source}\"")
        };
        // Later members refer to this one by its bare name.
        let is_variable = can_be_variable && !key.contains(&format!("\"{name}\""));
        let (place, declaration) = if is_variable {
            (source.to_string(), format!("const {source} = "))
        } else {
            (format!("{name}[{key}]"), format!("{name}[{key}] = "))
        };
        let store = if is_variable {
            format!(" {name}[{key}] = {source};")
        } else {
            String::new()
        };
        let reverse = format!(" {name}[{place}] = {key};");
        let end = p.lx.prev_end;
        let Some((init, init_end)) = init else {
            let (value, known) = match &self.previous {
                None => ("0".to_string(), Some(0.0)),
                Some((_, Some(n))) => ((n + 1.0).to_string(), Some(n + 1.0)),
                Some((previous, None)) => (format!("{name}[{previous}] + 1"), None),
            };
            p.change(start, end, format!("{declaration}{value};{store}{reverse}"));
            self.previous = Some((key, known));
            return;
        };
        p.change(start, init.span.start, declaration);
        let known = match init.kind {
            ExprKind::Number(n) => Some(n),
            _ => None,
        };
        // Names lead back from numbers only.
        let reverse = match init.kind {
            ExprKind::String(_) => String::new(),
            ExprKind::Number(_) => reverse,
            _ => format!(" if (typeof {place} !== \"string\"){reverse}"),
        };
        p.change(init_end, end, format!(";{store}{reverse}"));
        self.previous = Some((key, known));
    }
}
