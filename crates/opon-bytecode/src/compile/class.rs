//! Classes.

use super::expr::is_anonymous_function;
use super::*;
use crate::isa::decorated;
use crate::scope::{decorations_name, is_decorated, key_name, part, private_name, storage_name};

impl Fun<'_, '_> {
    pub(super) fn class(&mut self, class: &Class, name: Option<Name>, dst: Reg) {
        let mark = self.next;
        let at = class.span.start;
        let decorations = is_decorated(class).then(|| {
            let all = self.alloc();
            self.runtime(RuntimeFn::NewDecorations, all, all, 0);
            if !class.decorators.is_empty() {
                self.decorators(all, &class.decorators);
                self.add_decorated(all, [None; 3], decorated::CLASS);
            }
            all
        });
        let opened = self.open_scope(class, part::MAIN);
        let outer_strict = std::mem::replace(&mut self.strict, true);
        let strict_from = self.code.len() as u32;
        let name = class.name.filter(|&n| n != known::star_default).or(name);

        // The constructor, its prototype object, and the scope.
        let ctor = self.alloc_many(3);
        let proto = ctor + 1;
        let parent = self.alloc();
        match &class.super_class {
            Some(e) => self.expr_to(e, parent),
            None => self.special(parent, EMPTY),
        }
        self.new_private_names(class);
        if let Some(all) = decorations {
            let name = decorations_name(self.c.names);
            self.init_name(name, all);
        }

        let has_private_methods = class.members.iter().any(|m| {
            let key = match &m.kind {
                ClassMemberKind::Method { key, .. } | ClassMemberKind::Accessor { key, .. } => key,
                _ => return false,
            };
            !m.is_static && matches!(key, PropKey::Private(_))
        });
        let has_fields = has_private_methods || self.c.tree.of(class, part::FIELDS).is_some();
        let index = self.constructor(class, name, has_fields);
        self.functions.push(index);
        let local = self.functions.len() - 1;
        let scope = self.scope_register();
        self.mov(ctor + 2, scope);
        self.position = at;
        self.emit_index(Op::NewClass, ctor, parent, local);
        self.emit(Op::SetHome, 0, ctor, proto, 0);

        for is_private in [false, true] {
            // Private static methods exist before any static field runs, and
            // that is the only order that can be observed.
            for (i, member) in class.members.iter().enumerate() {
                let private = matches!(
                    &member.kind,
                    ClassMemberKind::Method {
                        key: PropKey::Private(_),
                        ..
                    }
                );
                // Decorators are evaluated in the order of the text.
                if private != is_private && decorations.is_none()
                    || (is_private && decorations.is_some())
                {
                    continue;
                }
                // What is private and static has to be on what the decorators of
                // the class make of it.
                let waits =
                    !class.decorators.is_empty() && member.is_static && is_private_part(member);
                match decorations {
                    Some(all) if waits || !member.decorators.is_empty() => {
                        self.decorated_member(member, i, ctor, proto, all);
                    }
                    _ => self.member_definition(member, i, ctor, proto),
                }
            }
        }

        let context = self.eval_context.clone();
        if let Some(root) = self.c.tree.of(class, part::FIELDS) {
            let function = self.initializer(class, root, false, &context);
            let base = self.alloc_many(2);
            self.mov(base, ctor);
            self.closure_of(function, base + 1);
            self.emit(Op::SetHome, 0, base + 1, proto, 0);
            self.runtime(RuntimeFn::SetFieldInitializer, base, base, 2);
            self.release(base);
        }
        // What the class is from here on.
        let made = match decorations {
            None => ctor,
            Some(all) => {
                let base = self.alloc_many(3);
                self.mov(base, all);
                self.mov(base + 1, ctor);
                match name {
                    Some(name) => self.load_string(base + 2, name),
                    None => self.special(base + 2, UNDEFINED),
                }
                self.runtime(RuntimeFn::ApplyDecorators, base, base, 3);
                base
            }
        };
        if let Some(name) = class.name.filter(|&n| n != known::star_default) {
            self.init_name(name, made);
        }
        if let Some(root) = self.c.tree.of(class, part::STATICS) {
            let function = self.initializer(class, root, true, &context);
            let base = self.alloc_many(2);
            self.closure_of(function, base);
            self.emit(Op::SetHome, 0, base, ctor, 0);
            self.mov(base + 1, made);
            self.emit(Op::Call, 0, base, base, 0);
            self.code.push(Instr::extra(0));
            self.release(base);
        }
        if let Some(all) = decorations
            && !class.decorators.is_empty()
        {
            self.finish_decorated(all, made, -1 - decorated::OF_CLASS);
        }
        self.strict = outer_strict;
        if !outer_strict {
            self.strict_parts
                .push((strict_from, self.code.len() as u32));
        }
        self.mov(dst, made);
        self.close_scope(opened);
        self.release(mark);
    }

    fn new_private_names(&mut self, class: &Class) {
        let mut done: Vec<Name> = Vec::new();
        for (i, member) in class.members.iter().enumerate() {
            use ClassMemberKind::*;
            if let Accessor { .. } = &member.kind {
                let storage = storage_name(self.c.names, i);
                self.new_private_name(storage, storage);
            }
            let (Method { key, .. } | Field { key, .. } | Accessor { key, .. }) = &member.kind
            else {
                continue;
            };
            // A getter and a setter share a name.
            if let PropKey::Private(name) = key
                && !done.contains(name)
            {
                done.push(*name);
                let variable = private_name(self.c.names, *name);
                self.new_private_name(variable, *name);
            }
        }
    }

    fn new_private_name(&mut self, variable: Name, description: Name) {
        let reg = self.alloc();
        self.load_string(reg, description);
        self.runtime(RuntimeFn::NewPrivateName, reg, reg, 1);
        self.init_name(variable, reg);
        self.release(reg);
    }

    /// Defines a method, or evaluates the computed key of a field.
    fn member_definition(&mut self, member: &ClassMember, i: usize, ctor: Reg, proto: Reg) {
        let mark = self.next;
        self.position = member.span.start;
        let target = if member.is_static { ctor } else { proto };
        match &member.kind {
            ClassMemberKind::Method {
                key: PropKey::Private(name),
                kind,
                function,
            } => {
                let base = self.alloc_many(4);
                self.mov(base, ctor);
                let key = self.private_key(*name);
                self.mov(base + 1, key);
                self.closure(function, None, base + 2);
                self.emit(Op::SetHome, 0, base + 2, target, 0);
                let kind = match kind {
                    MethodKind::Method => method_flag::METHOD,
                    MethodKind::Get => method_flag::GETTER,
                    MethodKind::Set => method_flag::SETTER,
                };
                self.emit(Op::SetName, kind, base + 2, base + 1, 0);
                if member.is_static {
                    self.emit_private(Op::DefinePrivate, kind, ctor, base + 1, base + 2);
                } else {
                    self.load_int(base + 3, kind as i32);
                    self.runtime(RuntimeFn::AddPrivateMethod, base, base, 4);
                }
            }
            ClassMemberKind::Method {
                key,
                kind,
                function,
            } => {
                if member.is_static && matches!(key, PropKey::Computed(_)) {
                    // The key must not turn out to be "prototype"; defining a
                    // non-configurable property fails with the right error.
                }
                self.define_method(target, key, *kind, function, 0);
            }
            ClassMemberKind::Field {
                key: PropKey::Computed(e),
                ..
            }
            | ClassMemberKind::Accessor {
                key: PropKey::Computed(e),
                ..
            } => {
                let key = self.expr_temp(e);
                self.emit(Op::ToKey, 0, key, key, key);
                if member.is_static {
                    self.runtime(RuntimeFn::CheckStaticKey, key, key, 1);
                }
                let name = key_name(self.c.names, i);
                self.init_name(name, key);
                if matches!(member.kind, ClassMemberKind::Accessor { .. }) {
                    self.auto_accessor(target, ctor, key, i, member.is_static);
                }
            }
            ClassMemberKind::Accessor { key, .. } => {
                let key = self.key(key);
                self.auto_accessor(target, ctor, key, i, member.is_static);
            }
            ClassMemberKind::Field { .. } | ClassMemberKind::StaticBlock(_) => {}
        }
        self.release(mark);
    }

    /// Evaluates decorators, for the element that comes next.
    fn decorators(&mut self, all: Reg, list: &[Expr]) {
        for decorator in list {
            let base = self.alloc_many(3);
            self.mov(base, all);
            self.callee(decorator, base + 1, None);
            self.position = decorator.span.start;
            self.runtime(RuntimeFn::AddDecorator, base, base, 3);
            self.release(base);
        }
    }

    /// `parts` are the target, the key and the value.
    fn add_decorated(&mut self, all: Reg, parts: [Option<Reg>; 3], what: i32) {
        let base = self.alloc_many(5);
        self.mov(base, all);
        for (i, part) in parts.into_iter().enumerate() {
            match part {
                Some(reg) => self.mov(base + 1 + i as Reg, reg),
                None => self.special(base + 1 + i as Reg, UNDEFINED),
            }
        }
        self.load_int(base + 4, what);
        self.runtime(RuntimeFn::AddDecorated, base, base, 5);
        self.release(base);
    }

    /// Runs what `addInitializer` was given for `which`.
    fn finish_decorated(&mut self, all: Reg, this: Reg, which: i32) {
        let base = self.alloc_many(3);
        self.mov(base, all);
        self.mov(base + 1, this);
        self.load_int(base + 2, which);
        self.runtime(RuntimeFn::FinishDecorated, base, base, 3);
        self.release(base);
    }

    /// As `member_definition`, with the decorators' record in `all`.
    fn decorated_member(
        &mut self,
        member: &ClassMember,
        i: usize,
        ctor: Reg,
        proto: Reg,
        all: Reg,
    ) {
        let mark = self.next;
        self.position = member.span.start;
        self.decorators(all, &member.decorators);
        let target = if member.is_static { ctor } else { proto };
        let (key, value, kind) = match &member.kind {
            ClassMemberKind::Method {
                key,
                kind,
                function,
            } => {
                let key = self.key(key);
                let value = self.alloc();
                self.closure(function, None, value);
                if function.flags.uses_super || function.flags.uses_direct_eval {
                    self.emit(Op::SetHome, 0, value, target, 0);
                }
                let kind = match kind {
                    MethodKind::Method => decorated::METHOD,
                    MethodKind::Get => decorated::GETTER,
                    MethodKind::Set => decorated::SETTER,
                };
                (key, Some(value), kind)
            }
            ClassMemberKind::Field { key, .. } | ClassMemberKind::Accessor { key, .. } => {
                let reg = self.key(key);
                if let PropKey::Computed(_) = key {
                    if member.is_static {
                        self.runtime(RuntimeFn::CheckStaticKey, reg, reg, 1);
                    }
                    let name = key_name(self.c.names, i);
                    self.init_name(name, reg);
                }
                if let ClassMemberKind::Field { .. } = member.kind {
                    (reg, None, decorated::FIELD)
                } else {
                    let storage = storage_name(self.c.names, i);
                    let value = self.alloc();
                    self.load_name(storage, value, u32::MAX);
                    (reg, Some(value), decorated::ACCESSOR)
                }
            }
            ClassMemberKind::StaticBlock(_) => unreachable!("the parser refuses them"),
        };
        let is_static = if member.is_static {
            decorated::STATIC
        } else {
            0
        };
        let what = kind | is_static | (i as i32) << decorated::INDEX_SHIFT;
        self.add_decorated(all, [Some(target), Some(key), value], what);
        self.release(mark);
    }

    fn auto_accessor(&mut self, target: Reg, ctor: Reg, key: Reg, i: usize, is_static: bool) {
        let base = self.alloc_many(5);
        self.mov(base, target);
        self.mov(base + 1, key);
        let storage = storage_name(self.c.names, i);
        self.load_name(storage, base + 2, u32::MAX);
        self.mov(base + 3, ctor);
        self.special(base + 4, if is_static { TRUE } else { FALSE });
        self.runtime(RuntimeFn::DefineAutoAccessor, base, base, 5);
    }

    fn constructor(&mut self, class: &Class, name: Option<Name>, has_fields: bool) -> u32 {
        let context = self.eval_context.clone();
        let source = (class.span.start, class.span.end);
        let derived = class.super_class.is_some();
        let compiled = match &class.constructor {
            Some(f) => {
                let outer = std::mem::replace(&mut self.c.class_has_fields, has_fields);
                let index = self.c.class_constructor(f, name, &context, source);
                self.c.class_has_fields = outer;
                index
            }
            None => {
                // Nothing in a default constructor names a variable, so it
                // needs no scope of its own.
                let scope = self.scope;
                let kind = if derived {
                    FnKind::DerivedConstructor
                } else {
                    FnKind::ClassConstructor
                };
                self.c.synthetic(scope, kind, name, source, &context, |f| {
                    f.has_fields = has_fields;
                    if derived {
                        f.default_derived_constructor();
                    } else {
                        f.initialize_fields();
                    }
                })
            }
        };
        compiled.unwrap_or_else(|error| {
            self.error.get_or_insert(error);
            0
        })
    }

    /// `constructor(...args) { super(...args); }`, except that it does not
    /// use the array iterator.
    fn default_derived_constructor(&mut self) {
        let base = self.alloc_many(3);
        // First, so that calls of this can be built in place; see `takes_rest`
        // in `opon-jit`.
        self.emit(Op::LoadRest, 0, base + 2, 0, 0);
        self.emit(Op::LoadCallee, 0, base, 0, 0);
        self.emit(Op::LoadSuperConstructor, 0, base, base, 0);
        self.emit(Op::LoadNewTarget, 0, base + 1, 0, 0);
        self.emit(Op::SuperCall, 1, base, base, 0);
        if self.has_fields {
            self.emit(Op::LoadCallee, 0, base + 1, 0, 0);
            self.mov(base + 2, base);
            self.run_field_initializer(base + 1);
        }
        self.emit(Op::Ret, 0, base, 0, 0);
    }

    /// The function that runs field initialisers, or static ones and static
    /// blocks, in order.
    fn initializer(
        &mut self,
        class: &Class,
        root: ScopeId,
        is_static: bool,
        context: &EvalSite,
    ) -> u32 {
        let source = (class.span.start, class.span.end);
        let context = EvalSite {
            in_class_field_init: true,
            ..context.clone()
        };
        let index = self
            .c
            .synthetic(root, FnKind::Method, None, source, &context, |f| {
                f.place_variables(root, &[]);
                f.initializer_variables(root);
                let this = f.alloc();
                f.emit(Op::LoadThis, 0, this, 0, 0);
                let is_method = |m: &ClassMember| matches!(m.kind, ClassMemberKind::Method { .. });
                let is_one = |m: &ClassMember| m.is_static == is_static && !m.decorators.is_empty();
                if class.members.iter().any(|m| is_method(m) && is_one(m)) {
                    let all = f.decorations();
                    let of = match is_static {
                        true => decorated::OF_STATICS,
                        false => decorated::OF_INSTANCES,
                    };
                    f.finish_decorated(all, this, -1 - of);
                    f.release(all);
                }
                for (i, member) in class.members.iter().enumerate() {
                    if member.is_static == is_static {
                        let mark = f.next;
                        f.position = member.span.start;
                        f.field(member, i, this);
                        f.release(mark);
                    }
                }
            });
        index.unwrap_or_else(|error| {
            self.error.get_or_insert(error);
            0
        })
    }

    fn initializer_variables(&mut self, root: ScopeId) {
        let hidden = self.c.tree.hidden;
        for var in self.scope_data(root).vars.clone() {
            let op = match var.name {
                known::this => Op::LoadThis,
                name if name == hidden.home => Op::LoadHome,
                name if name == hidden.callee => Op::LoadCallee,
                _ => continue, // `new.target` is undefined here
            };
            let reg = self.alloc();
            self.emit(op, 0, reg, 0, 0);
            self.init_name(var.name, reg);
            self.release(reg);
        }
    }

    fn decorations(&mut self) -> Reg {
        let reg = self.alloc();
        let name = decorations_name(self.c.names);
        self.load_name(name, reg, u32::MAX);
        reg
    }

    fn field(&mut self, member: &ClassMember, i: usize, this: Reg) {
        let is_decorated = !member.decorators.is_empty();
        self.field_definition(member, i, this, is_decorated);
        if is_decorated && !matches!(member.kind, ClassMemberKind::Method { .. }) {
            let all = self.decorations();
            self.finish_decorated(all, this, i as i32);
        }
    }

    /// Lets the decorators of a field change its initial value.
    fn init_decorated(&mut self, this: Reg, value: Reg, i: usize) {
        let base = self.decorations();
        self.alloc_many(3);
        self.mov(base + 1, this);
        self.mov(base + 2, value);
        self.load_int(base + 3, i as i32);
        self.runtime(RuntimeFn::InitDecorated, value, base, 4);
        self.release(base);
    }

    fn field_definition(&mut self, member: &ClassMember, i: usize, this: Reg, is_decorated: bool) {
        let (key, init) = match &member.kind {
            ClassMemberKind::Method { .. } => return,
            ClassMemberKind::StaticBlock(f) => {
                let opened = self.open_scope(&**f, part::MAIN);
                self.hoist_functions(&f.body);
                self.stmts(&f.body);
                self.close_scope(opened);
                return;
            }
            ClassMemberKind::Field { key, init } | ClassMemberKind::Accessor { key, init } => {
                (key, init)
            }
        };
        let init = init.as_ref().map(|f| match &f.body[..] {
            [
                Stmt {
                    kind: StmtKind::Return(Some(e)),
                    ..
                },
            ] => e,
            _ => unreachable!("a field initialiser returns an expression"),
        });
        let is_accessor = matches!(member.kind, ClassMemberKind::Accessor { .. });
        let value = self.alloc();
        let static_name = self.static_key(key);
        match init {
            None => self.special(value, UNDEFINED),
            Some(e) => match static_name {
                Some(name) => self.named_expr(e, name, value),
                None => self.expr_to(e, value),
            },
        }
        if let Some(name) = static_name
            && !is_accessor
        {
            if is_decorated {
                self.init_decorated(this, value, i);
            }
            let ic = self.ic(name);
            self.emit_index(Op::DefineProp, this, value, ic);
            return;
        }
        let key_reg = match key {
            PropKey::Computed(_) => {
                let reg = self.alloc();
                let name = key_name(self.c.names, i);
                self.load_name(name, reg, u32::MAX);
                reg
            }
            _ => self.key(key),
        };
        if static_name.is_none() && init.is_some_and(is_anonymous_function) {
            self.emit(Op::SetName, 0, value, key_reg, 0);
        }
        if is_decorated {
            self.init_decorated(this, value, i);
        }
        if is_accessor {
            let storage = storage_name(self.c.names, i);
            self.load_name(storage, key_reg, u32::MAX);
            self.emit_private(Op::DefinePrivate, method_flag::FIELD, this, key_reg, value);
        } else if matches!(key, PropKey::Private(_)) {
            self.emit_private(Op::DefinePrivate, method_flag::FIELD, this, key_reg, value);
        } else {
            self.emit(Op::DefineIndex, 0, this, key_reg, value);
        }
    }
}

/// Whether a member is a private method or accessor.
fn is_private_part(member: &ClassMember) -> bool {
    matches!(
        &member.kind,
        ClassMemberKind::Method {
            key: PropKey::Private(_),
            ..
        } | ClassMemberKind::Accessor {
            key: PropKey::Private(_),
            ..
        }
    )
}
