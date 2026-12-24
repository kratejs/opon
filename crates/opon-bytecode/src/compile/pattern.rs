//! Destructuring.

use super::expr::Target;
use super::*;

impl Fun<'_, '_> {
    /// Assigns `src` to a pattern. With `declare`, the names in it are being
    /// declared; otherwise it is an assignment.
    pub(super) fn destructure(&mut self, pattern: &Pattern, src: Reg, declare: Option<VarKind>) {
        let mark = self.next;
        self.position = pattern.span.start;
        match &pattern.kind {
            PatternKind::Ident(name) => self.bind_name(*name, src, declare, pattern.span.start),
            PatternKind::Expr(e) => {
                let target = self.target(e);
                self.store(target, src);
            }
            PatternKind::Array { elements, rest } => {
                self.array_pattern(elements, rest.as_deref(), src, declare);
            }
            PatternKind::Object { props, rest } => {
                self.object_pattern(props, rest.as_deref(), src, declare);
            }
        }
        self.release(mark);
    }

    pub(super) fn bind_name(&mut self, name: Name, src: Reg, declare: Option<VarKind>, at: u32) {
        match declare {
            Some(VarKind::Var) | None => self.store_name(name, src, at),
            Some(_) => self.init_name(name, src),
        }
    }

    /// The parts of an element's target, which come before its value.
    fn early_target(&mut self, pattern: &Pattern, declare: Option<VarKind>) -> Option<Target> {
        match &pattern.kind {
            PatternKind::Expr(e) => Some(self.target(e)),
            PatternKind::Ident(name) if matches!(declare, None | Some(VarKind::Var)) => {
                let e = Expr {
                    kind: ExprKind::Ident(*name),
                    span: pattern.span,
                };
                Some(self.target(&e))
            }
            _ => None,
        }
    }

    /// Applies an element's default to `value` and assigns it.
    fn element(
        &mut self,
        element: &PatternElement,
        target: Option<Target>,
        value: Reg,
        declare: Option<VarKind>,
    ) {
        if let Some(default) = &element.default {
            let given = self.label();
            self.jump_if(Op::JNotUndefined, value, given);
            match element.target.kind {
                PatternKind::Ident(name) => self.named_expr(default, name, value),
                _ => self.expr_to(default, value),
            }
            self.bind(given);
        }
        self.position = element.target.span.start;
        match target {
            Some(target) => self.store(target, value),
            None => self.destructure(&element.target, value, declare),
        }
    }

    fn array_pattern(
        &mut self,
        elements: &[Option<PatternElement>],
        rest: Option<&Pattern>,
        src: Reg,
        declare: Option<VarKind>,
    ) {
        let iterator = self.alloc_many(3);
        self.emit(Op::GetIterator, 0, iterator, src, 0);
        let start = self.code.len();
        self.controls.push(Control::Iterator {
            base: iterator,
            is_async: false,
        });
        for item in elements {
            let mark = self.next;
            let target = item
                .as_ref()
                .and_then(|e| self.early_target(&e.target, declare));
            let value = self.alloc();
            self.next_or_undefined(iterator, value);
            if let Some(item) = item {
                self.element(item, target, value, declare);
            }
            self.release(mark);
        }
        if let Some(rest) = rest {
            let target = self.early_target(rest, declare);
            let (array, value) = (self.alloc(), self.alloc());
            self.emit(Op::NewArray, 0, array, 0, 0);
            let (again, end) = (self.label_here(), self.label());
            self.jump_short(Op::IterNext, value, iterator, end);
            self.emit(Op::ArrayPush, 0, array, value, 0);
            self.jump(again);
            self.bind(end);
            match target {
                Some(target) => self.store(target, array),
                None => self.destructure(rest, array, declare),
            }
        }
        self.controls.pop();
        self.close_on_throw(start, iterator, false);
        self.emit(Op::IterClose, 0, iterator, 0, 0);
    }

    fn next_or_undefined(&mut self, iterator: Reg, value: Reg) {
        let (done, end) = (self.label(), self.label());
        self.jump_short(Op::IterNext, value, iterator, done);
        self.jump(end);
        self.bind(done);
        self.special(value, UNDEFINED);
        self.bind(end);
    }

    fn object_pattern(
        &mut self,
        props: &[PatternProp],
        rest: Option<&Pattern>,
        src: Reg,
        declare: Option<VarKind>,
    ) {
        if props.is_empty() || rest.is_some() {
            self.runtime(RuntimeFn::RequireObjectCoercible, src, src, 1);
        }
        // With a rest element, the keys used are kept for it to leave out.
        let call = rest.map(|_| {
            let base = self.alloc_many(2 + props.len());
            self.mov(base + 1, src);
            base
        });
        for (i, prop) in props.iter().enumerate() {
            let mark = self.next;
            let name = self.static_key(&prop.key);
            let key = match (name, call) {
                (Some(name), Some(base)) => {
                    self.load_string(base + 2 + i as Reg, name);
                    0
                }
                (Some(_), None) => 0,
                (None, _) => {
                    // The source is checked before a computed key converts.
                    if matches!(prop.key, PropKey::Computed(_)) && i == 0 && rest.is_none() {
                        self.runtime(RuntimeFn::RequireObjectCoercible, src, src, 1);
                    }
                    let key = self.key(&prop.key);
                    if let Some(base) = call {
                        self.mov(base + 2 + i as Reg, key);
                    }
                    key
                }
            };
            let target = self.early_target(&prop.value.target, declare);
            self.position = prop.value.target.span.start;
            let value = self.alloc();
            match name {
                Some(name) => {
                    let ic = self.ic(name);
                    self.emit_index(Op::GetProp, value, src, ic);
                }
                None => {
                    self.emit(Op::GetIndex, 0, value, src, key);
                }
            }
            self.element(&prop.value, target, value, declare);
            self.release(mark);
        }
        if let (Some(rest), Some(base)) = (rest, call) {
            let target = self.early_target(rest, declare);
            self.emit(Op::NewObject, 0, base, props.len().min(1000) as u16, 0);
            self.runtime(RuntimeFn::CopyDataProperties, base, base, 2 + props.len());
            match target {
                Some(target) => self.store(target, base),
                None => self.destructure(rest, base, declare),
            }
        }
    }
}
