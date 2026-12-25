//! Expressions.

use super::*;

/// Object literals up to this size are built by one instruction.
const MAX_LITERAL: usize = 64;
/// Array elements gathered in registers before they are stored.
const ARRAY_CHUNK: usize = 32;

/// An assignment target whose parts have been evaluated.
#[derive(Clone, Copy)]
pub(super) enum Target {
    /// A variable that is resolved when it is assigned.
    Name(Name, u32),
    /// A variable already resolved by name, because the resolution must come
    /// before the value is computed.
    Resolved(Name, Reg),
    Prop(Reg, Name),
    Index(Reg, Reg),
    Private(Reg, Reg),
    /// `this` and the home object in two registers, and the key.
    Super(Reg, Reg),
    /// Something that is no target: code that throws has been emitted.
    Invalid,
}

impl Fun<'_, '_> {
    /// Compiles an expression into a new temporary.
    pub(super) fn expr_temp(&mut self, e: &Expr) -> Reg {
        let dst = self.alloc();
        self.expr_to(e, dst);
        dst
    }

    /// Compiles an expression into any register: that of a variable, when it
    /// is one, else a new temporary. Nothing may assign variables between this
    /// and the use of the register; see `operand`.
    pub(super) fn expr_any(&mut self, e: &Expr) -> Reg {
        if let ExprKind::Ident(name) = e.kind
            && let Some((reg, _)) = self.direct_register(name, e.span.start)
        {
            return reg;
        }
        self.expr_temp(e)
    }

    /// As `expr_any`, but the value stays put while `later` is evaluated.
    fn operand(&mut self, e: &Expr, later: &[&Expr]) -> Reg {
        if let ExprKind::Ident(name) = e.kind
            && let Some((reg, reassigned)) = self.direct_register(name, e.span.start)
            && (!reassigned || !later.iter().any(|e| may_assign(e, name, &mut 32)))
        {
            return reg;
        }
        self.expr_temp(e)
    }

    /// Compiles an expression for its effects.
    pub(super) fn expr_discard(&mut self, e: &Expr) {
        let mark = self.next;
        match &e.kind {
            ExprKind::Update { op, arg, .. } => self.update(*op, true, arg, None),
            ExprKind::Assign {
                target,
                value,
                named,
            } => {
                self.assign(target, value, *named, None);
            }
            ExprKind::AssignOp { op, target, value } => {
                self.assign_op(*op, target, value, None);
            }
            ExprKind::Sequence(items) => items.iter().for_each(|e| self.expr_discard(e)),
            ExprKind::Logical {
                op: op @ (LogicalOp::And | LogicalOp::Or),
                left,
                right,
            } => {
                let end = self.label();
                self.condition(left, end, *op == LogicalOp::Or);
                self.expr_discard(right);
                self.bind(end);
            }
            ExprKind::Unary {
                op: UnaryOp::Void,
                arg,
            } => self.expr_discard(arg),
            _ => {
                self.expr_temp(e);
            }
        }
        self.release(mark);
    }

    /// Compiles an expression into `dst`. `dst` is written last, so it may be
    /// a variable the expression reads, but only for the kinds of expression
    /// `writes_last` lists.
    pub(super) fn expr_to(&mut self, e: &Expr, dst: Reg) {
        let mark = self.next;
        self.position = e.span.start;
        self.expr_inner(e, dst);
        self.release(mark);
    }

    fn expr_inner(&mut self, e: &Expr, dst: Reg) {
        let at = e.span.start;
        match &e.kind {
            ExprKind::Ident(name) => self.load_name(*name, dst, at),
            ExprKind::This => self.load_this(dst, at),
            ExprKind::NewTarget => self.load_hidden(known::new_target, dst, at),
            ExprKind::Null => self.special(dst, NULL),
            ExprKind::Undefined => self.special(dst, UNDEFINED),
            ExprKind::Bool(b) => self.special(dst, if *b { TRUE } else { FALSE }),
            ExprKind::Number(n) => self.load_number(dst, *n),
            ExprKind::String(s) => self.load_string(dst, *s),
            ExprKind::BigInt(digits) => {
                let k = self.constant(Constant::BigInt(digits.clone()));
                self.emit_imm(Op::LoadConst, dst, k as i32);
            }
            ExprKind::RegExp { pattern, flags } => {
                let base = self.alloc_many(2);
                self.load_string(base, *pattern);
                self.load_string(base + 1, *flags);
                self.runtime(RuntimeFn::NewRegExp, dst, base, 2);
            }
            ExprKind::Template(t) => self.template(t, dst),
            ExprKind::TaggedTemplate { tag, quasi } => self.tagged_template(tag, quasi, dst, false),
            ExprKind::Array(elements) => self.array(elements, dst),
            ExprKind::Object(members) => self.object(members, dst),
            ExprKind::Function(f) => self.closure(f, None, dst),
            ExprKind::Class(class) => self.class(class, None, dst),
            ExprKind::Unary { op, arg } => self.unary(*op, arg, dst),
            ExprKind::Update { op, prefix, arg } => self.update(*op, *prefix, arg, Some(dst)),
            ExprKind::Binary { .. } => self.binary_chain(e, dst),
            ExprKind::PrivateIn { name, right } => {
                let object = self.expr_any(right);
                let key = self.private_key(*name);
                self.position = at;
                self.emit(Op::HasPrivate, 0, dst, key, object);
            }
            ExprKind::Logical { op, left, right } => {
                let end = self.label();
                self.expr_to(left, dst);
                let jump = match op {
                    LogicalOp::And => Op::JFalse,
                    LogicalOp::Or => Op::JTrue,
                    LogicalOp::Coalesce => Op::JNotNullish,
                };
                self.jump_if(jump, dst, end);
                self.expr_to(right, dst);
                self.bind(end);
            }
            ExprKind::Assign {
                target,
                value,
                named,
            } => {
                self.assign(target, value, *named, Some(dst));
            }
            ExprKind::AssignOp { op, target, value } => {
                self.assign_op(*op, target, value, Some(dst));
            }
            ExprKind::AssignLogical {
                op,
                target,
                value,
                named,
            } => {
                self.assign_logical(*op, target, value, *named, dst);
            }
            ExprKind::Conditional {
                test,
                then,
                otherwise,
            } => {
                let (no, end) = (self.label(), self.label());
                self.condition(test, no, false);
                self.expr_to(then, dst);
                self.jump(end);
                self.bind(no);
                self.expr_to(otherwise, dst);
                self.bind(end);
            }
            ExprKind::Call { .. } => self.call(e, dst, None),
            ExprKind::New { callee, args } => self.new_object(callee, args, dst),
            ExprKind::SuperCall(args) => self.super_call(args, dst, at),
            ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::PrivateMember { .. }
            | ExprKind::SuperMember(_)
            | ExprKind::SuperIndex(_) => self.member(e, dst, None),
            ExprKind::OptionalChain(inner) => {
                let (none, end) = (self.label(), self.label());
                self.chain(inner, dst, none);
                self.jump(end);
                self.bind(none);
                self.special(dst, UNDEFINED);
                self.bind(end);
            }
            ExprKind::Sequence(items) => {
                let (last, rest) = items.split_last().expect("not empty");
                rest.iter().for_each(|e| self.expr_discard(e));
                self.expr_to(last, dst);
            }
            ExprKind::Yield { arg, delegate } => self.yield_(arg.as_deref(), *delegate, dst),
            ExprKind::Await(arg) => {
                let value = self.expr_any(arg);
                self.position = at;
                self.emit(Op::Await, 0, dst, value, 0);
            }
            ExprKind::ImportCall {
                phase,
                specifier,
                options,
            } => {
                let base = self.alloc_many(3);
                self.expr_to(specifier, base);
                match options {
                    Some(e) => self.expr_to(e, base + 1),
                    None => self.special(base + 1, UNDEFINED),
                }
                self.load_int(base + 2, *phase as i32);
                self.runtime(RuntimeFn::ImportCall, dst, base, 3);
            }
            ExprKind::ImportMeta => self.runtime(RuntimeFn::ImportMeta, dst, 0, 0),
            ExprKind::Paren(inner) => self.expr_to(inner, dst),
        }
    }

    // --- Hidden variables --------------------------------------------------------

    fn load_hidden(&mut self, name: Name, dst: Reg, at: u32) {
        let place = self.resolve(name, at).place;
        let outside = UnitKind::Eval {
            direct: true,
            function: false,
        };
        if matches!(place, Place::Global)
            || self.c.kind == outside && matches!(place, Place::Dynamic)
        {
            // Top-level code, or an arrow function in it.
            self.position = at;
            if name == known::this && self.c.kind != UnitKind::Module {
                return self.runtime(RuntimeFn::GlobalThis, dst, 0, 0);
            }
            return self.special(dst, UNDEFINED);
        }
        self.load_name(name, dst, at);
    }

    /// Whether `this` here belongs to a derived constructor, so that it may
    /// not be set yet.
    fn this_may_be_unset(&self) -> bool {
        let mut next = Some(self.scope);
        while let Some(id) = next {
            let scope = self.scope_data(id);
            if scope.find(known::this).is_some() {
                return scope.derived_this;
            }
            next = scope.parent;
        }
        matches!(
            self.c.kind,
            UnitKind::Eval {
                direct: true,
                function: true
            }
        )
    }

    pub(super) fn load_this(&mut self, dst: Reg, at: u32) {
        self.load_hidden(known::this, dst, at);
        if self.this_may_be_unset() {
            self.position = at;
            self.emit(Op::CheckThis, 0, dst, 0, 0);
        }
    }

    pub(super) fn private_key(&mut self, name: Name) -> Reg {
        let at = self.position;
        let name = crate::scope::private_name(self.c.names, name);
        if let Some((reg, _)) = self.direct_register(name, at) {
            return reg;
        }
        let dst = self.alloc();
        self.load_name(name, dst, at);
        dst
    }

    // --- Operators ------------------------------------------------------------------

    fn unary(&mut self, op: UnaryOp, arg: &Expr, dst: Reg) {
        let at = self.position;
        let instruction = match op {
            UnaryOp::Neg => {
                if let ExprKind::Number(n) = arg.kind {
                    return self.load_number(dst, -n);
                }
                if let ExprKind::BigInt(digits) = &arg.kind {
                    let k = self.constant(Constant::BigInt(format!("-{digits}").into()));
                    self.emit_imm(Op::LoadConst, dst, k as i32);
                    return;
                }
                Op::Neg
            }
            UnaryOp::Plus => Op::ToNumber,
            UnaryOp::Not => Op::Not,
            UnaryOp::BitNot => Op::BitNot,
            UnaryOp::Void => {
                self.expr_discard(arg);
                return self.special(dst, UNDEFINED);
            }
            UnaryOp::Typeof => {
                if let ExprKind::Ident(name) = unparen(arg).kind {
                    let name_at = arg.span.start;
                    match self.resolve(name, name_at).place {
                        Place::Global if name != known::undefined => {
                            let ic = self.ic(name);
                            self.emit_index(Op::GetGlobalOrUndefined, dst, 0, ic);
                            self.emit(Op::Typeof, 0, dst, dst, 0);
                            return;
                        }
                        Place::Dynamic => {
                            self.dynamic(Op::GetDynamicOrUndefined, name, dst);
                            self.emit(Op::Typeof, 0, dst, dst, 0);
                            return;
                        }
                        _ => {}
                    }
                }
                Op::Typeof
            }
            UnaryOp::Delete => return self.delete(arg, dst),
        };
        let value = self.expr_any(arg);
        self.position = at;
        self.emit(instruction, 0, dst, value, 0);
    }

    fn delete(&mut self, arg: &Expr, dst: Reg) {
        match &unparen(arg).kind {
            ExprKind::Ident(name) => match self.resolve(*name, arg.span.start).place {
                Place::Global | Place::Dynamic => {
                    self.dynamic(Op::DeleteDynamic, *name, dst);
                }
                _ => self.special(dst, FALSE),
            },
            ExprKind::OptionalChain(inner) => {
                let (none, end) = (self.label(), self.label());
                self.delete_member(inner, dst, Some(none));
                self.jump(end);
                self.bind(none);
                self.special(dst, TRUE);
                self.bind(end);
            }
            _ => self.delete_member(unparen(arg), dst, None),
        }
    }

    fn delete_member(&mut self, e: &Expr, dst: Reg, none: Option<Label>) {
        let object_of = |this: &mut Self, object: &Expr, optional: bool| {
            let reg = this.alloc();
            match none {
                Some(none) => this.chain(object, reg, none),
                None => this.expr_to(object, reg),
            }
            if optional {
                this.jump_if(Op::JNullish, reg, none.expect("in a chain"));
            }
            reg
        };
        match &e.kind {
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let object = object_of(self, object, *optional);
                let key = self.alloc();
                self.load_string(key, *property);
                self.position = e.span.start;
                self.emit(Op::Delete, 0, dst, object, key);
            }
            ExprKind::Index {
                object,
                index,
                optional,
            } => {
                let object = object_of(self, object, *optional);
                let key = self.expr_any(index);
                self.position = e.span.start;
                self.emit(Op::Delete, 0, dst, object, key);
            }
            ExprKind::SuperMember(_) | ExprKind::SuperIndex(_) => {
                let this = self.alloc();
                self.load_this(this, e.span.start);
                if let ExprKind::SuperIndex(index) = &e.kind {
                    self.expr_discard(index);
                }
                self.throw_error(ErrorType::Reference, "Unsupported reference to 'super'");
            }
            _ => {
                match none {
                    Some(none) => self.chain(e, dst, none),
                    None => self.expr_discard(e),
                }
                self.special(dst, TRUE);
            }
        }
    }

    /// A chain of left-nested binary operators, without recursing along it.
    fn binary_chain(&mut self, e: &Expr, dst: Reg) {
        let mut chain = Vec::new();
        let mut first = e;
        while let ExprKind::Binary { op, left, right } = &first.kind {
            chain.push((*op, right, first.span.start));
            first = left;
        }
        // The left operand of the whole chain, then of each step, is in `acc`.
        let mut acc = None;
        for (i, &(op, right, at)) in chain.iter().rev().enumerate() {
            let mark = self.next;
            let left = match acc {
                Some(reg) => reg,
                None => self.operand(first, &[right]),
            };
            let last = i + 1 == chain.len();
            // Intermediate results reuse one temporary.
            let to = match (last, acc) {
                (true, _) => dst,
                (false, Some(reg)) => reg,
                (false, None) if left >= mark => left,
                (false, None) => self.alloc(),
            };
            let inner = self.next;
            self.binary(op, to, left, right, at);
            self.release(inner);
            acc = Some(to);
        }
    }

    fn binary(&mut self, op: BinaryOp, dst: Reg, left: Reg, right: &Expr, at: u32) {
        if let Some(n) = small_int(right)
            && let Some(instruction) = immediate_op(op)
        {
            self.position = at;
            self.emit(instruction, 0, dst, left, n as u16);
            return;
        }
        let right = self.expr_any(right);
        self.position = at;
        self.emit(binary_op(op), 0, dst, left, right);
    }

    /// Jumps to `target` when the truth of `e` is `when`; falls through
    /// otherwise.
    pub(super) fn condition(&mut self, e: &Expr, target: Label, when: bool) {
        let mark = self.next;
        match &e.kind {
            ExprKind::Unary {
                op: UnaryOp::Not,
                arg,
            } => self.condition(arg, target, !when),
            ExprKind::Paren(inner) => self.condition(inner, target, when),
            ExprKind::Bool(b) => {
                if *b == when {
                    self.jump(target);
                }
            }
            ExprKind::Logical {
                op: op @ (LogicalOp::And | LogicalOp::Or),
                left,
                right,
            } => {
                // The value of the left side that decides the whole.
                let decides = *op == LogicalOp::Or;
                if decides == when {
                    self.condition(left, target, when);
                    self.condition(right, target, when);
                } else {
                    let end = self.label();
                    self.condition(left, end, decides);
                    self.condition(right, target, when);
                    self.bind(end);
                }
            }
            ExprKind::Binary { op, left, right } if compare_op(*op, when).is_some() => {
                let (plain, immediate) = compare_op(*op, when).unwrap();
                let a = self.operand(left, &[right]);
                match (small_int(right), immediate) {
                    (Some(n), Some(op)) => {
                        self.position = e.span.start;
                        self.jump_short(op, a, n as u16, target);
                    }
                    _ => {
                        let b = self.expr_any(right);
                        self.position = e.span.start;
                        self.jump_short(plain, a, b, target);
                    }
                }
            }
            _ => {
                let value = self.expr_any(e);
                self.jump_if(if when { Op::JTrue } else { Op::JFalse }, value, target);
            }
        }
        self.release(mark);
    }

    // --- Assignment -----------------------------------------------------------------

    /// Evaluates the parts of an assignment target.
    pub(super) fn target(&mut self, e: &Expr) -> Target {
        let at = e.span.start;
        self.position = at;
        match &e.kind {
            ExprKind::Ident(name) => match self.resolve(*name, at).place {
                Place::Dynamic => {
                    let reg = self.alloc();
                    self.dynamic(Op::ResolveDynamic, *name, reg);
                    Target::Resolved(*name, reg)
                }
                // A strict assignment to a global that does not exist when the
                // value is computed fails even if computing it creates one.
                Place::Global if self.strict => {
                    let reg = self.alloc();
                    self.dynamic(Op::ResolveDynamic, *name, reg);
                    Target::Resolved(*name, reg)
                }
                _ => Target::Name(*name, at),
            },
            ExprKind::Member {
                object, property, ..
            } => Target::Prop(self.expr_temp(object), *property),
            ExprKind::Index { object, index, .. } => {
                let object = self.expr_temp(object);
                Target::Index(object, self.expr_temp(index))
            }
            ExprKind::PrivateMember { object, name, .. } => {
                let object = self.expr_temp(object);
                Target::Private(object, self.private_key(*name))
            }
            ExprKind::SuperMember(_) | ExprKind::SuperIndex(_) => {
                let (base, key) = self.super_reference(e);
                Target::Super(base, key)
            }
            ExprKind::Paren(inner) => self.target(inner),
            _ => {
                // Annex B: `f() = x` fails once `f` has been called, before
                // `x` is evaluated.
                self.expr_discard(e);
                self.throw_error(ErrorType::Reference, "Invalid left-hand side in assignment");
                Target::Invalid
            }
        }
    }

    pub(super) fn store(&mut self, target: Target, src: Reg) {
        match target {
            Target::Name(name, at) => self.store_name(name, src, at),
            Target::Resolved(name, reference) => self.put_resolved(name, reference, src),
            Target::Prop(object, name) => {
                let ic = self.ic(name);
                self.emit_index(Op::PutProp, object, src, ic);
            }
            Target::Index(object, key) => {
                self.emit(Op::PutIndex, 0, object, key, src);
            }
            Target::Private(object, key) => {
                self.emit_private(Op::PutPrivate, 0, object, key, src);
            }
            Target::Super(base, key) => {
                self.emit(Op::PutSuper, 0, src, base, key);
            }
            Target::Invalid => {}
        }
    }

    /// `store` to a target that `load` has read just before: a variable that
    /// can be read has its first value.
    fn store_back(&mut self, target: Target, src: Reg) {
        match target {
            Target::Name(name, at) => self.store_name_from(name, src, at, u32::MAX),
            _ => self.store(target, src),
        }
    }

    fn load(&mut self, target: Target, dst: Reg) {
        match target {
            Target::Name(name, at) => self.load_name(name, dst, at),
            Target::Resolved(name, reference) => {
                let k = self.string(name);
                self.emit_index(Op::GetResolved, dst, reference, k);
            }
            Target::Prop(object, name) => {
                let ic = self.ic(name);
                self.emit_index(Op::GetProp, dst, object, ic);
            }
            Target::Index(object, key) => {
                self.emit(Op::GetIndex, 0, dst, object, key);
            }
            Target::Private(object, key) => {
                self.emit_private(Op::GetPrivate, 0, dst, object, key);
            }
            Target::Super(base, key) => {
                self.emit(Op::GetSuper, 0, dst, base, key);
            }
            Target::Invalid => {}
        }
    }

    /// Reads and writes of `target[key]` convert the key once.
    fn fix_key(&mut self, target: Target) {
        if let Target::Index(object, key) = target {
            // Null and undefined objects are reported before the key converts.
            self.emit(Op::ToKey, 0, key, key, object);
        }
    }

    /// Compiles a value that may take its name from what it is assigned to.
    pub(super) fn named_expr(&mut self, e: &Expr, name: Name, dst: Reg) {
        let mark = self.next;
        let e = unparen(e);
        self.position = e.span.start;
        match &e.kind {
            ExprKind::Function(f) if f.name.is_none() => self.closure(f, Some(name), dst),
            ExprKind::Class(c) if c.name.is_none() => self.class(c, Some(name), dst),
            _ => self.expr_to(e, dst),
        }
        self.release(mark);
    }

    fn assign(&mut self, target: &Pattern, value: &Expr, named: bool, dst: Option<Reg>) {
        let at = target.span.start;
        match &target.kind {
            PatternKind::Ident(name) => {
                let hint = if named { *name } else { known::empty };
                let anonymous = is_anonymous_function(value);
                let value_to = |this: &mut Self, reg| {
                    if named && anonymous {
                        this.named_expr(value, hint, reg);
                    } else {
                        this.expr_to(value, reg);
                    }
                };
                let var = self.resolve(*name, at);
                if let Place::Register { reg, check: false } = var.place
                    && !matches!(var.kind, BindingKind::Const | BindingKind::FunctionName)
                    && writes_last(value)
                {
                    value_to(self, reg);
                    if let Some(dst) = dst {
                        self.mov(dst, reg);
                    }
                    return;
                }
                let e = Expr {
                    kind: ExprKind::Ident(*name),
                    span: target.span,
                };
                let to = self.target(&e);
                let reg = dst.unwrap_or_else(|| self.alloc());
                value_to(self, reg);
                self.position = at;
                self.store(to, reg);
            }
            PatternKind::Expr(e) => {
                let to = self.target_for_store(e, value);
                let reg = match dst {
                    Some(dst) => {
                        self.expr_to(value, dst);
                        dst
                    }
                    None => self.expr_any(value),
                };
                self.position = at;
                self.store(to, reg);
            }
            _ => {
                let reg = dst.unwrap_or_else(|| self.alloc());
                self.expr_to(value, reg);
                self.destructure(target, reg, None);
            }
        }
    }

    /// As `target`, but leaves variables in place where `value` cannot change
    /// them.
    fn target_for_store(&mut self, e: &Expr, value: &Expr) -> Target {
        self.position = e.span.start;
        match &e.kind {
            ExprKind::Member {
                object, property, ..
            } => Target::Prop(self.operand(object, &[value]), *property),
            ExprKind::Index { object, index, .. } => {
                let object = self.operand(object, &[index, value]);
                Target::Index(object, self.operand(index, &[value]))
            }
            _ => self.target(e),
        }
    }

    fn assign_op(&mut self, op: BinaryOp, target: &Expr, value: &Expr, dst: Option<Reg>) {
        let at = target.span.start;
        if let ExprKind::Ident(name) = target.kind {
            let var = self.resolve(name, at);
            if let Place::Register { reg, check: false } = var.place
                && !matches!(var.kind, BindingKind::Const | BindingKind::FunctionName)
            {
                let left = self.operand(target, &[value]);
                self.binary(op, reg, left, value, at);
                if let Some(dst) = dst {
                    self.mov(dst, reg);
                }
                return;
            }
        }
        let to = match target.kind {
            ExprKind::Ident(_) => self.target(target),
            _ => self.target_for_store(target, value),
        };
        let to = match to {
            // The converted key needs a register of its own.
            Target::Index(object, key) => {
                let copy = self.alloc();
                self.mov(copy, key);
                Target::Index(object, copy)
            }
            to => to,
        };
        self.position = at;
        self.fix_key(to);
        let old = self.alloc();
        self.load(to, old);
        let result = dst.unwrap_or(old);
        self.binary(op, result, old, value, at);
        self.position = at;
        self.store_back(to, result);
    }

    fn assign_logical(
        &mut self,
        op: LogicalOp,
        target: &Expr,
        value: &Expr,
        named: bool,
        dst: Reg,
    ) {
        let end = self.label();
        let to = self.target(target);
        self.fix_key(to);
        self.load(to, dst);
        let jump = match op {
            LogicalOp::And => Op::JFalse,
            LogicalOp::Or => Op::JTrue,
            LogicalOp::Coalesce => Op::JNotNullish,
        };
        self.jump_if(jump, dst, end);
        match target.kind {
            ExprKind::Ident(name) if named => self.named_expr(value, name, dst),
            _ => self.expr_to(value, dst),
        }
        self.position = target.span.start;
        self.store_back(to, dst);
        self.bind(end);
    }

    fn update(&mut self, op: UpdateOp, prefix: bool, arg: &Expr, dst: Option<Reg>) {
        let instruction = if op == UpdateOp::Inc {
            Op::Inc
        } else {
            Op::Dec
        };
        let at = arg.span.start;
        if let ExprKind::Ident(name) = arg.kind {
            let var = self.resolve(name, at);
            if let Place::Register { reg, check: false } = var.place
                && !matches!(var.kind, BindingKind::Const | BindingKind::FunctionName)
            {
                match dst {
                    Some(dst) if !prefix => {
                        self.emit(Op::ToNumeric, 0, dst, reg, 0);
                        self.emit(instruction, 0, reg, dst, 0);
                    }
                    _ => {
                        self.emit(instruction, 0, reg, reg, 0);
                        if let Some(dst) = dst {
                            self.mov(dst, reg);
                        }
                    }
                }
                return;
            }
        }
        let to = self.target(arg);
        self.position = at;
        self.fix_key(to);
        let old = self.alloc();
        self.load(to, old);
        match dst {
            Some(dst) if !prefix => {
                self.emit(Op::ToNumeric, 0, dst, old, 0);
                self.emit(instruction, 0, old, dst, 0);
                self.store_back(to, old);
            }
            _ => {
                self.emit(instruction, 0, old, old, 0);
                self.store_back(to, old);
                if let Some(dst) = dst {
                    self.mov(dst, old);
                }
            }
        }
    }

    // --- Property access ------------------------------------------------------------

    /// Evaluates `this`, the key and the home object of `super.x`.
    fn super_reference(&mut self, e: &Expr) -> (Reg, Reg) {
        let base = self.alloc_many(2);
        let at = e.span.start;
        self.load_this(base, at);
        let key = self.alloc();
        match &e.kind {
            ExprKind::SuperMember(name) => self.load_string(key, *name),
            ExprKind::SuperIndex(index) => self.expr_to(index, key),
            _ => unreachable!(),
        }
        let home = self.c.tree.hidden.home;
        self.load_hidden(home, base + 1, at);
        self.position = at;
        // Now, not when it is used: `super.x = f()` may change it in `f`.
        self.emit(Op::LoadSuperConstructor, 0, base + 1, base + 1, 0);
        (base, key)
    }

    /// Compiles a member access. `none` is where optional links jump.
    fn member(&mut self, e: &Expr, dst: Reg, none: Option<Label>) {
        let at = e.span.start;
        match &e.kind {
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let object = self.link_object(object, *optional, none, &[]);
                self.position = at;
                self.mentions_arguments |= *property == known::arguments;
                let ic = self.ic(*property);
                self.emit_index(Op::GetProp, dst, object, ic);
            }
            ExprKind::Index {
                object,
                index,
                optional,
            } => {
                let object = self.link_object(object, *optional, none, &[index]);
                self.position = at;
                if let ExprKind::String(name) = index.kind
                    && !is_index_like(self.c.names.wtf8(name))
                {
                    let ic = self.ic(name);
                    self.emit_index(Op::GetProp, dst, object, ic);
                    return;
                }
                let key = self.expr_any(index);
                self.position = at;
                self.emit(Op::GetIndex, 0, dst, object, key);
            }
            ExprKind::PrivateMember {
                object,
                name,
                optional,
            } => {
                let object = self.link_object(object, *optional, none, &[]);
                self.position = at;
                let key = self.private_key(*name);
                self.emit_private(Op::GetPrivate, 0, dst, object, key);
            }
            ExprKind::SuperMember(_) | ExprKind::SuperIndex(_) => {
                let (base, key) = self.super_reference(e);
                self.emit(Op::GetSuper, 0, dst, base, key);
            }
            _ => unreachable!("not a member expression"),
        }
    }

    /// The object of a member access, tested when the link is optional.
    fn link_object(
        &mut self,
        object: &Expr,
        optional: bool,
        none: Option<Label>,
        later: &[&Expr],
    ) -> Reg {
        let reg = match none {
            Some(none) if in_chain(object) => {
                let reg = self.alloc();
                self.chain(object, reg, none);
                reg
            }
            _ => self.operand(object, later),
        };
        if optional {
            self.jump_if(Op::JNullish, reg, none.expect("in a chain"));
        }
        reg
    }

    /// Compiles a part of an optional chain.
    fn chain(&mut self, e: &Expr, dst: Reg, none: Label) {
        let mark = self.next;
        match &e.kind {
            ExprKind::Member { .. } | ExprKind::Index { .. } | ExprKind::PrivateMember { .. } => {
                self.member(e, dst, Some(none));
            }
            ExprKind::Call { .. } => self.call(e, dst, Some(none)),
            _ => self.expr_to(e, dst),
        }
        self.release(mark);
    }

    // --- Calls ----------------------------------------------------------------------

    /// Where stack traces see an access or a call of `e`, as in V8: at the name,
    /// or after an expression that does not end with one.
    fn name_position(&self, e: &Expr) -> u32 {
        match &e.kind {
            ExprKind::Ident(_) => e.span.start,
            ExprKind::Member { property, .. } | ExprKind::PrivateMember { name: property, .. } => {
                let length = self.c.names.wtf8(*property).len() as u32;
                e.span.end.saturating_sub(length).max(e.span.start)
            }
            _ => e.span.end,
        }
    }

    /// Evaluates a callee and its `this` into `base` and `base + 1`.
    pub(super) fn callee(&mut self, callee: &Expr, base: Reg, none: Option<Label>) {
        let at = callee.span.start;
        match &callee.kind {
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let object = self.link_object(object, *optional, none, &[]);
                self.position = self.name_position(callee);
                let ic = self.ic(*property);
                self.emit_index(Op::GetMethod, base, object, ic);
            }
            ExprKind::Index {
                object,
                index,
                optional,
            } => {
                let object = self.link_object(object, *optional, none, &[index]);
                let key = self.expr_any(index);
                self.position = at;
                self.emit(Op::GetIndexMethod, 0, base, object, key);
            }
            ExprKind::PrivateMember {
                object,
                name,
                optional,
            } => {
                let object = self.link_object(object, *optional, none, &[]);
                self.position = at;
                self.mov(base + 1, object);
                let key = self.private_key(*name);
                self.emit_private(Op::GetPrivate, 0, base, base + 1, key);
            }
            ExprKind::SuperMember(_) | ExprKind::SuperIndex(_) => {
                let (parts, key) = self.super_reference(callee);
                self.emit(Op::GetSuper, 0, base, parts, key);
                self.mov(base + 1, parts);
            }
            // `(a?.b)()` keeps its `this`, but does not extend the chain.
            ExprKind::Paren(inner) if matches!(inner.kind, ExprKind::OptionalChain(_)) => {
                self.callee(inner, base, None);
            }
            ExprKind::OptionalChain(inner) => {
                let (none, end) = (self.label(), self.label());
                self.callee(inner, base, Some(none));
                self.jump(end);
                self.bind(none);
                self.special(base, UNDEFINED);
                self.special(base + 1, UNDEFINED);
                self.bind(end);
            }
            ExprKind::Ident(name) if matches!(self.resolve(*name, at).place, Place::Dynamic) => {
                self.position = at;
                self.dynamic(Op::GetDynamicCallee, *name, base);
            }
            _ => {
                match none {
                    Some(none) => self.chain(callee, base, none),
                    None => self.expr_to(callee, base),
                }
                self.special(base + 1, UNDEFINED);
            }
        }
    }

    /// Evaluates arguments into registers from `self.next` on, or, when there
    /// is a spread, into one array. Returns the count, or `None` for an array.
    fn arguments(&mut self, args: &[Argument]) -> Option<u16> {
        if args.iter().any(|a| matches!(a, Argument::Spread(_))) {
            let array = self.alloc();
            self.emit(Op::NewArray, 0, array, 0, 0);
            for arg in args {
                let mark = self.next;
                let (Argument::Expr(e) | Argument::Spread(e)) = arg;
                let value = self.expr_any(e);
                self.position = e.span.start;
                let spread = matches!(arg, Argument::Spread(_));
                let op = if spread {
                    Op::ArraySpread
                } else {
                    Op::ArrayPush
                };
                self.emit(op, 0, array, value, 0);
                self.release(mark);
            }
            return None;
        }
        for arg in args {
            let (Argument::Expr(e) | Argument::Spread(e)) = arg;
            self.expr_temp(e);
        }
        Some(args.len() as u16)
    }

    /// Compiles a call, as a tail call when `dst` is unused because the
    /// caller returns it.
    pub(super) fn call(&mut self, e: &Expr, dst: Reg, none: Option<Label>) {
        self.call_with(e, dst, none, false);
    }

    pub(super) fn call_with(&mut self, e: &Expr, dst: Reg, none: Option<Label>, tail: bool) {
        let ExprKind::Call {
            callee,
            args,
            optional,
            direct_eval,
        } = &e.kind
        else {
            unreachable!("not a call")
        };
        if self.c.hosted && self.hosted_call(callee, args, dst) {
            return;
        }
        // The window must be the top of the register stack, so the callee is
        // evaluated above it and moved down by the instruction itself.
        let base = self.alloc_many(2);
        self.callee(callee, base, none);
        self.release(base + 2);
        if *optional {
            self.jump_if(Op::JNullish, base, none.expect("in a chain"));
        }
        let count = self.arguments(args);
        self.position = self.name_position(callee);
        match count {
            Some(count) if *direct_eval => {
                let site = self.eval_site();
                self.emit(Op::CallEval, tail as u8, dst, base, count);
                self.code.push(Instr::extra(site));
                if tail {
                    // Skipped when the callee turns out not to be `eval`.
                    self.emit(Op::Ret, 0, dst, 0, 0);
                    self.emit(Op::TailCall, 0, dst, base, count);
                    self.code.push(Instr::extra(0));
                }
            }
            Some(count) => {
                let op = if tail { Op::TailCall } else { Op::Call };
                self.emit(op, 0, dst, base, count);
                self.code.push(Instr::extra(0));
            }
            None => {
                // `x` is one more than the eval site, if this may be one.
                let site = if *direct_eval {
                    self.eval_site() + 1
                } else {
                    0
                };
                if site > u8::MAX as u32 {
                    self.fail("too many calls of eval with a spread argument");
                }
                self.emit(Op::CallSpread, site as u8, dst, base, 0);
            }
        }
    }

    /// A call of what `compile_hosted` adds to the language. Returns false if
    /// it is another one.
    fn hosted_call(&mut self, callee: &Expr, args: &[Argument], dst: Reg) -> bool {
        let ExprKind::Ident(name) = callee.kind else {
            return false;
        };
        let mark = self.next;
        let args: Vec<&Expr> = args
            .iter()
            .map(|(Argument::Expr(e) | Argument::Spread(e))| e)
            .collect();
        match self.c.names.wtf8(name) {
            b"$call" => {
                let base = self.alloc_many(args.len());
                for (k, arg) in args.iter().enumerate() {
                    self.expr_to(arg, base + k as Reg);
                }
                self.position = callee.span.start;
                self.emit(Op::Call, 0, dst, base, args.len() as u16 - 2);
                self.code.push(Instr::extra(0));
            }
            b"$push" => {
                let array = self.expr_any(args[0]);
                let value = self.expr_any(args[1]);
                self.emit(Op::ArrayPush, 0, array, value, 0);
            }
            b"$hole" => {
                let array = self.expr_any(args[0]);
                self.emit(Op::ArrayPush, 0, array, array, 0);
            }
            _ => return false,
        }
        self.release(mark);
        true
    }

    fn eval_site(&mut self) -> u32 {
        let scope = self.scope_register();
        let strict = self.strict;
        self.eval_sites.push(EvalSite {
            scope,
            strict,
            ..self.eval_context.clone()
        });
        self.eval_sites.len() as u32 - 1
    }

    fn new_object(&mut self, callee: &Expr, args: &[Argument], dst: Reg) {
        let at = self.position;
        let base = self.alloc_many(2);
        self.expr_to(callee, base);
        self.mov(base + 1, base);
        let count = self.arguments(args);
        self.position = at;
        match count {
            Some(count) => {
                self.emit(Op::New, 0, dst, base, count);
                self.code.push(Instr::extra(0));
            }
            None => {
                self.emit(Op::NewSpread, 0, dst, base, 0);
            }
        }
    }

    fn super_call(&mut self, args: &[Argument], dst: Reg, at: u32) {
        let base = self.alloc_many(2);
        let callee = self.c.tree.hidden.callee;
        self.load_hidden(callee, base, at);
        self.emit(Op::LoadSuperConstructor, 0, base, base, 0);
        self.load_hidden(known::new_target, base + 1, at);
        let count = self.arguments(args);
        self.position = at;
        self.emit(
            Op::SuperCall,
            count.is_none() as u8,
            dst,
            base,
            count.unwrap_or(0),
        );
        self.super_returned(dst, at);
    }

    /// Binds `this` to what `super()` returned and initialises the fields.
    pub(super) fn super_returned(&mut self, this: Reg, at: u32) {
        let mark = self.next;
        let base = self.alloc_many(2);
        self.load_hidden(known::this, base, at);
        self.emit(Op::CheckThisUnset, 0, base, 0, 0);
        self.store_name(known::this, this, at);
        let callee = self.c.tree.hidden.callee;
        self.load_hidden(callee, base, at);
        self.mov(base + 1, this);
        self.run_field_initializer(base);
        self.release(mark);
    }

    // --- Literals -------------------------------------------------------------------

    fn template(&mut self, t: &Template, dst: Reg) {
        let base = self.next;
        let mut count = 0;
        for (i, part) in t.quasis.iter().enumerate() {
            let text = part.cooked.expect("checked by the parser");
            if text != known::empty {
                let reg = self.alloc();
                self.load_string(reg, text);
                count += 1;
            }
            if let Some(e) = t.exprs.get(i) {
                let reg = self.expr_temp(e);
                count += 1;
                // Converting an object runs code, which must happen before the
                // next expression is evaluated. The last one is converted by
                // `Concat` itself.
                if t.exprs[i + 1..].iter().any(|e| small_int(e).is_none()) {
                    self.position = e.span.start;
                    self.emit(Op::ToString, 0, reg, reg, 0);
                }
            }
        }
        self.emit(Op::Concat, 0, dst, base, count);
    }

    pub(super) fn tagged_template(&mut self, tag: &Expr, quasi: &Template, dst: Reg, tail: bool) {
        let at = self.position;
        let base = self.alloc_many(2);
        self.callee(tag, base, None);
        self.release(base + 2);
        self.templates.push(TemplateStrings {
            cooked: quasi.quasis.iter().map(|q| q.cooked).collect(),
            raw: quasi.quasis.iter().map(|q| q.raw).collect(),
        });
        let index = self.templates.len() as i32 - 1;
        let strings = self.alloc();
        self.load_int(strings, index);
        self.runtime(RuntimeFn::TemplateObject, strings, strings, 1);
        quasi.exprs.iter().for_each(|e| {
            self.expr_temp(e);
        });
        self.position = at;
        let op = if tail { Op::TailCall } else { Op::Call };
        self.emit(op, 0, dst, base, quasi.exprs.len() as u16 + 1);
        self.code.push(Instr::extra(0));
    }

    fn array(&mut self, elements: &[ArrayElement], dst: Reg) {
        if elements.len() > 3 {
            let constants: Option<Vec<Constant>> = elements
                .iter()
                .map(|e| match e {
                    ArrayElement::Expr(e) => constant_of(e),
                    _ => None,
                })
                .collect();
            if let Some(constants) = constants {
                let k = self.constant(Constant::Array(constants));
                self.emit_imm(Op::CopyArray, dst, k as i32);
                return;
            }
        }
        let array = self.alloc();
        let plain = elements
            .iter()
            .take(ARRAY_CHUNK)
            .take_while(|e| matches!(e, ArrayElement::Expr(_)))
            .count();
        let base = self.next;
        for element in &elements[..plain] {
            let ArrayElement::Expr(e) = element else {
                unreachable!()
            };
            self.expr_temp(e);
        }
        self.emit(Op::NewArray, 0, array, base, plain as u16);
        self.release(base);
        for element in &elements[plain..] {
            match element {
                ArrayElement::Hole => {
                    self.emit(Op::ArrayPush, 0, array, array, 0);
                }
                ArrayElement::Expr(e) | ArrayElement::Spread(e) => {
                    let value = self.expr_any(e);
                    self.position = e.span.start;
                    let spread = matches!(element, ArrayElement::Spread(_));
                    let op = if spread {
                        Op::ArraySpread
                    } else {
                        Op::ArrayPush
                    };
                    self.emit(op, 0, array, value, 0);
                }
            }
            self.release(base);
        }
        self.mov(dst, array);
    }

    fn object(&mut self, members: &[ObjectMember], dst: Reg) {
        if let Some(keys) = self.literal_keys(members) {
            let base = self.next;
            for (member, &key) in members.iter().zip(&keys) {
                let reg = self.alloc();
                match member {
                    ObjectMember::Prop { value, .. } => self.named_expr(value, key, reg),
                    ObjectMember::Method { function, .. } => {
                        self.closure(function, Some(key), reg);
                    }
                    ObjectMember::Spread(_) => unreachable!(),
                }
            }
            self.literals.push(keys);
            let index = self.literals.len() - 1;
            self.emit_index(Op::NewObjectLiteral, dst, base, index);
            return;
        }
        let object = self.alloc();
        self.emit(
            Op::NewObject,
            0,
            object,
            members.len().min(u16::MAX as usize) as u16,
            0,
        );
        for member in members {
            let mark = self.next;
            match member {
                ObjectMember::Prop {
                    key: PropKey::Name(known::proto),
                    value,
                    shorthand: false,
                } => {
                    let value = self.expr_any(value);
                    self.emit(Op::SetProto, 0, object, value, 0);
                }
                ObjectMember::Prop { key, value, .. } => {
                    self.define_property(object, key, value);
                }
                ObjectMember::Method {
                    key,
                    kind,
                    function,
                } => {
                    self.define_method(object, key, *kind, function, method_flag::ENUMERABLE);
                }
                ObjectMember::Spread(e) => {
                    let base = self.alloc_many(2);
                    self.mov(base, object);
                    self.expr_to(e, base + 1);
                    self.runtime(RuntimeFn::CopyDataProperties, base, base, 2);
                }
            }
            self.release(mark);
        }
        self.mov(dst, object);
    }

    /// The keys, if `NewObjectLiteral` can build the object.
    fn literal_keys(&self, members: &[ObjectMember]) -> Option<Vec<Name>> {
        if members.is_empty() || members.len() > MAX_LITERAL {
            return None;
        }
        let mut keys = Vec::with_capacity(members.len());
        for member in members {
            let key = match member {
                ObjectMember::Prop {
                    key: PropKey::Name(key),
                    shorthand,
                    ..
                } if *key != known::proto || *shorthand => *key,
                ObjectMember::Method {
                    key: PropKey::Name(key),
                    kind: MethodKind::Method,
                    function,
                } if !function.flags.uses_super && !function.flags.uses_direct_eval => *key,
                _ => return None,
            };
            if keys.contains(&key) || is_index_like(self.c.names.wtf8(key)) {
                return None;
            }
            keys.push(key);
        }
        Some(keys)
    }

    /// A static key's name, when a property can be accessed by it.
    pub(super) fn static_key(&self, key: &PropKey) -> Option<Name> {
        match key {
            PropKey::Name(name) if !is_index_like(self.c.names.wtf8(*name)) => Some(*name),
            _ => None,
        }
    }

    /// Evaluates a property key to a register, converted.
    pub(super) fn key(&mut self, key: &PropKey) -> Reg {
        let reg = self.alloc();
        match key {
            PropKey::Name(name) => self.load_string(reg, *name),
            PropKey::Number(n) => {
                self.load_number(reg, *n);
                self.emit(Op::ToKey, 0, reg, reg, reg);
            }
            PropKey::BigInt(digits) => {
                let k = self.constant(Constant::BigInt(digits.clone()));
                self.emit_imm(Op::LoadConst, reg, k as i32);
                self.emit(Op::ToKey, 0, reg, reg, reg);
            }
            PropKey::Computed(e) => {
                self.expr_to(e, reg);
                self.position = e.span.start;
                self.emit(Op::ToKey, 0, reg, reg, reg);
            }
            PropKey::Private(name) => {
                let private = self.private_key(*name);
                self.mov(reg, private);
            }
        }
        reg
    }

    fn define_property(&mut self, object: Reg, key: &PropKey, value: &Expr) {
        if let Some(name) = self.static_key(key) {
            let reg = self.alloc();
            self.named_expr(value, name, reg);
            let ic = self.ic(name);
            self.emit_index(Op::DefineProp, object, reg, ic);
            return;
        }
        let key = self.key(key);
        let reg = self.expr_temp(value);
        if is_anonymous_function(value) {
            self.emit(Op::SetName, 0, reg, key, 0);
        }
        self.emit(Op::DefineIndex, 0, object, key, reg);
    }

    /// Defines a method, getter or setter on `object`.
    pub(super) fn define_method(
        &mut self,
        object: Reg,
        key: &PropKey,
        kind: MethodKind,
        function: &Function,
        flags: u8,
    ) {
        let key = self.key(key);
        let reg = self.alloc();
        self.closure(function, None, reg);
        if function.flags.uses_super || function.flags.uses_direct_eval {
            self.emit(Op::SetHome, 0, reg, object, 0);
        }
        let kind = match kind {
            MethodKind::Method => method_flag::METHOD,
            MethodKind::Get => method_flag::GETTER,
            MethodKind::Set => method_flag::SETTER,
        };
        self.emit(
            Op::DefineMethod,
            kind | flags | method_flag::SET_NAME,
            object,
            key,
            reg,
        );
    }

    // --- Generators -----------------------------------------------------------------

    /// After a `Yield` into `received`: if the generator was told to return,
    /// does so, running `finally` blocks on the way.
    fn return_if_told(&mut self, received: Reg) {
        let go_on = self.label();
        self.jump_short(Op::JStrictNeI, received + 1, resume::RETURN as u16, go_on);
        if self.is_async {
            self.emit(Op::Await, 0, received, received, 0);
        }
        self.leave_with(received);
        self.bind(go_on);
    }

    fn yield_(&mut self, arg: Option<&Expr>, delegate: bool, dst: Reg) {
        let at = self.position;
        if delegate {
            return self.yield_star(arg.expect("yield* has an operand"), dst);
        }
        let received = self.alloc_many(2);
        match arg {
            Some(e) => self.expr_to(e, received),
            None => self.special(received, UNDEFINED),
        }
        self.position = at;
        if self.is_async {
            self.emit(Op::Await, 0, received, received, 0);
        }
        self.emit(Op::Yield, 0, received, received, 0);
        self.return_if_told(received);
        self.mov(dst, received);
    }

    fn yield_star(&mut self, arg: &Expr, dst: Reg) {
        let at = self.position;
        let is_async = self.is_async;
        let iterator = self.alloc_many(3);
        let received = self.alloc_many(2);
        let result = self.alloc();
        self.expr_to(arg, result);
        self.position = at;
        // `IterResume` calls `next`, so an array needs a real iterator here.
        self.emit(
            Op::GetIterator,
            if is_async { 1 } else { 2 },
            iterator,
            result,
            0,
        );
        self.special(received, UNDEFINED);
        self.load_int(received + 1, resume::NEXT);

        let (again, done, missing) = (self.label_here(), self.label(), self.label());
        let (no_throw, finished) = (self.label(), self.label());
        self.emit(Op::IterResume, 0, result, iterator, received);
        // A missing method leaves the result empty, which is not undefined.
        let has_result = self.label();
        let probe = self.alloc();
        self.special(probe, EMPTY);
        self.jump_short(Op::JStrictEq, result, probe, missing);
        self.bind(has_result);
        if is_async {
            self.emit(Op::Await, 0, result, result, 0);
        }
        self.runtime(RuntimeFn::RequireObject, result, result, 1);
        // Done: the value goes to `probe`'s place, else the result is passed on.
        self.jump_short(Op::IterUnwrap, probe, result, done);
        if !is_async {
            // Do not look at the value of a result that is passed on.
            self.set_x(Op::IterUnwrap, 1);
        }
        if is_async {
            self.emit(Op::Yield, 1, received, probe, 0);
            // `AsyncGeneratorUnwrapYieldResumption`: the value of a return is
            // awaited first. If that fails, the inner iterator gets a throw.
            self.jump_short(Op::JStrictNeI, received + 1, resume::RETURN as u16, again);
            let start = self.code.len();
            self.emit(Op::Await, 0, received, received, 0);
            self.jump(again);
            self.handler(start, received);
            self.load_int(received + 1, resume::THROW);
        } else {
            // The inner result object goes out as it is; its value is not read.
            self.emit(Op::Yield, 3, received, result, 0);
        }
        self.jump(again);

        self.bind(missing);
        self.jump_short(Op::JStrictEqI, received + 1, resume::THROW as u16, no_throw);
        // No `return` method: return the received value.
        if is_async {
            self.emit(Op::Await, 0, received, received, 0);
        }
        self.leave_with(received);
        // No `throw` method: close the iterator, then complain.
        self.bind(no_throw);
        self.close_iterator(iterator, is_async);
        self.throw_error(
            ErrorType::Type,
            "The iterator does not provide a 'throw' method",
        );

        self.bind(done);
        self.jump_short(
            Op::JStrictNeI,
            received + 1,
            resume::RETURN as u16,
            finished,
        );
        self.leave_with(probe);
        self.bind(finished);
        self.mov(dst, probe);
    }
}

impl Fun<'_, '_> {
    /// Sets `x` of the last instruction with this opcode.
    fn set_x(&mut self, op: Op, x: u8) {
        let instr = self
            .code
            .iter_mut()
            .rev()
            .find(|i| i.op() == op)
            .expect("just emitted");
        instr.0 |= (x as u64) << 8;
    }
}

// ---------------------------------------------------------------------------
// Questions about expressions

pub(super) fn unparen(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    e
}

/// Whether the object of a member access may itself short-circuit the chain.
fn in_chain(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::PrivateMember { .. }
            | ExprKind::Call { .. }
    )
}

/// Whether `value` takes the name of what it is assigned to.
pub(super) fn is_anonymous_function(value: &Expr) -> bool {
    match &unparen(value).kind {
        ExprKind::Function(f) => f.name.is_none(),
        ExprKind::Class(c) => c.name.is_none(),
        _ => false,
    }
}

/// Whether compiling into a variable's own register is safe: the register is
/// written once, by the last instruction.
pub(super) fn writes_last(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null
        | ExprKind::Ident(_)
        | ExprKind::Binary { .. }
        | ExprKind::Call { .. }
        | ExprKind::New { .. }
        | ExprKind::Member { .. }
        | ExprKind::Index { .. }
        | ExprKind::Function(_)
        | ExprKind::Array(_)
        | ExprKind::Object(_)
        | ExprKind::Template(_) => true,
        ExprKind::Unary { op, .. } => *op != UnaryOp::Delete && *op != UnaryOp::Typeof,
        _ => false,
    }
}

/// Whether evaluating `e` may assign the register variable `name`. Gives up,
/// saying yes, after looking at `budget` nodes. Closures cannot: variables
/// they assign are not in registers.
fn may_assign(e: &Expr, name: Name, budget: &mut u32) -> bool {
    if *budget == 0 {
        return true;
    }
    *budget -= 1;
    let mut any = |e: &Expr| may_assign(e, name, budget);
    match &e.kind {
        ExprKind::Ident(_)
        | ExprKind::This
        | ExprKind::Null
        | ExprKind::Undefined
        | ExprKind::Bool(_)
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::BigInt(_)
        | ExprKind::RegExp { .. }
        | ExprKind::Function(_)
        | ExprKind::NewTarget
        | ExprKind::ImportMeta
        | ExprKind::SuperMember(_) => false,
        ExprKind::Member { object: e, .. }
        | ExprKind::PrivateMember { object: e, .. }
        | ExprKind::Unary { arg: e, .. }
        | ExprKind::Paren(e)
        | ExprKind::OptionalChain(e)
        | ExprKind::PrivateIn { right: e, .. } => any(e),
        ExprKind::Index {
            object: a,
            index: b,
            ..
        }
        | ExprKind::Binary {
            left: a, right: b, ..
        }
        | ExprKind::Logical {
            left: a, right: b, ..
        } => any(a) || any(b),
        ExprKind::Conditional {
            test,
            then,
            otherwise,
        } => any(test) || any(then) || any(otherwise),
        ExprKind::Call { callee, args, .. } | ExprKind::New { callee, args } => {
            any(callee)
                || args
                    .iter()
                    .any(|(Argument::Expr(e) | Argument::Spread(e))| any(e))
        }
        ExprKind::Template(t) => t.exprs.iter().any(any),
        ExprKind::Update { arg, .. } => match unparen(arg).kind {
            ExprKind::Ident(n) => n == name,
            _ => any(arg),
        },
        ExprKind::Assign { target, value, .. } => match target.kind {
            PatternKind::Ident(n) => n == name || any(value),
            _ => true,
        },
        ExprKind::AssignOp { target, value, .. } => match unparen(target).kind {
            ExprKind::Ident(n) => n == name || any(value),
            _ => any(target) || any(value),
        },
        _ => true,
    }
}

/// An integer literal that fits an instruction's 16-bit operand.
pub(super) fn small_int(e: &Expr) -> Option<i16> {
    let n = match &e.kind {
        ExprKind::Number(n) => *n,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            arg,
        } => match arg.kind {
            ExprKind::Number(n) if n != 0.0 => -n,
            _ => return None,
        },
        _ => return None,
    };
    let i = n as i16;
    (i as f64 == n && (i != 0 || n.is_sign_positive())).then_some(i)
}

fn constant_of(e: &Expr) -> Option<Constant> {
    Some(match &e.kind {
        ExprKind::Number(n) => Constant::Number(*n),
        ExprKind::String(s) => Constant::String(*s),
        ExprKind::Bool(b) => Constant::Bool(*b),
        ExprKind::Null => Constant::Null,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            arg,
        } => match arg.kind {
            ExprKind::Number(n) => Constant::Number(-n),
            _ => return None,
        },
        _ => return None,
    })
}

/// Whether text might spell an array index, which is no named property.
pub(super) fn is_index_like(text: &[u8]) -> bool {
    !text.is_empty() && text.len() <= 10 && text.iter().all(u8::is_ascii_digit)
}

fn binary_op(op: BinaryOp) -> Op {
    match op {
        BinaryOp::Add => Op::Add,
        BinaryOp::Sub => Op::Sub,
        BinaryOp::Mul => Op::Mul,
        BinaryOp::Div => Op::Div,
        BinaryOp::Rem => Op::Mod,
        BinaryOp::Exp => Op::Exp,
        BinaryOp::Shl => Op::Shl,
        BinaryOp::Shr => Op::Shr,
        BinaryOp::UShr => Op::UShr,
        BinaryOp::BitAnd => Op::BitAnd,
        BinaryOp::BitOr => Op::BitOr,
        BinaryOp::BitXor => Op::BitXor,
        BinaryOp::Eq => Op::Eq,
        BinaryOp::Ne => Op::Ne,
        BinaryOp::StrictEq => Op::StrictEq,
        BinaryOp::StrictNe => Op::StrictNe,
        BinaryOp::Lt => Op::Lt,
        BinaryOp::Le => Op::Le,
        BinaryOp::Gt => Op::Gt,
        BinaryOp::Ge => Op::Ge,
        BinaryOp::In => Op::In,
        BinaryOp::InstanceOf => Op::InstanceOf,
    }
}

fn immediate_op(op: BinaryOp) -> Option<Op> {
    Some(match op {
        BinaryOp::Add => Op::AddI,
        BinaryOp::Sub => Op::SubI,
        BinaryOp::Mul => Op::MulI,
        BinaryOp::BitAnd => Op::BitAndI,
        BinaryOp::BitOr => Op::BitOrI,
        BinaryOp::Shl => Op::ShlI,
        BinaryOp::Shr => Op::ShrI,
        BinaryOp::UShr => Op::UShrI,
        _ => return None,
    })
}

/// The jump taken when a comparison's truth is `when`, and its form with an
/// immediate operand.
fn compare_op(op: BinaryOp, when: bool) -> Option<(Op, Option<Op>)> {
    Some(match (op, when) {
        (BinaryOp::Lt, true) => (Op::JLt, Some(Op::JLtI)),
        (BinaryOp::Lt, false) => (Op::JNotLt, Some(Op::JNotLtI)),
        (BinaryOp::Le, true) => (Op::JLe, Some(Op::JLeI)),
        (BinaryOp::Le, false) => (Op::JNotLe, Some(Op::JNotLeI)),
        (BinaryOp::Gt, true) => (Op::JGt, Some(Op::JGtI)),
        (BinaryOp::Gt, false) => (Op::JNotGt, Some(Op::JNotGtI)),
        (BinaryOp::Ge, true) => (Op::JGe, Some(Op::JGeI)),
        (BinaryOp::Ge, false) => (Op::JNotGe, Some(Op::JNotGeI)),
        (BinaryOp::Eq, true) | (BinaryOp::Ne, false) => (Op::JEq, None),
        (BinaryOp::Eq, false) | (BinaryOp::Ne, true) => (Op::JNe, None),
        (BinaryOp::StrictEq, true) | (BinaryOp::StrictNe, false) => {
            (Op::JStrictEq, Some(Op::JStrictEqI))
        }
        (BinaryOp::StrictEq, false) | (BinaryOp::StrictNe, true) => {
            (Op::JStrictNe, Some(Op::JStrictNeI))
        }
        _ => return None,
    })
}
