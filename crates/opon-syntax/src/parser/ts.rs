//! TypeScript: types are recognised and dropped. Nothing here builds a tree,
//! so trying a type and backing out costs only the tokens read.

use super::rewrite::EnumWriter;
use super::stmt::Position;
use super::{Parser, unsupported, unsupported_message};
use crate::ast::*;
use crate::lexer::{Res, error};
use crate::names::known;
use crate::parser::scope::DeclKind;
use crate::token::T;

impl Parser<'_> {
    /// Runs `f`, and undoes all it did unless it returns `Ok(true)`.
    pub(super) fn speculate(&mut self, f: impl FnOnce(&mut Self) -> Res<bool>) -> bool {
        let snapshot = self.snapshot();
        if let Ok(true) = f(self) {
            return true;
        }
        self.restore(snapshot);
        false
    }

    /// Runs `f` and returns to the current token whatever it finds.
    fn look_ahead(&mut self, f: impl FnOnce(&mut Self) -> Res<bool>) -> bool {
        let snapshot = self.snapshot();
        let result = f(self);
        self.restore(snapshot);
        matches!(result, Ok(true))
    }

    // -- expressions --------------------------------------------------------

    /// `as T`, `as const` or `satisfies T` after an operand.
    pub(super) fn ts_as(&mut self) -> Res<bool> {
        let start = self.start();
        let result = self.ts_as_inner()?;
        if result {
            self.erase_as(start);
        }
        Ok(result)
    }
    fn ts_as_inner(&mut self) -> Res<bool> {
        let tok = self.tok();
        if tok.newline() || !(tok.is(known::as_) || tok.is(known::satisfies)) {
            return Ok(false);
        }
        self.bump()?;
        if tok.name == known::as_ && self.eat(T::Const)? {
            return Ok(true);
        }
        self.ts_type()?;
        Ok(true)
    }

    /// Reads the type arguments of `f<T>(x)` or `f<T>`; does nothing if the
    /// `<` is an operator. The rule is TypeScript's own.
    pub(super) fn ts_call_type_args(&mut self) -> bool {
        self.speculate(|p| {
            p.ts_type_args()?;
            let tok = p.tok();
            Ok(match tok.kind {
                T::LParen | T::TemplateHead | T::TemplateTail => true,
                T::Lt | T::Gt | T::Plus | T::Minus => false,
                _ if tok.newline() || tok.kind.precedence() > 0 => true,
                T::Ident => tok.is(known::as_) || tok.is(known::satisfies),
                T::Extends => true,
                T::Private
                | T::Number
                | T::BigInt
                | T::String
                | T::LBracket
                | T::LBrace
                | T::At
                | T::Bang
                | T::Tilde
                | T::PlusPlus
                | T::MinusMinus
                | T::SlashEq => false,
                kind => !kind.is_name(),
            })
        })
    }

    // -- declarations -------------------------------------------------------

    /// A statement that starts with a TypeScript word, if that is what it is.
    pub(super) fn ts_statement(&mut self, position: Position) -> Res<Option<StmtKind>> {
        let tok = self.tok();
        if !matches!(
            tok.name,
            known::type_
                | known::interface
                | known::declare
                | known::abstract_
                | known::namespace
                | known::module
                | known::global
        ) {
            return Ok(None);
        }
        let next = self.lx.peek();
        if next.newline() {
            return Ok(None);
        }
        match tok.name {
            known::type_ if next.kind == T::Ident => {
                self.bump()?;
                self.bump()?;
                self.ts_optional_type_params()?;
                self.expect(T::Eq)?;
                self.ts_type()?;
                self.semicolon()?;
            }
            known::interface if next.kind == T::Ident => {
                self.bump()?;
                self.bump()?;
                self.ts_optional_type_params()?;
                if self.eat(T::Extends)? {
                    self.ts_type_list()?;
                }
                if !self.at(T::LBrace) {
                    return self.unexpected();
                }
                self.ts_object_type()?;
            }
            known::abstract_ if next.kind == T::Class && position != Position::Single => {
                self.bump_erased()?;
                let class = self.class_decl(false, Vec::new())?;
                return Ok(Some(StmtKind::Class(Box::new(class))));
            }
            known::namespace if next.kind == T::Ident => {
                if !self.ts_namespace()? {
                    // Written as text. For the callers it is not nothing.
                    let block = Block {
                        body: Vec::new(),
                        span: self.span_from(tok.start),
                    };
                    return Ok(Some(StmtKind::Block(block)));
                }
            }
            known::module if matches!(next.kind, T::Ident | T::String) => {
                return module_keyword(Span::new(tok.start, next.span().end));
            }
            known::global if next.kind == T::LBrace => {
                self.ts_ambient(|p| {
                    p.bump()?;
                    p.ts_namespace_body()
                })?;
            }
            known::declare
                if matches!(
                    next.kind,
                    T::Ident | T::Var | T::Const | T::Function | T::Class | T::Enum | T::Import
                ) =>
            {
                self.bump()?;
                self.ts_ambient(|p| {
                    if !p.at_word(known::module) {
                        return p.statement(Position::Top).map(drop);
                    }
                    let tok = p.tok();
                    p.bump()?;
                    let name = p.tok();
                    if !p.eat(T::String)? {
                        return module_keyword(Span::new(tok.start, name.span().end));
                    }
                    if p.at(T::LBrace) {
                        return p.ts_namespace_body();
                    }
                    p.semicolon()
                })?;
            }
            _ => return Ok(None),
        }
        self.erase_statement(tok.start);
        Ok(Some(StmtKind::Empty))
    }

    /// Parses a declaration that has no effect, and drops all trace of it.
    fn ts_ambient(&mut self, f: impl FnOnce(&mut Self) -> Res<()>) -> Res<()> {
        let snapshot = self.snapshot();
        let module = std::mem::take(&mut self.module);
        let exports = std::mem::take(&mut self.exports);
        self.ambient = true;
        self.scopes.push(true);
        f(self)?;
        self.discard_effects(snapshot);
        self.module = module;
        self.exports = exports;
        Ok(())
    }

    fn ts_namespace_body(&mut self) -> Res<()> {
        self.expect(T::LBrace)?;
        while !self.at(T::RBrace) {
            self.statement(Position::Top)?;
        }
        self.bump()
    }

    /// `namespace A.B { ... }`. Returns whether it holds nothing but types,
    /// and so is nothing.
    fn ts_namespace(&mut self) -> Res<bool> {
        let start = self.start();
        self.bump()?;
        let mut path = vec![self.tok().name];
        self.expect(T::Ident)?;
        while self.eat(T::Dot)? {
            path.push(self.tok().name);
            self.expect(T::Ident)?;
        }
        if self.ambient {
            self.ts_namespace_body()?;
            return Ok(true);
        }
        if self.speculate(Self::ts_only_types) {
            return Ok(true);
        }
        if self.rewrites() {
            self.rewrite_namespace(start, &path)?;
            return Ok(false);
        }
        // Finds the end first, which the error shows.
        self.ts_ambient(Self::ts_namespace_body)?;
        unsupported("namespace declaration", self.span_from(start))
    }

    /// The body of a namespace, if it has only types in it.
    fn ts_only_types(&mut self) -> Res<bool> {
        self.expect(T::LBrace)?;
        while !self.at(T::RBrace) {
            if self.eat(T::Semi)? {
                continue;
            }
            self.eat(T::Export)?;
            let tok = self.tok();
            let next = self.lx.peek();
            if next.newline() {
                return Ok(false);
            }
            if tok.is(known::namespace) && next.kind == T::Ident {
                self.bump()?;
                self.ts_entity_name()?;
                if !self.ts_only_types()? {
                    return Ok(false);
                }
                continue;
            }
            let is_type = [known::type_, known::interface, known::declare]
                .iter()
                .any(|word| tok.is(*word));
            if !is_type || !matches!(self.statement(Position::Top)?.kind, StmtKind::Empty) {
                return Ok(false);
            }
        }
        self.bump()?;
        Ok(true)
    }

    /// At `enum`.
    pub(super) fn ts_enum(&mut self, start: u32, is_const: bool) -> Res<Stmt> {
        self.bump()?;
        let name = self.tok();
        if name.kind != T::Ident {
            return self.unexpected();
        }
        self.check_binding(name)?;
        self.bump()?;
        self.expect(T::LBrace)?;
        let text = self.lx.names.display(name.name).to_string();
        let is_repeated = self.scopes.declares(name.name);
        let rewrites = self.rewrites();
        let is_exported = rewrites && self.rewrite_enum_head(start, &text, is_repeated);
        let mut writer = EnumWriter::new(&text);
        let mut members = Vec::new();
        while !self.at(T::RBrace) {
            let member = self.tok();
            let key = match self.property_key()? {
                PropKey::Name(name) => name,
                PropKey::Computed(e) if matches!(e.kind, ExprKind::String(_)) => match e.kind {
                    ExprKind::String(name) => name,
                    _ => name.name,
                },
                _ => return error("An enum member cannot have this name.", member.span()),
            };
            let key_end = self.lx.prev_end;
            let init = if self.eat(T::Eq)? {
                Some(self.allowing_in(Self::assign)?)
            } else {
                None
            };
            let init_end = self.lx.prev_end;
            if !self.at(T::RBrace) {
                self.expect(T::Comma)?;
            }
            if rewrites {
                let can_be_variable = member.kind == T::Ident && self.check_binding(member).is_ok();
                let init = init.as_ref().map(|init| (init, init_end));
                writer.member(self, (member.start, key_end), can_be_variable, init);
            }
            members.push((key, init));
        }
        self.bump()?;
        if rewrites {
            self.rewrite_enum_end(&text, is_repeated, is_exported);
        } else if !self.transform_types && !self.ambient {
            return unsupported("enum", self.span_from(start));
        }
        // Enums of one name merge, as `var` declarations do.
        self.declare(name.name, DeclKind::Var, name.start)?;
        Ok(Stmt {
            kind: StmtKind::TsEnum(Box::new(TsEnum {
                name: name.name,
                is_const,
                members,
            })),
            span: self.span_from(start),
        })
    }

    // -- types --------------------------------------------------------------

    /// `: T`
    pub(super) fn ts_annotation(&mut self) -> Res<()> {
        let start = self.start();
        self.ts_annotation_inner()?;
        self.erase(start);
        Ok(())
    }
    fn ts_annotation_inner(&mut self) -> Res<()> {
        self.expect(T::Colon)?;
        self.ts_type()
    }

    pub(super) fn ts_optional_annotation(&mut self) -> Res<()> {
        if self.at(T::Colon) {
            return self.ts_annotation();
        }
        Ok(())
    }

    /// A return type after its colon: a type or a predicate such as
    /// `x is T`, `asserts x` or `asserts x is T`.
    pub(super) fn ts_return_type(&mut self) -> Res<()> {
        let start = self.start();
        self.ts_return_type_inner()?;
        self.erase(start);
        Ok(())
    }
    fn ts_return_type_inner(&mut self) -> Res<()> {
        let tok = self.tok();
        if tok.is(known::asserts) {
            let next = self.lx.peek();
            if matches!(next.kind, T::Ident | T::This) && !next.newline() {
                self.bump()?;
                self.bump()?;
                if self.eat_word(known::is)? {
                    self.ts_type()?;
                }
                return Ok(());
            }
        }
        if matches!(tok.kind, T::Ident | T::This) {
            let next = self.lx.peek();
            if next.is(known::is) && !next.newline() {
                self.bump()?;
                self.bump()?;
            }
        }
        self.ts_type()
    }

    /// `<T extends U = V, const K, in out X>`
    pub(super) fn ts_type_params(&mut self) -> Res<()> {
        let start = self.start();
        self.ts_type_params_inner()?;
        self.erase(start);
        Ok(())
    }
    fn ts_type_params_inner(&mut self) -> Res<()> {
        self.expect(T::Lt)?;
        while !self.at(T::Gt) {
            while matches!(self.kind(), T::Const | T::In)
                || self.at_word(known::out) && matches!(self.lx.peek().kind, T::Ident)
            {
                self.bump()?;
            }
            self.expect(T::Ident)?;
            if self.eat(T::Extends)? {
                self.ts_nested(Self::ts_type)?;
            }
            if self.eat(T::Eq)? {
                self.ts_nested(Self::ts_type)?;
            }
            if !self.eat(T::Comma)? {
                break;
            }
        }
        self.ts_close_angle()
    }

    fn ts_optional_type_params(&mut self) -> Res<()> {
        if self.at(T::Lt) {
            return self.ts_type_params();
        }
        Ok(())
    }

    /// `<A, B>`, at the `<`, which may be the start of `<<`.
    pub(super) fn ts_type_args(&mut self) -> Res<()> {
        let start = self.start();
        self.ts_type_args_inner()?;
        self.erase(start);
        Ok(())
    }
    fn ts_type_args_inner(&mut self) -> Res<()> {
        if self.at(T::Shl) {
            self.lx.split_first(T::Lt);
        }
        self.expect(T::Lt)?;
        self.ts_nested(|p| {
            loop {
                p.ts_type()?;
                if !p.eat(T::Comma)? {
                    return Ok(());
                }
            }
        })?;
        self.ts_close_angle()
    }

    /// Consumes one `>`, which may be the start of a longer token.
    fn ts_close_angle(&mut self) -> Res<()> {
        if matches!(self.kind(), T::Shr | T::UShr | T::Ge | T::ShrEq | T::UShrEq) {
            self.lx.split_first(T::Gt);
        }
        self.expect(T::Gt)
    }

    /// `A, B.C<D>`
    pub(super) fn ts_type_list(&mut self) -> Res<()> {
        let start = self.start();
        self.ts_type_list_inner()?;
        self.erase(start);
        Ok(())
    }
    fn ts_type_list_inner(&mut self) -> Res<()> {
        loop {
            self.ts_type()?;
            if !self.eat(T::Comma)? {
                return Ok(());
            }
        }
    }

    /// Runs `f` inside brackets, where conditional types are allowed again.
    fn ts_nested(&mut self, f: impl FnOnce(&mut Self) -> Res<()>) -> Res<()> {
        self.ts_conditional_allowed(true, f)
    }

    fn ts_conditional_allowed(
        &mut self,
        allowed: bool,
        f: impl FnOnce(&mut Self) -> Res<()>,
    ) -> Res<()> {
        let outer = std::mem::replace(&mut self.cx.no_conditional_types, !allowed);
        f(self)?;
        self.cx.no_conditional_types = outer;
        Ok(())
    }

    pub(super) fn ts_type(&mut self) -> Res<()> {
        let start = self.start();
        self.ts_type_inner()?;
        self.erase(start);
        Ok(())
    }
    fn ts_type_inner(&mut self) -> Res<()> {
        self.enter()?;
        if self.ts_starts_function_type() {
            self.ts_function_type()?;
        } else {
            self.ts_union()?;
            if !self.cx.no_conditional_types && self.at(T::Extends) && !self.tok().newline() {
                self.bump()?;
                self.ts_conditional_allowed(false, Self::ts_type)?;
                self.expect(T::Question)?;
                self.ts_type()?;
                self.expect(T::Colon)?;
                self.ts_type()?;
            }
        }
        self.leave();
        Ok(())
    }

    fn ts_starts_function_type(&mut self) -> bool {
        match self.kind() {
            T::Lt | T::New => true,
            T::Ident if self.at_word(known::abstract_) => self.lx.peek().kind == T::New,
            // A function type if this looks like a parameter list.
            T::LParen => self.look_ahead(|p| {
                p.bump()?;
                match p.kind() {
                    T::RParen | T::Ellipsis => return Ok(true),
                    T::Ident | T::This => p.bump()?,
                    T::LBrace | T::LBracket => drop(p.binding_pattern(None)?),
                    _ => return Ok(false),
                }
                if matches!(p.kind(), T::Colon | T::Comma | T::Question | T::Eq) {
                    return Ok(true);
                }
                Ok(p.eat(T::RParen)? && p.at(T::Arrow))
            }),
            _ => false,
        }
    }

    /// `abstract new <T>(x: T) => U`, with everything before `(` optional.
    fn ts_function_type(&mut self) -> Res<()> {
        self.eat_word(known::abstract_)?;
        self.eat(T::New)?;
        self.ts_optional_type_params()?;
        self.ts_params()?;
        self.expect(T::Arrow)?;
        // `A extends () => B extends C ? D : E ? F : G` is valid.
        self.ts_nested(Self::ts_return_type)
    }

    fn ts_params(&mut self) -> Res<()> {
        self.expect(T::LParen)?;
        self.ts_nested(|p| {
            while !p.at(T::RParen) {
                p.eat(T::Ellipsis)?;
                if !p.eat(T::This)? {
                    p.binding_pattern(None)?;
                }
                p.eat(T::Question)?;
                p.ts_optional_annotation()?;
                if !p.at(T::RParen) {
                    p.expect(T::Comma)?;
                }
            }
            Ok(())
        })?;
        self.expect(T::RParen)
    }

    fn ts_union(&mut self) -> Res<()> {
        self.eat(T::Pipe)?;
        loop {
            self.eat(T::Amp)?;
            loop {
                self.ts_operator()?;
                if !self.eat(T::Amp)? {
                    break;
                }
            }
            if !self.eat(T::Pipe)? {
                return Ok(());
            }
        }
    }

    /// `keyof T`, `readonly T`, `unique symbol`, `infer T` or a postfix type.
    fn ts_operator(&mut self) -> Res<()> {
        let tok = self.tok();
        let is_operator = [known::keyof, known::readonly, known::unique]
            .iter()
            .any(|word| tok.is(*word));
        if is_operator || tok.is(known::infer) {
            let next = self.lx.peek().kind;
            let starts_type = next.is_name() && !matches!(next, T::Extends | T::In)
                || matches!(
                    next,
                    T::LParen
                        | T::LBrace
                        | T::LBracket
                        | T::String
                        | T::Number
                        | T::TemplateHead
                        | T::TemplateTail
                );
            if is_operator && starts_type {
                self.bump()?;
                self.enter()?;
                self.ts_operator()?;
                self.leave();
                return Ok(());
            }
            if next == T::Ident {
                self.bump()?;
                self.bump()?;
                return self.ts_infer_constraint();
            }
        }
        self.ts_primary()?;
        while self.at(T::LBracket) && !self.tok().newline() {
            self.bump()?;
            if !self.at(T::RBracket) {
                self.ts_nested(Self::ts_type)?;
            }
            self.expect(T::RBracket)?;
        }
        Ok(())
    }

    /// `infer U extends X`, unless that `extends` starts a conditional type.
    fn ts_infer_constraint(&mut self) -> Res<()> {
        let start = self.start();
        if !self.at(T::Extends) || self.ts_failed.contains(&start) {
            return Ok(());
        }
        let in_extends = self.cx.no_conditional_types;
        let is_constraint = self.speculate(|p| {
            p.bump()?;
            p.ts_conditional_allowed(false, Self::ts_type)?;
            Ok(in_extends || !p.at(T::Question))
        });
        if !is_constraint {
            self.ts_failed.insert(start);
        }
        Ok(())
    }

    pub(super) fn ts_entity_name(&mut self) -> Res<()> {
        if !self.eat(T::This)? {
            self.expect(T::Ident)?;
        }
        self.ts_qualifiers()
    }

    fn ts_qualifiers(&mut self) -> Res<()> {
        while self.eat(T::Dot)? {
            if !self.kind().is_name() && !self.at(T::Private) {
                return self.unexpected();
            }
            self.bump()?;
        }
        Ok(())
    }

    fn ts_optional_type_args(&mut self) -> Res<()> {
        if matches!(self.kind(), T::Lt | T::Shl) && !self.tok().newline() {
            return self.ts_type_args();
        }
        Ok(())
    }

    fn ts_primary(&mut self) -> Res<()> {
        match self.kind() {
            T::Ident => {
                self.ts_entity_name()?;
                self.ts_optional_type_args()
            }
            T::This
            | T::Void
            | T::Null
            | T::True
            | T::False
            | T::String
            | T::Number
            | T::BigInt => self.bump(),
            T::Minus => {
                self.bump()?;
                if !matches!(self.kind(), T::Number | T::BigInt) {
                    return self.unexpected();
                }
                self.bump()
            }
            T::TemplateHead | T::TemplateTail => loop {
                let kind = self.kind();
                self.bump()?;
                if kind == T::TemplateTail {
                    return Ok(());
                }
                self.ts_nested(Self::ts_type)?;
                if !self.at(T::RBrace) {
                    return self.unexpected();
                }
                self.lx.rescan_template()?;
            },
            T::LBrace => self.ts_object_type(),
            T::LBracket => self.ts_tuple(),
            T::LParen => {
                self.bump()?;
                self.ts_nested(Self::ts_type)?;
                self.expect(T::RParen)
            }
            T::TypeOf => {
                self.bump()?;
                if self.at(T::Import) {
                    return self.ts_import_type();
                }
                self.ts_entity_name()?;
                self.ts_optional_type_args()
            }
            T::Import => self.ts_import_type(),
            _ => self.unexpected(),
        }
    }

    /// `import("m", { with: { ... } }).A<B>`
    fn ts_import_type(&mut self) -> Res<()> {
        self.bump()?;
        self.expect(T::LParen)?;
        self.ts_nested(Self::ts_type)?;
        if self.eat(T::Comma)? && !self.at(T::RParen) {
            self.ts_ignored_expression()?;
            self.eat(T::Comma)?;
        }
        self.expect(T::RParen)?;
        self.ts_qualifiers()?;
        self.ts_optional_type_args()
    }

    /// An expression inside a type, which must not mark the function.
    fn ts_ignored_expression(&mut self) -> Res<()> {
        let snapshot = self.snapshot();
        self.cx.allow_in = true;
        self.assign()?;
        self.discard_effects(snapshot);
        Ok(())
    }

    fn ts_tuple(&mut self) -> Res<()> {
        self.bump()?;
        self.ts_nested(|p| {
            while !p.at(T::RBracket) {
                p.eat(T::Ellipsis)?;
                if p.kind().is_name() {
                    // The label of `label: T` or `label?: T`.
                    p.speculate(|p| {
                        p.bump()?;
                        p.eat(T::Question)?;
                        p.eat(T::Colon)
                    });
                }
                p.ts_type()?;
                p.eat(T::Question)?;
                if !p.at(T::RBracket) {
                    p.expect(T::Comma)?;
                }
            }
            Ok(())
        })?;
        self.expect(T::RBracket)
    }

    /// An object type, mapped type or interface body.
    fn ts_object_type(&mut self) -> Res<()> {
        self.bump()?;
        self.ts_nested(|p| {
            if p.ts_starts_mapped_type() {
                return p.ts_mapped_type();
            }
            while !p.at(T::RBrace) {
                p.ts_member()?;
                if !p.eat(T::Comma)? {
                    p.semicolon()?;
                }
            }
            Ok(())
        })?;
        self.expect(T::RBrace)
    }

    fn ts_starts_mapped_type(&mut self) -> bool {
        self.look_ahead(|p| {
            if p.eat(T::Plus)? || p.eat(T::Minus)? {
                return Ok(p.at_word(known::readonly));
            }
            p.eat_word(known::readonly)?;
            Ok(p.eat(T::LBracket)? && p.eat(T::Ident)? && p.at(T::In))
        })
    }

    /// `-readonly [K in T as U]+?: V;`
    fn ts_mapped_type(&mut self) -> Res<()> {
        if self.eat(T::Plus)? || self.eat(T::Minus)? || self.at_word(known::readonly) {
            self.bump()?;
        }
        self.expect(T::LBracket)?;
        self.expect(T::Ident)?;
        self.expect(T::In)?;
        self.ts_type()?;
        if self.eat_word(known::as_)? {
            self.ts_type()?;
        }
        self.expect(T::RBracket)?;
        if self.eat(T::Plus)? || self.eat(T::Minus)? {
            self.expect(T::Question)?;
        } else {
            self.eat(T::Question)?;
        }
        self.ts_optional_annotation()?;
        if !self.eat(T::Comma)? {
            self.semicolon()?;
        }
        Ok(())
    }

    /// One member of an object type, without its separator.
    fn ts_member(&mut self) -> Res<()> {
        let is_construct = self.at(T::New) && matches!(self.lx.peek().kind, T::LParen | T::Lt);
        if is_construct {
            self.bump()?;
        }
        if is_construct || matches!(self.kind(), T::LParen | T::Lt) {
            return self.ts_signature();
        }
        while self.at_word(known::readonly) || self.at_word(known::get) || self.at_word(known::set)
        {
            let next = self.lx.peek().kind;
            if !next.is_name() && !matches!(next, T::String | T::Number | T::LBracket) {
                break;
            }
            self.bump()?;
        }
        if self.at(T::LBracket) {
            if self.ts_index_signature()? {
                return Ok(());
            }
            self.bump()?;
            self.ts_ignored_expression()?;
            self.expect(T::RBracket)?;
        } else {
            self.property_key()?;
        }
        self.eat(T::Question)?;
        if matches!(self.kind(), T::LParen | T::Lt) {
            return self.ts_signature();
        }
        self.ts_optional_annotation()
    }

    /// `<T>(x: T): U`
    fn ts_signature(&mut self) -> Res<()> {
        self.ts_optional_type_params()?;
        self.ts_params()?;
        if self.eat(T::Colon)? {
            self.ts_return_type()?;
        }
        Ok(())
    }

    /// `[key: string]: T`, if the `[` starts one.
    pub(super) fn ts_index_signature(&mut self) -> Res<bool> {
        let start = self.start();
        let result = self.ts_index_signature_inner()?;
        self.erase(start);
        Ok(result)
    }
    fn ts_index_signature_inner(&mut self) -> Res<bool> {
        let found = self.look_ahead(|p| {
            p.bump()?;
            Ok(p.eat(T::Ident)? && p.at(T::Colon))
        });
        if found {
            self.bump()?;
            self.bump()?;
            self.ts_annotation()?;
            self.expect(T::RBracket)?;
            self.ts_optional_annotation()?;
        }
        Ok(found)
    }
}

#[cold]
fn module_keyword<V>(span: Span) -> Res<V> {
    unsupported_message(
        "`module` keyword is not supported. Use `namespace` instead.",
        span,
    )
}
