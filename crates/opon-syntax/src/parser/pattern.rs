//! Binding patterns, and the conversion of expressions to patterns.

use super::Parser;
use super::scope::DeclKind;
use crate::ast::*;
use crate::lexer::{Res, error};
use crate::names::known;
use crate::token::{T, Tok};

/// What a converted expression becomes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// The whole left side of `=` or of a `for` head.
    Assignment,
    /// A part of an assignment pattern.
    Element,
    /// A parameter of an arrow function, or a part of one.
    Binding,
}

const INVALID_TARGET: &str = "Invalid destructuring assignment target";
const REST_LAST: &str = "Rest element must be last element";

impl Parser<'_> {
    /// Parses a binding identifier or pattern. `declare` is `None` for the
    /// parameters of function types, which bind nothing.
    pub(super) fn binding_pattern(&mut self, declare: Option<DeclKind>) -> Res<Pattern> {
        let tok = self.tok();
        let kind = match tok.kind {
            T::Ident => {
                self.bind(tok, declare)?;
                self.bump()?;
                PatternKind::Ident(tok.name)
            }
            T::LBracket => {
                self.enter()?;
                let kind = self.allowing_in(|p| p.array_binding(declare))?;
                self.leave();
                kind
            }
            T::LBrace => {
                self.enter()?;
                let kind = self.allowing_in(|p| p.object_binding(declare))?;
                self.leave();
                kind
            }
            _ => return self.unexpected(),
        };
        Ok(Pattern {
            kind,
            span: self.span_from(tok.start),
        })
    }

    fn bind(&mut self, tok: Tok, declare: Option<DeclKind>) -> Res<()> {
        self.check_binding(tok)?;
        let Some(kind) = declare else {
            return Ok(());
        };
        if kind == DeclKind::Lexical && tok.name == known::let_ {
            return error("let is disallowed as a lexically bound name", tok.span());
        }
        self.declare(tok.name, kind, tok.start)
    }

    fn array_binding(&mut self, declare: Option<DeclKind>) -> Res<PatternKind> {
        self.bump()?;
        let mut elements = Vec::new();
        let mut rest = None;
        while !self.at(T::RBracket) {
            if self.eat(T::Comma)? {
                elements.push(None);
                continue;
            }
            if self.eat(T::Ellipsis)? {
                rest = Some(Box::new(self.binding_pattern(declare)?));
                if self.at(T::Comma) {
                    return error(REST_LAST, self.tok().span());
                }
                break;
            }
            let target = self.binding_pattern(declare)?;
            elements.push(Some(self.with_default(target)?));
            if !self.at(T::RBracket) {
                self.expect(T::Comma)?;
            }
        }
        self.expect(T::RBracket)?;
        Ok(PatternKind::Array { elements, rest })
    }

    fn object_binding(&mut self, declare: Option<DeclKind>) -> Res<PatternKind> {
        self.bump()?;
        let mut props = Vec::new();
        let mut rest = None;
        while !self.at(T::RBrace) {
            if self.eat(T::Ellipsis)? {
                if !self.at(T::Ident) {
                    return self.unexpected();
                }
                rest = Some(Box::new(self.binding_pattern(declare)?));
                if self.at(T::Comma) {
                    return error(REST_LAST, self.tok().span());
                }
                break;
            }
            let tok = self.tok();
            let key = self.property_key()?;
            let target = if self.eat(T::Colon)? {
                self.binding_pattern(declare)?
            } else {
                // `{ a }` binds its key.
                if tok.kind != T::Ident {
                    return self.unexpected_shorthand(tok);
                }
                self.bind(tok, declare)?;
                Pattern {
                    kind: PatternKind::Ident(tok.name),
                    span: tok.span(),
                }
            };
            let value = self.with_default(target)?;
            props.push(PatternProp { key, value });
            if !self.at(T::RBrace) {
                self.expect(T::Comma)?;
            }
        }
        self.expect(T::RBrace)?;
        Ok(PatternKind::Object { props, rest })
    }

    pub(super) fn with_default(&mut self, target: Pattern) -> Res<PatternElement> {
        let default = if self.eat(T::Eq)? {
            Some(self.assign()?)
        } else {
            None
        };
        Ok(PatternElement { target, default })
    }

    /// A key without a value: names the key if it cannot stand alone.
    pub(super) fn unexpected_shorthand<V>(&self, tok: Tok) -> Res<V> {
        if tok.kind.is_name() {
            return self.unexpected_token(tok);
        }
        self.unexpected()
    }

    // -- conversion ---------------------------------------------------------

    /// The span of a parenthesised expression covers the parentheses.
    fn is_parenthesised(&self, span: Span) -> bool {
        self.lx.src.get(span.start as usize) == Some(&b'(')
    }

    /// Reinterprets an expression as an assignment target or a parameter.
    pub(super) fn convert_pattern(&mut self, mut expr: Expr, target: Target) -> Res<Pattern> {
        let span = expr.span;
        let kind = match &mut expr.kind {
            ExprKind::Ident(name) => {
                self.check_eval_arguments(*name, span)?;
                PatternKind::Ident(*name)
            }
            ExprKind::Paren(inner) if target != Target::Binding => match inner.kind {
                ExprKind::Ident(name) => {
                    self.check_eval_arguments(name, span)?;
                    PatternKind::Ident(name)
                }
                _ => return self.invalid_target(span, target),
            },
            ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::PrivateMember { .. }
            | ExprKind::SuperMember(_)
            | ExprKind::SuperIndex(_)
                if target != Target::Binding =>
            {
                PatternKind::Expr(Box::new(expr))
            }
            // Annex B: `f() = 1` throws when it runs.
            ExprKind::Call { .. } if target == Target::Assignment && !self.cx.strict => {
                PatternKind::Expr(Box::new(expr))
            }
            ExprKind::Array(elements) if !self.is_parenthesised(span) => {
                let elements = std::mem::take(elements);
                self.array_to_pattern(elements, span, target)?
            }
            ExprKind::Object(members) if !self.is_parenthesised(span) => {
                let members = std::mem::take(members);
                self.object_to_pattern(members, span, target)?
            }
            _ => return self.invalid_target(span, target),
        };
        Ok(Pattern { kind, span })
    }

    #[cold]
    fn invalid_target<V>(&self, span: Span, target: Target) -> Res<V> {
        let message = match target {
            Target::Assignment => "Invalid left-hand side in assignment",
            Target::Element | Target::Binding => INVALID_TARGET,
        };
        error(message, span)
    }

    fn array_to_pattern(
        &mut self,
        items: Vec<ArrayElement>,
        span: Span,
        target: Target,
    ) -> Res<PatternKind> {
        let inner = part_of(target);
        let mut elements = Vec::with_capacity(items.len());
        let mut rest = None;
        for item in items {
            if rest.is_some() {
                return error(REST_LAST, span);
            }
            match item {
                ArrayElement::Hole => elements.push(None),
                ArrayElement::Expr(e) => elements.push(Some(self.convert_element(e, inner)?)),
                ArrayElement::Spread(e) => rest = Some(Box::new(self.convert_pattern(e, inner)?)),
            }
        }
        if rest.is_some() && self.spread_commas.contains(&span.start) {
            return error(REST_LAST, span);
        }
        Ok(PatternKind::Array { elements, rest })
    }

    fn object_to_pattern(
        &mut self,
        members: Vec<ObjectMember>,
        span: Span,
        target: Target,
    ) -> Res<PatternKind> {
        let inner = part_of(target);
        let mut props = Vec::with_capacity(members.len());
        let mut rest = None;
        for member in members {
            if rest.is_some() {
                return error(REST_LAST, span);
            }
            match member {
                ObjectMember::Prop { key, value, .. } => props.push(PatternProp {
                    key,
                    value: self.convert_element(value, inner)?,
                }),
                ObjectMember::Method { function, .. } => {
                    return error(INVALID_TARGET, function.span);
                }
                ObjectMember::Spread(e) => {
                    let e_span = e.span;
                    let pattern = self.convert_pattern(e, inner)?;
                    if matches!(
                        pattern.kind,
                        PatternKind::Array { .. } | PatternKind::Object { .. }
                    ) {
                        return error(
                            "`...` must be followed by an assignable reference in assignment contexts",
                            e_span,
                        );
                    }
                    rest = Some(Box::new(pattern));
                }
            }
        }
        if rest.is_some() && self.spread_commas.contains(&span.start) {
            return error(REST_LAST, span);
        }
        Ok(PatternKind::Object { props, rest })
    }

    /// Converts `target` or `target = default`.
    pub(super) fn convert_element(
        &mut self,
        mut expr: Expr,
        target: Target,
    ) -> Res<PatternElement> {
        let span = expr.span;
        if let ExprKind::Assign {
            target: left,
            value,
            ..
        } = &mut expr.kind
        {
            // `(a = 1)` starts before its target; it is not a default.
            if left.span.start != span.start {
                return self.invalid_target(span, target);
            }
            if target == Target::Binding {
                self.check_is_binding(left)?;
            } else if matches!(&left.kind, PatternKind::Expr(e) if matches!(e.kind, ExprKind::Call { .. }))
            {
                return self.invalid_target(span, target);
            }
            let empty = Pattern {
                kind: PatternKind::Ident(known::empty),
                span,
            };
            return Ok(PatternElement {
                target: std::mem::replace(left, empty),
                default: Some(std::mem::take(&mut **value)),
            });
        }
        Ok(PatternElement {
            target: self.convert_pattern(expr, target)?,
            default: None,
        })
    }

    /// An assignment pattern that must also be valid as a binding pattern:
    /// plain names only, without parentheses.
    fn check_is_binding(&self, pattern: &Pattern) -> Res<()> {
        match &pattern.kind {
            PatternKind::Ident(_) if !self.is_parenthesised(pattern.span) => {}
            PatternKind::Ident(_) | PatternKind::Expr(_) => {
                return error(INVALID_TARGET, pattern.span);
            }
            PatternKind::Array { elements, rest } => {
                for element in elements.iter().flatten() {
                    self.check_is_binding(&element.target)?;
                }
                if let Some(rest) = rest {
                    self.check_is_binding(rest)?;
                }
            }
            PatternKind::Object { props, rest } => {
                for prop in props {
                    self.check_is_binding(&prop.value.target)?;
                }
                if let Some(rest) = rest {
                    self.check_is_binding(rest)?;
                }
            }
        }
        Ok(())
    }
}

fn part_of(target: Target) -> Target {
    match target {
        Target::Binding => Target::Binding,
        _ => Target::Element,
    }
}
