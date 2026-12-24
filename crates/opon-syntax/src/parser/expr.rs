//! Expressions.

use super::pattern::Target;
use super::{Context, Cover, Parser, Resume, Snapshot, unsupported_message};
use crate::ast::*;
use crate::lexer::{Res, error};
use crate::names::{KNOWN_COUNT, known};
use crate::token::*;

/// Which logical operators an unparenthesised operand ends in, since `??`
/// does not mix with `&&` and `||`.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Logical {
    #[default]
    None,
    AndOr,
    Coalesce,
}

/// A parenthesised list that is still either an expression, call arguments or
/// the parameters of an arrow function.
struct CoverList {
    items: Vec<Argument>,
    /// The comma after the last item, or after a spread.
    bad_comma: Option<Span>,
    /// The comma follows a spread: fine in a call.
    spread_comma: bool,
    /// Has a type annotation, so it must be an arrow function.
    typed: bool,
    /// State of the code around, which starts afresh inside the list.
    outer_flags: FnFlags,
    outer_cover: Cover,
    /// See `Parser::deepest`.
    outer_deepest: u32,
}

enum ArrowHead {
    Arrow(Expr),
    NotArrow(CoverList),
    /// Speculation failed and the parser is back at the start.
    Retry,
}

fn expr(kind: ExprKind, span: Span) -> Expr {
    Expr { kind, span }
}

/// Adds what was learnt inside an arrow function, or part of one, to the
/// function around it.
pub(super) fn merge_flags(outer: &mut FnFlags, inner: FnFlags) {
    outer.uses_this |= inner.uses_this;
    outer.uses_arguments |= inner.uses_arguments;
    outer.uses_super |= inner.uses_super;
    outer.uses_new_target |= inner.uses_new_target;
    outer.uses_direct_eval |= inner.uses_direct_eval;
}

fn merge_cover(outer: Cover, inner: Cover) -> Cover {
    Cover {
        pattern_only: outer.pattern_only,
        operator: outer.operator.or(inner.operator),
        await_name: outer.await_name.or(inner.await_name),
    }
}

/// Keeps parentheses that matter as a node; widens the span for the others.
fn parenthesise(mut inner: Expr, span: Span) -> Expr {
    let observable = match &inner.kind {
        ExprKind::Ident(_) | ExprKind::OptionalChain(_) => true,
        ExprKind::Function(f) => f.name.is_none(),
        ExprKind::Class(c) => c.name.is_none(),
        _ => false,
    };
    if observable {
        return expr(ExprKind::Paren(Box::new(inner)), span);
    }
    inner.span = span;
    inner
}

impl Parser<'_> {
    /// `Expression`: one or more assignment expressions.
    pub(super) fn expression(&mut self) -> Res<Expr> {
        let first = self.assign()?;
        self.sequence_rest(first)
    }

    #[inline(never)]
    pub(super) fn sequence_rest(&mut self, first: Expr) -> Res<Expr> {
        if !self.at(T::Comma) {
            return Ok(first);
        }
        let start = first.span.start;
        let mut list = vec![first];
        while self.eat(T::Comma)? {
            list.push(self.assign()?);
        }
        Ok(expr(ExprKind::Sequence(list), self.span_from(start)))
    }

    /// `AssignmentExpression`
    pub(super) fn assign(&mut self) -> Res<Expr> {
        let outer = self.cover.pattern_only.take();
        let result = self.assign_cover()?;
        self.check_not_pattern()?;
        self.cover.pattern_only = outer;
        Ok(result)
    }

    pub(super) fn check_not_pattern(&self) -> Res<()> {
        match self.cover.pattern_only {
            Some((span, message)) => error(message, span),
            None => Ok(()),
        }
    }

    /// An assignment expression that may still become a pattern. If it is a
    /// literal that is only valid as one, `cover.pattern_only` says so.
    pub(super) fn assign_cover(&mut self) -> Res<Expr> {
        self.enter()?;
        let outer = self.cover.pattern_only.take();
        let result = self.assign_inner()?;
        if self.cover.pattern_only.is_some() {
            let literal = matches!(result.kind, ExprKind::Array(_) | ExprKind::Object(_));
            if !literal || self.lx.src[result.span.start as usize] == b'(' {
                self.check_not_pattern()?;
            }
        }
        if outer.is_some() {
            self.cover.pattern_only = outer;
        }
        self.leave();
        Ok(result)
    }

    fn assign_inner(&mut self) -> Res<Expr> {
        let in_conditional = std::mem::take(&mut self.in_conditional);
        let tok = self.tok();
        let primary = match tok.kind {
            T::Ident => {
                if (tok.name.0 as usize) < KNOWN_COUNT && !tok.escaped() {
                    match tok.name {
                        known::yield_ if self.cx.is_generator => return self.yield_expr(),
                        known::await_ if self.cx.is_async => {
                            let left = self.unary()?;
                            return self.assign_rest(left, in_conditional);
                        }
                        known::async_ => match self.async_arrow(in_conditional)? {
                            Ok(arrow) => return Ok(arrow),
                            Err(left) => return self.assign_tail(left, in_conditional),
                        },
                        _ => {}
                    }
                }
                self.check_word(tok)?;
                self.bump()?;
                if self.at(T::Arrow) && !self.tok().newline() {
                    return self.arrow_from_name(tok, tok.start, false, in_conditional);
                }
                self.reference(tok)?
            }
            T::LParen => match self.paren(true, in_conditional)? {
                Ok(arrow) => return Ok(arrow),
                Err(primary) => primary,
            },
            T::Number | T::String | T::This | T::LBrace | T::LBracket => self.primary()?,
            T::Lt | T::Shl if self.ts => {
                return match self.generic_arrow(tok.start, false, in_conditional)? {
                    Some(arrow) => Ok(arrow),
                    None => self.type_assertion(),
                };
            }
            _ => {
                let left = self.binary_operand(0)?;
                return self.assign_rest(left, in_conditional);
            }
        };
        if matches!(self.kind(), T::Comma | T::RParen | T::Semi) {
            return Ok(primary);
        }
        self.assign_tail(primary, in_conditional)
    }

    /// Everything that may follow a primary expression.
    fn assign_tail(&mut self, primary: Expr, in_conditional: bool) -> Res<Expr> {
        let left = self.subscripts(primary, true)?;
        let left = self.postfix(left)?;
        self.assign_rest(left, in_conditional)
    }

    /// Binary operators, then `?:` or an assignment.
    fn assign_rest(&mut self, left: Expr, in_conditional: bool) -> Res<Expr> {
        let left = self.binary_rest(left, 0)?;
        let kind = self.kind();
        if kind == T::Question {
            // `(a?: T) => ...`: nothing else has these tokens after `?`.
            if self.ts && matches!(self.lx.peek_byte().0, b',' | b')' | b':' | b'=') {
                return Ok(left);
            }
            return self.conditional(left, in_conditional);
        }
        if !kind.is_assign() {
            return Ok(left);
        }
        self.assignment(left, kind)
    }

    /// The rest of `test ? then : otherwise`, at the `?`.
    #[inline(never)]
    fn conditional(&mut self, left: Expr, in_conditional: bool) -> Res<Expr> {
        let start = left.span.start;
        self.bump()?;
        let ts = self.ts;
        let then = self.allowing_in(|p| {
            p.in_conditional = ts;
            p.assign()
        })?;
        self.expect(T::Colon)?;
        self.in_conditional = in_conditional;
        let otherwise = self.assign()?;
        let kind = ExprKind::Conditional {
            test: Box::new(left),
            then: Box::new(then),
            otherwise: Box::new(otherwise),
        };
        Ok(expr(kind, self.span_from(start)))
    }

    /// The rest of an assignment, at its operator `kind`.
    #[inline(never)]
    fn assignment(&mut self, left: Expr, kind: T) -> Res<Expr> {
        let start = left.span.start;
        let named = matches!(left.kind, ExprKind::Ident(_));
        let kind = if kind == T::Eq {
            // The doubts about a literal on the left are settled.
            self.cover.pattern_only = None;
            let target = Box::new(self.convert_pattern(left, Target::Assignment)?);
            self.bump()?;
            let value = Box::new(self.assign()?);
            ExprKind::Assign {
                target,
                value,
                named,
            }
        } else if let Some(op) = kind.binary_op() {
            let target = Box::new(self.simple_target(left, true)?);
            self.bump()?;
            let value = Box::new(self.assign()?);
            ExprKind::AssignOp { op, target, value }
        } else {
            let op = match kind {
                T::AmpAmpEq => LogicalOp::And,
                T::PipePipeEq => LogicalOp::Or,
                _ => LogicalOp::Coalesce,
            };
            let target = Box::new(self.simple_target(left, false)?);
            self.bump()?;
            let value = Box::new(self.assign()?);
            ExprKind::AssignLogical {
                op,
                target,
                value,
                named,
            }
        };
        Ok(expr(kind, self.span_from(start)))
    }

    /// Checks the operand of `op=`, `++` or `--`, and drops parentheses.
    #[inline(never)]
    fn simple_target(&mut self, mut target: Expr, allow_call: bool) -> Res<Expr> {
        let span = target.span;
        if let ExprKind::Paren(inner) = &mut target.kind
            && matches!(inner.kind, ExprKind::Ident(_))
        {
            let inner = std::mem::take(&mut **inner);
            target = inner;
        }
        match target.kind {
            ExprKind::Ident(name) => self.check_eval_arguments(name, span)?,
            ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::PrivateMember { .. }
            | ExprKind::SuperMember(_)
            | ExprKind::SuperIndex(_) => {}
            // Annex B: fails when it runs.
            ExprKind::Call { .. } if allow_call && !self.cx.strict => {}
            _ => return error("Invalid left-hand side expression in assignment", span),
        }
        Ok(target)
    }

    #[inline(never)]
    fn yield_expr(&mut self) -> Res<Expr> {
        let tok = self.tok();
        if self.cx.in_params {
            return error(
                "Yield expression not allowed in formal parameter",
                tok.span(),
            );
        }
        self.cover.operator.get_or_insert(tok.span());
        self.bump()?;
        let no_operand = self.tok().newline()
            || matches!(
                self.kind(),
                T::RParen
                    | T::RBracket
                    | T::RBrace
                    | T::Comma
                    | T::Semi
                    | T::Colon
                    | T::In
                    | T::Eof
            );
        let delegate = !no_operand && self.eat(T::Star)?;
        let arg = if no_operand {
            None
        } else {
            Some(Box::new(self.assign()?))
        };
        Ok(expr(
            ExprKind::Yield { arg, delegate },
            self.span_from(tok.start),
        ))
    }

    // -- arrow functions ----------------------------------------------------

    /// At `async`. `Ok` is an arrow function; `Err` some other expression that
    /// starts here, read up to its first subscript.
    #[inline(never)]
    fn async_arrow(&mut self, in_conditional: bool) -> Res<Result<Expr, Expr>> {
        let tok = self.tok();
        let next = self.lx.peek();
        if !next.newline() {
            match next.kind {
                T::Ident => {
                    let state = self.lx.save();
                    self.bump()?;
                    let param = self.tok();
                    self.bump()?;
                    if self.at(T::Arrow) && !self.tok().newline() {
                        self.check_word(param)?;
                        let arrow = self.arrow_from_name(param, tok.start, true, in_conditional)?;
                        return Ok(Ok(arrow));
                    }
                    self.lx.restore(state);
                }
                T::LParen => return self.async_paren(in_conditional),
                T::Lt if self.ts => {
                    self.bump()?;
                    if let Some(arrow) = self.generic_arrow(tok.start, true, in_conditional)? {
                        return Ok(Ok(arrow));
                    }
                    return Ok(Err(expr(ExprKind::Ident(tok.name), tok.span())));
                }
                _ => {}
            }
        }
        Ok(Err(self.primary()?))
    }

    /// `async (...)`: a call or the head of an arrow function.
    #[inline(never)]
    fn async_paren(&mut self, in_conditional: bool) -> Res<Result<Expr, Expr>> {
        let tok = self.tok();
        let snapshot = (self.ts && in_conditional).then(|| Box::new(self.snapshot()));
        self.bump()?;
        let list = self.cover_list()?;
        let list = match self.arrow_head(list, tok.start, true, snapshot)? {
            ArrowHead::Arrow(arrow) => return Ok(Ok(arrow)),
            ArrowHead::Retry => return self.async_paren(in_conditional),
            ArrowHead::NotArrow(list) => list,
        };
        if list.typed {
            return self.unexpected();
        }
        self.check_not_pattern()?;
        self.rejoin(list.outer_flags, list.outer_cover, list.outer_deepest);
        let callee = Box::new(expr(ExprKind::Ident(tok.name), tok.span()));
        let kind = ExprKind::Call {
            callee,
            args: list.items,
            optional: false,
            direct_eval: false,
        };
        Ok(Err(expr(kind, self.span_from(tok.start))))
    }

    /// At `(`. `Ok` is an arrow function, `Err` a parenthesised expression.
    #[inline(never)]
    fn paren(&mut self, allow_arrow: bool, in_conditional: bool) -> Res<Result<Expr, Expr>> {
        let start = self.start();
        let snapshot = (self.ts && in_conditional).then(|| Box::new(self.snapshot()));
        let mut list = self.cover_list()?;
        if allow_arrow {
            list = match self.arrow_head(list, start, false, snapshot)? {
                ArrowHead::Arrow(arrow) => return Ok(Ok(arrow)),
                ArrowHead::Retry => return self.paren(allow_arrow, in_conditional),
                ArrowHead::NotArrow(list) => list,
            };
        }
        if list.typed || list.items.is_empty() {
            return self.unexpected();
        }
        if let Some(span) = list.bad_comma {
            return error("Unexpected token ','", span);
        }
        self.check_not_pattern()?;
        self.rejoin(list.outer_flags, list.outer_cover, list.outer_deepest);
        let span = self.span_from(start);
        let mut items = Vec::with_capacity(list.items.len());
        for item in list.items {
            match item {
                Argument::Expr(e) => items.push(e),
                Argument::Spread(e) => return error("Unexpected token '...'", e.span),
            }
        }
        if items.len() == 1
            && let Some(inner) = items.pop()
        {
            return Ok(Err(parenthesise(inner, span)));
        }
        Ok(Err(expr(ExprKind::Sequence(items), span)))
    }

    /// Returns to the state around a list that is not an arrow function's.
    #[inline(never)]
    fn rejoin(&mut self, outer_flags: FnFlags, outer_cover: Cover, outer_deepest: u32) {
        self.deepest = self.deepest.max(outer_deepest);
        let inner = std::mem::replace(&mut self.flags, outer_flags);
        merge_flags(&mut self.flags, inner);
        self.cover = merge_cover(outer_cover, self.cover);
    }

    /// Reads `( ... )` without deciding what it is.
    #[inline(never)]
    fn cover_list(&mut self) -> Res<CoverList> {
        let mut list = CoverList {
            items: Vec::new(),
            bad_comma: None,
            spread_comma: false,
            typed: false,
            outer_flags: std::mem::take(&mut self.flags),
            outer_cover: std::mem::take(&mut self.cover),
            outer_deepest: std::mem::replace(&mut self.deepest, self.depth),
        };
        self.bump()?;
        let allow_in = std::mem::replace(&mut self.cx.allow_in, true);
        while !self.at(T::RParen) {
            let is_spread = self.eat(T::Ellipsis)?;
            let mut item = self.assign_cover()?;
            if self.ts {
                item = self.cover_item_type(item, is_spread, &mut list.typed)?;
            }
            list.items.push(if is_spread {
                Argument::Spread(item)
            } else {
                Argument::Expr(item)
            });
            if self.at(T::RParen) {
                break;
            }
            let comma = self.tok().span();
            self.expect(T::Comma)?;
            if is_spread || self.at(T::RParen) {
                list.bad_comma = Some(comma);
                list.spread_comma |= is_spread;
            }
        }
        self.cx.allow_in = allow_in;
        self.bump()?;
        Ok(list)
    }

    /// `?`, `: T` and a default value after an arrow function parameter.
    #[inline(never)]
    fn cover_item_type(&mut self, item: Expr, is_spread: bool, typed: &mut bool) -> Res<Expr> {
        if self.at(T::Question) {
            self.bump_erased()?;
            *typed = true;
        }
        if !self.at(T::Colon) {
            return Ok(item);
        }
        *typed = true;
        self.ts_annotation()?;
        if is_spread || !self.at(T::Eq) {
            return Ok(item);
        }
        let start = item.span.start;
        let named = matches!(item.kind, ExprKind::Ident(_));
        let doubts = self.cover.pattern_only.take();
        let target = Box::new(self.convert_pattern(item, Target::Assignment)?);
        self.bump()?;
        let value = Box::new(self.assign()?);
        // Settled for this parameter, but not for the ones before it.
        self.cover.pattern_only = doubts.filter(|(span, _)| span.start < start);
        let kind = ExprKind::Assign {
            target,
            value,
            named,
        };
        Ok(expr(kind, self.span_from(start)))
    }

    /// After a list: reads the rest of the arrow function if it is one.
    /// `snapshot`, from before the list, is set in the middle of `?:`.
    #[inline(never)]
    fn arrow_head(
        &mut self,
        list: CoverList,
        start: u32,
        is_async: bool,
        snapshot: Option<Box<Snapshot>>,
    ) -> Res<ArrowHead> {
        if self.at(T::Arrow) && !self.tok().newline() {
            let arrow = self.arrow(list, start, is_async, snapshot.is_some())?;
            return Ok(ArrowHead::Arrow(arrow));
        }
        if !self.ts || !self.at(T::Colon) || self.ts_failed.contains(&start) {
            return Ok(ArrowHead::NotArrow(list));
        }
        let has_return_type = self.speculate(|p| {
            let end = p.lx.prev_end;
            p.bump_erased()?;
            p.ts_return_type()?;
            p.join_arrow_tail(end);
            Ok(p.at(T::Arrow) && !p.tok().newline())
        });
        if !has_return_type {
            return Ok(ArrowHead::NotArrow(list));
        }
        let Some(snapshot) = snapshot else {
            let arrow = self.arrow(list, start, is_async, false)?;
            return Ok(ArrowHead::Arrow(arrow));
        };
        // `a ? (b): c => d` needs a second `:` to hold a return type.
        if let Ok(arrow) = self.arrow(list, start, is_async, true)
            && self.at(T::Colon)
        {
            return Ok(ArrowHead::Arrow(arrow));
        }
        self.ts_failed.insert(start);
        self.restore(*snapshot);
        self.in_conditional = false;
        Ok(ArrowHead::Retry)
    }

    /// At the `<` of `<T>(x) => x`. `None`, with nothing consumed, when it is
    /// something else.
    #[inline(never)]
    fn generic_arrow(
        &mut self,
        start: u32,
        is_async: bool,
        in_conditional: bool,
    ) -> Res<Option<Expr>> {
        if self.ts_failed.contains(&start) {
            return Ok(None);
        }
        let mut list = None;
        let is_arrow = self.speculate(|p| {
            let head = p.start();
            p.ts_type_params()?;
            if !p.at(T::LParen) {
                return Ok(false);
            }
            p.join_arrow_head(head);
            list = Some(p.cover_list()?);
            if p.at(T::Colon) {
                let end = p.lx.prev_end;
                p.bump_erased()?;
                p.ts_return_type()?;
                p.join_arrow_tail(end);
            }
            Ok(p.at(T::Arrow) && !p.tok().newline())
        });
        match list {
            Some(list) if is_arrow => {
                Ok(Some(self.arrow(list, start, is_async, in_conditional)?))
            }
            _ => {
                self.ts_failed.insert(start);
                Ok(None)
            }
        }
    }

    #[cold]
    fn type_assertion(&mut self) -> Res<Expr> {
        let start = self.start();
        self.ts_type_args()?;
        let operand = self.unary()?;
        if self.transform_types || self.ambient {
            self.rewrite_assertion(start);
            return Ok(operand);
        }
        let span = self.span_from(start);
        unsupported_message(
            "The angle-bracket syntax for type assertions, `<T>expr`, is not supported in \
             type strip mode. Instead, use the 'as' syntax: `expr as T`.",
            span,
        )
    }

    /// `name => ...`, at the arrow.
    #[inline(never)]
    fn arrow_from_name(
        &mut self,
        param: Tok,
        start: u32,
        is_async: bool,
        in_conditional: bool,
    ) -> Res<Expr> {
        let item = expr(ExprKind::Ident(param.name), param.span());
        let is_await = param.name == known::await_;
        let list = CoverList {
            items: vec![Argument::Expr(item)],
            bad_comma: None,
            spread_comma: false,
            typed: false,
            outer_flags: std::mem::take(&mut self.flags),
            outer_cover: std::mem::take(&mut self.cover),
            outer_deepest: std::mem::replace(&mut self.deepest, self.depth),
        };
        self.cover.await_name = is_await.then(|| param.span());
        self.arrow(list, start, is_async, in_conditional)
    }

    /// At `=>`, with the parameters read but not yet converted.
    #[inline(never)]
    fn arrow(
        &mut self,
        list: CoverList,
        start: u32,
        is_async: bool,
        in_conditional: bool,
    ) -> Res<Expr> {
        if let Some(span) = self.cover.operator {
            return error(
                "Yield or await expression not allowed in formal parameter",
                span,
            );
        }
        if let Some(span) = self.cover.await_name.filter(|_| is_async) {
            return error("await is not allowed as a parameter name here", span);
        }
        if let Some(span) = list.bad_comma
            && (list.spread_comma || list.items.is_empty())
        {
            return error("Rest parameter must be last formal parameter", span);
        }
        let mut items = Vec::with_capacity(list.items.len());
        let mut rest = None;
        for item in list.items {
            match item {
                Argument::Expr(e) => items.push(self.convert_element(e, Target::Binding)?),
                Argument::Spread(e) => {
                    rest = Some(Box::new(self.convert_pattern(e, Target::Binding)?));
                }
            }
        }
        let params = Params::new(items, rest);

        // An outer async arrow's parameters may not even hold a nested arrow
        // with the name `await` in its own parameters.
        let await_name = self.cover.await_name;
        self.cover = Cover::default();
        let outer = self.cx;
        self.cx = Context {
            is_async,
            is_generator: false,
            in_params: false,
            allow_return: true,
            in_static_block: false,
            top_level_await: false,
            in_loop: false,
            in_switch: false,
            first_label: self.labels.len() as u32,
            ..outer
        };
        self.scopes.push(true);
        self.declare_params(&params)?;
        self.bump()?;
        let body_start = self.start();
        let mut known = None;
        let body = if self.at(T::LBrace) {
            self.cx.allow_in = true;
            known = self.known_body(start);
            match known {
                Some(known) => self.skip_body(known)?,
                None => self.function_body(params.simple)?,
            }
        } else {
            self.in_conditional = in_conditional;
            let value = self.assign()?;
            let span = value.span;
            vec![Stmt {
                kind: StmtKind::Return(Some(value)),
                span,
            }]
        };
        if self.cx.strict && !outer.strict {
            self.check_strict_params(&params)?;
        }
        self.pop_scope()?;
        let flags = self.flags;
        let mut function = Function {
            name: None,
            kind: FnKind::Arrow,
            is_async,
            is_generator: false,
            params,
            body,
            strict: self.cx.strict,
            flags,
            span: self.span_from(start),
            body_span: self.span_from(body_start),
            late: None,
        };
        // Whether TypeScript's `(a): b => c` is an arrow function depends on more
        // than what follows.
        if !self.ts {
            let resume = Resume {
                at: start,
                start,
                name: None,
                is_expression: true,
                kind: FnKind::Arrow,
                is_async,
                is_generator: false,
                cx: outer,
            };
            self.leave_out(&mut function, known, resume);
        }
        self.deepest = self.deepest.max(list.outer_deepest);
        self.cx = outer;
        self.flags = list.outer_flags;
        merge_flags(&mut self.flags, flags);
        self.cover = list.outer_cover;
        self.cover.await_name = self.cover.await_name.or(await_name);
        let span = function.span;
        Ok(expr(ExprKind::Function(Box::new(function)), span))
    }

    // -- operators ----------------------------------------------------------

    fn binary(&mut self, min: u8) -> Res<Expr> {
        let left = self.binary_operand(min)?;
        self.binary_rest(left, min)
    }

    fn binary_operand(&mut self, min: u8) -> Res<Expr> {
        if !self.at(T::Private) {
            return self.unary();
        }
        self.private_in(min)
    }

    /// `#x in object`
    #[inline(never)]
    fn private_in(&mut self, min: u8) -> Res<Expr> {
        let tok = self.tok();
        self.bump()?;
        if !self.at(T::In) || !self.cx.allow_in || min >= PREC_RELATIONAL {
            return self.unexpected_token(tok);
        }
        self.use_private(tok.name, tok.span())?;
        self.bump()?;
        let right = Box::new(self.binary(PREC_RELATIONAL)?);
        let kind = ExprKind::PrivateIn {
            name: tok.name,
            right,
        };
        Ok(expr(kind, self.span_from(tok.start)))
    }

    /// Reads operators that bind tighter than `min`, looping along the left.
    fn binary_rest(&mut self, mut left: Expr, min: u8) -> Res<Expr> {
        let mut logical = Logical::None;
        loop {
            let tok = self.tok();
            let precedence = tok.kind.precedence();
            if precedence <= min {
                if self.ts && tok.kind == T::Ident && min < PREC_RELATIONAL && self.ts_as()? {
                    logical = Logical::None;
                    continue;
                }
                break;
            }
            if tok.kind == T::In && !self.cx.allow_in {
                break;
            }
            self.bump()?;
            let right = if tok.kind == T::StarStar {
                self.enter()?;
                let right = self.binary(PREC_EXP - 1)?;
                self.leave();
                right
            } else {
                self.binary(precedence)?
            };
            let span = Span::new(left.span.start, self.lx.prev_end);
            let (left_box, right_box) = (Box::new(left), Box::new(right));
            left = if let Some(op) = tok.kind.binary_op() {
                logical = Logical::None;
                let kind = ExprKind::Binary {
                    op,
                    left: left_box,
                    right: right_box,
                };
                expr(kind, span)
            } else {
                let (op, group) = match tok.kind {
                    T::AmpAmp => (LogicalOp::And, Logical::AndOr),
                    T::PipePipe => (LogicalOp::Or, Logical::AndOr),
                    _ => (LogicalOp::Coalesce, Logical::Coalesce),
                };
                let clash = |other: Logical| other != Logical::None && other != group;
                if clash(logical) || clash(logical_tail(&right_box, self.lx.src)) {
                    return self.unexpected_token(tok);
                }
                logical = group;
                let kind = ExprKind::Logical {
                    op,
                    left: left_box,
                    right: right_box,
                };
                expr(kind, span)
            };
        }
        Ok(left)
    }

    pub(super) fn unary(&mut self) -> Res<Expr> {
        let tok = self.tok();
        let op = match tok.kind {
            T::Bang => UnaryOp::Not,
            T::Tilde => UnaryOp::BitNot,
            T::Plus => UnaryOp::Plus,
            T::Minus => UnaryOp::Neg,
            T::TypeOf => UnaryOp::Typeof,
            T::Void => UnaryOp::Void,
            T::Delete => UnaryOp::Delete,
            T::PlusPlus | T::MinusMinus => return self.prefix_update(tok),
            T::Ident if tok.is(known::await_) && self.cx.is_async => return self.await_expr(),
            T::Lt | T::Shl if self.ts => return self.type_assertion(),
            _ => {
                let primary = self.primary()?;
                let left = self.subscripts(primary, true)?;
                return self.postfix(left);
            }
        };
        self.bump()?;
        let arg = self.unary_operand()?;
        if op == UnaryOp::Delete {
            self.check_delete(&arg)?;
        }
        let arg = Box::new(arg);
        Ok(expr(ExprKind::Unary { op, arg }, self.span_from(tok.start)))
    }

    fn unary_operand(&mut self) -> Res<Expr> {
        self.enter()?;
        let arg = self.unary()?;
        self.leave();
        if self.at(T::StarStar) {
            return error(
                "Unary operator used immediately before exponentiation expression. \
                 Parenthesis must be used to disambiguate operator precedence",
                self.tok().span(),
            );
        }
        Ok(arg)
    }

    #[inline(never)]
    fn check_delete(&self, arg: &Expr) -> Res<()> {
        let mut inner = arg;
        while let ExprKind::Paren(e) | ExprKind::OptionalChain(e) = &inner.kind {
            inner = e;
        }
        match inner.kind {
            ExprKind::Ident(_) if self.cx.strict => error(
                "Delete of an unqualified identifier in strict mode.",
                arg.span,
            ),
            ExprKind::PrivateMember { .. } => error("Private fields can not be deleted", arg.span),
            _ => Ok(()),
        }
    }

    #[inline(never)]
    fn prefix_update(&mut self, tok: Tok) -> Res<Expr> {
        self.bump()?;
        self.enter()?;
        let arg = self.unary()?;
        self.leave();
        let kind = ExprKind::Update {
            op: update_op(tok.kind),
            prefix: true,
            arg: Box::new(self.simple_target(arg, true)?),
        };
        Ok(expr(kind, self.span_from(tok.start)))
    }

    #[inline]
    fn postfix(&mut self, left: Expr) -> Res<Expr> {
        let tok = self.tok();
        if !matches!(tok.kind, T::PlusPlus | T::MinusMinus) || tok.newline() {
            return Ok(left);
        }
        let start = left.span.start;
        let arg = Box::new(self.simple_target(left, true)?);
        self.bump()?;
        let kind = ExprKind::Update {
            op: update_op(tok.kind),
            prefix: false,
            arg,
        };
        Ok(expr(kind, self.span_from(start)))
    }

    #[inline(never)]
    fn await_expr(&mut self) -> Res<Expr> {
        let tok = self.tok();
        if self.cx.in_params {
            return error(
                "Illegal await-expression in formal parameters of async function",
                tok.span(),
            );
        }
        self.cover.operator.get_or_insert(tok.span());
        self.has_top_level_await |= self.cx.top_level_await;
        self.bump()?;
        let arg = Box::new(self.unary_operand()?);
        Ok(expr(ExprKind::Await(arg), self.span_from(tok.start)))
    }

    // -- left-hand sides ----------------------------------------------------

    /// Member accesses, calls and tagged templates after `left`.
    pub(super) fn subscripts(&mut self, mut left: Expr, allow_call: bool) -> Res<Expr> {
        let start = left.span.start;
        let mut in_chain = false;
        loop {
            let tok = self.tok();
            let kind = match tok.kind {
                T::Dot => {
                    self.bump()?;
                    self.member(left, false)?
                }
                T::LBracket => self.index(left, false)?,
                T::LParen if allow_call => {
                    let direct_eval = !in_chain && is_eval(&left);
                    self.flags.uses_direct_eval |= direct_eval;
                    ExprKind::Call {
                        callee: Box::new(left),
                        args: self.arguments()?,
                        optional: false,
                        direct_eval,
                    }
                }
                T::QuestionDot => {
                    if !allow_call {
                        return error("Invalid optional chain from new expression", tok.span());
                    }
                    in_chain = true;
                    self.bump()?;
                    if self.ts && matches!(self.kind(), T::Lt | T::Shl) {
                        self.ts_type_args()?;
                        if !self.at(T::LParen) {
                            return self.unexpected();
                        }
                    }
                    match self.kind() {
                        T::LParen => ExprKind::Call {
                            callee: Box::new(left),
                            args: self.arguments()?,
                            optional: true,
                            direct_eval: false,
                        },
                        T::LBracket => self.index(left, true)?,
                        _ => self.member(left, true)?,
                    }
                }
                T::TemplateHead | T::TemplateTail => {
                    if in_chain {
                        return error("Invalid tagged template on optional chain", tok.span());
                    }
                    ExprKind::TaggedTemplate {
                        tag: Box::new(left),
                        quasi: Box::new(self.template(true)?),
                    }
                }
                T::Bang if self.ts && !tok.newline() => {
                    self.bump_erased()?;
                    continue;
                }
                T::Lt | T::Shl if self.ts && self.ts_call_type_args() => continue,
                _ => break,
            };
            left = expr(kind, self.span_from(start));
        }
        if in_chain {
            let span = left.span;
            left = expr(ExprKind::OptionalChain(Box::new(left)), span);
        }
        Ok(left)
    }

    pub(super) fn member(&mut self, object: Expr, optional: bool) -> Res<ExprKind> {
        let tok = self.tok();
        let object = Box::new(object);
        if tok.kind.is_name() {
            self.bump()?;
            return Ok(ExprKind::Member {
                object,
                property: tok.name,
                optional,
            });
        }
        if tok.kind != T::Private {
            return self.unexpected();
        }
        self.bump()?;
        self.use_private(tok.name, tok.span())?;
        Ok(ExprKind::PrivateMember {
            object,
            name: tok.name,
            optional,
        })
    }

    fn index(&mut self, object: Expr, optional: bool) -> Res<ExprKind> {
        Ok(ExprKind::Index {
            object: Box::new(object),
            index: Box::new(self.bracketed()?),
            optional,
        })
    }

    /// `[ Expression ]`
    #[inline(never)]
    fn bracketed(&mut self) -> Res<Expr> {
        self.bump()?;
        let index = self.allowing_in(Self::expression)?;
        self.expect(T::RBracket)?;
        Ok(index)
    }

    pub(super) fn arguments(&mut self) -> Res<Vec<Argument>> {
        self.expect(T::LParen)?;
        let allow_in = std::mem::replace(&mut self.cx.allow_in, true);
        let first = self.arg_stack.len();
        while !self.at(T::RParen) {
            let arg = if self.eat(T::Ellipsis)? {
                Argument::Spread(self.assign()?)
            } else {
                Argument::Expr(self.assign()?)
            };
            self.arg_stack.push(arg);
            if !self.at(T::RParen) {
                self.expect(T::Comma)?;
            }
        }
        self.cx.allow_in = allow_in;
        self.bump()?;
        Ok(self.arg_stack.drain(first..).collect())
    }

    #[inline(never)]
    fn new_expr(&mut self) -> Res<Expr> {
        let start = self.start();
        self.bump()?;
        if self.eat(T::Dot)? {
            if !self.at_word(known::target) {
                return self.unexpected();
            }
            self.bump()?;
            let span = self.span_from(start);
            if !self.cx.allow_new_target {
                return error("new.target expression is not allowed here", span);
            }
            self.flags.uses_new_target = true;
            return Ok(expr(ExprKind::NewTarget, span));
        }
        self.enter()?;
        let starts_import = self.at(T::Import);
        let callee = if self.at(T::Super) {
            self.super_expr(false)?
        } else {
            self.primary()?
        };
        if starts_import && matches!(callee.kind, ExprKind::ImportCall { .. }) {
            return error("Cannot use new with import", callee.span);
        }
        let callee = Box::new(self.subscripts(callee, false)?);
        self.leave();
        let args = if self.at(T::LParen) {
            self.arguments()?
        } else {
            Vec::new()
        };
        Ok(expr(ExprKind::New { callee, args }, self.span_from(start)))
    }

    #[inline(never)]
    fn super_expr(&mut self, allow_call: bool) -> Res<Expr> {
        let tok = self.tok();
        self.bump()?;
        if self.ts && self.at(T::Lt) {
            self.ts_type_args()?;
        }
        let kind = match self.kind() {
            T::Dot if self.cx.allow_super_property => {
                self.bump()?;
                let name = self.tok();
                if !name.kind.is_name() {
                    return self.unexpected();
                }
                self.bump()?;
                ExprKind::SuperMember(name.name)
            }
            T::LBracket if self.cx.allow_super_property => {
                ExprKind::SuperIndex(Box::new(self.bracketed()?))
            }
            T::LParen if allow_call && self.cx.allow_super_call => {
                ExprKind::SuperCall(self.arguments()?)
            }
            _ => return error("'super' keyword unexpected here", tok.span()),
        };
        self.flags.uses_super = true;
        Ok(expr(kind, self.span_from(tok.start)))
    }

    /// `import(...)`, `import.defer(...)`, `import.source(...)`, `import.meta`
    #[inline(never)]
    fn import_expr(&mut self) -> Res<Expr> {
        let start = self.start();
        self.bump()?;
        let mut phase = ImportPhase::Evaluation;
        if self.eat(T::Dot)? {
            let tok = self.tok();
            if tok.is(known::meta) {
                self.bump()?;
                let span = self.span_from(start);
                if self.kind != SourceKind::Module {
                    return error("Cannot use 'import.meta' outside a module", span);
                }
                return Ok(expr(ExprKind::ImportMeta, span));
            }
            phase = if tok.is(known::defer) {
                ImportPhase::Defer
            } else if tok.is(known::source) {
                ImportPhase::Source
            } else {
                return self.unexpected();
            };
            self.bump()?;
        }
        self.expect(T::LParen)?;
        let (specifier, options) = self.allowing_in(|p| {
            let specifier = Box::new(p.assign()?);
            let mut options = None;
            if p.eat(T::Comma)? && !p.at(T::RParen) {
                options = Some(Box::new(p.assign()?));
                p.eat(T::Comma)?;
            }
            Ok((specifier, options))
        })?;
        self.expect(T::RParen)?;
        let kind = ExprKind::ImportCall {
            phase,
            specifier,
            options,
        };
        Ok(expr(kind, self.span_from(start)))
    }

    // -- primary expressions ------------------------------------------------

    /// A use of the identifier `tok`, already consumed and checked.
    fn reference(&mut self, tok: Tok) -> Res<Expr> {
        if tok.name == known::arguments {
            if self.cx.no_arguments {
                return error(
                    "'arguments' is not allowed in class field initializer or static \
                     initialization block",
                    tok.span(),
                );
            }
            self.flags.uses_arguments = true;
        }
        Ok(expr(ExprKind::Ident(tok.name), tok.span()))
    }

    pub(super) fn primary(&mut self) -> Res<Expr> {
        let tok = self.tok();
        let kind = match tok.kind {
            T::Ident => {
                if tok.is(known::async_) {
                    let next = self.lx.peek();
                    if next.kind == T::Function && !next.newline() {
                        self.bump()?;
                        return self.function_expr(tok.start, true);
                    }
                }
                self.check_word(tok)?;
                self.bump()?;
                return self.reference(tok);
            }
            T::This => {
                self.flags.uses_this = true;
                ExprKind::This
            }
            T::Null => ExprKind::Null,
            T::True => ExprKind::Bool(true),
            T::False => ExprKind::Bool(false),
            T::Number => {
                self.check_octal(tok)?;
                ExprKind::Number(tok.number)
            }
            T::BigInt => ExprKind::BigInt(self.lx.bigint_digits(tok)),
            T::String => {
                self.check_octal(tok)?;
                ExprKind::String(tok.name)
            }
            T::Slash | T::SlashEq => {
                let (pattern, flags) = self.lx.rescan_regexp()?;
                let span = self.tok().span();
                self.regexps.push(RegExpLiteral {
                    pattern,
                    flags,
                    span,
                });
                ExprKind::RegExp { pattern, flags }
            }
            T::LBracket => return self.array_literal(),
            T::LBrace => return self.object_literal(),
            T::LParen => match self.paren(false, false)? {
                Ok(e) | Err(e) => return Ok(e),
            },
            T::Function => return self.function_expr(tok.start, false),
            T::Class | T::At => {
                let decorators = self.decorators()?;
                if !self.at(T::Class) {
                    return self.unexpected();
                }
                let class = Box::new(self.class(false, decorators)?);
                let span = class.span;
                return Ok(expr(ExprKind::Class(class), span));
            }
            T::TemplateHead | T::TemplateTail => {
                let template = Box::new(self.template(false)?);
                return Ok(expr(
                    ExprKind::Template(template),
                    self.span_from(tok.start),
                ));
            }
            T::New => return self.new_expr(),
            T::Super => return self.super_expr(true),
            T::Import => return self.import_expr(),
            _ => return self.unexpected(),
        };
        self.bump()?;
        Ok(expr(kind, self.span_from(tok.start)))
    }

    #[inline(never)]
    fn template(&mut self, tagged: bool) -> Res<Template> {
        let mut template = Template {
            quasis: Vec::new(),
            exprs: Vec::new(),
        };
        loop {
            let tok = self.tok();
            let cooked = self.lx.cooked;
            if cooked.is_none() && !tagged {
                return error("Invalid escape sequence in template", tok.span());
            }
            template.quasis.push(TemplatePart {
                cooked,
                raw: tok.name,
            });
            self.bump()?;
            if tok.kind == T::TemplateTail {
                return Ok(template);
            }
            template.exprs.push(self.allowing_in(Self::expression)?);
            if !self.at(T::RBrace) {
                return self.unexpected();
            }
            self.lx.rescan_template()?;
        }
    }

    #[inline(never)]
    fn array_literal(&mut self) -> Res<Expr> {
        let start = self.start();
        self.bump()?;
        let allow_in = std::mem::replace(&mut self.cx.allow_in, true);
        let mut elements = Vec::new();
        while !self.at(T::RBracket) {
            if self.eat(T::Comma)? {
                elements.push(ArrayElement::Hole);
                continue;
            }
            if self.eat(T::Ellipsis)? {
                elements.push(ArrayElement::Spread(self.assign_cover()?));
                if self.at(T::Comma) {
                    self.spread_commas.insert(start);
                }
            } else {
                elements.push(ArrayElement::Expr(self.assign_cover()?));
            }
            if !self.at(T::RBracket) {
                self.expect(T::Comma)?;
            }
        }
        self.cx.allow_in = allow_in;
        self.bump()?;
        Ok(expr(ExprKind::Array(elements), self.span_from(start)))
    }

    #[inline(never)]
    fn object_literal(&mut self) -> Res<Expr> {
        let start = self.start();
        self.bump()?;
        let allow_in = std::mem::replace(&mut self.cx.allow_in, true);
        let mut members = Vec::new();
        let mut has_proto = false;
        while !self.at(T::RBrace) {
            if self.eat(T::Ellipsis)? {
                members.push(ObjectMember::Spread(self.assign_cover()?));
                if self.at(T::Comma) {
                    self.spread_commas.insert(start);
                }
            } else {
                members.push(self.object_member(&mut has_proto)?);
            }
            if !self.at(T::RBrace) {
                self.expect(T::Comma)?;
            }
        }
        self.cx.allow_in = allow_in;
        self.bump()?;
        Ok(expr(ExprKind::Object(members), self.span_from(start)))
    }

    #[inline(never)]
    fn object_member(&mut self, has_proto: &mut bool) -> Res<ObjectMember> {
        let tok = self.tok();
        let mut kind = MethodKind::Method;
        let (mut is_async, mut is_generator) = (false, false);
        let mut is_method = true;
        let key = if tok.is(known::get) || tok.is(known::set) || tok.is(known::async_) {
            self.bump()?;
            if matches!(
                self.kind(),
                T::Comma | T::RBrace | T::Colon | T::LParen | T::Eq | T::Lt
            ) {
                is_method = false;
                PropKey::Name(tok.name)
            } else if tok.name == known::async_ {
                if self.tok().newline() {
                    return self.unexpected();
                }
                is_async = true;
                is_generator = self.eat(T::Star)?;
                self.property_key()?
            } else {
                kind = if tok.name == known::get {
                    MethodKind::Get
                } else {
                    MethodKind::Set
                };
                self.property_key()?
            }
        } else if self.eat(T::Star)? {
            is_generator = true;
            self.property_key()?
        } else {
            is_method = false;
            self.property_key()?
        };
        if is_method || self.at(T::LParen) || self.ts && self.at(T::Lt) {
            let fn_kind = match kind {
                MethodKind::Method => FnKind::Method,
                MethodKind::Get => FnKind::Getter,
                MethodKind::Set => FnKind::Setter,
            };
            let function = self.method(tok.start, fn_kind, is_async, is_generator)?;
            let Some(function) = function else {
                return self.unexpected();
            };
            return Ok(ObjectMember::Method {
                key,
                kind,
                function,
            });
        }
        if self.eat(T::Colon)? {
            if matches!(key, PropKey::Name(known::proto)) {
                if *has_proto && self.cover.pattern_only.is_none() {
                    self.cover.pattern_only = Some((
                        tok.span(),
                        "Duplicate __proto__ fields are not allowed in object literals",
                    ));
                }
                *has_proto = true;
            }
            return Ok(ObjectMember::Prop {
                key,
                value: self.assign_cover()?,
                shorthand: false,
            });
        }
        if tok.kind != T::Ident {
            return self.unexpected_shorthand(tok);
        }
        self.check_word(tok)?;
        let mut value = self.reference(tok)?;
        if self.at(T::Eq) {
            // Only valid if the literal becomes a pattern.
            self.check_eval_arguments(tok.name, tok.span())?;
            let message = "Invalid shorthand property initializer";
            let doubt = (self.tok().span(), message);
            self.bump()?;
            let default = Box::new(self.assign()?);
            self.cover.pattern_only.get_or_insert(doubt);
            let target = Box::new(Pattern {
                kind: PatternKind::Ident(tok.name),
                span: tok.span(),
            });
            let kind = ExprKind::Assign {
                target,
                value: default,
                named: true,
            };
            value = expr(kind, self.span_from(tok.start));
        }
        Ok(ObjectMember::Prop {
            key,
            value,
            shorthand: true,
        })
    }

    /// Any property key but a private name.
    #[inline(never)]
    pub(super) fn property_key(&mut self) -> Res<PropKey> {
        let tok = self.tok();
        let key = match tok.kind {
            T::String => {
                self.check_octal(tok)?;
                PropKey::Name(tok.name)
            }
            T::Number => {
                self.check_octal(tok)?;
                PropKey::Number(tok.number)
            }
            T::BigInt => PropKey::BigInt(self.lx.bigint_digits(tok)),
            T::LBracket => {
                self.bump()?;
                let key = self.allowing_in(Self::assign)?;
                self.expect(T::RBracket)?;
                return Ok(PropKey::Computed(Box::new(key)));
            }
            kind if kind.is_name() => PropKey::Name(tok.name),
            _ => return self.unexpected(),
        };
        self.bump()?;
        Ok(key)
    }
}

/// The logical operator at the root of an operand without parentheses.
fn logical_tail(operand: &Expr, src: &[u8]) -> Logical {
    match &operand.kind {
        ExprKind::Logical { op, left, .. } => {
            // Parentheses widen the span, so the left operand starts later,
            // unless it is parenthesised itself.
            let widened =
                src[operand.span.start as usize] == b'(' && left.span.start != operand.span.start;
            match op {
                _ if widened => Logical::None,
                LogicalOp::Coalesce => Logical::Coalesce,
                _ => Logical::AndOr,
            }
        }
        _ => Logical::None,
    }
}

fn update_op(kind: T) -> UpdateOp {
    if kind == T::PlusPlus {
        UpdateOp::Inc
    } else {
        UpdateOp::Dec
    }
}

/// Whether a callee makes a direct eval. `(eval)(x)` is one too: parentheses
/// keep a reference what it is.
pub(super) fn is_eval(mut callee: &Expr) -> bool {
    while let ExprKind::Paren(inner) = &callee.kind {
        callee = inner;
    }
    matches!(callee.kind, ExprKind::Ident(known::eval))
}
