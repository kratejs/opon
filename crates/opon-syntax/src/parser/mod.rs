//! The parser: recursive descent, with precedence climbing for binary
//! operators.
//!
//! Parenthesised expressions, literals and arrow heads share a prefix. They
//! are read once as expressions and converted to patterns when `=>` or `=`
//! follows, so plain JavaScript never backtracks.

mod class;
mod expr;
mod function;
mod module;
mod pattern;
mod rewrite;
pub(crate) mod scope;
mod stmt;
mod ts;

use crate::ast::*;
use crate::error::{ErrorKind, SyntaxError};
use crate::late::{self, Body, FindEscapes};
use crate::lexer::{Lexer, LexerState, Res, error};
use crate::names::{FxBuild, Name, Names, known};
use crate::token::{LEGACY_OCTAL, T, Tok};
pub use rewrite::{Stripped, strip_types};
use scope::{ClassScope, Scopes};
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub struct ParseOptions {
    pub kind: SourceKind,
    /// Accept TypeScript and erase its types.
    pub typescript: bool,
    /// Also accept the TypeScript syntax that has run-time meaning: enums and
    /// parameter properties.
    pub transform_types: bool,
    /// Start in strict mode, as eval inside strict code does.
    pub strict: bool,
    /// Allow `await` at the top level of a script, which is then async.
    pub top_level_await: bool,
    /// Set when the source is the argument of a direct eval.
    pub eval: Option<EvalContext>,
    /// Annex B `<!--` and `-->` comments. Modules never have them.
    pub allow_html_comments: bool,
    /// Leave out the bodies of functions, with the help of this: see `late`.
    pub defer: Option<FindEscapes>,
    /// The most levels of nested syntax to accept.
    pub max_depth: u32,
    /// The most native stack, in bytes, to use on the calling thread. Source
    /// text within `max_depth` that needs more, which is rare, is parsed on a
    /// short-lived thread with a larger stack.
    pub max_stack: usize,
}

impl Default for ParseOptions {
    fn default() -> ParseOptions {
        ParseOptions {
            kind: SourceKind::Script,
            typescript: false,
            transform_types: false,
            strict: false,
            top_level_await: false,
            eval: None,
            allow_html_comments: true,
            defer: None,
            max_depth: 5_000,
            // Half of what a Rust thread gets by default.
            max_stack: 1 << 20,
        }
    }
}

/// What the code around a direct eval allows inside it.
#[derive(Clone, Debug, Default)]
pub struct EvalContext {
    /// `new.target` is allowed.
    pub in_function: bool,
    /// `super.x` is allowed.
    pub in_method: bool,
    /// `super()` is allowed.
    pub in_derived_constructor: bool,
    /// `arguments` is an error.
    pub in_class_field_init: bool,
    /// Private names of the enclosing classes, without `#`.
    pub private_names: Vec<Name>,
}

/// Parses a script or module.
pub fn parse(
    source: &str,
    names: &mut Names,
    options: &ParseOptions,
) -> Result<Program, SyntaxError> {
    parse_wtf8(source.as_bytes(), names, options)
}

/// Parses source text that may hold lone surrogates. `source` must be
/// well-formed WTF-8: surrogate pairs are joined into one scalar.
pub fn parse_wtf8(
    source: &[u8],
    names: &mut Names,
    options: &ParseOptions,
) -> Result<Program, SyntaxError> {
    run(source, names, options, &[], |p| p.program())
}

/// How to get back to a function whose body was left out.
#[derive(Clone, Copy, Debug)]
pub struct Resume {
    /// The parameters, or an arrow function itself.
    at: u32,
    start: u32,
    name: Option<Name>,
    /// Of a function expression.
    is_expression: bool,
    kind: FnKind,
    is_async: bool,
    is_generator: bool,
    /// Around the function.
    cx: Context,
}

/// Parses a function whose body was left out of `source` before. `bodies` are
/// all that were, in order, and `options` those of that time. `None` if that
/// takes more stack than `options` allow: this makes no thread of its own.
pub fn parse_late(
    source: &[u8],
    names: &mut Names,
    options: &ParseOptions,
    bodies: &[Body],
    resume: &Resume,
) -> Result<Option<Box<Function>>, SyntaxError> {
    let (result, out_of_stack) = attempt(source, names, options, bodies, options.max_stack, |p| {
        p.late_function(resume)
    });
    if out_of_stack {
        return Ok(None);
    }
    result.map(Some)
}
impl Resume {
    /// Whether the function is an expression, whose name is only for itself.
    pub fn is_expression(&self) -> bool {
        self.is_expression
    }
}

/// Native stack for one level of nesting, generously, whether for parsing (up
/// to 5,600 bytes), compiling (5,300) or dropping (350). Functions and classes
/// take the most. Unoptimised frames are far larger.
const STACK_PER_LEVEL: usize = if cfg!(debug_assertions) {
    64 << 10
} else {
    8 << 10
};

/// Runs a parse on this thread. Also returns whether it took too much stack.
fn attempt<V>(
    source: &[u8],
    names: &mut Names,
    options: &ParseOptions,
    bodies: &[Body],
    max_stack: usize,
    f: impl Fn(&mut Parser<'_>) -> Res<V>,
) -> (Result<V, SyntaxError>, bool) {
    let mut parser = match Parser::new(source, names, options, bodies, max_stack) {
        Ok(parser) => parser,
        Err(e) => return (Err(*e), false),
    };
    let result = f(&mut parser);
    // Closes what is open, which leaves nothing in the lists.
    parser.scopes.truncate(0);
    parser.scopes.trusted = false;
    parser.lx.names.scopes = std::mem::take(&mut parser.scopes);
    // A speculative parse may have hidden that a limit was reached.
    let result = match parser.limit {
        Limit::None => result,
        _ => error("Source text is nested too deeply", parser.tok().span()),
    };
    (result.map_err(|e| *e), parser.limit == Limit::Stack)
}

/// Native stack that is enough for a program of this depth.
pub fn stack_for(depth: u32) -> usize {
    (depth as usize + 10).saturating_mul(STACK_PER_LEVEL)
}

/// Does something that recurses through a program of this depth, on this
/// thread if `left` bytes of native stack are enough for that, and otherwise on
/// a short-lived one. `None` if there can be no such thread.
pub fn with_stack_for<R: Send>(
    depth: u32,
    left: usize,
    work: impl FnOnce() -> R + Send,
) -> Option<R> {
    let need = stack_for(depth);
    // WebAssembly has no threads, and its own way to fail.
    if need <= left || cfg!(target_family = "wasm") {
        return Some(work());
    }
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(need + (64 << 10));
        let thread = thread.spawn_scoped(scope, work).ok()?;
        match thread.join() {
            Ok(result) => Some(result),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// Runs a parse on this thread, or again on one with enough stack for
/// `max_depth` levels if this one's is too small.
fn run<V: Send>(
    source: &[u8],
    names: &mut Names,
    options: &ParseOptions,
    bodies: &[Body],
    f: impl Fn(&mut Parser<'_>) -> Res<V> + Sync,
) -> Result<V, SyntaxError> {
    let attempt =
        |names: &mut Names, max_stack| attempt(source, names, options, bodies, max_stack, &f);
    let (result, out_of_stack) = attempt(names, options.max_stack);
    if !out_of_stack {
        return result;
    }
    let size = (options.max_depth as usize + 100)
        .saturating_mul(STACK_PER_LEVEL)
        .min(1 << 30);
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(size)
            .spawn_scoped(scope, || attempt(names, size - (size >> 4)).0)
            .ok()
            .and_then(|thread| thread.join().ok())
            // Without threads the first result stands.
            .unwrap_or(result)
    })
}

/// The result of [`parse_function`].
#[derive(Debug)]
pub struct DynamicFunction {
    pub function: Box<Function>,
    /// The assembled source text (WTF-8), which all spans index.
    pub source: Vec<u8>,
    pub regexps: Vec<RegExpLiteral>,
    /// As `Program::depth`.
    pub depth: u32,
}

/// Parses the arguments of the `Function` constructor and its async and
/// generator variants, as CreateDynamicFunction does: the parameters and the
/// body must each parse alone, so neither can close the other early.
/// `params` is the parameter arguments joined with commas.
pub fn parse_function(
    params: &str,
    body: &str,
    is_async: bool,
    is_generator: bool,
    names: &mut Names,
    options: &ParseOptions,
) -> Result<DynamicFunction, SyntaxError> {
    let (params, body) = (params.as_bytes(), body.as_bytes());
    parse_function_wtf8(params, body, is_async, is_generator, names, options)
}

/// [`parse_function`] for text that may hold lone surrogates.
pub fn parse_function_wtf8(
    params: &[u8],
    body: &[u8],
    is_async: bool,
    is_generator: bool,
    names: &mut Names,
    options: &ParseOptions,
) -> Result<DynamicFunction, SyntaxError> {
    // The function is created in the global scope and is always sloppy at
    // first, whatever the caller is.
    let options = ParseOptions {
        kind: SourceKind::Script,
        strict: false,
        eval: None,
        ..options.clone()
    };
    let body = [b"\n", body, b"\n"].concat();
    type Check = fn(&mut Parser<'_>) -> Res<()>;
    let (check_params, check_body): (Check, Check) = match (is_async, is_generator) {
        (false, false) => (
            |p| p.lone_params(false, false),
            |p| p.lone_body(false, false),
        ),
        (false, true) => (|p| p.lone_params(false, true), |p| p.lone_body(false, true)),
        (true, false) => (|p| p.lone_params(true, false), |p| p.lone_body(true, false)),
        (true, true) => (|p| p.lone_params(true, true), |p| p.lone_body(true, true)),
    };
    let head = [
        if is_async { &b"async "[..] } else { b"" },
        b"function",
        if is_generator { b"*" } else { b"" },
        b" anonymous(",
        params,
        b"\n) ",
    ]
    .concat();
    let source = [&head[..], b"{", &body, b"}"].concat();
    let whole = run(&source, names, &options, &[], |p| {
        let (function, regexps) = p.lone_function()?;
        Ok((function, regexps, p.deepest))
    });
    // If the body is where it was put, no token or comment goes from one part
    // into the other, and each is sound by itself. Otherwise, and for the right
    // error, they have to be read alone.
    let body_span = Span::new(head.len() as u32, source.len() as u32);
    if !matches!(&whole, Ok((function, ..)) if function.body_span == body_span) {
        run(params, names, &options, &[], check_params)?;
        run(&body, names, &options, &[], check_body)?;
    }
    let (function, regexps, depth) = whole?;
    Ok(DynamicFunction {
        function,
        source,
        regexps,
        depth,
    })
}

/// Grammar parameters and other facts about the code being parsed. Saved and
/// replaced as a whole at function boundaries.
#[derive(Clone, Copy, Debug, Default)]
struct Context {
    strict: bool,
    /// `await` is an operator.
    is_async: bool,
    /// `yield` is an operator.
    is_generator: bool,
    /// Inside formal parameters, where both operators are errors.
    in_params: bool,
    /// A bare `in` is an operator: false in the head of a `for`.
    allow_in: bool,
    allow_return: bool,
    allow_new_target: bool,
    allow_super_property: bool,
    allow_super_call: bool,
    /// In a field initialiser or static block.
    no_arguments: bool,
    /// Directly in a static block, where `await` is not even a name.
    in_static_block: bool,
    /// At the top level of a module.
    top_level_await: bool,
    in_loop: bool,
    in_switch: bool,
    /// Labels before this index belong to an enclosing function.
    first_label: u32,
    /// After `extends` in a type, where `?` belongs to the type around.
    no_conditional_types: bool,
}

/// Errors that depend on whether an expression turns out to be a pattern.
#[derive(Clone, Copy, Default)]
struct Cover {
    /// Valid only in a pattern: `{a = 1}`, or a repeated `__proto__`.
    pattern_only: Option<(Span, &'static str)>,
    /// `yield` or `await` expressions, which arrow parameters must not hold.
    operator: Option<Span>,
    /// The identifier `await`, which async arrow parameters must not hold.
    await_name: Option<Span>,
}

/// The limit that nesting has reached, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Limit {
    None,
    Depth,
    Stack,
}

struct Label {
    name: Name,
    is_loop: bool,
}

struct Parser<'a> {
    lx: Lexer<'a>,
    cx: Context,
    flags: FnFlags,
    cover: Cover,
    scopes: Scopes,
    labels: Vec<Label>,
    classes: Vec<ClassScope>,
    private_refs: Vec<(Name, Span)>,
    outer_private_names: Vec<Name>,
    /// Array and object literals with a comma after a spread, by start: an
    /// error if they become patterns.
    spread_commas: HashSet<u32, FxBuild>,
    regexps: Vec<RegExpLiteral>,
    /// Lists under construction. Each list is moved to a vector of its exact
    /// size when it ends: most are short, and a growing vector would reserve
    /// four times what they need.
    stmt_stack: Vec<Stmt>,
    arg_stack: Vec<Argument>,
    param_stack: Vec<PatternElement>,
    module: ModuleInfo,
    exports: module::Exports,
    has_top_level_await: bool,
    kind: SourceKind,
    ts: bool,
    transform_types: bool,
    /// Inside `declare ...`: nothing parsed here has an effect.
    ambient: bool,
    /// Set just before parsing `a` in `x ? a : b`, where `(a): b => c` is an
    /// arrow function only if another `:` follows it.
    in_conditional: bool,
    /// Speculative parses that failed, so that none is tried twice.
    ts_failed: HashSet<u32, FxBuild>,
    /// What `strip_types` writes differently.
    text: rewrite::Edits,
    /// Parameter properties of the constructor being parsed.
    param_properties: Vec<(Name, Span)>,
    depth: u32,
    /// The most that `depth` has been.
    deepest: u32,
    max_depth: u32,
    stack_base: usize,
    max_stack: usize,
    limit: Limit,
    defer: Option<FindEscapes>,
    /// Bodies that need not be read.
    bodies: &'a [Body],
    /// Those left out now.
    left_out: Vec<Body>,
    /// Where the function that `late_function` is to read starts.
    wanted: u32,
}

/// Everything a speculative parse can change.
struct Snapshot {
    lexer: LexerState,
    cx: Context,
    flags: FnFlags,
    cover: Cover,
    scopes: usize,
    labels: usize,
    classes: usize,
    private_refs: usize,
    regexps: usize,
    stacks: [usize; 3],
    depth: u32,
    deepest: u32,
    ambient: bool,
    text: rewrite::Mark,
}

#[inline(always)]
fn stack_pointer() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

impl<'a> Parser<'a> {
    fn new(
        source: &'a [u8],
        names: &'a mut Names,
        options: &ParseOptions,
        bodies: &'a [Body],
        max_stack: usize,
    ) -> Res<Parser<'a>> {
        if source.len() >= u32::MAX as usize {
            return error("Source text is too long", Span::default());
        }
        let is_module = options.kind == SourceKind::Module;
        let html_comments = options.allow_html_comments && !is_module;
        let eval = options.eval.clone().unwrap_or_default();
        Ok(Parser {
            scopes: std::mem::take(&mut names.scopes),
            lx: Lexer::new(source, names, html_comments),
            cx: Context {
                strict: options.strict || is_module,
                is_async: is_module || options.top_level_await,
                top_level_await: is_module || options.top_level_await,
                allow_in: true,
                allow_new_target: eval.in_function,
                allow_super_property: eval.in_method,
                allow_super_call: eval.in_derived_constructor,
                no_arguments: eval.in_class_field_init,
                ..Context::default()
            },
            flags: FnFlags::default(),
            cover: Cover::default(),
            labels: Vec::new(),
            classes: Vec::new(),
            private_refs: Vec::new(),
            outer_private_names: eval.private_names,
            spread_commas: HashSet::default(),
            regexps: Vec::new(),
            stmt_stack: Vec::new(),
            arg_stack: Vec::new(),
            param_stack: Vec::new(),
            module: ModuleInfo::default(),
            exports: module::Exports::default(),
            has_top_level_await: false,
            kind: options.kind,
            ts: options.typescript || options.transform_types,
            transform_types: options.transform_types,
            ambient: false,
            in_conditional: false,
            ts_failed: HashSet::default(),
            text: rewrite::Edits::default(),
            param_properties: Vec::new(),
            depth: 0,
            deepest: 0,
            max_depth: options.max_depth,
            stack_base: stack_pointer(),
            max_stack,
            limit: Limit::None,
            defer: options
                .defer
                .filter(|_| late::is_long_program(source.len())),
            bodies,
            left_out: Vec::new(),
            wanted: u32::MAX,
        })
    }

    fn program(&mut self) -> Res<Program> {
        self.lx.skip_hashbang();
        self.lx.next()?;
        self.scopes.push(true);
        let mut body = Vec::new();
        self.directives(&mut body, true)?;
        while !self.at(T::Eof) {
            body.push(self.statement(stmt::Position::Top)?);
        }
        self.resolve_exports()?;
        self.pop_scope()?;
        Ok(Program {
            kind: self.kind,
            strict: self.cx.strict,
            body,
            has_top_level_await: self.has_top_level_await,
            module: std::mem::take(&mut self.module),
            flags: self.flags,
            regexps: std::mem::take(&mut self.regexps),
            depth: self.deepest,
            span: Span::new(0, self.lx.src.len() as u32),
            typescript: self.ts,
            transform_types: self.transform_types,
            left_out: {
                self.left_out.sort_unstable_by_key(|body| body.start);
                // Speculative parses may have read some twice.
                self.left_out.dedup_by_key(|body| body.start);
                std::mem::take(&mut self.left_out).into()
            },
        })
    }

    // -- tokens -------------------------------------------------------------

    #[inline]
    fn tok(&self) -> Tok {
        self.lx.tok
    }

    #[inline]
    fn kind(&self) -> T {
        self.lx.tok.kind
    }

    #[inline]
    fn at(&self, kind: T) -> bool {
        self.lx.tok.kind == kind
    }

    /// At the contextual keyword `name`.
    #[inline]
    fn at_word(&self, name: Name) -> bool {
        self.lx.tok.is(name)
    }

    #[inline]
    fn start(&self) -> u32 {
        self.lx.tok.start
    }

    /// From `start` to the end of the last consumed token.
    #[inline]
    fn span_from(&self, start: u32) -> Span {
        Span::new(start, self.lx.prev_end)
    }

    #[inline]
    fn bump(&mut self) -> Res<()> {
        self.lx.advance()
    }

    #[inline]
    fn eat(&mut self, kind: T) -> Res<bool> {
        if self.at(kind) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn eat_word(&mut self, name: Name) -> Res<bool> {
        if self.at_word(name) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    #[inline]
    fn expect(&mut self, kind: T) -> Res<()> {
        if self.at(kind) {
            return self.bump();
        }
        self.unexpected()
    }

    #[cold]
    #[inline(never)]
    fn unexpected<V>(&self) -> Res<V> {
        self.unexpected_token(self.tok())
    }

    #[cold]
    #[inline(never)]
    fn unexpected_token<V>(&self, tok: Tok) -> Res<V> {
        let text = &self.lx.src[tok.start as usize..tok.end.max(tok.start) as usize];
        let text = String::from_utf8_lossy(text);
        let message = match tok.kind {
            T::Eof => "Unexpected end of input".into(),
            T::Number | T::BigInt => "Unexpected number".into(),
            T::String => "Unexpected string".into(),
            T::TemplateHead | T::TemplateTail => "Unexpected template string".into(),
            T::Ident => format!("Unexpected identifier '{text}'"),
            T::EscapedKeyword => "Keyword must not contain escaped characters".into(),
            _ => format!("Unexpected token '{text}'"),
        };
        error(message, tok.span())
    }

    /// Consumes a semicolon, or inserts one where the grammar allows.
    #[inline]
    fn semicolon(&mut self) -> Res<()> {
        if self.at(T::Semi) {
            return self.bump();
        }
        if self.ends_statement() {
            return Ok(());
        }
        self.unexpected()
    }

    #[inline]
    fn ends_statement(&self) -> bool {
        matches!(self.kind(), T::Semi | T::RBrace | T::Eof) || self.tok().newline()
    }

    /// Reports legacy octal escapes and numbers in strict code. Checked when
    /// the literal is used, since the lexer runs ahead of `"use strict"`.
    #[inline]
    fn check_octal(&self, tok: Tok) -> Res<()> {
        if tok.flags & LEGACY_OCTAL != 0 && self.cx.strict {
            let message = if tok.kind == T::String {
                "Octal escape sequences are not allowed in strict mode."
            } else {
                "Octal literals are not allowed in strict mode."
            };
            return error(message, tok.span());
        }
        Ok(())
    }

    // -- recursion and speculation ------------------------------------------

    #[inline]
    fn enter(&mut self) -> Res<()> {
        self.depth += 1;
        self.deepest = self.deepest.max(self.depth);
        if self.depth > self.max_depth || self.stack_base.abs_diff(stack_pointer()) > self.max_stack
        {
            return self.reached_limit();
        }
        Ok(())
    }

    #[cold]
    fn reached_limit(&mut self) -> Res<()> {
        if self.limit == Limit::None {
            self.limit = if self.depth > self.max_depth {
                Limit::Depth
            } else {
                Limit::Stack
            };
        }
        error("Source text is nested too deeply", self.tok().span())
    }

    #[inline]
    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            lexer: self.lx.save(),
            cx: self.cx,
            flags: self.flags,
            cover: self.cover,
            scopes: self.scopes.depth(),
            labels: self.labels.len(),
            classes: self.classes.len(),
            private_refs: self.private_refs.len(),
            regexps: self.regexps.len(),
            stacks: [
                self.stmt_stack.len(),
                self.arg_stack.len(),
                self.param_stack.len(),
            ],
            depth: self.depth,
            deepest: self.deepest,
            ambient: self.ambient,
            text: self.text.mark(),
        }
    }

    fn restore(&mut self, to: Snapshot) {
        self.lx.restore(to.lexer);
        self.discard_effects(to);
    }

    /// Undoes everything since the snapshot except moving through the source.
    fn discard_effects(&mut self, to: Snapshot) {
        self.text.truncate(to.text);
        self.cx = to.cx;
        self.flags = to.flags;
        self.cover = to.cover;
        self.scopes.truncate(to.scopes);
        self.labels.truncate(to.labels);
        self.classes.truncate(to.classes);
        self.private_refs.truncate(to.private_refs);
        self.regexps.truncate(to.regexps);
        self.stmt_stack.truncate(to.stacks[0]);
        self.arg_stack.truncate(to.stacks[1]);
        self.param_stack.truncate(to.stacks[2]);
        self.depth = to.depth;
        self.deepest = self.deepest.max(to.deepest);
        self.ambient = to.ambient;
    }

    /// Runs `f` with `in` allowed as an operator, as inside any brackets.
    #[inline]
    fn allowing_in<V>(&mut self, f: impl FnOnce(&mut Self) -> Res<V>) -> Res<V> {
        let outer = std::mem::replace(&mut self.cx.allow_in, true);
        let result = f(self)?;
        self.cx.allow_in = outer;
        Ok(result)
    }

    // -- names --------------------------------------------------------------

    /// Checks an identifier used as a reference, binding or label against the
    /// words that only some contexts reserve.
    fn check_word(&mut self, tok: Tok) -> Res<()> {
        let name = tok.name;
        if name.0 as usize >= crate::names::KNOWN_COUNT {
            return Ok(());
        }
        let reserved = match name {
            known::yield_ => self.cx.strict || self.cx.is_generator,
            known::await_ => {
                if self.cover.await_name.is_none() {
                    self.cover.await_name = Some(tok.span());
                }
                self.cx.is_async || self.cx.in_static_block || self.kind == SourceKind::Module
            }
            _ => self.cx.strict && is_strict_reserved(name),
        };
        if reserved {
            return self.reserved_word(tok);
        }
        Ok(())
    }

    #[cold]
    fn reserved_word(&self, tok: Tok) -> Res<()> {
        if tok.name == known::await_ {
            return error(
                "await is only valid in async functions and the top level bodies of modules",
                tok.span(),
            );
        }
        error("Unexpected strict mode reserved word", tok.span())
    }

    /// Checks the name of a binding: `check_word`, and in strict code not
    /// `eval` or `arguments`.
    fn check_binding(&mut self, tok: Tok) -> Res<()> {
        self.check_word(tok)?;
        self.check_eval_arguments(tok.name, tok.span())
    }

    fn check_eval_arguments(&self, name: Name, span: Span) -> Res<()> {
        if self.cx.strict && matches!(name, known::eval | known::arguments) {
            return error("Unexpected eval or arguments in strict mode", span);
        }
        Ok(())
    }
}

/// Reserved in strict code, besides `yield`.
fn is_strict_reserved(name: Name) -> bool {
    matches!(
        name,
        known::let_
            | known::static_
            | known::implements
            | known::interface
            | known::package
            | known::private
            | known::protected
            | known::public
    )
}

/// An error for TypeScript that cannot be erased, in Node's words.
#[cold]
fn unsupported<V>(what: &str, span: Span) -> Res<V> {
    unsupported_message(
        format!("TypeScript {what} is not supported in strip-only mode"),
        span,
    )
}

#[cold]
fn unsupported_message<V>(message: impl Into<String>, span: Span) -> Res<V> {
    Err(Box::new(SyntaxError {
        message: message.into(),
        span,
        kind: ErrorKind::UnsupportedTypeScript,
    }))
}
