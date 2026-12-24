//! Import and export declarations.

use super::scope::DeclKind;
use super::stmt::Position;
use super::{Parser, unsupported};
use crate::ast::*;
use crate::lexer::{Res, error};
use crate::names::{FxBuild, FxHashMap, Name, known};
use crate::token::{T, Tok};
use std::collections::HashSet;

/// Exports seen so far. Which local names exist, and which are imports, is
/// only known at the end of the module.
#[derive(Default)]
pub(super) struct Exports {
    names: HashSet<Name, FxBuild>,
    entries: Vec<Entry>,
}

enum Entry {
    Local {
        local: Name,
        exported: Name,
        span: Span,
    },
    Indirect(IndirectExport),
}

/// `a as b` between braces. `local` keeps its token: only an identifier may
/// name a local binding.
struct Specifier {
    local: Tok,
    renamed: Tok,
    type_only: bool,
}

impl Specifier {
    fn span(&self) -> Span {
        Span::new(self.local.start, self.renamed.end)
    }
}

impl Parser<'_> {
    fn check_module_item(&self, position: Position, what: &str) -> Res<()> {
        let span = self.tok().span();
        if self.kind != SourceKind::Module && !self.ambient {
            return error(format!("Cannot use {what} outside a module"), span);
        }
        if position != Position::Top {
            return error(
                format!("{what} may only appear at the top level of a module"),
                span,
            );
        }
        Ok(())
    }

    // -- import -------------------------------------------------------------

    pub(super) fn import(&mut self, position: Position) -> Res<StmtKind> {
        // `import type` erases to nothing, which any kind of source may hold.
        self.check_module_item(position, "import statement")?;
        let start = self.start();
        self.bump()?;
        let mut type_only = false;
        let mut phase = ImportPhase::Evaluation;
        let mut imports: Vec<(ImportName, Tok)> = Vec::new();
        if self.at(T::String) {
            self.module_request(phase, false)?;
            self.semicolon()?;
            return Ok(StmtKind::Empty);
        }
        if self.ts && self.at_word(known::type_) {
            let next = self.lx.peek();
            type_only = match next.kind {
                T::LBrace | T::Star => true,
                // `import type from "m"` imports a default named `type`.
                T::Ident if next.is(known::from) => self.third_token_is_from(),
                T::Ident => true,
                _ => false,
            };
            if type_only {
                self.bump()?;
            }
        }
        if self.at_word(known::defer) && self.lx.peek().kind == T::Star {
            self.bump()?;
            phase = ImportPhase::Defer;
        } else if self.at_word(known::source) {
            let next = self.lx.peek();
            if next.kind == T::Ident && (!next.is(known::from) || self.third_token_is_from()) {
                self.bump()?;
                phase = ImportPhase::Source;
            }
        }
        let mut more = true;
        if self.at(T::Ident) {
            let local = self.import_binding(type_only)?;
            if self.ts && self.at(T::Eq) {
                return self.import_equals(local, type_only, start);
            }
            let name = if phase == ImportPhase::Source {
                ImportName::Source
            } else {
                ImportName::Named(known::default)
            };
            imports.push((name, local));
            more = phase != ImportPhase::Source && self.eat(T::Comma)?;
        }
        if more && self.eat(T::Star)? {
            if !self.eat_word(known::as_)? {
                return self.unexpected();
            }
            imports.push((ImportName::Namespace, self.import_binding(type_only)?));
        } else if more {
            for specifier in self.specifiers()? {
                if specifier.type_only || type_only {
                    continue;
                }
                let local = specifier.renamed;
                if local.kind != T::Ident {
                    return self.unexpected_shorthand(local);
                }
                self.check_binding(local)?;
                self.declare(local.name, DeclKind::Lexical, local.start)?;
                imports.push((ImportName::Named(specifier.local.name), local));
            }
        }
        if !self.eat_word(known::from)? {
            return self.unexpected();
        }
        let request = self.module_request(phase, type_only)?;
        self.semicolon()?;
        if type_only {
            self.erase_statement(start);
        } else {
            let entries = imports.into_iter().map(|(import, local)| ImportEntry {
                request,
                import,
                local: local.name,
                span: local.span(),
            });
            self.module.imports.extend(entries);
        }
        Ok(StmtKind::Empty)
    }

    /// Whether the token after the next one is `from`.
    fn third_token_is_from(&mut self) -> bool {
        let state = self.lx.save();
        let found = self.bump().is_ok() && self.lx.peek().is(known::from);
        self.lx.restore(state);
        found
    }

    fn import_binding(&mut self, type_only: bool) -> Res<Tok> {
        let tok = self.tok();
        if tok.kind != T::Ident {
            return self.unexpected();
        }
        self.check_binding(tok)?;
        self.bump()?;
        // `import x = ...` is an error with a message of its own.
        if !type_only && !(self.ts && self.at(T::Eq)) {
            self.declare(tok.name, DeclKind::Lexical, tok.start)?;
        }
        Ok(tok)
    }

    /// `import x = require("m")` or `import x = A.B`, at the `=`.
    fn import_equals(&mut self, local: Tok, type_only: bool, start: u32) -> Res<StmtKind> {
        self.bump()?;
        self.ts_entity_name()?;
        if self.eat(T::LParen)? {
            self.expect(T::String)?;
            self.expect(T::RParen)?;
        }
        if !type_only && !self.ambient && !self.rewrites() {
            self.semicolon()?;
            return unsupported("import equals declaration", self.span_from(start));
        }
        self.semicolon()?;
        if type_only {
            self.erase_statement(start);
        } else if self.rewrites() {
            self.declare(local.name, DeclKind::Lexical, local.start)?;
            self.rewrite_import_equals(start);
        }
        Ok(StmtKind::Empty)
    }

    /// `"specifier" with { ... }`. Returns its index in the request list.
    fn module_request(&mut self, phase: ImportPhase, type_only: bool) -> Res<u32> {
        let tok = self.tok();
        self.expect(T::String)?;
        let mut attributes: Vec<(Name, Name)> = Vec::new();
        if self.eat(T::With)? {
            self.expect(T::LBrace)?;
            while !self.at(T::RBrace) {
                let key = self.tok();
                if !key.kind.is_name() && key.kind != T::String {
                    return self.unexpected();
                }
                if attributes.iter().any(|(name, _)| *name == key.name) {
                    let name = self.lx.names.display(key.name);
                    return error(
                        format!("Import attributes has a duplicate key '{name}'"),
                        key.span(),
                    );
                }
                self.bump()?;
                self.expect(T::Colon)?;
                attributes.push((key.name, self.tok().name));
                self.expect(T::String)?;
                if !self.at(T::RBrace) {
                    self.expect(T::Comma)?;
                }
            }
            self.bump()?;
        }
        if type_only {
            return Ok(0);
        }
        let requests = &mut self.module.requests;
        let same = |r: &ModuleRequest| {
            r.specifier == tok.name
                && r.phase == phase
                && r.attributes.len() == attributes.len()
                && attributes.iter().all(|a| r.attributes.contains(a))
        };
        if let Some(index) = requests.iter().position(same) {
            return Ok(index as u32);
        }
        requests.push(ModuleRequest {
            specifier: tok.name,
            attributes,
            phase,
            span: tok.span(),
        });
        Ok(requests.len() as u32 - 1)
    }

    /// `{ a, b as c, "d" as e }`
    fn specifiers(&mut self) -> Res<Vec<Specifier>> {
        self.expect(T::LBrace)?;
        let mut list = Vec::new();
        while !self.at(T::RBrace) {
            let start = self.start();
            let specifier = self.specifier()?;
            let type_only = specifier.type_only;
            list.push(specifier);
            if !self.at(T::RBrace) {
                self.expect(T::Comma)?;
            }
            if type_only {
                self.erase(start);
            }
        }
        self.bump()?;
        Ok(list)
    }

    fn specifier(&mut self) -> Res<Specifier> {
        let mut local = self.module_name()?;
        let mut type_only = false;
        if self.ts && local.is(known::type_) && !matches!(self.kind(), T::Comma | T::RBrace) {
            // `type as x` renames `type`; `type as` and `type as as x` are
            // types named `as`.
            let is_rename = self.at_word(known::as_) && {
                let next = self.lx.peek();
                match next.kind {
                    T::Comma | T::RBrace => false,
                    _ if next.is(known::as_) => {
                        let state = self.lx.save();
                        self.bump()?;
                        let after = self.lx.peek().kind;
                        self.lx.restore(state);
                        matches!(after, T::Comma | T::RBrace)
                    }
                    _ => true,
                }
            };
            if !is_rename {
                type_only = true;
                local = self.module_name()?;
            }
        }
        let mut renamed = local;
        if self.eat_word(known::as_)? {
            renamed = self.module_name()?;
        }
        Ok(Specifier {
            local,
            renamed,
            type_only,
        })
    }

    /// `ModuleExportName`: any identifier name, or a well-formed string.
    fn module_name(&mut self) -> Res<Tok> {
        let tok = self.tok();
        if tok.kind == T::String {
            if self.lx.names.str(tok.name).is_none() {
                return error(
                    "Invalid module export name: contains unpaired surrogate character",
                    tok.span(),
                );
            }
        } else if !tok.kind.is_name() {
            return self.unexpected();
        }
        self.bump()?;
        Ok(tok)
    }

    // -- export -------------------------------------------------------------

    pub(super) fn export(&mut self, position: Position, decorators: Vec<Expr>) -> Res<StmtKind> {
        self.check_module_item(position, "export statement")?;
        let start = self.start();
        self.bump()?;
        let tok = self.tok();
        self.text.export = (start, tok.start);
        let has_decorators = !decorators.is_empty();
        let decorable =
            matches!(tok.kind, T::Class | T::Default) || self.ts && tok.is(known::abstract_);
        if has_decorators && !decorable {
            return self.unexpected();
        }
        match tok.kind {
            T::Star => self.export_star(false),
            T::LBrace => self.export_list(false),
            T::Default => {
                let kind = self.export_default(decorators)?;
                if matches!(kind, StmtKind::Empty) {
                    // An interface.
                    self.erase_statement(start);
                }
                Ok(kind)
            }
            T::Eq if self.ts => {
                self.bump()?;
                if self.rewrites() {
                    self.rewrite_export_equals(start);
                }
                self.expression()?;
                self.semicolon()?;
                if !self.ambient && !self.rewrites() {
                    return unsupported("export assignment", self.span_from(start));
                }
                Ok(StmtKind::Empty)
            }
            T::Import if self.ts => self.import(position),
            _ if has_decorators && tok.kind == T::Ident => {
                self.bump()?;
                self.export_class(decorators)
            }
            T::Class | T::At => {
                let mut decorators = decorators;
                if self.at(T::At) {
                    if has_decorators {
                        return error("Decorators must not precede and follow export", tok.span());
                    }
                    decorators = self.decorators()?;
                    if self.at(T::Default) {
                        return self.unexpected();
                    }
                }
                if self.ts && self.at_word(known::abstract_) {
                    self.bump_erased()?;
                }
                self.export_class(decorators)
            }
            T::Var | T::Const | T::Function | T::Enum => {
                let kind = self.export_declaration(position)?;
                if matches!(kind, StmtKind::Empty) {
                    // Only the signature of a function.
                    self.erase_statement(start);
                }
                Ok(kind)
            }
            T::Ident => {
                if self.ts
                    && let Some(kind) = self.ts_export(position)?
                {
                    if matches!(kind, StmtKind::Empty) {
                        self.erase_statement(start);
                    }
                    return Ok(kind);
                }
                let next = self.lx.peek();
                if tok.is(known::let_)
                    || tok.is(known::async_) && next.kind == T::Function && !next.newline()
                {
                    return self.export_declaration(position);
                }
                self.unexpected()
            }
            _ => self.unexpected(),
        }
    }

    fn export_class(&mut self, decorators: Vec<Expr>) -> Res<StmtKind> {
        if !self.at(T::Class) {
            return self.unexpected();
        }
        let pos = self.lx.peek().start;
        let class = self.class_decl(false, decorators)?;
        if let Some(name) = class.name {
            self.add_export(name, name, pos)?;
        }
        Ok(StmtKind::Class(Box::new(class)))
    }

    fn export_declaration(&mut self, position: Position) -> Res<StmtKind> {
        let stmt = self.statement(position)?;
        match &stmt.kind {
            StmtKind::Var(decl) => {
                for (name, pos) in Self::names_of(decl) {
                    self.add_export(name, name, pos)?;
                }
            }
            StmtKind::Function(function) => {
                if let Some(name) = function.name {
                    self.add_export(name, name, function.span.start)?;
                }
            }
            StmtKind::Class(class) => {
                if let Some(name) = class.name {
                    self.add_export(name, name, class.span.start)?;
                }
            }
            StmtKind::TsEnum(e) => self.add_export(e.name, e.name, stmt.span.start)?,
            _ => {}
        }
        Ok(stmt.kind)
    }

    /// Export forms that only TypeScript has.
    fn ts_export(&mut self, position: Position) -> Res<Option<StmtKind>> {
        let tok = self.tok();
        let next = self.lx.peek();
        if tok.is(known::type_) && matches!(next.kind, T::LBrace | T::Star) {
            self.bump()?;
            return if self.at(T::Star) {
                self.export_star(true).map(Some)
            } else {
                self.export_list(true).map(Some)
            };
        }
        if tok.is(known::as_) && next.is(known::namespace) {
            self.bump()?;
            self.bump()?;
            self.expect(T::Ident)?;
            self.semicolon()?;
            return Ok(Some(StmtKind::Empty));
        }
        let is_declaration = [
            known::type_,
            known::interface,
            known::declare,
            known::abstract_,
            known::namespace,
            known::module,
        ]
        .iter()
        .any(|word| tok.is(*word));
        if is_declaration {
            return self.export_declaration(position).map(Some);
        }
        Ok(None)
    }

    /// `export * from "m"` or `export * as x from "m"`, at the star.
    fn export_star(&mut self, type_only: bool) -> Res<StmtKind> {
        self.bump()?;
        let exported = if self.eat_word(known::as_)? {
            Some(self.module_name()?)
        } else {
            None
        };
        if !self.eat_word(known::from)? {
            return self.unexpected();
        }
        let request = self.module_request(ImportPhase::Evaluation, type_only)?;
        self.semicolon()?;
        if type_only {
            return Ok(StmtKind::Empty);
        }
        match exported {
            None => self.module.star_exports.push(request),
            Some(tok) => {
                self.export_name(tok.name, tok.span())?;
                self.exports.entries.push(Entry::Indirect(IndirectExport {
                    request,
                    import: ImportName::Namespace,
                    exported: tok.name,
                    span: tok.span(),
                }));
            }
        }
        Ok(StmtKind::Empty)
    }

    /// `export { a, b as c }`, perhaps with `from`.
    fn export_list(&mut self, type_only: bool) -> Res<StmtKind> {
        let mut specifiers = self.specifiers()?;
        let request = if self.eat_word(known::from)? {
            Some(self.module_request(ImportPhase::Evaluation, type_only)?)
        } else {
            None
        };
        self.semicolon()?;
        specifiers.retain(|s| !type_only && !s.type_only);
        for specifier in specifiers {
            let Specifier { local, renamed, .. } = specifier;
            let span = specifier.span();
            self.export_name(renamed.name, renamed.span())?;
            let entry = if let Some(request) = request {
                Entry::Indirect(IndirectExport {
                    request,
                    import: ImportName::Named(local.name),
                    exported: renamed.name,
                    span,
                })
            } else {
                if local.kind != T::Ident {
                    return self.unexpected_token(local);
                }
                self.check_word(local)?;
                Entry::Local {
                    local: local.name,
                    exported: renamed.name,
                    span,
                }
            };
            self.exports.entries.push(entry);
        }
        Ok(StmtKind::Empty)
    }

    fn export_default(&mut self, decorators: Vec<Expr>) -> Res<StmtKind> {
        let default_pos = self.start();
        self.bump()?;
        let tok = self.tok();
        if self.ts {
            let next = self.lx.peek();
            if tok.is(known::abstract_) && next.kind == T::Class && !next.newline() {
                self.bump_erased()?;
            } else if tok.is(known::interface) && next.kind == T::Ident && !next.newline() {
                return self.statement(Position::Top).map(|stmt| stmt.kind);
            }
        }
        let is_async = tok.is(known::async_) && {
            let next = self.lx.peek();
            next.kind == T::Function && !next.newline()
        };
        if is_async {
            self.bump()?;
        }
        if self.at(T::Class) || self.at(T::At) {
            let decorators = if decorators.is_empty() {
                self.decorators()?
            } else {
                decorators
            };
            if !self.at(T::Class) {
                return self.unexpected();
            }
            let class = self.class_decl(true, decorators)?;
            self.add_export(
                class.name.unwrap_or(known::star_default),
                known::default,
                default_pos,
            )?;
            return Ok(StmtKind::Class(Box::new(class)));
        }
        if !decorators.is_empty() {
            return self.unexpected();
        }
        if self.at(T::Function) {
            let function = self.function_decl(tok.start, is_async, true, false)?;
            let Some(function) = function else {
                return Ok(StmtKind::Empty);
            };
            self.add_export(
                function.name.unwrap_or(known::star_default),
                known::default,
                default_pos,
            )?;
            return Ok(StmtKind::Function(function));
        }
        let value = self.assign()?;
        self.semicolon()?;
        self.declare(known::star_default, DeclKind::Lexical, default_pos)?;
        self.add_export(known::star_default, known::default, default_pos)?;
        Ok(StmtKind::ExportDefault(value))
    }

    fn add_export(&mut self, local: Name, exported: Name, pos: u32) -> Res<()> {
        let length = self.lx.names.wtf8(exported).len() as u32;
        let span = Span::new(pos, pos + length);
        self.export_name(exported, span)?;
        self.exports.entries.push(Entry::Local {
            local,
            exported,
            span,
        });
        Ok(())
    }

    fn export_name(&mut self, exported: Name, span: Span) -> Res<()> {
        if self.exports.names.insert(exported) || self.ambient {
            return Ok(());
        }
        let name = self.lx.names.display(exported);
        error(format!("Duplicate export of '{name}'"), span)
    }

    /// Splits exports into the module's own bindings and re-exported imports,
    /// at the end of the module, while its scope is still open.
    pub(super) fn resolve_exports(&mut self) -> Res<()> {
        if self.exports.entries.is_empty() {
            return Ok(());
        }
        let imports: FxHashMap<Name, usize> = self
            .module
            .imports
            .iter()
            .enumerate()
            .map(|(index, import)| (import.local, index))
            .collect();
        for entry in std::mem::take(&mut self.exports.entries) {
            match entry {
                Entry::Indirect(export) => self.module.indirect_exports.push(export),
                Entry::Local {
                    local,
                    exported,
                    span,
                } => {
                    if let Some(&index) = imports.get(&local) {
                        let import = &self.module.imports[index];
                        self.module.indirect_exports.push(IndirectExport {
                            request: import.request,
                            import: import.import,
                            exported,
                            span,
                        });
                    } else if self.scopes.declares(local) {
                        self.module.local_exports.push(LocalExport {
                            local,
                            exported,
                            span,
                        });
                    } else {
                        let name = self.lx.names.display(local);
                        return error(format!("Export '{name}' is not defined in module"), span);
                    }
                }
            }
        }
        Ok(())
    }
}
