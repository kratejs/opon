//! Scope analysis: which variables exist, which are captured by closures, and
//! which reads can come before initialisation.
//!
//! One walk over the tree builds a [`ScopeTree`]. References are collected by
//! name in each scope and resolved when the scope closes, by which time all of
//! its declarations are known. The compiler then walks the tree again and
//! finds each scope by the address of its node.

use crate::unit::BindingKind;
use opon_syntax::ast::*;
use opon_syntax::late::{Escape, Escapes};
use opon_syntax::names::{FxHashMap, Name, Names, known};
use std::sync::Arc;

pub type ScopeId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    /// A script's top level: declarations are properties of the realm.
    Script,
    Module,
    /// The top level of eval code.
    Eval,
    /// A function's parameters, and its body too unless `VarBody` exists.
    Function,
    /// The body of a function whose parameters contain expressions.
    VarBody,
    Block,
    Catch,
    Class,
    With,
    /// A class static block: a scope for `var` that is not a function.
    StaticBlock,
}

#[derive(Debug, Clone)]
pub struct Variable {
    pub name: Name,
    pub kind: BindingKind,
    /// Lives in a heap scope instead of a register.
    pub captured: bool,
    /// Assigned other than by its declaration.
    pub reassigned: bool,
    /// Some read may come before the declaration has run, so the variable
    /// starts out empty and those reads are checked.
    pub early: bool,
    /// Reads from the same function after this offset need no check.
    pub ready_at: u32,
    /// Slot in the heap scope, or register.
    pub slot: u16,
}

#[derive(Debug)]
pub struct Scope {
    pub kind: ScopeKind,
    pub parent: Option<ScopeId>,
    pub vars: Vec<Variable>,
    index: Index,
    /// Instead of both, for a scope around a function that is compiled late.
    kept: Option<Arc<Kept>>,
    refs: Refs,
    pub strict: bool,
    /// The scope that owns the function this scope is in.
    pub function: ScopeId,
    /// Names must be findable at run time: eval or `with` is inside.
    pub dynamic: bool,
    /// A sloppy direct eval may add variables here.
    pub extensible: bool,
    pub is_arrow: bool,
    /// Holds the parameters of a function whose body has a scope apart.
    pub params_only: bool,
    /// `this` here is unset until `super()` returns.
    pub derived_this: bool,
    /// Slots of the heap scope. Zero: the scope does not exist at run time,
    /// unless it is `dynamic`.
    pub heap_slots: u16,
    /// Annex B: block functions declared here that also assign a `var`.
    pub annex_b: Vec<Name>,
}

/// Where the names of a list are. Most lists are short and quicker searched
/// than looked up, so this is empty for them.
#[derive(Debug, Default)]
struct Index(FxHashMap<Name, u32>);
/// The longest list that is searched.
const SHORT: usize = 12;

impl Index {
    #[inline]
    fn find<T>(&self, list: &[T], name_of: impl Fn(&T) -> Name, name: Name) -> Option<usize> {
        if list.len() <= SHORT {
            return list.iter().position(|item| name_of(item) == name);
        }
        self.0.get(&name).map(|&i| i as usize)
    }
    /// Notes a whole list.
    fn all<T>(&mut self, list: &[T], name_of: impl Fn(&T) -> Name) {
        if list.len() > SHORT {
            let names = list.iter().enumerate();
            self.0 = names.map(|(i, item)| (name_of(item), i as u32)).collect();
        }
    }
    /// Notes that something was appended to a list.
    #[inline]
    fn appended<T>(&mut self, list: &[T], name_of: impl Fn(&T) -> Name) {
        let from = match list.len() {
            0..=SHORT => return,
            n if n == SHORT + 1 => 0,
            n => n - 1,
        };
        for (i, item) in list.iter().enumerate().skip(from) {
            self.0.insert(name_of(item), i as u32);
        }
    }
}

/// The names a scope mentions.
#[derive(Debug, Default)]
struct Refs {
    list: Vec<(Name, Ref)>,
    index: Index,
}
impl Refs {
    fn contains(&self, name: Name) -> bool {
        self.index.find(&self.list, |r| r.0, name).is_some()
    }
    fn merge(&mut self, name: Name, r: Ref) {
        if let Some(i) = self.index.find(&self.list, |r| r.0, name) {
            let known = &mut self.list[i].1;
            known.first = known.first.min(r.first);
            known.from_closure |= r.from_closure;
            known.assigned |= r.assigned;
            return;
        }
        self.list.push((name, r));
        self.index.appended(&self.list, |r| r.0);
    }
    fn clear(&mut self) {
        self.list.clear();
        self.index.0.clear();
    }
}

#[derive(Debug, Clone, Copy)]
struct Ref {
    /// The first offset it is used at from the declaring function, or zero.
    first: u32,
    from_closure: bool,
    assigned: bool,
}

impl Scope {
    pub fn find(&self, name: Name) -> Option<&Variable> {
        if let Some(kept) = &self.kept {
            return kept.find(name);
        }
        let i = self.index.find(&self.vars, |v| v.name, name)?;
        Some(&self.vars[i])
    }
    pub fn find_mut(&mut self, name: Name) -> Option<&mut Variable> {
        let i = self.index.find(&self.vars, |v| v.name, name)?;
        Some(&mut self.vars[i])
    }
    /// Whether the scope is a heap cell at run time.
    pub fn is_heap(&self) -> bool {
        self.heap_slots > 0
            || self.dynamic && self.kind != ScopeKind::Script
            || self.kind == ScopeKind::With
    }
    pub fn is_function(&self) -> bool {
        matches!(
            self.kind,
            ScopeKind::Function | ScopeKind::Script | ScopeKind::Module | ScopeKind::Eval
        )
    }
    pub fn holds_vars(&self) -> bool {
        self.is_function() || matches!(self.kind, ScopeKind::VarBody | ScopeKind::StaticBlock)
    }
    fn declare(&mut self, name: Name, kind: BindingKind, ready_at: u32) {
        if let Some(var) = self.find_mut(name) {
            // `var x` repeats, or a function replaces a `var` or parameter.
            if kind == BindingKind::Function && var.kind != BindingKind::Param {
                var.kind = kind;
            }
            return;
        }
        self.vars.push(Variable {
            name,
            kind,
            captured: false,
            reassigned: false,
            early: false,
            ready_at,
            slot: 0,
        });
        self.index.appended(&self.vars, |v| v.name);
    }
}

/// Names of variables the language gives a function without declaring them.
#[derive(Debug, Clone, Copy)]
pub struct Hidden {
    /// The object `super.x` starts from.
    pub home: Name,
    /// The running function, for `super()` in nested arrows.
    pub callee: Name,
}

impl Hidden {
    pub fn new(names: &mut Names) -> Hidden {
        Hidden {
            home: names.intern("*home*"),
            callee: names.intern("*callee*"),
        }
    }
}

#[derive(Debug)]
pub struct ScopeTree {
    pub scopes: Vec<Scope>,
    by_node: FxHashMap<(usize, u8), ScopeId>,
    pub hidden: Hidden,
}

/// Which scope of a node is meant, where one node has several.
pub mod part {
    pub const MAIN: u8 = 0;
    pub const BODY: u8 = 1;
    /// The synthetic function that initialises instance fields.
    pub const FIELDS: u8 = 2;
    /// The synthetic function that runs static fields and blocks.
    pub const STATICS: u8 = 3;
}

impl ScopeTree {
    pub fn of<T>(&self, node: &T, part: u8) -> Option<ScopeId> {
        self.by_node
            .get(&(node as *const T as usize, part))
            .copied()
    }
}

pub fn private_name(names: &mut Names, name: Name) -> Name {
    let mut text = vec![b'#'];
    text.extend_from_slice(names.wtf8(name));
    names.intern_wtf8(&text)
}

/// The hidden variable that holds a class element's computed key.
pub fn key_name(names: &mut Names, index: usize) -> Name {
    names.intern(&format!("*key{index}*"))
}

/// The hidden variable that holds an auto-accessor's private storage name.
pub fn storage_name(names: &mut Names, index: usize) -> Name {
    names.intern(&format!("*storage{index}*"))
}

/// The hidden variable that holds what `RuntimeFn::NewDecorations` made.
pub fn decorations_name(names: &mut Names) -> Name {
    names.intern("*decorations*")
}

pub fn analyze(program: &Program, kind: ScopeKind, names: &mut Names) -> ScopeTree {
    let mut a = Analyzer::new(names);
    let root = a.open(kind, program, part::MAIN, program.strict);
    a.hoist(&program.body);
    a.stmts(&program.body);
    if kind == ScopeKind::Module {
        for import in &program.module.imports {
            a.scope().declare(import.local, BindingKind::Import, 0);
        }
        // The linker fills in imports, so they live in the module's scope.
        for import in &program.module.imports {
            if a.scope().refs.contains(import.local) {
                a.reference_from(import.local, 0, true, false);
            }
        }
        // Exports are read from outside, which is what being captured means.
        for export in &program.module.local_exports {
            a.reference_from(export.local, 0, true, false);
        }
    }
    a.close(root);
    a.tree
}

/// What a function mentions of the variables around it.
pub fn find_escapes(f: &Function, is_expression: bool, names: &mut Names) -> Escapes {
    let mut a = Analyzer::new(names);
    a.open(ScopeKind::Function, &(), part::MAIN, f.strict);
    a.lone_function(f, is_expression);
    let scope = a.scope();
    let names = scope.refs.list.iter().map(|&(name, r)| Escape {
        name,
        first: r.first,
        assigned: r.assigned,
    });
    Escapes {
        names: names.collect(),
        dynamic: scope.dynamic,
    }
}

/// What functions that are compiled later need to know of a scope around them:
/// all that `Fun::resolve` and `Fun::this_may_be_unset` look at outside of the
/// function they compile.
#[derive(Debug)]
pub struct Outer {
    parent: Option<u32>,
    kind: ScopeKind,
    strict: bool,
    dynamic: bool,
    extensible: bool,
    derived_this: bool,
    heap_slots: u16,
    /// Those that are in the heap.
    vars: Arc<Kept>,
}
/// Variables that do not change any more.
#[derive(Debug, Default)]
struct Kept {
    vars: Vec<Variable>,
    index: Index,
}
impl Kept {
    fn new(vars: Vec<Variable>) -> Kept {
        let mut index = Index::default();
        index.all(&vars, |v| v.name);
        Kept { vars, index }
    }
    fn find(&self, name: Name) -> Option<&Variable> {
        let i = self.index.find(&self.vars, |v| v.name, name)?;
        Some(&self.vars[i])
    }
}

/// Scopes that are kept for later, each after the one around it.
#[derive(Debug, Default)]
pub struct Outers(Vec<Outer>);

impl Outers {
    /// Keeps a scope of a tree and those around it, but for scopes that change
    /// nothing. `known` has the places of those kept before.
    pub fn keep(
        &mut self,
        tree: &ScopeTree,
        id: ScopeId,
        known: &mut FxHashMap<ScopeId, u32>,
    ) -> u32 {
        let mut path = Vec::new();
        let mut next = Some(id);
        let mut parent = None;
        while let Some(id) = next {
            if let Some(&place) = known.get(&id) {
                parent = Some(place);
                break;
            }
            path.push(id);
            next = tree.scopes[id as usize].parent;
        }
        for id in path.into_iter().rev() {
            let scope = &tree.scopes[id as usize];
            let matters = scope.is_heap() || scope.extensible || scope.dynamic;
            if matters || parent.is_none() {
                // A script's variables are the realm's, and found by name.
                let is_kept = |v: &&Variable| v.captured && scope.kind != ScopeKind::Script;
                self.0.push(Outer {
                    parent,
                    kind: scope.kind,
                    strict: scope.strict,
                    dynamic: scope.dynamic,
                    extensible: scope.extensible,
                    derived_this: scope.derived_this,
                    heap_slots: scope.heap_slots,
                    vars: Arc::new(Kept::new(
                        scope.vars.iter().filter(is_kept).cloned().collect(),
                    )),
                });
                parent = Some(self.0.len() as u32 - 1);
            }
            known.insert(id, parent.expect("just kept"));
        }
        parent.expect("every scope is in a program")
    }
}

/// Analyzes a function that was left out. `outer` is the place of the scope
/// around it. Also returns the places of the scopes of the tree that are not
/// new.
pub fn analyze_late(
    f: &Function,
    is_expression: bool,
    outers: &Outers,
    outer: u32,
    names: &mut Names,
) -> (ScopeTree, FxHashMap<ScopeId, u32>) {
    let mut a = Analyzer::new(names);
    let mut path = vec![outer];
    while let Some(parent) = outers.0[path[path.len() - 1] as usize].parent {
        path.push(parent);
    }
    let mut known = FxHashMap::default();
    for (id, &place) in path.iter().rev().enumerate() {
        let from = &outers.0[place as usize];
        a.open(from.kind, from, part::MAIN, from.strict);
        let scope = a.scope();
        scope.dynamic = from.dynamic;
        scope.extensible = from.extensible;
        scope.derived_this = from.derived_this;
        scope.heap_slots = from.heap_slots;
        scope.kept = Some(from.vars.clone());
        known.insert(id as ScopeId, place);
    }
    a.lone_function(f, is_expression);
    (a.tree, known)
}

struct Analyzer<'n> {
    tree: ScopeTree,
    names: &'n mut Names,
    current: ScopeId,
    /// Empty lists of closed scopes, for their memory.
    spare: Vec<Refs>,
}

impl<'n> Analyzer<'n> {
    fn new(names: &'n mut Names) -> Self {
        let hidden = Hidden::new(names);
        Analyzer {
            tree: ScopeTree {
                scopes: Vec::new(),
                by_node: FxHashMap::default(),
                hidden,
            },
            names,
            current: 0,
            spare: Vec::new(),
        }
    }

    /// A function whose surroundings are not there.
    fn lone_function(&mut self, f: &Function, is_expression: bool) {
        if is_expression {
            let key = (f as *const Function as usize, EXPRESSION);
            self.tree.by_node.insert(key, 0);
        }
        self.function(f);
    }

    fn open<T>(&mut self, kind: ScopeKind, node: &T, part: u8, strict: bool) -> ScopeId {
        let id = self.tree.scopes.len() as ScopeId;
        let is_root = id == 0;
        let is_function = is_root || kind == ScopeKind::Function;
        let function = if is_function {
            id
        } else {
            self.tree.scopes[self.current as usize].function
        };
        let refs = self.spare.pop().unwrap_or_default();
        self.tree.scopes.push(Scope {
            kind,
            parent: (!is_root).then_some(self.current),
            vars: Vec::new(),
            index: Index::default(),
            kept: None,
            refs,
            strict,
            function,
            dynamic: false,
            extensible: false,
            is_arrow: false,
            params_only: false,
            derived_this: false,
            heap_slots: 0,
            annex_b: Vec::new(),
        });
        self.tree
            .by_node
            .insert((node as *const T as usize, part), id);
        self.current = id;
        id
    }

    fn scope(&mut self) -> &mut Scope {
        &mut self.tree.scopes[self.current as usize]
    }

    /// Resolves the references made in a scope and assigns heap slots.
    fn close(&mut self, id: ScopeId) {
        debug_assert_eq!(id, self.current);
        let scope = &mut self.tree.scopes[id as usize];
        let is_function = scope.is_function();
        let mut refs = std::mem::take(&mut scope.refs);
        // What is left are the names of outer variables.
        refs.list.retain(|&(name, r)| match scope.find_mut(name) {
            Some(var) => {
                var.captured |= r.from_closure;
                var.reassigned |= r.assigned;
                var.early |= r.from_closure || r.first < var.ready_at;
                false
            }
            None => true,
        });
        // Nested code found by name at run time can reach every variable.
        if scope.dynamic {
            scope.vars.iter_mut().for_each(|v| {
                v.captured = true;
                v.reassigned = true;
                v.early = true;
            });
        }
        match scope.kind {
            // These are not registers but properties of the realm.
            ScopeKind::Script => {}
            _ => {
                let mut slots = 0;
                for var in scope.vars.iter_mut().filter(|v| v.captured) {
                    var.slot = slots;
                    slots += 1;
                }
                scope.heap_slots = slots;
            }
        }
        let (parent, dynamic) = (scope.parent, scope.dynamic);
        if let Some(parent) = parent {
            let to = &mut self.tree.scopes[parent as usize];
            to.dynamic |= dynamic;
            for &(name, mut r) in &refs.list {
                r.from_closure |= is_function;
                to.refs.merge(name, r);
            }
            self.current = parent;
        }
        refs.clear();
        self.spare.push(refs);
    }

    fn reference_from(&mut self, name: Name, at: u32, from_closure: bool, assigned: bool) {
        let r = Ref {
            first: at,
            from_closure,
            assigned,
        };
        self.scope().refs.merge(name, r);
    }
    fn reference(&mut self, name: Name, at: u32) {
        self.reference_from(name, at, false, false);
    }
    fn assignment(&mut self, name: Name, at: u32) {
        self.reference_from(name, at, false, true);
    }

    fn ready_at(&mut self, name: Name, at: u32) {
        self.scope().find_mut(name).expect("just declared").ready_at = at;
    }

    // --- Declarations -------------------------------------------------------

    /// Declares what a statement list declares lexically, before any of it is
    /// visited: Annex B needs to know the names of all enclosing blocks.
    fn hoist(&mut self, body: &[Stmt]) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::Var(decl) => self.declare_lexical(decl, stmt.span.end),
                StmtKind::Class(class) => {
                    if let Some(name) = class.name {
                        self.scope()
                            .declare(name, BindingKind::Class, stmt.span.end);
                    }
                }
                StmtKind::ExportDefault(_) => {
                    self.scope()
                        .declare(known::star_default, BindingKind::Const, stmt.span.end);
                }
                StmtKind::TsEnum(e) => self.scope().declare(e.name, BindingKind::Var, 0),
                _ => {
                    if let Some(function) = labelled_function(stmt) {
                        self.scope()
                            .declare(function.name.unwrap(), BindingKind::Function, 0);
                    }
                }
            }
        }
    }

    fn declare_lexical(&mut self, decl: &VarDecl, ready_at: u32) {
        let kind = match decl.kind {
            VarKind::Var => return,
            VarKind::Let => BindingKind::Let,
            _ => BindingKind::Const,
        };
        for declarator in &decl.decls {
            // `let a = 1, b = a` may read `a` before the whole statement ends.
            // The right side of `for (let a of a)` never sees it ready.
            let ready = if ready_at != u32::MAX
                && matches!(declarator.target.kind, PatternKind::Ident(_))
            {
                declarator.span.end.min(ready_at)
            } else {
                ready_at
            };
            bound_names(&declarator.target, &mut |name| {
                self.scope().declare(name, kind, ready)
            });
        }
    }

    fn declare_var(&mut self, name: Name) {
        let mut id = self.current;
        while !self.tree.scopes[id as usize].holds_vars() {
            // `catch (e) { var e }` declares outside but assigns the catch
            // variable, which is what plain resolution gives.
            id = self.tree.scopes[id as usize].parent.unwrap();
        }
        self.tree.scopes[id as usize].declare(name, BindingKind::Var, 0);
    }

    /// Annex B.3.3: whether a sloppy block function also becomes a `var`.
    fn hoist_block_function(&mut self, function: &Function) {
        let name = function.name.unwrap();
        if function.is_async || function.is_generator || function.strict {
            return;
        }
        let mut id = self.current;
        if self.tree.scopes[id as usize].strict || self.tree.scopes[id as usize].holds_vars() {
            return;
        }
        loop {
            id = self.tree.scopes[id as usize].parent.unwrap();
            let scope = &self.tree.scopes[id as usize];
            let found = scope.find(name).map(|v| v.kind);
            if scope.holds_vars() {
                if found.is_some_and(|k| {
                    k.is_lexical() || k == BindingKind::Param || k == BindingKind::Import
                }) {
                    return;
                }
                // A separate body scope hides the parameters from this walk.
                if scope.kind == ScopeKind::VarBody {
                    let params = &self.tree.scopes[scope.parent.unwrap() as usize];
                    if params.find(name).is_some() {
                        return;
                    }
                }
                break;
            }
            // Blocks conflict, except a catch clause's plain parameter.
            if found.is_some_and(|k| k != BindingKind::CatchParam) {
                return;
            }
        }
        if self.tree.scopes[id as usize].find(name).is_none() {
            self.tree.scopes[id as usize].declare(name, BindingKind::Var, 0);
        }
        self.scope().annex_b.push(name);
        // The copy reads the block's variable and writes the outer one.
        let at = function.span.end;
        let r = Ref {
            first: at,
            from_closure: false,
            assigned: true,
        };
        self.tree.scopes[id as usize].refs.merge(name, r);
    }

    // --- Statements ---------------------------------------------------------

    fn stmts(&mut self, body: &[Stmt]) {
        body.iter().for_each(|s| self.stmt(s));
    }

    fn block(&mut self, block: &Block) {
        self.block_scope(block, &block.body, |_| {});
    }

    /// Visits a statement list in a scope of its own if it declares anything.
    fn block_scope<T>(&mut self, node: &T, body: &[Stmt], before: impl FnOnce(&mut Self)) {
        if !body.iter().any(declares) {
            before(self);
            return self.stmts(body);
        }
        let strict = self.scope().strict;
        let id = self.open(ScopeKind::Block, node, part::MAIN, strict);
        self.hoist(body);
        before(self);
        self.stmts(body);
        self.close(id);
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Empty | StmtKind::Debugger | StmtKind::Break(_) | StmtKind::Continue(_) => {}
            StmtKind::Expr(e) | StmtKind::Throw(e) => self.expr(e),
            StmtKind::ExportDefault(e) => self.expr(e),
            StmtKind::Return(e) => e.iter().for_each(|e| self.expr(e)),
            StmtKind::Block(block) => self.block(block),
            StmtKind::Var(decl) => self.var_decl(decl),
            StmtKind::Function(function) => {
                self.hoist_block_function(function);
                self.function(function);
            }
            StmtKind::Class(class) => self.class(class),
            StmtKind::If {
                test,
                then,
                otherwise,
            } => {
                self.expr(test);
                self.clause(then);
                otherwise.iter().for_each(|s| self.clause(s));
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                let mut scope = None;
                match init.as_deref() {
                    Some(ForInit::Var(decl)) => {
                        if decl.kind != VarKind::Var {
                            let strict = self.scope().strict;
                            scope = Some(self.open(ScopeKind::Block, stmt, part::MAIN, strict));
                            self.declare_lexical(decl, stmt.span.end);
                        }
                        self.var_decl(decl);
                    }
                    Some(ForInit::Expr(e)) => self.expr(e),
                    None => {}
                }
                test.iter().for_each(|e| self.expr(e));
                update.iter().for_each(|e| self.expr(e));
                self.clause(body);
                scope.into_iter().for_each(|id| self.close(id));
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.for_head(stmt, left, right, body);
            }
            StmtKind::While { test, body } | StmtKind::DoWhile { body, test } => {
                self.expr(test);
                self.clause(body);
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.block(block);
                if let Some((param, body)) = handler.as_deref() {
                    let strict = self.scope().strict;
                    let id = self.open(ScopeKind::Catch, body, part::BODY, strict);
                    if let Some(param) = param {
                        // Only a plain name may be redeclared by `var`.
                        let kind = match param.kind {
                            PatternKind::Ident(_) => BindingKind::CatchParam,
                            _ => BindingKind::Let,
                        };
                        let ready = param.span.end;
                        bound_names(param, &mut |name| self.scope().declare(name, kind, ready));
                        self.pattern(param);
                    }
                    self.block(body);
                    self.close(id);
                }
                finalizer.iter().for_each(|b| self.block(b));
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.expr(discriminant);
                let has_scope = cases.iter().any(|c| c.body.iter().any(declares));
                let strict = self.scope().strict;
                let id = has_scope.then(|| self.open(ScopeKind::Block, stmt, part::MAIN, strict));
                if id.is_some() {
                    cases.iter().for_each(|c| self.hoist(&c.body));
                    // Any case may be entered first, so order proves nothing.
                    self.scope()
                        .vars
                        .iter_mut()
                        .for_each(|v| v.ready_at = u32::MAX);
                }
                for case in cases {
                    case.test.iter().for_each(|e| self.expr(e));
                    self.stmts(&case.body);
                }
                id.into_iter().for_each(|id| self.close(id));
            }
            StmtKind::Labeled { body, .. } => self.clause_in_place(body),
            StmtKind::With { object, body } => {
                self.expr(object);
                let id = self.open(ScopeKind::With, stmt, part::MAIN, false);
                self.scope().dynamic = true;
                self.clause(body);
                self.close(id);
            }
            StmtKind::TsEnum(e) => {
                self.assignment(e.name, stmt.span.start);
                e.members
                    .iter()
                    .filter_map(|m| m.1.as_ref())
                    .for_each(|e| self.expr(e));
            }
        }
    }

    /// The body of `if`, a loop or `with`: a declaration there (a sloppy
    /// function) behaves as if in a block.
    fn clause(&mut self, stmt: &Stmt) {
        if labelled_function(stmt).is_some() {
            let strict = self.scope().strict;
            let id = self.open(ScopeKind::Block, stmt, part::MAIN, strict);
            self.hoist(std::slice::from_ref(stmt));
            self.stmt(stmt);
            self.close(id);
        } else {
            self.stmt(stmt);
        }
    }
    fn clause_in_place(&mut self, stmt: &Stmt) {
        self.stmt(stmt);
    }

    fn for_head(&mut self, stmt: &Stmt, left: &ForHead, right: &Expr, body: &Stmt) {
        match left {
            ForHead::Var(decl) if decl.kind != VarKind::Var => {
                let strict = self.scope().strict;
                // `right` sees the loop's variables, uninitialised, in a scope
                // of its own.
                let id = self.open(ScopeKind::Block, right, part::BODY, strict);
                self.declare_lexical(decl, u32::MAX);
                self.scope()
                    .vars
                    .iter_mut()
                    .for_each(|v| v.ready_at = u32::MAX);
                self.expr(right);
                self.close(id);
                let id = self.open(ScopeKind::Block, stmt, part::MAIN, strict);
                self.declare_lexical(decl, decl.decls[0].span.end);
                self.pattern(&decl.decls[0].target);
                self.clause(body);
                self.close(id);
            }
            ForHead::Var(decl) => {
                self.var_decl(decl);
                self.for_target(&decl.decls[0].target);
                self.expr(right);
                self.clause(body);
            }
            ForHead::Pattern(pattern) => {
                self.expr(right);
                self.for_target(pattern);
                self.pattern(pattern);
                self.clause(body);
            }
        }
    }

    /// A loop assigns its target again and again.
    fn for_target(&mut self, pattern: &Pattern) {
        let at = pattern.span.start;
        bound_names(pattern, &mut |name| self.assignment(name, at));
    }

    fn var_decl(&mut self, decl: &VarDecl) {
        for d in &decl.decls {
            if decl.kind == VarKind::Var {
                bound_names(&d.target, &mut |name| self.declare_var(name));
                if d.init.is_some() {
                    // Unlike `let`, a `var` can be read before this.
                    let at = d.span.start;
                    bound_names(&d.target, &mut |name| self.assignment(name, at));
                }
            }
            d.init.iter().for_each(|e| self.expr(e));
            self.pattern(&d.target);
        }
    }

    /// Visits the expressions in a pattern, and its assignment targets.
    fn pattern(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Ident(_) => {}
            PatternKind::Expr(e) => self.expr(e),
            PatternKind::Array { elements, rest } => {
                elements
                    .iter()
                    .flatten()
                    .for_each(|e| self.pattern_element(e));
                rest.iter().for_each(|p| self.pattern(p));
            }
            PatternKind::Object { props, rest } => {
                for prop in props {
                    self.key(&prop.key);
                    self.pattern_element(&prop.value);
                }
                rest.iter().for_each(|p| self.pattern(p));
            }
        }
    }
    fn pattern_element(&mut self, element: &PatternElement) {
        self.pattern(&element.target);
        element.default.iter().for_each(|e| self.expr(e));
    }

    fn key(&mut self, key: &PropKey) {
        if let PropKey::Computed(e) = key {
            self.expr(e);
        }
    }

    // --- Functions and classes ------------------------------------------------

    fn function(&mut self, f: &Function) {
        if let Some(late) = &f.late {
            return self.late_function(f, &late.escapes);
        }
        let id = self.open(ScopeKind::Function, f, part::MAIN, f.strict);
        let is_arrow = f.kind == FnKind::Arrow;
        self.scope().is_arrow = is_arrow;
        for item in &f.params.items {
            bound_names(&item.target, &mut |n| {
                self.scope().declare(n, BindingKind::Param, 0)
            });
        }
        if let Some(rest) = &f.params.rest {
            bound_names(rest, &mut |n| {
                self.scope().declare(n, BindingKind::Param, 0)
            });
        }
        if !f.params.simple {
            // A default can see its own and later parameters uninitialised.
            for item in &f.params.items {
                let end = item
                    .default
                    .as_ref()
                    .map_or(item.target.span.end, |e| e.span.end);
                bound_names(&item.target, &mut |n| self.ready_at(n, end));
            }
            if let Some(rest) = &f.params.rest {
                bound_names(rest, &mut |n| self.ready_at(n, rest.span.end));
            }
            f.params.items.iter().for_each(|p| self.pattern_element(p));
            f.params.rest.iter().for_each(|p| self.pattern(p));
        }
        if f.flags.uses_direct_eval && !f.strict {
            self.scope().extensible = true;
        }
        let body = has_param_expressions(f)
            .then(|| self.open(ScopeKind::VarBody, f, part::BODY, f.strict));
        if body.is_some() {
            self.tree.scopes[id as usize].params_only = true;
            self.scope().extensible = f.flags.uses_direct_eval && !f.strict;
        }
        self.hoist(&f.body);
        self.stmts(&f.body);
        body.into_iter().for_each(|body| self.close(body));

        if !is_arrow {
            self.declare_hidden(f);
        }
        if let Some(name) = f.name
            && matches!(f.kind, FnKind::Normal)
            && self.scope().find(name).is_none()
            && (self.scope().dynamic || self.scope().refs.contains(name))
        {
            // Only an expression's name is bound inside. A declaration's is
            // the outer variable, which the compiler distinguishes.
            if self.is_expression(f) {
                self.scope().declare(name, BindingKind::FunctionName, 0);
            }
        }
        self.close(id);
    }

    /// A function without its body: what is known of it has the same effect.
    fn late_function(&mut self, f: &Function, escapes: &Escapes) {
        // The compiler asks for the scope around it.
        let key = (f as *const Function as usize, part::MAIN);
        self.tree.by_node.insert(key, self.current);
        let scope = self.scope();
        scope.dynamic |= escapes.dynamic;
        for escape in &escapes.names {
            let r = Ref {
                first: escape.first,
                from_closure: true,
                assigned: escape.assigned,
            };
            scope.refs.merge(escape.name, r);
        }
    }

    fn is_expression(&self, f: &Function) -> bool {
        self.tree
            .by_node
            .contains_key(&(f as *const Function as usize, EXPRESSION))
    }

    /// Declares `this` and the like where they are used.
    fn declare_hidden(&mut self, f: &Function) {
        let Hidden { home, callee } = self.tree.hidden;
        let all = f.flags.uses_direct_eval;
        let is_method = !matches!(f.kind, FnKind::Normal);
        for name in [
            known::this,
            known::new_target,
            home,
            callee,
            known::arguments,
        ] {
            let wanted = self.scope().refs.contains(name)
                || all && (is_method || name != home && name != callee);
            if wanted && self.scope().find(name).is_none() {
                self.scope().declare(name, BindingKind::Var, 0);
            }
        }
        if f.kind == FnKind::DerivedConstructor
            && let Some(this) = self.scope().find_mut(known::this)
        {
            this.reassigned = true;
            self.scope().derived_this = true;
        }
        if self.maps_arguments(f) {
            // The arguments object shares the parameters, first slots first.
            for var in &mut self.scope().vars {
                if var.kind == BindingKind::Param {
                    var.captured = true;
                    var.reassigned = true;
                }
            }
        }
    }

    fn maps_arguments(&mut self, f: &Function) -> bool {
        !f.strict
            && f.params.simple
            && !f.params.items.is_empty()
            && self
                .scope()
                .find(known::arguments)
                .is_some_and(|v| v.kind == BindingKind::Var)
    }

    fn class(&mut self, class: &Class) {
        class.decorators.iter().for_each(|e| self.expr(e));
        let id = self.open(ScopeKind::Class, class, part::MAIN, true);
        if let Some(name) = class.name.filter(|&n| n != known::star_default) {
            self.scope()
                .declare(name, BindingKind::Const, class.span.end);
        }
        if is_decorated(class) {
            let name = decorations_name(self.names);
            self.scope().declare(name, BindingKind::Var, 0);
        }
        for (i, member) in class.members.iter().enumerate() {
            use ClassMemberKind::*;
            let (Method { key, .. } | Field { key, .. } | Accessor { key, .. }) = &member.kind
            else {
                continue;
            };
            match key {
                PropKey::Private(name) => {
                    let name = private_name(self.names, *name);
                    self.scope().declare(name, BindingKind::PrivateName, 0);
                }
                PropKey::Computed(_) if !matches!(member.kind, Method { .. }) => {
                    let name = key_name(self.names, i);
                    self.scope().declare(name, BindingKind::Var, 0);
                }
                _ => {}
            }
            if matches!(member.kind, Accessor { .. }) {
                let name = storage_name(self.names, i);
                self.scope().declare(name, BindingKind::PrivateName, 0);
            }
        }
        class.super_class.iter().for_each(|e| self.expr(e));
        for member in &class.members {
            member.decorators.iter().for_each(|e| self.expr(e));
            use ClassMemberKind::*;
            if let Method { key, .. } | Field { key, .. } | Accessor { key, .. } = &member.kind {
                self.key(key);
            }
            if let Method { function, .. } = &member.kind {
                self.function(function);
            }
        }
        class.constructor.iter().for_each(|f| self.function(f));
        self.initializers(class, false, part::FIELDS);
        self.initializers(class, true, part::STATICS);
        self.close(id);
    }

    /// The synthetic function that runs a class's field initialisers.
    fn initializers(&mut self, class: &Class, is_static: bool, part: u8) {
        if !has_initializers(class, is_static) {
            return;
        }
        let id = self.open(ScopeKind::Function, class, part, true);
        let mut uses_eval = false;
        for (i, member) in class.members.iter().enumerate() {
            if member.is_static != is_static {
                continue;
            }
            if !member.decorators.is_empty() {
                let name = decorations_name(self.names);
                self.reference(name, 1);
            }
            match &member.kind {
                ClassMemberKind::Field { key, init } | ClassMemberKind::Accessor { key, init } => {
                    self.reference(known::this, 1);
                    match key {
                        PropKey::Private(name) => {
                            let name = private_name(self.names, *name);
                            self.reference(name, 1);
                        }
                        PropKey::Computed(_) => {
                            let name = key_name(self.names, i);
                            self.reference(name, 1);
                        }
                        _ => {}
                    }
                    if matches!(member.kind, ClassMemberKind::Accessor { .. }) {
                        let name = storage_name(self.names, i);
                        self.reference(name, 1);
                    }
                    if let Some(init) = init {
                        uses_eval |= init.flags.uses_direct_eval;
                        self.stmts(&init.body);
                    }
                }
                ClassMemberKind::StaticBlock(f) => {
                    uses_eval |= f.flags.uses_direct_eval;
                    let block = self.open(ScopeKind::StaticBlock, &**f, part::MAIN, true);
                    self.hoist(&f.body);
                    self.stmts(&f.body);
                    self.close(block);
                }
                ClassMemberKind::Method { .. } => {}
            }
        }
        let Hidden { home, callee } = self.tree.hidden;
        for name in [known::this, known::new_target, home, callee] {
            if uses_eval || self.scope().refs.contains(name) {
                self.scope().declare(name, BindingKind::Var, 0);
            }
        }
        self.close(id);
    }

    // --- Expressions ------------------------------------------------------------

    fn args(&mut self, args: &[Argument]) {
        args.iter()
            .for_each(|(Argument::Expr(e) | Argument::Spread(e))| self.expr(e));
    }

    fn private(&mut self, name: Name, at: u32) {
        let name = private_name(self.names, name);
        self.reference(name, at);
    }

    fn super_property(&mut self, at: u32) {
        self.reference(known::this, at);
        let home = self.tree.hidden.home;
        self.reference(home, at);
    }

    fn expr(&mut self, mut e: &Expr) {
        // Long operator chains lean left; follow that side without recursion.
        loop {
            let at = e.span.start;
            match &e.kind {
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    self.expr(right);
                    e = left;
                    continue;
                }
                ExprKind::Member { object, .. } | ExprKind::Paren(object) => {
                    e = object;
                    continue;
                }
                ExprKind::Null
                | ExprKind::Undefined
                | ExprKind::Bool(_)
                | ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::BigInt(_)
                | ExprKind::RegExp { .. }
                | ExprKind::ImportMeta => {}
                ExprKind::Ident(name) => self.reference(*name, at),
                ExprKind::This => self.reference(known::this, at),
                ExprKind::NewTarget => self.reference(known::new_target, at),
                ExprKind::Template(t) => t.exprs.iter().for_each(|e| self.expr(e)),
                ExprKind::TaggedTemplate { tag, quasi } => {
                    self.expr(tag);
                    quasi.exprs.iter().for_each(|e| self.expr(e));
                }
                ExprKind::Array(elements) => {
                    for element in elements {
                        if let ArrayElement::Expr(e) | ArrayElement::Spread(e) = element {
                            self.expr(e);
                        }
                    }
                }
                ExprKind::Object(members) => {
                    for member in members {
                        match member {
                            ObjectMember::Prop { key, value, .. } => {
                                self.key(key);
                                self.expr(value);
                            }
                            ObjectMember::Method { key, function, .. } => {
                                self.key(key);
                                self.function(function);
                            }
                            ObjectMember::Spread(e) => self.expr(e),
                        }
                    }
                }
                ExprKind::Function(f) => {
                    let key = (&**f as *const Function as usize, EXPRESSION);
                    self.tree.by_node.insert(key, 0);
                    self.function(f);
                }
                ExprKind::Class(class) => self.class(class),
                ExprKind::Unary { arg, .. } | ExprKind::Await(arg) => self.expr(arg),
                ExprKind::Update { arg, .. } => {
                    self.target(arg);
                    self.expr(arg);
                }
                ExprKind::PrivateIn { name, right } => {
                    self.private(*name, at);
                    self.expr(right);
                }
                ExprKind::Assign { target, value, .. } => {
                    self.for_target(target);
                    self.pattern(target);
                    self.expr(value);
                }
                ExprKind::AssignOp { target, value, .. }
                | ExprKind::AssignLogical { target, value, .. } => {
                    self.target(target);
                    self.expr(target);
                    self.expr(value);
                }
                ExprKind::Conditional {
                    test,
                    then,
                    otherwise,
                } => {
                    self.expr(test);
                    self.expr(then);
                    self.expr(otherwise);
                }
                ExprKind::Call {
                    callee,
                    args,
                    direct_eval,
                    ..
                } => {
                    self.args(args);
                    if *direct_eval {
                        self.direct_eval(at);
                    }
                    self.expr(callee);
                }
                ExprKind::New { callee, args } => {
                    self.expr(callee);
                    self.args(args);
                }
                ExprKind::SuperCall(args) => {
                    self.args(args);
                    self.assignment(known::this, at);
                    self.reference(known::new_target, at);
                    let callee = self.tree.hidden.callee;
                    self.reference(callee, at);
                }
                ExprKind::Index { object, index, .. } => {
                    self.expr(object);
                    self.expr(index);
                }
                ExprKind::PrivateMember { object, name, .. } => {
                    self.private(*name, at);
                    self.expr(object);
                }
                ExprKind::SuperMember(_) => self.super_property(at),
                ExprKind::SuperIndex(index) => {
                    self.super_property(at);
                    self.expr(index);
                }
                ExprKind::OptionalChain(inner) => self.expr(inner),
                ExprKind::Sequence(items) => items.iter().for_each(|e| self.expr(e)),
                ExprKind::Yield { arg, .. } => arg.iter().for_each(|e| self.expr(e)),
                ExprKind::ImportCall {
                    specifier, options, ..
                } => {
                    self.expr(specifier);
                    options.iter().for_each(|e| self.expr(e));
                }
            }
            return;
        }
    }

    fn target(&mut self, target: &Expr) {
        if let ExprKind::Ident(name) = target.kind {
            self.assignment(name, target.span.start);
        }
    }

    /// Everything in sight of a direct eval must be findable by name.
    fn direct_eval(&mut self, at: u32) {
        self.scope().dynamic = true;
        // The hidden variables of the enclosing function, through arrows.
        for name in [known::this, known::new_target, known::arguments] {
            self.reference(name, at);
        }
    }
}

/// Marks a function node as an expression.
const EXPRESSION: u8 = 0xFF;

pub fn bound_names(pattern: &Pattern, f: &mut dyn FnMut(Name)) {
    match &pattern.kind {
        PatternKind::Ident(name) => f(*name),
        PatternKind::Expr(_) => {}
        PatternKind::Array { elements, rest } => {
            elements
                .iter()
                .flatten()
                .for_each(|e| bound_names(&e.target, f));
            rest.iter().for_each(|p| bound_names(p, f));
        }
        PatternKind::Object { props, rest } => {
            props.iter().for_each(|p| bound_names(&p.value.target, f));
            rest.iter().for_each(|p| bound_names(p, f));
        }
    }
}

/// The function a statement declares, through any labels.
pub fn labelled_function(mut stmt: &Stmt) -> Option<&Function> {
    loop {
        match &stmt.kind {
            StmtKind::Function(f) => return Some(f),
            StmtKind::Labeled { body, .. } => stmt = body,
            _ => return None,
        }
    }
}

/// Whether a statement declares something in the block it is in.
fn declares(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Var(decl) => decl.kind != VarKind::Var,
        StmtKind::Class(_) => true,
        _ => labelled_function(stmt).is_some(),
    }
}

/// Whether the body needs a variable scope apart from the parameters.
pub fn has_param_expressions(f: &Function) -> bool {
    fn any(pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Ident(_) | PatternKind::Expr(_) => false,
            PatternKind::Array { elements, rest } => {
                elements.iter().flatten().any(element) || rest.iter().any(|p| any(p))
            }
            PatternKind::Object { props, rest } => {
                props
                    .iter()
                    .any(|p| matches!(p.key, PropKey::Computed(_)) || element(&p.value))
                    || rest.iter().any(|p| any(p))
            }
        }
    }
    fn element(e: &PatternElement) -> bool {
        e.default.is_some() || any(&e.target)
    }
    !f.params.simple && (f.params.items.iter().any(element) || f.params.rest.iter().any(|p| any(p)))
}

pub fn has_initializers(class: &Class, is_static: bool) -> bool {
    // Decorators of methods can add some.
    let has_any = |m: &ClassMember| {
        !matches!(m.kind, ClassMemberKind::Method { .. }) || !m.decorators.is_empty()
    };
    class
        .members
        .iter()
        .any(|m| m.is_static == is_static && has_any(m))
}

/// Whether a class or any of its members has decorators.
pub fn is_decorated(class: &Class) -> bool {
    !class.decorators.is_empty() || class.members.iter().any(|m| !m.decorators.is_empty())
}
