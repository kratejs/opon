//! Statements and variable declarations.

use super::pattern::Target;
use super::scope::DeclKind;
use super::{Label, Parser};
use crate::ast::*;
use crate::lexer::{Res, error};
use crate::names::{KNOWN_COUNT, Name, known};
use crate::token::{T, Tok};

/// Where a statement stands, which decides the declarations it may be.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Position {
    /// Directly in a script or module.
    Top,
    /// In a block or function body.
    List,
    /// Directly in a `case`.
    Case,
    /// After a label that is in a list: functions, but no other declaration.
    Labelled,
    /// The body of `if`, a loop or `with`: no declarations.
    Single,
}

impl Position {
    fn is_list(self) -> bool {
        matches!(self, Position::Top | Position::List | Position::Case)
    }
}

impl Parser<'_> {
    pub(super) fn statement(&mut self, position: Position) -> Res<Stmt> {
        self.enter()?;
        let start = self.start();
        let first = self.kind();
        let kind = self.statement_kind(position, start)?;
        if self.ts
            && matches!(kind, StmtKind::Empty)
            && !matches!(first, T::Semi | T::Import | T::Export)
        {
            self.erase_statement(start);
        }
        self.leave();
        Ok(Stmt {
            kind,
            span: self.span_from(start),
        })
    }

    /// Statements up to a token that ends the list.
    pub(super) fn statements(
        &mut self,
        position: Position,
        ends: impl Fn(T) -> bool,
    ) -> Res<Vec<Stmt>> {
        let first = self.stmt_stack.len();
        while !ends(self.kind()) {
            let stmt = self.statement(position)?;
            self.stmt_stack.push(stmt);
        }
        Ok(self.stmt_stack.drain(first..).collect())
    }

    fn statement_kind(&mut self, position: Position, start: u32) -> Res<StmtKind> {
        let tok = self.tok();
        match tok.kind {
            T::Ident => {
                if let Some(kind) = self.word_statement(position, tok)? {
                    return Ok(kind);
                }
            }
            T::LBrace => return Ok(StmtKind::Block(self.block()?)),
            T::Semi => {
                self.bump()?;
                return Ok(StmtKind::Empty);
            }
            T::Var => {
                self.bump()?;
                return self.var_statement(VarKind::Var);
            }
            T::Const => {
                if self.ts && self.lx.peek().kind == T::Enum {
                    self.bump()?;
                    return Ok(self.ts_enum(start, true)?.kind);
                }
                self.check_lexical(position)?;
                self.bump()?;
                return self.var_statement(VarKind::Const);
            }
            T::Function => return self.function_statement(position, start, false),
            T::Class => {
                self.check_lexical(position)?;
                let class = self.class_decl(false, Vec::new())?;
                return Ok(StmtKind::Class(Box::new(class)));
            }
            T::At => {
                self.check_lexical(position)?;
                let decorators = self.decorators()?;
                if self.at(T::Export) {
                    return self.export(position, decorators);
                }
                if self.ts && self.at_word(known::abstract_) {
                    self.bump_erased()?;
                }
                if !self.at(T::Class) {
                    return self.unexpected();
                }
                let class = self.class_decl(false, decorators)?;
                return Ok(StmtKind::Class(Box::new(class)));
            }
            T::If => return self.if_statement(),
            T::For => return self.for_statement(),
            T::While => {
                self.bump()?;
                let test = self.parenthesised()?;
                let body = self.loop_body()?;
                return Ok(StmtKind::While { test, body });
            }
            T::Do => {
                self.bump()?;
                let body = self.loop_body()?;
                self.expect(T::While)?;
                let test = self.parenthesised()?;
                // A semicolon is always inserted here if missing.
                self.eat(T::Semi)?;
                return Ok(StmtKind::DoWhile { body, test });
            }
            T::Return => return self.return_statement(tok),
            T::Break | T::Continue => return self.jump_statement(tok),
            T::Throw => {
                self.bump()?;
                if self.tok().newline() {
                    return error("Illegal newline after throw", self.tok().span());
                }
                let value = self.expression()?;
                self.semicolon()?;
                return Ok(StmtKind::Throw(value));
            }
            T::Try => return self.try_statement(),
            T::Switch => return self.switch_statement(),
            T::With => {
                if self.cx.strict {
                    return error(
                        "Strict mode code may not include a with statement",
                        tok.span(),
                    );
                }
                self.flags.has_with = true;
                self.bump()?;
                let object = self.parenthesised()?;
                let body = Box::new(self.statement(Position::Single)?);
                return Ok(StmtKind::With { object, body });
            }
            T::Debugger => {
                self.bump()?;
                self.semicolon()?;
                return Ok(StmtKind::Debugger);
            }
            T::Import if !matches!(self.lx.peek().kind, T::LParen | T::Dot) => {
                return self.import(position);
            }
            T::Export => return self.export(position, Vec::new()),
            T::Enum if self.ts => return Ok(self.ts_enum(start, false)?.kind),
            _ => {}
        }
        let value = self.expression()?;
        self.semicolon()?;
        Ok(StmtKind::Expr(value))
    }

    /// Statements that start with an identifier but are not expressions.
    #[inline(never)]
    fn word_statement(&mut self, position: Position, tok: Tok) -> Res<Option<StmtKind>> {
        if self.lx.peek_byte().0 == b':' {
            return self.labelled(position).map(Some);
        }
        if tok.name.0 as usize >= KNOWN_COUNT || tok.escaped() {
            return Ok(None);
        }
        match tok.name {
            known::let_ => {
                let next = self.lx.peek().kind;
                if !position.is_list() {
                    // `if (a) let \n b` is two statements in sloppy code.
                    if next == T::LBracket {
                        return self.lexical_in_single();
                    }
                    return Ok(None);
                }
                if self.cx.strict || starts_binding(next) {
                    self.bump()?;
                    return self.var_statement(VarKind::Let).map(Some);
                }
            }
            known::async_ => {
                let next = self.lx.peek();
                if next.kind == T::Function && !next.newline() {
                    self.bump()?;
                    return self.function_statement(position, tok.start, true).map(Some);
                }
            }
            known::using | known::await_ => {
                if let Some(kind) = self.eat_using(false)? {
                    self.check_using(position, tok)?;
                    return self.var_statement(kind).map(Some);
                }
            }
            _ if self.ts => return self.ts_statement(position),
            _ => {}
        }
        Ok(None)
    }

    /// Consumes `using` or `await using` if a declaration follows.
    fn eat_using(&mut self, in_for: bool) -> Res<Option<VarKind>> {
        let state = self.lx.save();
        let kind = if self.at_word(known::await_) {
            if !self.cx.is_async {
                return Ok(None);
            }
            self.bump()?;
            VarKind::AwaitUsing
        } else {
            VarKind::Using
        };
        if self.at_word(known::using) && (kind == VarKind::Using || !self.tok().newline()) {
            // The next token may be a regular expression, so only peek.
            let next = self.lx.peek();
            let mut is_decl = next.kind == T::Ident && !next.newline();
            if is_decl && in_for && kind == VarKind::Using && next.is(known::of) {
                // `for (using of x)` loops over `x`; `for (using of = x;;)`
                // declares `of`.
                let state = self.lx.save();
                self.bump()?;
                is_decl = matches!(self.lx.peek().kind, T::Eq | T::Colon);
                self.lx.restore(state);
            }
            if is_decl {
                self.bump()?;
                if kind == VarKind::AwaitUsing {
                    self.has_top_level_await |= self.cx.top_level_await;
                }
                return Ok(Some(kind));
            }
        }
        self.lx.restore(state);
        Ok(None)
    }

    fn check_using(&self, position: Position, tok: Tok) -> Res<()> {
        let message = match position {
            Position::List => return Ok(()),
            Position::Top if self.kind == SourceKind::Module => return Ok(()),
            Position::Top => "Using declarations are not allowed at the top level of a script",
            Position::Case => "Using declarations are not allowed directly in a switch case",
            _ => return self.lexical_in_single(),
        };
        error(message, tok.span())
    }

    fn check_lexical(&self, position: Position) -> Res<()> {
        if position.is_list() {
            return Ok(());
        }
        self.lexical_in_single()
    }

    #[cold]
    fn lexical_in_single<V>(&self) -> Res<V> {
        error(
            "Lexical declaration cannot appear in a single-statement context",
            self.tok().span(),
        )
    }

    #[inline(never)]
    pub(super) fn block(&mut self) -> Res<Block> {
        self.scopes.push(false);
        let block = self.block_in_scope()?;
        self.pop_scope()?;
        Ok(block)
    }

    fn block_in_scope(&mut self) -> Res<Block> {
        let start = self.start();
        self.expect(T::LBrace)?;
        let body = self.statements(Position::List, |kind| kind == T::RBrace)?;
        self.bump()?;
        Ok(Block {
            body,
            span: self.span_from(start),
        })
    }

    /// `( Expression )`
    fn parenthesised(&mut self) -> Res<Expr> {
        self.expect(T::LParen)?;
        let value = self.expression()?;
        self.expect(T::RParen)?;
        Ok(value)
    }

    #[inline(never)]
    fn function_statement(
        &mut self,
        position: Position,
        start: u32,
        is_async: bool,
    ) -> Res<StmtKind> {
        let labelled = position == Position::Labelled;
        if !position.is_list() && (!labelled || self.cx.strict) {
            let message = if self.cx.strict {
                "In strict mode code, functions can only be declared at top level or inside a block."
            } else {
                "In sloppy mode code, functions can only be declared at top level, inside a \
                 block, or as the body of an if statement."
            };
            return error(message, self.tok().span());
        }
        let function = self.function_decl(start, is_async, false, labelled)?;
        Ok(function.map_or(StmtKind::Empty, StmtKind::Function))
    }

    // -- declarations -------------------------------------------------------

    #[inline(never)]
    pub(super) fn var_statement(&mut self, kind: VarKind) -> Res<StmtKind> {
        let decl = self.var_decl(kind, false)?;
        self.semicolon()?;
        Ok(StmtKind::Var(decl))
    }

    /// The declarators after the keyword.
    fn var_decl(&mut self, kind: VarKind, in_for: bool) -> Res<VarDecl> {
        let declare = match kind {
            VarKind::Var => DeclKind::Var,
            _ => DeclKind::Lexical,
        };
        let is_using = matches!(kind, VarKind::Using | VarKind::AwaitUsing);
        let mut decls = Vec::new();
        loop {
            let start = self.start();
            if is_using && !self.at(T::Ident) {
                return self.unexpected();
            }
            let target = self.binding_pattern(Some(declare))?;
            if self.ts {
                if self.at(T::Bang) && !self.tok().newline() {
                    self.bump_erased()?;
                }
                self.ts_optional_annotation()?;
            }
            let init = if self.eat(T::Eq)? {
                Some(self.assign()?)
            } else {
                let is_head =
                    in_for && decls.is_empty() && (self.at(T::In) || self.at_word(known::of));
                let is_pattern = !matches!(target.kind, PatternKind::Ident(_));
                let needed = is_pattern || kind == VarKind::Const || is_using;
                if needed && !is_head && !self.ambient {
                    let what = if is_pattern { "destructuring" } else { "const" };
                    return error(
                        format!("Missing initializer in {what} declaration"),
                        target.span,
                    );
                }
                None
            };
            if decls.is_empty() {
                // Nearly always the only one.
                decls.reserve_exact(1);
            }
            decls.push(Declarator {
                target,
                init,
                span: self.span_from(start),
            });
            if !self.eat(T::Comma)? {
                return Ok(VarDecl { kind, decls });
            }
        }
    }

    // -- control flow -------------------------------------------------------

    #[inline(never)]
    fn if_statement(&mut self) -> Res<StmtKind> {
        self.bump()?;
        let test = self.parenthesised()?;
        let then = Box::new(self.if_body()?);
        let otherwise = if self.eat(T::Else)? {
            Some(Box::new(self.if_body()?))
        } else {
            None
        };
        Ok(StmtKind::If {
            test,
            then,
            otherwise,
        })
    }

    /// Annex B: a function here is as if it stood in a block of its own, so
    /// that is what the tree holds.
    #[inline(never)]
    fn if_body(&mut self) -> Res<Stmt> {
        if !self.at(T::Function) || self.cx.strict {
            return self.statement(Position::Single);
        }
        let start = self.start();
        self.scopes.push(false);
        let function = self.function_decl(start, false, false, true)?;
        self.pop_scope()?;
        let span = self.span_from(start);
        let kind = function.map_or(StmtKind::Empty, StmtKind::Function);
        let body = vec![Stmt { kind, span }];
        Ok(Stmt {
            kind: StmtKind::Block(Block { body, span }),
            span,
        })
    }

    fn loop_body(&mut self) -> Res<Box<Stmt>> {
        let outer = std::mem::replace(&mut self.cx.in_loop, true);
        let body = self.statement(Position::Single)?;
        self.cx.in_loop = outer;
        Ok(Box::new(body))
    }

    #[inline(never)]
    fn for_statement(&mut self) -> Res<StmtKind> {
        self.bump()?;
        let tok = self.tok();
        let is_await = tok.is(known::await_) && self.cx.is_async;
        if is_await {
            self.has_top_level_await |= self.cx.top_level_await;
            self.bump()?;
        }
        self.expect(T::LParen)?;
        self.scopes.push(false);
        self.cx.allow_in = false;
        let head = self.for_head(is_await)?;
        self.cx.allow_in = true;
        let is_of = self.at_word(known::of);
        let kind = if is_of || self.at(T::In) {
            let left = match head {
                Some(ForInit::Var(decl)) => ForHead::Var(self.check_for_decl(decl, is_of)?),
                Some(ForInit::Expr(e)) => {
                    self.cover.pattern_only = None;
                    ForHead::Pattern(self.convert_pattern(e, Target::Assignment)?)
                }
                None => return self.unexpected(),
            };
            if is_await && !is_of {
                return self.unexpected();
            }
            self.bump()?;
            let right = if is_of {
                self.assign()?
            } else {
                self.expression()?
            };
            self.expect(T::RParen)?;
            let body = self.loop_body()?;
            let left = Box::new(left);
            if is_of {
                StmtKind::ForOf {
                    left,
                    right,
                    body,
                    is_await,
                }
            } else {
                StmtKind::ForIn { left, right, body }
            }
        } else {
            if is_await {
                return self.unexpected();
            }
            self.check_not_pattern()?;
            self.expect(T::Semi)?;
            let test = self.expression_before(T::Semi)?;
            self.expect(T::Semi)?;
            let update = self.expression_before(T::RParen)?;
            self.expect(T::RParen)?;
            let body = self.loop_body()?;
            StmtKind::For {
                init: head.map(Box::new),
                test: test.map(Box::new),
                update: update.map(Box::new),
                body,
            }
        };
        self.pop_scope()?;
        Ok(kind)
    }

    fn expression_before(&mut self, end: T) -> Res<Option<Expr>> {
        if self.at(end) {
            return Ok(None);
        }
        self.expression().map(Some)
    }

    /// The first part of a `for` head. An expression that a loop over values
    /// could assign to is left unchecked, as `assign_cover` does.
    #[inline(never)]
    fn for_head(&mut self, is_await: bool) -> Res<Option<ForInit>> {
        let tok = self.tok();
        let keyword = match tok.kind {
            T::Semi => return Ok(None),
            T::Var => Some(VarKind::Var),
            T::Const => Some(VarKind::Const),
            T::Ident
                if tok.is(known::let_)
                    && (self.cx.strict || starts_binding(self.lx.peek().kind)) =>
            {
                Some(VarKind::Let)
            }
            _ => None,
        };
        if let Some(kind) = keyword {
            self.bump()?;
            return Ok(Some(ForInit::Var(self.var_decl(kind, true)?)));
        }
        if let Some(kind) = self.eat_using(true)? {
            return Ok(Some(ForInit::Var(self.var_decl(kind, true)?)));
        }
        self.cover.pattern_only = None;
        let first = self.assign_cover()?;
        if self.at_word(known::of) {
            // The grammar looks ahead for `let` and `async of`.
            let is_async = matches!(first.kind, ExprKind::Ident(known::async_));
            if tok.is(known::let_) || tok.is(known::async_) && is_async && !is_await {
                return error(
                    "The left-hand side of a for-of loop may not start with this word",
                    tok.span(),
                );
            }
        }
        if self.at(T::Comma) {
            self.check_not_pattern()?;
            return Ok(Some(ForInit::Expr(self.sequence_rest(first)?)));
        }
        Ok(Some(ForInit::Expr(first)))
    }

    fn check_for_decl(&self, decl: VarDecl, is_of: bool) -> Res<VarDecl> {
        let first = &decl.decls[0];
        let name = if is_of { "for-of" } else { "for-in" };
        if decl.decls.len() != 1 {
            return error(
                format!("Invalid left-hand side in {name} loop: Must have a single binding."),
                first.span,
            );
        }
        if !is_of && matches!(decl.kind, VarKind::Using | VarKind::AwaitUsing) {
            return error(
                "Using declarations are not allowed in for-in loops",
                first.span,
            );
        }
        let legacy = !is_of
            && !self.cx.strict
            && decl.kind == VarKind::Var
            && matches!(first.target.kind, PatternKind::Ident(_));
        if first.init.is_some() && !legacy {
            return error(
                format!("{name} loop variable declaration may not have an initializer."),
                first.span,
            );
        }
        Ok(decl)
    }

    #[inline(never)]
    fn return_statement(&mut self, tok: Tok) -> Res<StmtKind> {
        if !self.cx.allow_return {
            return error("Illegal return statement", tok.span());
        }
        self.bump()?;
        let value = if self.ends_statement() {
            None
        } else {
            Some(self.expression()?)
        };
        self.semicolon()?;
        Ok(StmtKind::Return(value))
    }

    /// `break` or `continue`
    #[inline(never)]
    fn jump_statement(&mut self, tok: Tok) -> Res<StmtKind> {
        self.bump()?;
        let is_break = tok.kind == T::Break;
        let mut label = None;
        let target = self.tok();
        if target.kind == T::Ident && !target.newline() {
            self.check_word(target)?;
            let visible = &self.labels[self.cx.first_label as usize..];
            let found = visible.iter().rev().find(|l| l.name == target.name);
            let message = match found {
                None => Some("Undefined label"),
                Some(l) if !is_break && !l.is_loop => {
                    Some("Illegal continue statement: not an iteration statement")
                }
                Some(_) => None,
            };
            if let Some(message) = message {
                let name = self.lx.names.display(target.name);
                return error(format!("{message}: '{name}'"), target.span());
            }
            self.bump()?;
            label = Some(target.name);
        } else if is_break && !self.cx.in_loop && !self.cx.in_switch {
            return error("Illegal break statement", tok.span());
        } else if !is_break && !self.cx.in_loop {
            return error(
                "Illegal continue statement: no surrounding iteration statement",
                tok.span(),
            );
        }
        self.semicolon()?;
        Ok(if is_break {
            StmtKind::Break(label)
        } else {
            StmtKind::Continue(label)
        })
    }

    #[inline(never)]
    fn try_statement(&mut self) -> Res<StmtKind> {
        self.bump()?;
        let block = self.block()?;
        let mut handler = None;
        if self.eat(T::Catch)? {
            // The parameter and the block's own names must not clash.
            self.scopes.push(false);
            let mut param = None;
            if self.eat(T::LParen)? {
                let kind = if self.at(T::Ident) {
                    DeclKind::CatchName
                } else {
                    DeclKind::CatchPattern
                };
                param = Some(self.binding_pattern(Some(kind))?);
                if self.ts {
                    self.ts_optional_annotation()?;
                }
                self.expect(T::RParen)?;
            }
            let body = self.block_in_scope()?;
            self.pop_scope()?;
            handler = Some(Box::new((param, body)));
        }
        let finalizer = if self.eat(T::Finally)? {
            Some(Box::new(self.block()?))
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return error("Missing catch or finally after try", self.tok().span());
        }
        Ok(StmtKind::Try {
            block,
            handler,
            finalizer,
        })
    }

    #[inline(never)]
    fn switch_statement(&mut self) -> Res<StmtKind> {
        self.bump()?;
        let discriminant = self.parenthesised()?;
        self.expect(T::LBrace)?;
        self.scopes.push(false);
        let outer = std::mem::replace(&mut self.cx.in_switch, true);
        let mut cases = Vec::new();
        let mut has_default = false;
        while !self.at(T::RBrace) {
            let tok = self.tok();
            let test = if self.eat(T::Case)? {
                Some(self.expression()?)
            } else {
                self.expect(T::Default)?;
                if std::mem::replace(&mut has_default, true) {
                    return error(
                        "More than one default clause in switch statement",
                        tok.span(),
                    );
                }
                None
            };
            self.expect(T::Colon)?;
            let body = self.statements(Position::Case, |kind| {
                matches!(kind, T::Case | T::Default | T::RBrace)
            })?;
            cases.push(SwitchCase { test, body });
        }
        self.cx.in_switch = outer;
        self.pop_scope()?;
        self.bump()?;
        Ok(StmtKind::Switch {
            discriminant,
            cases,
        })
    }

    /// One or more labels and their statement. Read in a loop, because every
    /// label of a set is a `continue` target if the statement is a loop.
    #[inline(never)]
    fn labelled(&mut self, position: Position) -> Res<StmtKind> {
        let first = self.labels.len();
        let mut starts = Vec::new();
        while self.at(T::Ident) && self.lx.peek_byte().0 == b':' {
            let tok = self.tok();
            self.check_word(tok)?;
            let visible = &self.labels[self.cx.first_label as usize..];
            if visible.iter().any(|l| l.name == tok.name) {
                let name = self.lx.names.display(tok.name);
                return error(
                    format!("Label '{name}' has already been declared"),
                    tok.span(),
                );
            }
            self.labels.push(Label {
                name: tok.name,
                is_loop: false,
            });
            starts.push((tok.name, tok.start));
            self.bump()?;
            self.bump()?;
        }
        if matches!(self.kind(), T::For | T::While | T::Do) {
            for label in &mut self.labels[first..] {
                label.is_loop = true;
            }
        }
        let inner = if position == Position::Single {
            Position::Single
        } else {
            Position::Labelled
        };
        let mut body = self.statement(inner)?;
        self.labels.truncate(first);
        while let Some((label, start)) = starts.pop() {
            let kind = StmtKind::Labeled {
                label,
                body: Box::new(body),
            };
            if starts.is_empty() {
                return Ok(kind);
            }
            body = Stmt {
                kind,
                span: self.span_from(start),
            };
        }
        self.unexpected()
    }

    /// The names a declaration binds, with their positions.
    pub(super) fn names_of(decl: &VarDecl) -> Vec<(Name, u32)> {
        let mut names = Vec::new();
        for declarator in &decl.decls {
            super::scope::bound_names(&declarator.target, &mut |name, pos| {
                names.push((name, pos));
            });
        }
        names
    }
}

/// After `let`: the token makes it a declaration rather than a name.
fn starts_binding(kind: T) -> bool {
    matches!(kind, T::Ident | T::LBracket | T::LBrace | T::EscapedKeyword)
}
