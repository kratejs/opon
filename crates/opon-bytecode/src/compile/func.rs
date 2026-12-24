//! Functions and top-level code.

use super::*;
use crate::functions::{Head, LateFunction};
use crate::scope::{bound_names, labelled_function, part};
use opon_syntax::late::Late;
use opon_syntax::names::FxBuild;
use std::collections::HashSet;

impl Compiler<'_> {
    /// Compiles with short jumps, and again with long ones if they do not
    /// reach. Returns the function's index in the unit.
    fn with_retry(
        &mut self,
        mut compile: impl FnMut(&mut Self, bool) -> Result<std::result::Result<CompiledFunction, ()>>,
    ) -> Result<u32> {
        let slot = self.functions.reserve();
        let mark = self.functions.mark();
        for long_jumps in [false, true] {
            if let Ok(function) = compile(self, long_jumps)? {
                self.functions.set(slot, function);
                return Ok(self.functions.number(slot));
            }
            self.functions.forget(mark);
        }
        Err(TOO_LARGE)
    }

    pub(super) fn program(&mut self, program: &Program) -> Result<Option<ModuleRecord>> {
        self.with_retry(|c, long| c.program_code(program, long))?;
        Ok((program.kind == SourceKind::Module).then(|| self.module_record(program)))
    }

    fn program_code(
        &mut self,
        program: &Program,
        long: bool,
    ) -> Result<std::result::Result<CompiledFunction, ()>> {
        let kind = self.kind;
        let mut f = Fun::new(self, 0, 0, long);
        f.strict = program.strict;
        f.eval_context = f.c.context.clone();
        f.is_async = program.has_top_level_await;
        f.outer_scope_used = f.c.tree.scopes[0].dynamic;
        let sloppy_eval = matches!(kind, UnitKind::Eval { .. }) && !program.strict;
        match kind {
            // The linker makes the module's scope, for importers to reach.
            UnitKind::Module => {
                f.heap_scopes.push((0, f.outer_scope));
                f.outer_scope_used = true;
                for i in 0..f.c.tree.scopes[0].vars.len() {
                    let var = &f.c.tree.scopes[0].vars[i];
                    if !var.captured {
                        let start = if var.kind.is_lexical() {
                            EMPTY
                        } else {
                            UNDEFINED
                        };
                        let reg = f.alloc();
                        f.c.tree.scopes[0].vars[i].slot = reg;
                        f.special(reg, start);
                    }
                }
            }
            UnitKind::Script => {}
            UnitKind::Eval { .. } => f.place_variables(0, &[]),
        }
        let mut declarations = None;
        if kind == UnitKind::Script || sloppy_eval {
            let found = f.declarations(program)?;
            // Short code mostly has none.
            if !found.is_empty() {
                let global = !matches!(kind, UnitKind::Eval { direct: true, .. });
                let declare = if global {
                    RuntimeFn::DeclareGlobals
                } else {
                    RuntimeFn::DeclareEvalVars
                };
                let scope = f.scope_register();
                let reg = f.alloc();
                f.mov(reg, scope);
                f.runtime(declare, reg, reg, 1);
                f.release(reg);
            }
            declarations = Some(found);
        } else if kind != UnitKind::Module {
            f.hoist_functions(&program.body);
        }
        if kind == UnitKind::Module {
            f.module_functions(&program.body)?;
            f.stmts(&program.body);
            f.emit(Op::RetUndefined, 0, 0, 0, 0);
        } else {
            let completion = f.alloc();
            f.special(completion, UNDEFINED);
            f.completion = Some(completion);
            f.stmts(&program.body);
            f.emit(Op::Ret, 0, completion, 0, 0);
        }
        f.finish(FunctionInfo {
            name: None,
            kind: FnKind::Normal,
            flags: CodeFlags {
                strict: program.strict,
                is_async: program.has_top_level_await,
                is_generator: false,
                is_constructor: false,
                needs_arguments: false,
            },
            param_count: 0,
            length: 0,
            declarations,
            source: (program.span.start, program.span.end),
        })
    }

    fn module_record(&mut self, program: &Program) -> ModuleRecord {
        let info = &program.module;
        let scope = &self.tree.scopes[0];
        let slot = |name| {
            scope
                .find(name)
                .filter(|v| v.captured)
                .map(|v| v.slot as u32)
        };
        let mut slots: Vec<_> = scope.vars.iter().filter(|v| v.captured).collect();
        slots.sort_by_key(|v| v.slot);
        ModuleRecord {
            requests: info
                .requests
                .iter()
                .map(|r| Request {
                    specifier: r.specifier,
                    attributes: r.attributes.clone(),
                    phase: r.phase,
                })
                .collect(),
            imports: info
                .imports
                .iter()
                .map(|i| Import {
                    request: i.request,
                    import: i.import,
                    slot: slot(i.local).unwrap_or(u32::MAX),
                    position: i.span.start,
                })
                .collect(),
            local_exports: info
                .local_exports
                .iter()
                .filter_map(|e| Some((e.exported, slot(e.local)?)))
                .collect(),
            indirect_exports: info
                .indirect_exports
                .iter()
                .map(|e| (e.request, e.import, e.exported))
                .collect(),
            star_exports: info.star_exports.clone(),
            has_top_level_await: program.has_top_level_await,
            scope: ScopeNames {
                names: slots.iter().map(|v| (v.name, v.kind)).collect(),
                is_var_scope: false,
                params_only: false,
            },
            functions: self.module_functions.clone(),
        }
    }

    fn function(&mut self, f: &Function, name: Option<Name>, context: &EvalSite) -> Result<u32> {
        if let Some(late) = &f.late {
            let source = (f.span.start, f.span.end);
            return self.late_function(f, late, name, context, source);
        }
        self.with_retry(|c, long| c.function_code(f, name, context, long, None))
    }

    /// `source` is the class's text, which is what `toString` shows.
    pub(super) fn class_constructor(
        &mut self,
        f: &Function,
        name: Option<Name>,
        context: &EvalSite,
        source: (u32, u32),
    ) -> Result<u32> {
        if let Some(late) = &f.late {
            return self.late_function(f, late, name, context, source);
        }
        self.with_retry(|c, long| c.function_code(f, name, context, long, Some(source)))
    }

    /// Notes what it takes to compile a function when it is first called.
    fn late_function(
        &mut self,
        f: &Function,
        late: &Late,
        name: Option<Name>,
        context: &EvalSite,
        source: (u32, u32),
    ) -> Result<u32> {
        let param_count = late.param_count;
        let head = Head {
            name: own_name(f).or(name),
            kind: f.kind,
            flags: CodeFlags {
                strict: f.strict,
                is_async: f.is_async,
                is_generator: f.is_generator,
                is_constructor: is_constructor(f),
                needs_arguments: false,
            },
            param_count,
            length: f.params.length,
            register_count: param_count,
            source,
        };
        let scope = self.tree.of(f, part::MAIN).expect("noted by the analysis");
        let has_fields = f.kind == FnKind::ClassConstructor && self.class_has_fields;
        let late = LateFunction::new(
            late.resume,
            head,
            scope,
            context.clone(),
            has_fields,
            late.depth,
        );
        Ok(self.functions.push_late(late))
    }

    /// Compiles a function that was left out before. Its tree has been analyzed.
    pub(super) fn left_out(&mut self, f: &Function, late: &LateFunction) -> Result<()> {
        self.class_has_fields = late.has_fields;
        let (name, source) = (late.head.name, late.head.source);
        self.with_retry(|c, long| c.function_code(f, name, &late.context, long, Some(source)))?;
        Ok(())
    }

    fn function_code(
        &mut self,
        node: &Function,
        name: Option<Name>,
        context: &EvalSite,
        long: bool,
        source: Option<(u32, u32)>,
    ) -> Result<std::result::Result<CompiledFunction, ()>> {
        let root = self
            .tree
            .of(node, part::MAIN)
            .expect("functions have scopes");
        let params = &node.params;
        let param_count = parameter_count(node)? as usize;
        let is_arrow = node.kind == FnKind::Arrow;
        let is_class_constructor = matches!(
            node.kind,
            FnKind::ClassConstructor | FnKind::DerivedConstructor
        );
        let mut f = Fun::new(self, root, param_count as Reg, long);
        f.position = node.span.start;
        f.strict = node.strict;
        f.is_async = node.is_async;
        f.is_generator = node.is_generator;
        f.tail_calls = !is_class_constructor;
        // Arrows and field initialisers see what is around them.
        f.eval_context = context.clone();
        if !is_arrow {
            f.eval_context.in_function = true;
            f.eval_context.in_method = node.kind != FnKind::Normal;
            f.eval_context.in_derived_constructor = node.kind == FnKind::DerivedConstructor;
            f.eval_context.in_class_field_init = false;
        }

        // A simple parameter that is not captured stays where it arrives. The
        // last of several with one name wins.
        let mut placed = Vec::new();
        for (i, item) in params.items.iter().enumerate().rev() {
            if let PatternKind::Ident(name) = item.target.kind
                && !placed.iter().any(|p: &(Name, Reg)| p.0 == name)
            {
                placed.push((name, i as Reg));
            }
        }
        let checked = f
            .scope_data(root)
            .vars
            .iter()
            .any(|v| v.ready_at > 0 && v.early);
        if checked && !params.simple {
            // A default may look at a parameter that is not set yet, so the
            // variables are apart from the arriving values.
            placed.clear();
        }
        f.place_variables(root, &placed);
        let needs_arguments =
            f.hidden_variables(node, root, params.simple) || params.rest.is_some();
        if checked && !params.simple {
            f.empty_parameters(root);
        }

        // Before the parameters' defaults, which may use the fields.
        if node.kind == FnKind::ClassConstructor {
            f.has_fields = f.c.class_has_fields;
            f.initialize_fields();
        }
        for (i, item) in params.items.iter().enumerate() {
            let arrived = i as Reg;
            if params.simple
                && let PatternKind::Ident(name) = item.target.kind
                && placed.iter().any(|&(n, reg)| n == name && reg != arrived)
            {
                // A later parameter has the same name.
                continue;
            }
            f.position = item.target.span.start;
            if let Some(default) = &item.default {
                let given = f.label();
                f.jump_if(Op::JNotUndefined, arrived, given);
                match item.target.kind {
                    PatternKind::Ident(name) => f.named_expr(default, name, arrived),
                    _ => f.expr_to(default, arrived),
                }
                f.bind(given);
            }
            f.destructure(&item.target, arrived, Some(VarKind::Let));
        }
        if let Some(rest) = &params.rest {
            let reg = f.alloc();
            f.emit(Op::LoadRest, 0, reg, param_count as Reg, 0);
            f.destructure(rest, reg, Some(VarKind::Let));
            f.release(reg);
        }

        // With expressions in the parameters, the body's variables are apart
        // from them and start with their values.
        if let Some(body) = f.c.tree.of(node, part::BODY) {
            let shared: Vec<Name> = f
                .scope_data(body)
                .vars
                .iter()
                .filter(|v| !v.kind.is_lexical() && f.scope_data(root).find(v.name).is_some())
                .map(|v| v.name)
                .collect();
            let base = f.alloc_many(shared.len());
            for (i, &name) in shared.iter().enumerate() {
                f.load_name(name, base + i as Reg, u32::MAX);
            }
            f.enter_scope(body);
            for (i, &name) in shared.iter().enumerate() {
                f.init_name(name, base + i as Reg);
            }
        }
        f.hoist_functions(&node.body);
        if node.is_generator {
            f.emit(Op::InitialYield, 0, 0, 0, 0);
        }
        f.stmts(&node.body);
        f.emit(Op::RetUndefined, 0, 0, 0, 0);
        let mentions_arguments = f.mentions_arguments && !node.strict;
        f.finish(FunctionInfo {
            name: own_name(node).or(name),
            kind: node.kind,
            flags: CodeFlags {
                strict: node.strict,
                is_async: node.is_async,
                is_generator: node.is_generator,
                is_constructor: is_constructor(node),
                needs_arguments: needs_arguments || mentions_arguments,
            },
            param_count: param_count as u16,
            length: params.length,
            declarations: None,
            source: source.unwrap_or((node.span.start, node.span.end)),
        })
    }

    /// Compiles code that stands for a function but has no node of its own.
    pub(super) fn synthetic(
        &mut self,
        root: ScopeId,
        kind: FnKind,
        name: Option<Name>,
        source: (u32, u32),
        context: &EvalSite,
        mut body: impl FnMut(&mut Fun),
    ) -> Result<u32> {
        self.with_retry(|c, long| {
            let mut f = Fun::new(c, root, 0, long);
            f.position = source.0;
            f.strict = true;
            f.eval_context = EvalSite {
                in_function: true,
                in_method: true,
                ..context.clone()
            };
            body(&mut f);
            f.emit(Op::RetUndefined, 0, 0, 0, 0);
            let is_constructor =
                matches!(kind, FnKind::ClassConstructor | FnKind::DerivedConstructor);
            f.finish(FunctionInfo {
                name,
                kind,
                flags: CodeFlags {
                    strict: true,
                    is_async: false,
                    is_generator: false,
                    is_constructor,
                    needs_arguments: kind == FnKind::DerivedConstructor,
                },
                param_count: 0,
                length: 0,
                declarations: None,
                source,
            })
        })
    }
}

/// The name a function was written with.
fn own_name(f: &Function) -> Option<Name> {
    f.name.map(|name| {
        if name == known::star_default {
            known::default
        } else {
            name
        }
    })
}
fn is_constructor(f: &Function) -> bool {
    match f.kind {
        FnKind::ClassConstructor | FnKind::DerivedConstructor => true,
        FnKind::Normal => !f.is_async && !f.is_generator,
        _ => false,
    }
}
/// Parameters that arrive in registers: every one before a rest.
fn parameter_count(f: &Function) -> Result<u16> {
    let count = f.params.items.len();
    if count > MAX_REGISTERS as usize / 2 {
        return Err(CompileError {
            message: "too many parameters",
            position: f.span.start,
        });
    }
    Ok(count as u16)
}

impl Fun<'_, '_> {
    /// Emits a closure of `node`. `name` is used if it has none of its own.
    pub(super) fn closure(&mut self, node: &Function, name: Option<Name>, dst: Reg) {
        let context = self.eval_context.clone();
        let name = name.or_else(|| self.c.dynamic_name.take());
        match self.c.function(node, name, &context) {
            Ok(index) => self.closure_of(index, dst),
            Err(error) => {
                self.error.get_or_insert(error);
            }
        }
    }

    pub(super) fn closure_of(&mut self, index: u32, dst: Reg) {
        self.functions.push(index);
        let scope = self.scope_register();
        let local = self.functions.len() - 1;
        self.emit_index(Op::NewClosure, dst, scope, local);
    }

    /// Sets up `this`, `arguments` and the like where scope analysis found
    /// them used. Returns whether extra arguments are looked at.
    fn hidden_variables(&mut self, node: &Function, root: ScopeId, simple: bool) -> bool {
        let hidden = self.c.tree.hidden;
        let mut needs_arguments = false;
        let vars = self.scope_data(root).vars.clone();
        for var in &vars {
            let op = match var.name {
                _ if !matches!(var.kind, BindingKind::Var | BindingKind::FunctionName) => continue,
                name if var.kind == BindingKind::FunctionName => {
                    debug_assert_eq!(Some(name), node.name);
                    Op::LoadCallee
                }
                known::this => Op::LoadThis,
                known::new_target => Op::LoadNewTarget,
                known::arguments if node.kind != FnKind::Arrow => Op::LoadArguments,
                name if name == hidden.home => Op::LoadHome,
                name if name == hidden.callee => Op::LoadCallee,
                _ => continue,
            };
            let reg = if var.captured { self.alloc() } else { var.slot };
            match op {
                Op::LoadThis if node.kind == FnKind::DerivedConstructor => {
                    self.special(reg, EMPTY);
                    self.this_place = if var.captured {
                        ThisPlace::Scope(self.scope_register(), var.slot)
                    } else {
                        ThisPlace::Register(reg)
                    };
                }
                Op::LoadThis => {
                    if !node.strict {
                        self.emit(Op::CoerceThis, 0, 0, 0, 0);
                    }
                    self.emit(op, 0, reg, 0, 0);
                }
                Op::LoadArguments => {
                    // A `var arguments` that a function declaration replaces
                    // is not this one.
                    needs_arguments = true;
                    let sloppy = !node.strict && simple;
                    let mapped = sloppy && !node.params.items.is_empty();
                    if mapped {
                        self.store_mapped_parameters(node);
                    }
                    let scope = if mapped { self.scope_register() } else { 0 };
                    let kind = if mapped { 1 } else { 2 * sloppy as u8 };
                    self.emit(op, kind, reg, scope, 0);
                }
                _ => {
                    self.emit(op, 0, reg, 0, 0);
                }
            }
            if var.captured {
                self.init_name(var.name, reg);
                self.release(reg);
            }
        }
        needs_arguments
    }

    /// The mapped arguments object reads parameters from the scope, so they
    /// are there before it is made.
    fn store_mapped_parameters(&mut self, node: &Function) {
        let root = self.root;
        let names: Vec<Name> = node
            .params
            .items
            .iter()
            .map(|item| match item.target.kind {
                PatternKind::Ident(name) => name,
                _ => unreachable!("simple"),
            })
            .collect();
        for (i, &name) in names.iter().enumerate() {
            self.init_name(name, i as Reg);
            let slot = self.scope_data(root).find(name).expect("a parameter").slot;
            let hidden = names[i + 1..].contains(&name);
            self.mapped_params.push((!hidden).then_some(slot));
        }
    }

    /// Marks every parameter variable as not set yet.
    fn empty_parameters(&mut self, root: ScopeId) {
        let empty = self.alloc();
        self.special(empty, EMPTY);
        for var in self.scope_data(root).vars.clone() {
            if var.kind == BindingKind::Param && var.early {
                self.init_name(var.name, empty);
            }
        }
        self.release(empty);
    }

    /// Runs the field initialisers in a base class's constructor.
    pub(super) fn initialize_fields(&mut self) {
        if self.has_fields {
            let base = self.alloc_many(2);
            self.emit(Op::LoadCallee, 0, base, 0, 0);
            self.emit(Op::LoadThis, 0, base + 1, 0, 0);
            self.run_field_initializer(base);
            self.release(base);
        }
    }

    /// Gives a new object its class's private methods and fields. The class is
    /// in `base`, the object after it: the window of a call.
    pub(super) fn run_field_initializer(&mut self, base: Reg) {
        let none = self.label();
        self.runtime(RuntimeFn::FieldInitializer, base, base, 2);
        self.jump_if(Op::JUndefined, base, none);
        self.emit(Op::Call, 0, base, base, 0);
        self.code.push(Instr::extra(0));
        self.bind(none);
    }

    /// Module functions exist before the module runs: a cycle may call them.
    /// The linker creates those that others can reach.
    fn module_functions(&mut self, body: &[Stmt]) -> Result<()> {
        self.c.module_functions.clear();
        for stmt in body {
            let Some(node) = labelled_function(stmt) else {
                continue;
            };
            let var = self
                .scope_data(0)
                .find(node.name.unwrap())
                .expect("hoisted")
                .clone();
            if !var.captured {
                self.closure(node, None, var.slot);
                continue;
            }
            let context = self.eval_context.clone();
            let index = self.c.function(node, None, &context)?;
            self.functions.push(index);
            let local = self.functions.len() as u32 - 1;
            self.c.module_functions.push((var.slot as u32, local));
        }
        Ok(())
    }

    /// What a script or sloppy eval declares outside itself.
    fn declarations(&mut self, program: &Program) -> Result<Declarations> {
        let mut out = Declarations::default();
        let is_script = self.c.kind == UnitKind::Script;
        for var in &self.c.tree.scopes[0].vars {
            if var.kind.is_lexical() {
                if is_script {
                    out.lexical.push((var.name, var.kind));
                }
            } else if var.kind == BindingKind::Var {
                out.vars.push(var.name);
            }
        }
        for stmt in &program.body {
            if let Some(f) = labelled_function(stmt) {
                let name = f.name.expect("declarations have names");
                let context = self.eval_context.clone();
                let index = self.c.function(f, None, &context)?;
                self.functions.push(index);
                let local = self.functions.len() as u32 - 1;
                out.functions.push((name, local));
            }
        }
        // The last of several with one name counts.
        let mut seen = HashSet::<Name, FxBuild>::default();
        out.functions.reverse();
        out.functions.retain(|f| seen.insert(f.0));
        out.functions.reverse();
        // A `var` that exists only because of a block function is declared
        // only where that causes no conflict.
        let mut declared = HashSet::<Name, FxBuild>::default();
        var_names(&program.body, &mut |name| {
            declared.insert(name);
        });
        let is_var = |name: &Name| declared.contains(name);
        out.annex_b = out.vars.iter().copied().filter(|n| !is_var(n)).collect();
        out.vars.retain(is_var);
        Ok(out)
    }
}

/// The names `var` statements declare, at any depth outside functions.
fn var_names(body: &[Stmt], f: &mut dyn FnMut(Name)) {
    fn decl(d: &VarDecl, f: &mut dyn FnMut(Name)) {
        if d.kind == VarKind::Var {
            d.decls.iter().for_each(|d| bound_names(&d.target, f));
        }
    }
    fn one(stmt: &Stmt, f: &mut dyn FnMut(Name)) {
        var_names(std::slice::from_ref(stmt), f);
    }
    for stmt in body {
        match &stmt.kind {
            StmtKind::Var(d) => decl(d, f),
            StmtKind::TsEnum(e) => f(e.name),
            StmtKind::Block(b) => var_names(&b.body, f),
            StmtKind::If {
                then, otherwise, ..
            } => {
                one(then, f);
                otherwise.iter().for_each(|s| one(s, f));
            }
            StmtKind::For { init, body, .. } => {
                if let Some(ForInit::Var(d)) = init.as_deref() {
                    decl(d, f);
                }
                one(body, f);
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                if let ForHead::Var(d) = &**left {
                    decl(d, f);
                }
                one(body, f);
            }
            StmtKind::While { body, .. }
            | StmtKind::DoWhile { body, .. }
            | StmtKind::Labeled { body, .. }
            | StmtKind::With { body, .. } => one(body, f),
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                var_names(&block.body, f);
                handler.iter().for_each(|h| var_names(&h.1.body, f));
                finalizer.iter().for_each(|b| var_names(&b.body, f));
            }
            StmtKind::Switch { cases, .. } => cases.iter().for_each(|c| var_names(&c.body, f)),
            _ => {}
        }
    }
}
