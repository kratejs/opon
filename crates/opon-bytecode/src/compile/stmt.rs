//! Statements and the ways out of them.

use super::*;
use crate::scope::{labelled_function, part};

impl Fun<'_, '_> {
    // --- Leaving ---------------------------------------------------------------------

    /// Leaves the function with the value in `value`, closing iterators and
    /// running `finally` blocks on the way.
    pub(super) fn leave_with(&mut self, value: Reg) {
        self.exit(Exit::Return, value);
    }

    fn exit(&mut self, exit: Exit, value: Reg) {
        let depth = match exit {
            Exit::Jump { depth, .. } => depth,
            Exit::Return => 0,
        };
        for i in (depth..self.controls.len()).rev() {
            match &mut self.controls[i] {
                Control::Target { .. } => {}
                Control::Iterator { base, is_async } => {
                    let (base, is_async) = (*base, *is_async);
                    self.close_iterator(base, is_async);
                }
                Control::Finally {
                    entry,
                    kind,
                    value: saved,
                    exits,
                } => {
                    let number = exits.iter().position(|e| *e == exit).unwrap_or(exits.len());
                    if number == exits.len() {
                        exits.push(exit);
                    }
                    let (entry, kind, saved) = (*entry, *kind, *saved);
                    if exit == Exit::Return {
                        self.mov(saved, value);
                    }
                    self.load_int(kind, completion::FIRST_EXIT + number as i32);
                    return self.jump(entry);
                }
            }
        }
        match exit {
            Exit::Jump { to, .. } => self.jump(to),
            Exit::Return => {
                self.emit(Op::Ret, 0, value, 0, 0);
            }
        }
    }

    pub(super) fn close_iterator(&mut self, iterator: Reg, is_async: bool) {
        if !is_async {
            self.emit(Op::IterClose, 0, iterator, 0, 0);
            return;
        }
        let end = self.label();
        let result = self.alloc();
        self.jump_short(Op::IterReturn, result, iterator, end);
        self.emit(Op::Await, 0, result, result, 0);
        self.runtime(RuntimeFn::RequireObject, result, result, 1);
        self.bind(end);
        self.release(result);
    }

    /// Protects the code since `start`: an exception closes the iterator and
    /// goes on.
    pub(super) fn close_on_throw(&mut self, start: usize, iterator: Reg, is_async: bool) {
        let end = self.label();
        self.jump(end);
        let error = self.alloc();
        self.handler(start, error);
        if is_async {
            // Errors from closing are dropped in favour of the first one.
            let (closing, closed) = (self.code.len(), self.label());
            let result = self.alloc();
            self.jump_short(Op::IterReturn, result, iterator, closed);
            self.emit(Op::Await, 0, result, result, 0);
            self.jump(closed);
            self.handler(closing, result);
            self.bind(closed);
            self.release(result);
        } else {
            self.emit(Op::IterClose, 1, iterator, 0, 0);
        }
        self.emit(Op::Throw, 0, error, 0, 0);
        self.release(error);
        self.bind(end);
    }

    /// Runs `body` so that `finalizer` runs however it is left.
    fn try_finally(
        &mut self,
        body: impl FnOnce(&mut Self),
        finalizer: impl FnOnce(&mut Self, Reg),
    ) {
        let kind = self.alloc_many(2);
        let value = kind + 1;
        let entry = self.label();
        self.controls.push(Control::Finally {
            entry,
            kind,
            value,
            exits: Vec::new(),
        });
        let start = self.code.len();
        body(self);
        self.load_int(kind, completion::NORMAL);
        let Some(Control::Finally { exits, .. }) = self.controls.pop() else {
            unreachable!()
        };
        self.jump(entry);
        self.handler(start, value);
        self.load_int(kind, completion::THROW);
        self.bind(entry);

        // The finalizer's own completion value counts only if it is left early.
        let saved = self.completion.map(|c| {
            let saved = self.alloc();
            self.mov(saved, c);
            self.special(c, UNDEFINED);
            (c, saved)
        });
        finalizer(self, kind);
        if let Some((c, saved)) = saved {
            self.mov(c, saved);
        }

        for (i, exit) in exits.into_iter().enumerate() {
            let next = self.label();
            self.jump_short(
                Op::JStrictNeI,
                kind,
                completion::FIRST_EXIT as u16 + i as u16,
                next,
            );
            self.exit(exit, value);
            self.bind(next);
        }
        // Last, as it is the rarest.
        let next = self.label();
        self.jump_short(Op::JStrictNeI, kind, completion::THROW as u16, next);
        self.emit(Op::Throw, 0, value, 0, 0);
        self.bind(next);
        self.release(kind);
    }

    // --- Statement lists ---------------------------------------------------------------

    pub(super) fn stmts(&mut self, body: &[Stmt]) {
        // `using` declarations are disposed of when the list ends.
        let using = body.iter().any(|s| match &s.kind {
            StmtKind::Var(d) => matches!(d.kind, VarKind::Using | VarKind::AwaitUsing),
            _ => false,
        });
        if using {
            let is_async = body
                .iter()
                .any(|s| matches!(&s.kind, StmtKind::Var(d) if d.kind == VarKind::AwaitUsing));
            return self.with_disposal(|f, _| body.iter().for_each(|s| f.stmt(s)), is_async);
        }
        body.iter().for_each(|s| self.stmt(s));
    }

    /// Runs `body` with a list for `using` declarations to add to.
    fn with_disposal(&mut self, body: impl FnOnce(&mut Self, Reg), is_async: bool) {
        let list = self.alloc();
        self.runtime(RuntimeFn::NewDisposables, list, 0, 0);
        let outer = self.disposables.replace(list);
        self.try_finally(
            |f| body(f, list),
            |f, kind| {
                // (list, kind, value), the arguments of `DisposeNext`.
                let base = f.alloc_many(4);
                let pending = base + 3;
                let (again, end) = (f.label_here(), f.label());
                f.mov(base, list);
                f.mov(base + 1, kind);
                f.mov(base + 2, kind + 1);
                f.runtime(RuntimeFn::DisposeNext, pending, base, 3);
                f.mov(kind, base + 1);
                f.mov(kind + 1, base + 2);
                let empty = f.alloc();
                f.special(empty, EMPTY);
                f.jump_short(Op::JStrictEq, pending, empty, end);
                if is_async {
                    let start = f.code.len();
                    f.emit(Op::Await, 0, pending, pending, 0);
                    f.jump(again);
                    f.handler(start, base);
                    f.runtime(RuntimeFn::DisposeFailed, pending, base, 3);
                    f.mov(kind, base + 1);
                    f.mov(kind + 1, base + 2);
                }
                f.jump(again);
                f.bind(end);
                f.release(base);
            },
        );
        self.disposables = outer;
        self.release(list);
    }

    /// Creates the functions a statement list declares.
    pub(super) fn hoist_functions(&mut self, body: &[Stmt]) {
        for stmt in body {
            if let Some(f) = labelled_function(stmt) {
                let mark = self.next;
                let name = f.name.unwrap();
                match self.resolve(name, u32::MAX).place {
                    Place::Register { reg, .. } => self.closure(f, None, reg),
                    _ => {
                        let reg = self.alloc();
                        self.closure(f, None, reg);
                        self.init_name(name, reg);
                    }
                }
                self.release(mark);
            }
        }
    }

    pub(super) fn block(&mut self, block: &Block) {
        let opened = self.open_scope(block, part::MAIN);
        if opened.is_some() {
            self.hoist_functions(&block.body);
        }
        self.stmts(&block.body);
        self.close_scope(opened);
    }

    /// The body of `if`, a loop or `with`.
    fn clause(&mut self, stmt: &Stmt) {
        let opened = match labelled_function(stmt) {
            Some(_) => self.open_scope(stmt, part::MAIN),
            None => None,
        };
        if opened.is_some() {
            self.hoist_functions(std::slice::from_ref(stmt));
        }
        self.stmt(stmt);
        self.close_scope(opened);
    }

    /// A statement whose value is undefined unless something in it gives one.
    fn reset_completion(&mut self) {
        if let Some(c) = self.completion {
            self.special(c, UNDEFINED);
        }
    }

    pub(super) fn stmt(&mut self, stmt: &Stmt) {
        let mark = self.next;
        self.position = stmt.span.start;
        // Only a loop directly inside a label belongs to it.
        let labels = std::mem::take(&mut self.pending_labels);
        match &stmt.kind {
            StmtKind::Empty => {}
            StmtKind::Debugger => {
                self.emit(Op::Debugger, 0, 0, 0, 0);
            }
            StmtKind::Expr(e) => match self.completion {
                Some(c) => {
                    // Not directly: the expression may be abandoned halfway.
                    let value = self.expr_any(e);
                    self.mov(c, value);
                }
                None => self.expr_discard(e),
            },
            StmtKind::Block(block) => self.block(block),
            StmtKind::Var(decl) => self.var_decl(decl),
            StmtKind::Function(f) => self.function_declaration(f),
            StmtKind::Class(class) => {
                let reg = self.alloc();
                let hint = (class.name == Some(known::star_default)).then_some(known::default);
                self.class(class, hint, reg);
                self.init_name(class.name.expect("declarations have names"), reg);
            }
            StmtKind::ExportDefault(e) => {
                let reg = self.alloc();
                self.named_expr(e, known::default, reg);
                self.init_name(known::star_default, reg);
            }
            StmtKind::If {
                test,
                then,
                otherwise,
            } => {
                self.reset_completion();
                let (no, end) = (self.label(), self.label());
                self.condition(test, no, false);
                self.clause(then);
                if let Some(otherwise) = otherwise {
                    self.jump(end);
                    self.bind(no);
                    self.clause(otherwise);
                } else {
                    self.bind(no);
                }
                self.bind(end);
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                self.reset_completion();
                self.for_stmt(
                    stmt,
                    init.as_deref(),
                    test.as_deref(),
                    update.as_deref(),
                    body,
                    labels,
                );
            }
            StmtKind::ForIn { left, right, body } => {
                self.reset_completion();
                self.for_in(stmt, left, right, body, labels);
            }
            StmtKind::ForOf {
                left,
                right,
                body,
                is_await,
            } => {
                self.reset_completion();
                self.for_of(stmt, left, right, body, *is_await, labels);
            }
            StmtKind::While { test, body } => {
                self.reset_completion();
                let (check, end) = (self.label(), self.label());
                let always = matches!(test.kind, ExprKind::Bool(true));
                if !always {
                    self.jump(check);
                }
                let top = self.label_here();
                self.loop_body(body, labels, Some(end), check);
                self.bind(check);
                self.condition(test, top, true);
                self.bind(end);
            }
            StmtKind::DoWhile { body, test } => {
                self.reset_completion();
                let (check, end) = (self.label(), self.label());
                let top = self.label_here();
                self.loop_body(body, labels, Some(end), check);
                self.bind(check);
                self.condition(test, top, true);
                self.bind(end);
            }
            StmtKind::Return(value) => match value {
                Some(e) => self.return_expr(e),
                None => {
                    if self
                        .controls
                        .iter()
                        .any(|c| !matches!(c, Control::Target { .. }))
                    {
                        let reg = self.alloc();
                        self.special(reg, UNDEFINED);
                        self.leave_with(reg);
                    } else {
                        self.emit(Op::RetUndefined, 0, 0, 0, 0);
                    }
                }
            },
            StmtKind::Break(label) => {
                let found = self
                    .controls
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(i, c)| match c {
                        Control::Target {
                            labels,
                            plain,
                            break_to,
                            ..
                        } => {
                            let hit = label.map_or(*plain, |l| labels.contains(&l));
                            break_to.filter(|_| hit).map(|to| (to, i + 1))
                        }
                        _ => None,
                    });
                let (to, depth) = found.expect("checked by the parser");
                self.exit(Exit::Jump { to, depth }, 0);
            }
            StmtKind::Continue(label) => {
                let found = self
                    .controls
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(i, c)| match c {
                        Control::Target {
                            labels,
                            continue_to: Some(to),
                            ..
                        } => {
                            let hit = label.is_none_or(|l| labels.contains(&l));
                            hit.then_some((*to, i + 1))
                        }
                        _ => None,
                    });
                let (to, depth) = found.expect("checked by the parser");
                self.exit(Exit::Jump { to, depth }, 0);
            }
            StmtKind::Throw(e) => {
                let value = self.expr_any(e);
                self.position = stmt.span.start;
                self.emit(Op::Throw, 1, value, 0, 0);
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.reset_completion();
                match finalizer {
                    Some(finalizer) => self.try_finally(
                        |f| f.try_catch(block, handler.as_deref()),
                        |f, _| f.block(finalizer),
                    ),
                    None => self.try_catch(block, handler.as_deref()),
                }
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.reset_completion();
                self.switch(stmt, discriminant, cases, labels);
            }
            StmtKind::Labeled { label, body } => {
                let mut labels = labels;
                labels.push(*label);
                let is_loop = matches!(
                    body.kind,
                    StmtKind::For { .. }
                        | StmtKind::ForIn { .. }
                        | StmtKind::ForOf { .. }
                        | StmtKind::While { .. }
                        | StmtKind::DoWhile { .. }
                );
                if is_loop || matches!(body.kind, StmtKind::Labeled { .. }) {
                    self.pending_labels = labels;
                    self.stmt(body);
                } else {
                    let end = self.label();
                    self.controls.push(Control::Target {
                        labels,
                        plain: false,
                        break_to: Some(end),
                        continue_to: None,
                    });
                    self.stmt(body);
                    self.controls.pop();
                    self.bind(end);
                }
            }
            StmtKind::With { object, body } => {
                self.reset_completion();
                let value = self.expr_temp(object);
                let parent = self.scope_register();
                self.position = object.span.start;
                self.emit(Op::WithScope, 0, value, value, parent);
                let id = self.c.tree.of(stmt, part::MAIN).expect("with has a scope");
                let outer = std::mem::replace(&mut self.scope, id);
                self.heap_scopes.push((id, value));
                self.clause(body);
                self.heap_scopes.pop();
                self.scope = outer;
            }
            StmtKind::TsEnum(e) => self.ts_enum(e),
        }
        self.release(mark);
    }

    fn return_expr(&mut self, e: &Expr) {
        let plain = self
            .controls
            .iter()
            .all(|c| matches!(c, Control::Target { .. }));
        // Only strict code has proper tail calls, and only where nothing is
        // left to do in this frame.
        let is_tail = plain && self.caught == 0 && self.tail_calls;
        if self.strict && is_tail && !self.is_async && !self.is_generator {
            return self.return_tail(e);
        }
        let mut left = self.controls.iter().rev();
        let next = left.find(|c| !matches!(c, Control::Target { .. }));
        let value = if plain && !self.is_async {
            self.expr_any(e)
        } else if let Some(&Control::Finally { value: saved, .. }) = next {
            // Where the `finally` block wants it. If this throws instead, the
            // exception goes to the same place.
            self.expr_to(e, saved);
            saved
        } else {
            self.expr_temp(e)
        };
        if self.is_async && self.is_generator {
            self.emit(Op::Await, 0, value, value, 0);
        }
        self.leave_with(value);
    }

    /// `return e`, with the calls in tail position made as such.
    fn return_tail(&mut self, e: &Expr) {
        let mark = self.next;
        match &e.kind {
            ExprKind::Call { .. } | ExprKind::TaggedTemplate { .. } => {
                let dst = self.alloc();
                match &e.kind {
                    ExprKind::TaggedTemplate { tag, quasi } => {
                        self.tagged_template(tag, quasi, dst, true);
                    }
                    _ => self.call_with(e, dst, None, true),
                }
                // For callees that cannot replace the frame, such as builtins.
                self.emit(Op::Ret, 0, dst, 0, 0);
            }
            ExprKind::Conditional {
                test,
                then,
                otherwise,
            } => {
                let no = self.label();
                self.condition(test, no, false);
                self.return_tail(then);
                self.bind(no);
                self.return_tail(otherwise);
            }
            ExprKind::Logical { op, left, right } => {
                let value = self.expr_temp(left);
                let go_on = self.label();
                let jump = match op {
                    LogicalOp::And => Op::JTrue,
                    LogicalOp::Or => Op::JFalse,
                    LogicalOp::Coalesce => Op::JNullish,
                };
                self.jump_if(jump, value, go_on);
                self.emit(Op::Ret, 0, value, 0, 0);
                self.bind(go_on);
                self.return_tail(right);
            }
            ExprKind::Sequence(items) => {
                let (last, rest) = items.split_last().expect("not empty");
                rest.iter().for_each(|e| self.expr_discard(e));
                self.return_tail(last);
            }
            ExprKind::Paren(inner) => self.return_tail(inner),
            _ => {
                let value = self.expr_any(e);
                self.emit(Op::Ret, 0, value, 0, 0);
            }
        }
        self.release(mark);
    }

    // --- Declarations ------------------------------------------------------------------

    fn var_decl(&mut self, decl: &VarDecl) {
        for d in &decl.decls {
            let mark = self.next;
            let at = d.span.start;
            self.position = at;
            if let PatternKind::Ident(name) = d.target.kind {
                match &d.init {
                    None if decl.kind == VarKind::Var => {}
                    None => {
                        let reg = self.alloc();
                        self.special(reg, UNDEFINED);
                        self.init_name(name, reg);
                    }
                    Some(init) => self.declare(decl.kind, name, init, at),
                }
            } else {
                let init = d.init.as_ref().expect("patterns are initialised");
                let value = self.expr_any(init);
                self.destructure(&d.target, value, Some(decl.kind));
            }
            self.release(mark);
        }
    }

    fn declare(&mut self, kind: VarKind, name: Name, init: &Expr, at: u32) {
        // Straight into the variable's register when it has one. A checked
        // (early) variable must stay empty until the value is complete.
        let var = self.resolve(name, if kind == VarKind::Var { at } else { u32::MAX });
        let is_using = matches!(kind, VarKind::Using | VarKind::AwaitUsing);
        if let Place::Register { reg, check: false } = var.place
            && !is_using
            && super::expr::writes_last(init)
        {
            return self.named_expr(init, name, reg);
        }
        if kind == VarKind::Var {
            // The variable is resolved before the value is computed.
            let e = Expr {
                kind: ExprKind::Ident(name),
                span: opon_syntax::ast::Span::new(at, at),
            };
            let target = self.target(&e);
            let reg = self.alloc();
            self.named_expr(init, name, reg);
            self.position = at;
            return self.store(target, reg);
        }
        let reg = self.alloc();
        self.named_expr(init, name, reg);
        self.position = at;
        if is_using {
            let base = self.alloc_many(3);
            let list = self.disposables.expect("inside a disposal scope");
            self.mov(base, list);
            self.mov(base + 1, reg);
            self.special(
                base + 2,
                if kind == VarKind::AwaitUsing {
                    TRUE
                } else {
                    FALSE
                },
            );
            self.runtime(RuntimeFn::AddDisposable, base, base, 3);
        }
        self.init_name(name, reg);
    }

    fn function_declaration(&mut self, f: &Function) {
        let name = f.name.expect("declarations have names");
        if !self.scope_data(self.scope).annex_b.contains(&name) {
            return;
        }
        // Copy the block's function to the outer variable.
        let reg = self.alloc();
        self.load_name(name, reg, u32::MAX);
        // It is the function's own variable, whatever is between: a catch
        // parameter may have the same name.
        let block = self.scope;
        let mut outer = block;
        while !self.scope_data(outer).holds_vars() {
            outer = self.scope_data(outer).parent.expect("blocks have parents");
        }
        // Scopes are numbered from the outside in.
        let inner = self.heap_scopes.iter().position(|s| s.0 > outer);
        let hidden = self
            .heap_scopes
            .split_off(inner.unwrap_or(self.heap_scopes.len()));
        self.scope = outer;
        if self.scope_data(outer).kind == ScopeKind::Eval && !self.strict {
            // The variable is where the eval declared it, which a lookup by
            // name might miss: a `with` object can be nearer.
            let base = self.alloc_many(2);
            self.load_string(base, name);
            self.mov(base + 1, reg);
            self.runtime(RuntimeFn::AssignEvalVar, base, base, 2);
            self.release(base);
        } else {
            self.store_name(name, reg, u32::MAX);
        }
        self.scope = block;
        self.heap_scopes.extend(hidden);
    }

    fn ts_enum(&mut self, e: &TsEnum) {
        let object = self.alloc();
        self.emit(
            Op::NewObject,
            0,
            object,
            e.members.len().min(1000) as u16,
            0,
        );
        let mut next = Some(0.0);
        for (name, init) in &e.members {
            let mark = self.next;
            let value = self.alloc();
            let mut is_string = false;
            match init {
                Some(init) => {
                    next = match init.kind {
                        ExprKind::Number(n) => Some(n + 1.0),
                        _ => None,
                    };
                    is_string = matches!(init.kind, ExprKind::String(_));
                    self.expr_to(init, value);
                }
                None => {
                    self.load_number(value, next.unwrap_or(0.0));
                    next = next.map(|n| n + 1.0);
                }
            }
            let key = self.key(&PropKey::Name(*name));
            self.emit(Op::PutIndex, 0, object, key, value);
            if !is_string {
                self.emit(Op::PutIndex, 0, object, value, key);
            }
            self.release(mark);
        }
        self.store_name(e.name, object, u32::MAX);
    }

    // --- Loops -------------------------------------------------------------------------

    /// `break_to` is `None` when an enclosing `Target` handles `break`.
    fn loop_body(
        &mut self,
        body: &Stmt,
        labels: Vec<Name>,
        break_to: Option<Label>,
        continue_to: Label,
    ) {
        self.controls.push(Control::Target {
            labels,
            plain: true,
            break_to,
            continue_to: Some(continue_to),
        });
        self.clause(body);
        self.controls.pop();
    }

    fn for_stmt(
        &mut self,
        stmt: &Stmt,
        init: Option<&ForInit>,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<Name>,
    ) {
        // `using` in the head is disposed of when the loop ends.
        match init {
            Some(ForInit::Var(d)) if matches!(d.kind, VarKind::Using | VarKind::AwaitUsing) => self
                .with_disposal(
                    |f, _| f.for_loop(stmt, init, test, update, body, labels),
                    d.kind == VarKind::AwaitUsing,
                ),
            _ => self.for_loop(stmt, init, test, update, body, labels),
        }
    }

    fn for_loop(
        &mut self,
        stmt: &Stmt,
        init: Option<&ForInit>,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<Name>,
    ) {
        let opened = match init {
            Some(ForInit::Var(decl)) if decl.kind != VarKind::Var => {
                self.open_scope(stmt, part::MAIN)
            }
            _ => None,
        };
        match init {
            Some(ForInit::Var(decl)) => self.var_decl(decl),
            Some(ForInit::Expr(e)) => self.expr_discard(e),
            None => {}
        }
        let copies = matches!(init, Some(ForInit::Var(d)) if d.kind == VarKind::Let);
        if copies {
            self.copy_scope();
        }
        let (check, go_on, end) = (self.label(), self.label(), self.label());
        if test.is_some() {
            self.jump(check);
        }
        let top = self.label_here();
        self.loop_body(body, labels, Some(end), go_on);
        self.bind(go_on);
        if copies {
            self.copy_scope();
        }
        if let Some(update) = update {
            self.position = update.span.start;
            self.expr_discard(update);
        }
        self.bind(check);
        match test {
            Some(test) => self.condition(test, top, true),
            None => self.jump(top),
        }
        self.bind(end);
        self.close_scope(opened);
    }

    /// Evaluates what a `for`-`in` or `for`-`of` loops over. The loop's
    /// variables are in scope but uninitialised.
    fn loop_subject(&mut self, left: &ForHead, right: &Expr) -> Reg {
        let dst = self.alloc();
        if let ForHead::Var(decl) = left
            && decl.kind == VarKind::Var
            && let Some(init) = &decl.decls[0].init
            && let PatternKind::Ident(name) = decl.decls[0].target.kind
        {
            // Annex B: `for (var x = 1 in o)`
            self.declare(VarKind::Var, name, init, decl.decls[0].span.start);
        }
        let opened = self.open_scope(right, part::BODY);
        self.expr_to(right, dst);
        self.close_scope(opened);
        dst
    }

    /// Assigns an iteration's value to the head and runs the body.
    #[expect(clippy::too_many_arguments, reason = "the parts of one loop")]
    fn iteration(
        &mut self,
        stmt: &Stmt,
        left: &ForHead,
        value: Reg,
        body: &Stmt,
        labels: Vec<Name>,
        end: Option<Label>,
        next: Label,
    ) {
        let opened = match left {
            ForHead::Var(decl) if decl.kind != VarKind::Var => self.open_scope(stmt, part::MAIN),
            _ => None,
        };
        match left {
            ForHead::Var(decl) if matches!(decl.kind, VarKind::Using | VarKind::AwaitUsing) => {
                let PatternKind::Ident(name) = decl.decls[0].target.kind else {
                    unreachable!()
                };
                let is_async = decl.kind == VarKind::AwaitUsing;
                self.with_disposal(
                    |f, list| {
                        let base = f.alloc_many(3);
                        f.mov(base, list);
                        f.mov(base + 1, value);
                        f.special(base + 2, if is_async { TRUE } else { FALSE });
                        f.runtime(RuntimeFn::AddDisposable, base, base, 3);
                        f.release(base);
                        f.init_name(name, value);
                        f.loop_body(body, labels, end, next);
                    },
                    is_async,
                );
            }
            ForHead::Var(decl) => {
                self.destructure(&decl.decls[0].target, value, Some(decl.kind));
                self.loop_body(body, labels, end, next);
            }
            ForHead::Pattern(pattern) => {
                self.destructure(pattern, value, None);
                self.loop_body(body, labels, end, next);
            }
        }
        self.close_scope(opened);
    }

    fn for_in(
        &mut self,
        stmt: &Stmt,
        left: &ForHead,
        right: &Expr,
        body: &Stmt,
        labels: Vec<Name>,
    ) {
        let subject = self.loop_subject(left, right);
        let (next, end) = (self.label(), self.label());
        self.jump_if(Op::JNullish, subject, end);
        let keys = self.alloc_many(2);
        self.emit(Op::ForInStart, 0, keys, subject, 0);
        let value = self.alloc();
        self.bind(next);
        self.jump_short(Op::ForInNext, value, keys, end);
        let go_on = self.label();
        self.iteration(stmt, left, value, body, labels, Some(end), go_on);
        self.bind(go_on);
        self.jump(next);
        self.bind(end);
    }

    fn for_of(
        &mut self,
        stmt: &Stmt,
        left: &ForHead,
        right: &Expr,
        body: &Stmt,
        is_async: bool,
        labels: Vec<Name>,
    ) {
        let subject = self.loop_subject(left, right);
        self.position = right.span.start;
        let iterator = self.alloc_many(3);
        self.emit(Op::GetIterator, is_async as u8, iterator, subject, 0);
        let value = self.alloc();
        let (finished, end) = (self.label(), self.label());
        let again = self.label_here();
        if is_async {
            self.emit(Op::IterCall, 0, value, iterator, 0);
            self.emit(Op::Await, 0, value, value, 0);
            self.runtime(RuntimeFn::RequireObject, value, value, 1);
            self.jump_short(Op::IterUnwrap, value, value, finished);
        } else {
            self.jump_short(Op::IterNext, value, iterator, finished);
        }
        let start = self.code.len();
        // A `break` closes the iterator, a `continue` does not, so the
        // iterator sits between the two targets.
        let (go_on, inner_labels) = (self.label(), labels.clone());
        self.controls.push(Control::Target {
            labels,
            plain: true,
            break_to: Some(end),
            continue_to: None,
        });
        self.controls.push(Control::Iterator {
            base: iterator,
            is_async,
        });
        self.iteration(stmt, left, value, body, inner_labels, None, go_on);
        self.controls.pop();
        self.controls.pop();
        self.bind(go_on);
        self.jump(again);
        self.close_on_throw(start, iterator, is_async);
        self.bind(finished);
        self.bind(end);
    }

    // --- The rest ----------------------------------------------------------------------

    fn try_catch(&mut self, block: &Block, handler: Option<&(Option<Pattern>, Block)>) {
        let start = self.code.len();
        let Some((param, body)) = handler else {
            return self.block(block);
        };
        self.caught += 1;
        self.block(block);
        self.caught -= 1;
        let end = self.label();
        self.jump(end);
        let error = self.alloc();
        self.handler(start, error);
        self.reset_completion();
        let opened = self.open_scope(body, part::BODY);
        if let Some(param) = param {
            self.destructure(param, error, Some(VarKind::Let));
        }
        self.block(body);
        self.close_scope(opened);
        self.release(error);
        self.bind(end);
    }

    fn switch(
        &mut self,
        stmt: &Stmt,
        discriminant: &Expr,
        cases: &[SwitchCase],
        labels: Vec<Name>,
    ) {
        let value = self.expr_temp(discriminant);
        let opened = self.open_scope(stmt, part::MAIN);
        if opened.is_some() {
            cases.iter().for_each(|c| self.hoist_functions(&c.body));
        }
        let using = |kind| {
            cases
                .iter()
                .flat_map(|c| &c.body)
                .any(|s| matches!(&s.kind, StmtKind::Var(d) if d.kind == kind))
        };
        let is_async = using(VarKind::AwaitUsing);
        if is_async || using(VarKind::Using) {
            self.with_disposal(|f, _| f.switch_cases(value, cases, labels), is_async);
        } else {
            self.switch_cases(value, cases, labels);
        }
        self.close_scope(opened);
    }

    fn switch_cases(&mut self, value: Reg, cases: &[SwitchCase], labels: Vec<Name>) {
        let targets: Vec<Label> = cases.iter().map(|_| self.label()).collect();
        let end = self.label();
        let default = cases
            .iter()
            .position(|c| c.test.is_none())
            .map_or(end, |i| targets[i]);
        if let Some((min, size)) = jump_table(cases) {
            let k = self.constants.len();
            self.constants.push(Constant::Undefined);
            let at = self.emit_imm(Op::Switch, value, k as i32);
            self.jump(default);
            // The table points at one jump per case, so labels need no
            // knowledge of tables.
            let mut offsets = vec![0; size];
            for (case, &target) in cases.iter().zip(&targets) {
                let Some(n) = case.test.as_ref().and_then(super::expr::small_int) else {
                    continue;
                };
                let slot = &mut offsets[(n as i32 - min) as usize];
                if *slot == 0 {
                    *slot = (self.code.len() - at - 1) as i32;
                    self.jump(target);
                }
            }
            self.constants[k] = Constant::JumpTable { min, offsets };
        } else {
            for (case, &target) in cases.iter().zip(&targets) {
                let Some(test) = &case.test else { continue };
                let mark = self.next;
                if let Some(n) = super::expr::small_int(test) {
                    self.jump_short(Op::JStrictEqI, value, n as u16, target);
                } else {
                    let test = self.expr_any(test);
                    self.jump_short(Op::JStrictEq, value, test, target);
                }
                self.release(mark);
            }
            self.jump(default);
        }
        self.controls.push(Control::Target {
            labels,
            plain: true,
            break_to: Some(end),
            continue_to: None,
        });
        for (case, &target) in cases.iter().zip(&targets) {
            self.bind(target);
            case.body.iter().for_each(|s| self.stmt(s));
        }
        self.controls.pop();
        self.bind(end);
    }
}

/// The smallest case and table size, if a jump table suits a switch.
fn jump_table(cases: &[SwitchCase]) -> Option<(i32, usize)> {
    let mut values = Vec::with_capacity(cases.len());
    for case in cases {
        if let Some(test) = &case.test {
            values.push(super::expr::small_int(test)? as i32);
        }
    }
    let (min, max) = (*values.iter().min()?, *values.iter().max()?);
    let size = (max - min) as usize + 1;
    (values.len() >= 4 && size <= values.len() * 4).then_some((min, size))
}
