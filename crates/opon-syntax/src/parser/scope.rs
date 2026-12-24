//! Declared names: redeclaration errors, private names and labels.

use super::Parser;
use crate::ast::{Pattern, PatternKind, Span};
use crate::lexer::{Res, error};
use crate::names::{FxHashMap, Name};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DeclKind {
    /// `var`, and functions at the top level of a function or script.
    Var,
    /// `let`, `const`, `using`, classes, imports, functions in blocks.
    Lexical,
    /// A plain sloppy function in a block, which Annex B lets repeat.
    BlockFunction,
    Param,
    /// `catch (e)`, which a `var e` may shadow.
    CatchName,
    /// A name from `catch ({e})`.
    CatchPattern,
}

#[derive(Clone, Debug)]
pub(crate) struct Decl {
    name: Name,
    kind: DeclKind,
    pos: u32,
    scope: u32,
    /// The shadowed declaration of the same name, or `NONE`.
    previous: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Scope {
    first: u32,
    /// `var` declarations stop here.
    pub is_function: bool,
}

const NONE: u32 = u32::MAX;

/// All open scopes on one stack. `latest` maps each name to its innermost
/// declaration, so every check is a single array access.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scopes {
    decls: Vec<Decl>,
    scopes: Vec<Scope>,
    latest: Vec<u32>,
    hoisted: Vec<(Name, u32)>,
    /// Nothing is declared twice, as the text was read before.
    pub trusted: bool,
}

impl Scopes {
    pub fn is_large(&self) -> bool {
        self.decls.capacity() + self.latest.capacity() > 4 << 10
    }

    pub fn push(&mut self, is_function: bool) {
        self.scopes.push(Scope {
            first: self.decls.len() as u32,
            is_function,
        });
    }

    pub fn current(&self) -> Scope {
        self.scopes[self.scopes.len() - 1]
    }

    pub fn depth(&self) -> usize {
        self.scopes.len()
    }

    fn find(&self, name: Name) -> Option<&Decl> {
        let index = *self.latest.get(name.0 as usize)?;
        let decl = self.decls.get(index as usize)?;
        (decl.scope as usize + 1 == self.scopes.len()).then_some(decl)
    }

    pub fn declares(&self, name: Name) -> bool {
        self.find(name).is_some()
    }

    fn add(&mut self, name: Name, kind: DeclKind, pos: u32) {
        let index = name.0 as usize;
        if index >= self.latest.len() {
            self.latest.resize((index + 1).next_power_of_two(), NONE);
        }
        self.decls.push(Decl {
            name,
            kind,
            pos,
            scope: self.scopes.len() as u32 - 1,
            previous: self.latest[index],
        });
        self.latest[index] = self.decls.len() as u32 - 1;
    }

    /// Declares a name in the current scope; false if that is an error.
    pub fn declare(&mut self, name: Name, kind: DeclKind, pos: u32) -> bool {
        if self.trusted {
            return true;
        }
        use DeclKind::*;
        match (self.find(name).map(|d| d.kind), kind) {
            (None, _) | (Some(CatchName), Var) => self.add(name, kind, pos),
            (Some(Var | Param), Var) | (Some(BlockFunction), BlockFunction) => {}
            _ => return false,
        }
        true
    }

    /// Closes the current scope. A `var` also belongs to the scope around, up
    /// to the function; one that conflicts there is returned.
    pub fn pop(&mut self) -> Option<(Name, u32)> {
        let scope = self.current();
        let mut hoisted = std::mem::take(&mut self.hoisted);
        for decl in self.decls.drain(scope.first as usize..).rev() {
            self.latest[decl.name.0 as usize] = decl.previous;
            if decl.kind == DeclKind::Var && !scope.is_function {
                hoisted.push((decl.name, decl.pos));
            }
        }
        self.scopes.pop();
        let mut conflict = None;
        for (name, pos) in hoisted.drain(..).rev() {
            if !self.declare(name, DeclKind::Var, pos) {
                conflict = conflict.or(Some((name, pos)));
            }
        }
        self.hoisted = hoisted;
        conflict
    }

    /// Drops scopes that were left open, by an abandoned speculative parse for
    /// example.
    pub fn truncate(&mut self, depth: usize) {
        while self.scopes.len() > depth {
            let scope = self.current();
            for decl in self.decls.drain(scope.first as usize..).rev() {
                self.latest[decl.name.0 as usize] = decl.previous;
            }
            self.scopes.pop();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PrivateKind {
    Getter,
    Setter,
    Other,
}

/// The private names of a class being parsed.
#[derive(Default)]
pub(super) struct ClassScope {
    /// Kind and staticness; a getter and setter pair becomes `Other`.
    names: FxHashMap<Name, (PrivateKind, bool)>,
    /// Where this class starts in `Parser::private_refs`.
    first_ref: usize,
}

impl Parser<'_> {
    pub(super) fn declare(&mut self, name: Name, kind: DeclKind, pos: u32) -> Res<()> {
        if self.ambient || self.scopes.declare(name, kind, pos) {
            return Ok(());
        }
        self.redeclared(name, pos)
    }

    #[cold]
    fn redeclared(&self, name: Name, pos: u32) -> Res<()> {
        let name = self.lx.names.display(name);
        let span = Span::new(pos, pos + name.len() as u32);
        error(
            format!("Identifier '{name}' has already been declared"),
            span,
        )
    }

    pub(super) fn pop_scope(&mut self) -> Res<()> {
        match self.scopes.pop() {
            Some((name, pos)) => self.redeclared(name, pos),
            None => Ok(()),
        }
    }

    // -- private names ------------------------------------------------------

    pub(super) fn push_class(&mut self) {
        self.classes.push(ClassScope {
            names: FxHashMap::default(),
            first_ref: self.private_refs.len(),
        });
    }

    pub(super) fn declare_private(
        &mut self,
        name: Name,
        kind: PrivateKind,
        is_static: bool,
        span: Span,
    ) -> Res<()> {
        let Some(class) = self.classes.last_mut() else {
            return Ok(());
        };
        use PrivateKind::*;
        match class.names.get(&name).copied() {
            None => {
                class.names.insert(name, (kind, is_static));
            }
            Some((Getter, s)) if kind == Setter && s == is_static => {
                class.names.insert(name, (Other, s));
            }
            Some((Setter, s)) if kind == Getter && s == is_static => {
                class.names.insert(name, (Other, s));
            }
            Some(_) => {
                let name = self.lx.names.display(name);
                return error(
                    format!("Identifier '#{name}' has already been declared"),
                    span,
                );
            }
        }
        Ok(())
    }

    /// Records a use of `#name`, resolved when the classes around it end.
    pub(super) fn use_private(&mut self, name: Name, span: Span) -> Res<()> {
        if self.classes.is_empty() {
            return self.outer_private(name, span);
        }
        self.private_refs.push((name, span));
        Ok(())
    }

    fn outer_private(&self, name: Name, span: Span) -> Res<()> {
        // A function that is read again may be in a class that is not. The
        // first time its names were looked for there.
        if self.wanted != u32::MAX || self.outer_private_names.contains(&name) {
            return Ok(());
        }
        let name = self.lx.names.display(name);
        error(
            format!("Private field '#{name}' must be declared in an enclosing class"),
            span,
        )
    }

    pub(super) fn pop_class(&mut self) -> Res<()> {
        let Some(class) = self.classes.pop() else {
            return Ok(());
        };
        let mut kept = class.first_ref;
        for i in class.first_ref..self.private_refs.len() {
            let (name, span) = self.private_refs[i];
            if class.names.contains_key(&name) {
                continue;
            }
            if self.classes.is_empty() {
                self.outer_private(name, span)?;
            }
            self.private_refs[kept] = (name, span);
            kept += 1;
        }
        self.private_refs.truncate(kept);
        Ok(())
    }
}

/// Calls `f` with each name a pattern binds and its position.
pub(super) fn bound_names(pattern: &Pattern, f: &mut impl FnMut(Name, u32)) {
    match &pattern.kind {
        PatternKind::Ident(name) => f(*name, pattern.span.start),
        PatternKind::Expr(_) => {}
        PatternKind::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                bound_names(&element.target, f);
            }
            if let Some(rest) = rest {
                bound_names(rest, f);
            }
        }
        PatternKind::Object { props, rest } => {
            for prop in props {
                bound_names(&prop.value.target, f);
            }
            if let Some(rest) = rest {
                bound_names(rest, f);
            }
        }
    }
}
