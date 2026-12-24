//! Functions: parameters, bodies, directives and their early errors.

use super::scope::DeclKind;
use super::stmt::Position;
use super::{Context, Cover, Parser, Resume, unsupported};
use crate::ast::*;
use crate::late::{self, Body, Escapes, Late};
use crate::lexer::{Res, error};
use crate::names::{Name, known};
use crate::token::{T, Tok};
use std::sync::Arc;

const DUPLICATE_PARAM: &str = "Duplicate parameter name not allowed in this context";

impl Params {
    pub(super) fn new(items: Vec<PatternElement>, rest: Option<Box<Pattern>>) -> Params {
        let is_simple = |e: &PatternElement| {
            e.default.is_none() && matches!(e.target.kind, PatternKind::Ident(_))
        };
        Params {
            simple: rest.is_none() && items.iter().all(is_simple),
            length: items.iter().take_while(|e| e.default.is_none()).count() as u32,
            items,
            rest,
        }
    }
}

/// State of the code around a function, put back when it ends.
pub(super) struct Outer {
    cx: Context,
    flags: FnFlags,
    cover: Cover,
}

impl<'a> Parser<'a> {
    /// Starts a non-arrow function: its own flags, scope and context. Field
    /// initialisers and static blocks are functions too.
    pub(super) fn enter_function(&mut self, cx: Context) -> Outer {
        self.scopes.push(true);
        let first_label = self.labels.len() as u32;
        Outer {
            cx: std::mem::replace(
                &mut self.cx,
                Context {
                    first_label,
                    allow_in: true,
                    ..cx
                },
            ),
            flags: std::mem::take(&mut self.flags),
            cover: std::mem::take(&mut self.cover),
        }
    }

    /// Ends the function and returns its flags.
    pub(super) fn leave_function(&mut self, outer: Outer) -> Res<FnFlags> {
        self.pop_scope()?;
        let flags = std::mem::replace(&mut self.flags, outer.flags);
        self.flags.uses_direct_eval |= flags.uses_direct_eval;
        self.cx = outer.cx;
        self.cover = outer.cover;
        Ok(flags)
    }

    /// A function expression, at `function`.
    #[inline(never)]
    pub(super) fn function_expr(&mut self, start: u32, is_async: bool) -> Res<Expr> {
        self.bump()?;
        let is_generator = self.eat(T::Star)?;
        let name = self.tok();
        let mut has_name = None;
        if name.kind == T::Ident {
            // The name is checked with the function's own `yield` and `await`.
            let outer = self.cx;
            self.cx.is_async = is_async;
            self.cx.is_generator = is_generator;
            self.cx.in_static_block = false;
            self.check_binding(name)?;
            self.cx = outer;
            self.bump()?;
            has_name = Some(name);
        }
        let function = self.function_rest(
            start,
            has_name,
            true,
            FnKind::Normal,
            is_async,
            is_generator,
        )?;
        let Some(function) = function else {
            return self.unexpected();
        };
        let span = function.span;
        Ok(Expr {
            kind: ExprKind::Function(function),
            span,
        })
    }

    /// A function declaration, at `function`. `None` for a TypeScript
    /// signature without a body.
    #[inline(never)]
    pub(super) fn function_decl(
        &mut self,
        start: u32,
        is_async: bool,
        is_default: bool,
        plain_only: bool,
    ) -> Res<Option<Box<Function>>> {
        self.bump()?;
        let is_generator = self.eat(T::Star)?;
        if plain_only && (is_async || is_generator) {
            return error(
                "Async functions and generators can only be declared at the top level or \
                 inside a block",
                self.span_from(start),
            );
        }
        let mut name = self.tok();
        if is_default && name.kind != T::Ident {
            name.name = known::star_default;
            name.end = name.start;
        } else {
            if name.kind != T::Ident {
                return self.unexpected();
            }
            self.check_binding(name)?;
            self.bump()?;
        }
        let at_top = self.scopes.current().is_function;
        let in_module = self.kind == SourceKind::Module && self.scopes.depth() == 1;
        let kind = if at_top && !in_module {
            DeclKind::Var
        } else if at_top || self.cx.strict || is_async || is_generator {
            DeclKind::Lexical
        } else {
            DeclKind::BlockFunction
        };
        let function = self.function_rest(
            start,
            Some(name),
            false,
            FnKind::Normal,
            is_async,
            is_generator,
        )?;
        if function.is_some() {
            self.declare(name.name, kind, name.start)?;
        }
        Ok(function)
    }

    /// The parameters and body of a method.
    pub(super) fn method(
        &mut self,
        start: u32,
        kind: FnKind,
        is_async: bool,
        is_generator: bool,
    ) -> Res<Option<Box<Function>>> {
        self.function_rest(start, None, false, kind, is_async, is_generator)
    }

    /// Everything after the name.
    #[inline(never)]
    fn function_rest(
        &mut self,
        start: u32,
        name: Option<Tok>,
        is_expression: bool,
        kind: FnKind,
        is_async: bool,
        is_generator: bool,
    ) -> Res<Option<Box<Function>>> {
        let is_method = kind != FnKind::Normal;
        let resume = Resume {
            at: self.start(),
            start,
            name: name.map(|n| n.name),
            is_expression,
            kind,
            is_async,
            is_generator,
            cx: self.cx,
        };
        let outer_deepest = std::mem::replace(&mut self.deepest, self.depth);
        let outer_strict = self.cx.strict;
        let outer = self.enter_function(Context {
            strict: outer_strict,
            is_async,
            is_generator,
            in_params: true,
            allow_return: true,
            allow_new_target: true,
            allow_super_property: is_method,
            allow_super_call: kind == FnKind::DerivedConstructor,
            ..Context::default()
        });
        let is_constructor = matches!(kind, FnKind::ClassConstructor | FnKind::DerivedConstructor);
        let outer_properties = std::mem::take(&mut self.param_properties);
        if self.ts && self.at(T::Lt) {
            self.ts_type_params()?;
        }
        let params_span = self.tok().span();
        self.expect(T::LParen)?;
        let (params, duplicate) = self.params(T::RParen, is_constructor)?;
        self.expect(T::RParen)?;
        if self.ts && self.at(T::Colon) {
            self.bump_erased()?;
            self.ts_return_type()?;
        }
        check_accessor_params(kind, &params, params_span)?;
        self.cx.in_params = false;
        let body_start = self.start();
        if self.ts && !self.at(T::LBrace) {
            // An overload signature, or an abstract or ambient function.
            self.semicolon()?;
            self.param_properties = outer_properties;
            self.leave_function(outer)?;
            return Ok(None);
        }
        let known = self.known_body(start);
        let mut body = match known {
            Some(known) => self.skip_body(known)?,
            None => self.function_body(params.simple)?,
        };
        if let Some(span) = duplicate
            && (self.cx.strict || !params.simple || is_method)
        {
            return error(DUPLICATE_PARAM, span);
        }
        if self.cx.strict && !outer_strict {
            if let Some(name) = name {
                self.check_strict_name(name.name, name.span())?;
            }
            self.check_strict_params(&params)?;
        }
        let properties = std::mem::replace(&mut self.param_properties, outer_properties);
        if !properties.is_empty() {
            self.flags.uses_this = true;
            self.rewrite_param_properties(&properties, &body, body_start);
            assign_param_properties(&mut body, &properties);
        }
        let strict = self.cx.strict;
        let flags = self.leave_function(outer)?;
        let mut function = Box::new(Function {
            name: name.map(|n| n.name),
            kind,
            is_async,
            is_generator,
            params,
            body,
            strict,
            flags,
            span: self.span_from(start),
            body_span: self.span_from(body_start),
            late: None,
        });
        // The tree of such a constructor has more than its text.
        if properties.is_empty() {
            self.leave_out(&mut function, known, resume);
        }
        self.deepest = self.deepest.max(outer_deepest);
        Ok(Some(function))
    }

    /// The function at the current token, if its body need not be read. `start`
    /// is where the function starts.
    pub(super) fn known_body(&self, start: u32) -> Option<&'a Body> {
        if start == self.wanted || !self.at(T::LBrace) {
            return None;
        }
        late::find(self.bodies, self.start())
    }

    /// Goes to the end of a body, and has the effects of reading it.
    pub(super) fn skip_body(&mut self, body: &Body) -> Res<Vec<Stmt>> {
        self.lx.tok.end = body.end;
        self.lx.pos = body.end as usize;
        self.bump()?;
        self.cx.strict = body.strict;
        super::expr::merge_flags(&mut self.flags, body.flags);
        self.flags.has_with |= body.flags.has_with;
        Ok(Vec::new())
    }

    /// Drops the body of a function that has just been read, if it can be
    /// compiled later, or notes that it is missing already.
    pub(super) fn leave_out(
        &mut self,
        function: &mut Function,
        known: Option<&Body>,
        resume: Resume,
    ) {
        // More of them are an error for the compiler to raise.
        let Ok(param_count @ 0..10_000) = u16::try_from(function.params.items.len()) else {
            return;
        };
        let (escapes, depth) = match known {
            Some(body) => (body.escapes.clone(), body.depth),
            None => match self.look_at(function, resume.is_expression) {
                Some(found) => found,
                None => return,
            },
        };
        // The number of parameters is all that the code around it needs.
        function.params.items = Vec::new();
        function.params.rest = None;
        function.late = Some(Box::new(Late {
            escapes,
            resume,
            depth,
            param_count,
        }));
    }

    /// Finds out what a function has to do with the code around it, and drops
    /// its body. Also returns how deep it was. `None` if the function should be
    /// compiled at once.
    fn look_at(
        &mut self,
        function: &mut Function,
        is_expression: bool,
    ) -> Option<(Arc<Escapes>, u32)> {
        let find_escapes = self.defer?;
        // Looking at the tree takes stack as reading it did, on top of what is
        // in use here.
        let depth = self.deepest - self.depth;
        let needed = self.stack_base.abs_diff(super::stack_pointer()) + super::stack_for(depth);
        if needed > self.max_stack {
            return None;
        }
        let Span { start, end } = function.body_span;
        let before = &self.lx.src[..function.span.start as usize];
        if !late::can_wait(before, end - start)
            || function.span.start == self.wanted
            || self.lx.src[start as usize] != b'{'
        {
            return None;
        }
        let escapes = find_escapes(function, is_expression, self.lx.names).shared();
        function.body = Vec::new();
        self.left_out.push(Body {
            start,
            end,
            strict: function.strict,
            flags: function.flags,
            escapes: escapes.clone(),
            depth,
        });
        Some((escapes, depth))
    }

    /// See `parse_late`.
    pub(super) fn late_function(&mut self, resume: &Resume) -> Res<Box<Function>> {
        self.wanted = resume.start;
        // TypeScript asks whether an enum was declared before.
        self.scopes.trusted = !self.ts;
        self.scopes.push(true);
        self.lx.pos = resume.at as usize;
        self.lx.next()?;
        self.cx = Context {
            first_label: 0,
            ..resume.cx
        };
        let function = if resume.kind == FnKind::Arrow {
            let mut expr = self.assign()?;
            match std::mem::replace(&mut expr.kind, ExprKind::Null) {
                ExprKind::Function(function) => Some(function),
                _ => None,
            }
        } else {
            let Resume {
                start,
                is_expression,
                kind,
                is_async,
                is_generator,
                ..
            } = *resume;
            self.function_rest(start, None, is_expression, kind, is_async, is_generator)?
        };
        let Some(mut function) = function else {
            return self.unexpected();
        };
        function.name = resume.name;
        Ok(function)
    }

    /// Formal parameters up to `end`, declared in the current scope. Also
    /// returns the first repeated name, which only some functions may have.
    #[inline(never)]
    fn params(&mut self, end: T, is_constructor: bool) -> Res<(Params, Option<Span>)> {
        let first = self.param_stack.len();
        let mut rest = None;
        let mut duplicate = None;
        while !self.at(end) {
            if self.ts && self.param_stack.len() == first && self.at(T::This) {
                // `this: T` is a type, not a parameter.
                let start = self.start();
                self.bump()?;
                self.ts_optional_annotation()?;
                if !self.at(end) {
                    self.expect(T::Comma)?;
                }
                self.erase(start);
                continue;
            }
            let modifier = if self.ts {
                self.param_modifiers(is_constructor)?
            } else {
                None
            };
            let is_rest = self.eat(T::Ellipsis)?;
            let target = self.binding_pattern(None)?;
            self.declare_params_of(&target, &mut duplicate);
            if self.ts {
                if !is_rest && self.at(T::Question) {
                    self.bump_erased()?;
                }
                self.ts_optional_annotation()?;
            }
            if let Some(span) = modifier {
                let PatternKind::Ident(name) = target.kind else {
                    return error(
                        "A parameter property may not be declared using a binding pattern.",
                        span,
                    );
                };
                if is_rest {
                    return error(
                        "A parameter property cannot be declared using a rest parameter.",
                        span,
                    );
                }
                self.param_properties.push((name, target.span));
            }
            if is_rest {
                rest = Some(Box::new(target));
                if !self.at(end) {
                    return error(
                        "Rest parameter must be last formal parameter",
                        self.tok().span(),
                    );
                }
                break;
            }
            let target_start = target.span.start;
            let item = self.with_default(target)?;
            self.param_stack.push(item);
            if modifier.is_some() && !self.transform_types && !self.ambient {
                return unsupported("parameter property", self.span_from(target_start));
            }
            if !self.at(end) {
                self.expect(T::Comma)?;
            }
        }
        let items = self.param_stack.drain(first..).collect();
        Ok((Params::new(items, rest), duplicate))
    }

    /// `private`, `readonly` and so on before a constructor parameter.
    fn param_modifiers(&mut self, is_constructor: bool) -> Res<Option<Span>> {
        let mut first = None;
        while let tok = self.tok()
            && tok.kind == T::Ident
            && !tok.escaped()
            && matches!(
                tok.name,
                known::public
                    | known::private
                    | known::protected
                    | known::readonly
                    | known::override_
            )
            && matches!(self.lx.peek().kind, T::Ident | T::LBrace | T::LBracket)
        {
            if !is_constructor {
                return error(
                    "A parameter property is only allowed in a constructor implementation",
                    tok.span(),
                );
            }
            first.get_or_insert(tok.span());
            self.bump_erased()?;
        }
        Ok(first)
    }

    fn declare_params_of(&mut self, target: &Pattern, duplicate: &mut Option<Span>) {
        super::scope::bound_names(target, &mut |name, pos| {
            if !self.scopes.declare(name, DeclKind::Param, pos) {
                let length = self.lx.names.wtf8(name).len() as u32;
                duplicate.get_or_insert(Span::new(pos, pos + length));
            }
        });
    }

    /// Declares the parameters of an arrow function, which must be distinct.
    pub(super) fn declare_params(&mut self, params: &Params) -> Res<()> {
        let mut duplicate = None;
        for item in &params.items {
            self.declare_params_of(&item.target, &mut duplicate);
        }
        if let Some(rest) = &params.rest {
            self.declare_params_of(rest, &mut duplicate);
        }
        match duplicate {
            Some(span) => error(DUPLICATE_PARAM, span),
            None => Ok(()),
        }
    }

    /// Parameters read before `"use strict"` made the function strict. They
    /// are simple, or the directive itself was an error.
    pub(super) fn check_strict_params(&mut self, params: &Params) -> Res<()> {
        for item in &params.items {
            if let PatternKind::Ident(name) = item.target.kind {
                self.check_strict_name(name, item.target.span)?;
            }
        }
        Ok(())
    }

    fn check_strict_name(&self, name: Name, span: Span) -> Res<()> {
        self.check_eval_arguments(name, span)?;
        if name == known::yield_ || super::is_strict_reserved(name) {
            return error("Unexpected strict mode reserved word", span);
        }
        Ok(())
    }

    /// `{ directives statements }`
    #[inline(never)]
    pub(super) fn function_body(&mut self, simple_params: bool) -> Res<Vec<Stmt>> {
        self.expect(T::LBrace)?;
        let mut body = Vec::new();
        self.directives(&mut body, simple_params)?;
        let rest = self.statements(Position::List, |kind| kind == T::RBrace)?;
        if body.is_empty() {
            body = rest;
        } else {
            body.extend(rest);
        }
        self.bump()?;
        Ok(body)
    }

    /// The directive prologue. `"use strict"` takes effect here.
    #[inline(never)]
    pub(super) fn directives(&mut self, body: &mut Vec<Stmt>, simple_params: bool) -> Res<()> {
        let mut octal = None;
        while self.at(T::String) {
            let tok = self.tok();
            let stmt = self.statement(Position::List)?;
            // Parentheses would have widened the span.
            let is_directive = matches!(
                &stmt.kind,
                StmtKind::Expr(e) if e.span == tok.span() && matches!(e.kind, ExprKind::String(_))
            );
            body.push(stmt);
            if !is_directive {
                break;
            }
            if tok.flags & crate::token::LEGACY_OCTAL != 0 {
                octal.get_or_insert(tok);
            }
            let text = &self.lx.src[tok.start as usize + 1..tok.end as usize - 1];
            if text == b"use strict" {
                if !simple_params {
                    return error(
                        "Illegal 'use strict' directive in function with non-simple parameter list",
                        tok.span(),
                    );
                }
                self.cx.strict = true;
            }
            if let Some(octal) = octal {
                self.check_octal(octal)?;
            }
        }
        Ok(())
    }

    // -- the Function constructor -------------------------------------------

    fn lone_context(is_async: bool, is_generator: bool) -> Context {
        Context {
            is_async,
            is_generator,
            allow_return: true,
            allow_new_target: true,
            ..Context::default()
        }
    }

    /// Checks that the text is `FormalParameters` and nothing else.
    pub(super) fn lone_params(&mut self, is_async: bool, is_generator: bool) -> Res<()> {
        self.lx.next()?;
        self.enter_function(Context {
            in_params: true,
            ..Self::lone_context(is_async, is_generator)
        });
        self.params(T::Eof, false)?;
        Ok(())
    }

    /// Checks that the text is a `FunctionBody` and nothing else.
    pub(super) fn lone_body(&mut self, is_async: bool, is_generator: bool) -> Res<()> {
        self.lx.next()?;
        self.enter_function(Self::lone_context(is_async, is_generator));
        let mut body = Vec::new();
        self.directives(&mut body, true)?;
        while !self.at(T::Eof) {
            body.push(self.statement(Position::List)?);
        }
        self.pop_scope()
    }

    /// Parses text that is one function expression.
    pub(super) fn lone_function(&mut self) -> Res<(Box<Function>, Vec<RegExpLiteral>)> {
        self.lx.next()?;
        self.scopes.push(true);
        let is_async = self.eat_word(known::async_)?;
        if !self.at(T::Function) {
            return self.unexpected();
        }
        let mut expr = self.function_expr(0, is_async)?;
        if !self.at(T::Eof) {
            return self.unexpected();
        }
        match std::mem::replace(&mut expr.kind, ExprKind::Null) {
            ExprKind::Function(function) => Ok((function, std::mem::take(&mut self.regexps))),
            _ => self.unexpected(),
        }
    }
}

fn check_accessor_params(kind: FnKind, params: &Params, span: Span) -> Res<()> {
    match kind {
        FnKind::Getter if !params.items.is_empty() || params.rest.is_some() => {
            error("Getter must not have any formal parameters.", span)
        }
        FnKind::Setter if params.items.len() != 1 || params.rest.is_some() => {
            error("Setter must have exactly one formal parameter.", span)
        }
        _ => Ok(()),
    }
}

/// Before which statement of a constructor `this.x = x` goes for parameter
/// properties: the first, but after the directives and the `super()` call.
pub(super) fn param_properties_at(body: &[Stmt]) -> usize {
    let super_call = body.iter().position(
        |stmt| matches!(&stmt.kind, StmtKind::Expr(e) if matches!(e.kind, ExprKind::SuperCall(_))),
    );
    match super_call {
        Some(index) => index + 1,
        None => body
            .iter()
            .take_while(|stmt| {
                matches!(&stmt.kind, StmtKind::Expr(e) if matches!(e.kind, ExprKind::String(_)))
            })
            .count(),
    }
}

fn assign_param_properties(body: &mut Vec<Stmt>, properties: &[(Name, Span)]) {
    let at = param_properties_at(body);
    let assignments = properties.iter().map(|&(name, span)| {
        let expr = |kind| Expr { kind, span };
        let member = expr(ExprKind::Member {
            object: Box::new(expr(ExprKind::This)),
            property: name,
            optional: false,
        });
        let assign = expr(ExprKind::Assign {
            target: Box::new(Pattern {
                kind: PatternKind::Expr(Box::new(member)),
                span,
            }),
            value: Box::new(expr(ExprKind::Ident(name))),
            named: false,
        });
        Stmt {
            kind: StmtKind::Expr(assign),
            span,
        }
    });
    body.splice(at..at, assignments.collect::<Vec<_>>());
}
