//! Classes and decorators.

use super::scope::{DeclKind, PrivateKind};
use super::stmt::Position;
use super::{Context, Parser};
use crate::ast::*;
use crate::lexer::{Res, error};
use crate::names::known;
use crate::token::{T, Tok};

/// Modifiers before a class member's name.
#[derive(Default)]
struct Modifiers {
    is_static: bool,
    is_accessor: bool,
    is_async: bool,
    is_generator: bool,
    kind: Option<MethodKind>,
    /// `abstract` or `declare`: the member has no run-time meaning.
    erased: bool,
}

impl Parser<'_> {
    /// `@a @b.c(d) @(e)`
    #[inline(never)]
    pub(super) fn decorators(&mut self) -> Res<Vec<Expr>> {
        let mut list = Vec::new();
        while self.eat(T::At)? {
            list.push(self.decorator()?);
        }
        Ok(list)
    }

    fn decorator(&mut self) -> Res<Expr> {
        if self.at(T::LParen) {
            return self.primary();
        }
        let tok = self.tok();
        if tok.kind != T::Ident {
            return self.unexpected();
        }
        let mut callee = self.primary()?;
        while self.eat(T::Dot)? {
            let kind = self.member(callee, false)?;
            callee = Expr {
                kind,
                span: self.span_from(tok.start),
            };
        }
        if self.ts && self.at(T::Lt) {
            self.ts_call_type_args();
        }
        if self.at(T::LParen) {
            let direct_eval = super::expr::is_eval(&callee);
            self.flags.uses_direct_eval |= direct_eval;
            let kind = ExprKind::Call {
                callee: Box::new(callee),
                args: self.arguments()?,
                optional: false,
                direct_eval,
            };
            callee = Expr {
                kind,
                span: self.span_from(tok.start),
            };
        }
        Ok(callee)
    }

    pub(super) fn class_decl(&mut self, is_default: bool, decorators: Vec<Expr>) -> Res<Class> {
        let mut pos = self.lx.peek().start;
        let mut class = self.class(true, decorators)?;
        if class.name.is_none() {
            if !is_default {
                return error("Class declarations need a name", class.span);
            }
            class.name = Some(known::star_default);
            pos = class.span.start;
        }
        if let Some(name) = class.name {
            self.declare(name, DeclKind::Lexical, pos)?;
        }
        Ok(class)
    }

    /// At `class`. All of a class is strict code.
    #[inline(never)]
    pub(super) fn class(&mut self, is_decl: bool, decorators: Vec<Expr>) -> Res<Class> {
        let start = self.start();
        self.bump()?;
        let outer_strict = std::mem::replace(&mut self.cx.strict, true);
        let mut name = None;
        let tok = self.tok();
        let is_name = tok.kind == T::Ident
            && !(self.ts
                && tok.is(known::implements)
                && matches!(self.lx.peek().kind, T::Ident | T::LBrace));
        if is_name {
            self.check_binding(tok)?;
            self.bump()?;
            name = Some(tok.name);
        } else if is_decl && !matches!(tok.kind, T::LBrace | T::Extends | T::Ident | T::Lt) {
            return self.unexpected();
        }
        if self.ts && self.at(T::Lt) {
            self.ts_type_params()?;
        }
        let mut super_class = None;
        if self.eat(T::Extends)? {
            super_class = Some(self.heritage()?);
        }
        if self.ts && self.at_word(known::implements) {
            self.bump_erased()?;
            self.ts_type_list()?;
        }
        let mut class = Class {
            name,
            super_class,
            constructor: None,
            members: Vec::new(),
            decorators,
            span: Span::default(),
        };
        self.expect(T::LBrace)?;
        let outer_start = std::mem::replace(&mut self.text.class_start, self.lx.prev_end);
        self.push_class();
        let allow_in = std::mem::replace(&mut self.cx.allow_in, true);
        while !self.at(T::RBrace) {
            if !self.eat(T::Semi)? {
                self.class_member(&mut class)?;
            }
        }
        self.cx.allow_in = allow_in;
        self.pop_class()?;
        self.text.class_start = outer_start;
        self.cx.strict = outer_strict;
        self.bump()?;
        class.span = self.span_from(start);
        Ok(class)
    }

    fn heritage(&mut self) -> Res<Expr> {
        let primary = self.primary()?;
        let superclass = self.subscripts(primary, true)?;
        if self.ts && self.at(T::Lt) {
            self.ts_type_args()?;
        }
        Ok(superclass)
    }

    /// Whether the token can start the name of a class member.
    fn starts_member_name(&self, tok: Tok) -> bool {
        tok.kind.is_name()
            || matches!(
                tok.kind,
                T::String | T::Number | T::BigInt | T::LBracket | T::Private
            )
    }

    /// Reads one modifier; false if the word is the member's own name.
    fn class_modifier(&mut self, modifiers: &mut Modifiers) -> Res<bool> {
        let tok = self.tok();
        if tok.kind != T::Ident || tok.escaped() || tok.name.0 as usize >= crate::names::KNOWN_COUNT
        {
            return Ok(false);
        }
        let next = self.lx.peek();
        let named = self.starts_member_name(next);
        let same_line = !next.newline();
        match tok.name {
            known::static_ if !modifiers.is_static && (named || matches!(next.kind, T::Star)) => {
                modifiers.is_static = true;
            }
            known::accessor if named && same_line => modifiers.is_accessor = true,
            known::public
            | known::private
            | known::protected
            | known::readonly
            | known::override_
                if self.ts && same_line && (named || next.kind == T::Star) =>
            {
                self.bump_erased()?;
                return Ok(true);
            }
            known::abstract_ | known::declare if self.ts && same_line && named => {
                modifiers.erased = true;
            }
            _ => return Ok(false),
        }
        self.bump()?;
        Ok(true)
    }

    #[inline(never)]
    fn class_member(&mut self, class: &mut Class) -> Res<()> {
        let decorators = self.decorators()?;
        let first = self.tok();
        let mut modifiers = Modifiers::default();
        if first.is(known::static_) && self.lx.peek_byte().0 == b'{' {
            if !decorators.is_empty() {
                return error(
                    "Decorators cannot be applied to a static block",
                    first.span(),
                );
            }
            self.bump()?;
            let block = self.static_block()?;
            class.members.push(ClassMember {
                is_static: true,
                kind: ClassMemberKind::StaticBlock(block),
                decorators,
                span: self.span_from(first.start),
            });
            return Ok(());
        }
        while !modifiers.is_accessor && self.class_modifier(&mut modifiers)? {}

        // `Function.prototype.toString` starts after `static`.
        let start = self.start();
        if self.ts && self.at(T::LBracket) && self.ts_index_signature()? {
            self.semicolon()?;
            self.erase_statement(first.start);
            return Ok(());
        }
        let tok = self.tok();
        if !modifiers.is_accessor {
            if tok.is(known::get) || tok.is(known::set) || tok.is(known::async_) {
                let next = self.lx.peek();
                if tok.name == known::async_ {
                    let is_star = next.kind == T::Star;
                    if !next.newline() && (is_star || self.starts_member_name(next)) {
                        self.bump()?;
                        modifiers.is_async = true;
                        modifiers.is_generator = self.eat(T::Star)?;
                    }
                } else if self.starts_member_name(next) {
                    self.bump()?;
                    modifiers.kind = Some(if tok.name == known::get {
                        MethodKind::Get
                    } else {
                        MethodKind::Set
                    });
                }
            } else if self.eat(T::Star)? {
                modifiers.is_generator = true;
            }
        }
        self.member_after_modifiers(class, decorators, modifiers, first.start, start)
    }

    #[inline(never)]
    fn member_after_modifiers(
        &mut self,
        class: &mut Class,
        decorators: Vec<Expr>,
        modifiers: Modifiers,
        member_start: u32,
        start: u32,
    ) -> Res<()> {
        let key_tok = self.tok();
        let is_static = modifiers.is_static;
        let key = if key_tok.kind == T::Private {
            if key_tok.name == known::constructor {
                return error(
                    "Classes may not have a private field named '#constructor'",
                    key_tok.span(),
                );
            }
            self.bump()?;
            PropKey::Private(key_tok.name)
        } else {
            self.property_key()?
        };
        if self.ts && (self.at(T::Question) || self.at(T::Bang) && !self.tok().newline()) {
            self.bump_erased()?;
        }
        let is_constructor_name = matches!(key, PropKey::Name(known::constructor));
        let plain = modifiers.kind.is_none() && !modifiers.is_async && !modifiers.is_generator;
        let is_method = !plain || self.at(T::LParen) || self.ts && self.at(T::Lt);
        if is_static && matches!(key, PropKey::Name(known::prototype)) {
            return error(
                "Classes may not have a static property named 'prototype'",
                key_tok.span(),
            );
        }

        let member = if is_method && !modifiers.is_accessor {
            let kind = modifiers.kind.unwrap_or(MethodKind::Method);
            let is_constructor = is_constructor_name && !is_static;
            if is_constructor && !plain {
                return error(
                    "Class constructor may not be an accessor, generator or async",
                    key_tok.span(),
                );
            }
            let fn_kind = match kind {
                _ if is_constructor && class.super_class.is_some() => FnKind::DerivedConstructor,
                _ if is_constructor => FnKind::ClassConstructor,
                MethodKind::Method => FnKind::Method,
                MethodKind::Get => FnKind::Getter,
                MethodKind::Set => FnKind::Setter,
            };
            let function =
                self.method(start, fn_kind, modifiers.is_async, modifiers.is_generator)?;
            // A signature without a body leaves nothing behind.
            let Some(function) = function.filter(|_| !modifiers.erased) else {
                self.erase_statement(member_start);
                return Ok(());
            };
            if is_constructor {
                if class.constructor.is_some() {
                    return error("A class may only have one constructor", key_tok.span());
                }
                if !decorators.is_empty() {
                    return error(
                        "Decorators cannot be applied to a constructor",
                        key_tok.span(),
                    );
                }
                class.constructor = Some(function);
                return Ok(());
            }
            ClassMemberKind::Method {
                key,
                kind,
                function,
            }
        } else {
            if is_constructor_name {
                return error(
                    "Classes may not have a field named 'constructor'",
                    key_tok.span(),
                );
            }
            if self.ts {
                self.ts_optional_annotation()?;
            }
            let init = if self.eat(T::Eq)? {
                Some(self.field_init()?)
            } else {
                None
            };
            self.semicolon()?;
            if modifiers.erased {
                self.erase_statement(member_start);
                return Ok(());
            }
            if modifiers.is_accessor {
                ClassMemberKind::Accessor { key, init }
            } else {
                ClassMemberKind::Field { key, init }
            }
        };

        if key_tok.kind == T::Private {
            let kind = match member {
                ClassMemberKind::Method {
                    kind: MethodKind::Get,
                    ..
                } => PrivateKind::Getter,
                ClassMemberKind::Method {
                    kind: MethodKind::Set,
                    ..
                } => PrivateKind::Setter,
                _ => PrivateKind::Other,
            };
            self.declare_private(key_tok.name, kind, is_static, key_tok.span())?;
        }
        class.members.push(ClassMember {
            is_static,
            kind: member,
            decorators,
            span: self.span_from(member_start),
        });
        Ok(())
    }

    /// A field initialiser, wrapped in a function that returns its value.
    #[inline(never)]
    fn field_init(&mut self) -> Res<Box<Function>> {
        let outer = self.enter_function(Context {
            strict: true,
            allow_new_target: true,
            allow_super_property: true,
            no_arguments: true,
            ..Context::default()
        });
        let value = self.assign()?;
        let span = value.span;
        let flags = self.leave_function(outer)?;
        let body = vec![Stmt {
            kind: StmtKind::Return(Some(value)),
            span,
        }];
        Ok(synthetic_method(body, flags, span))
    }

    #[inline(never)]
    fn static_block(&mut self) -> Res<Box<Function>> {
        let start = self.start();
        let outer = self.enter_function(Context {
            strict: true,
            allow_new_target: true,
            allow_super_property: true,
            no_arguments: true,
            in_static_block: true,
            ..Context::default()
        });
        self.expect(T::LBrace)?;
        let mut body = Vec::new();
        while !self.at(T::RBrace) {
            body.push(self.statement(Position::List)?);
        }
        let flags = self.leave_function(outer)?;
        self.bump()?;
        Ok(synthetic_method(body, flags, self.span_from(start)))
    }
}

fn synthetic_method(body: Vec<Stmt>, flags: FnFlags, span: Span) -> Box<Function> {
    Box::new(Function {
        late: None,
        name: None,
        kind: FnKind::Method,
        is_async: false,
        is_generator: false,
        params: Params::new(Vec::new(), None),
        body,
        strict: true,
        flags,
        span,
        body_span: span,
    })
}
