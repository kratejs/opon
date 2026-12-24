//! Calls of array methods whose loop runs as bytecode, a copy made for one
//! callback (see `opon_vm::hosted`): the loop is built in place like any other
//! callee, and the callback into it. Also the instructions such loops need.

use super::build::*;
use super::bytecode::*;
use super::env::*;
use super::ir::*;
use opon_bytecode::isa::Instr;
use opon_vm::Value;
use opon_vm::cell::Kind;
use opon_vm::code::{Callees, Code};
use opon_vm::hosted::{Method, callback_code};
use opon_vm::native::{self, Found, layout as at};
use opon_vm::object::Internal;

impl Builder<'_> {
    /// The code that a function is known to have.
    pub fn known_code(&self, v: V) -> Option<Internal<Code>> {
        if let Some(f) = self.constant_value(v) {
            return callback_code(f);
        }
        let place = Place::Fixed(at::FUNCTION_CODE as u32);
        let code = self.env.facts.load(v, NO_VALUE, place)?;
        Internal::from_value(Value(self.constant_of(code)?))
    }

    /// The copy that the call at hand goes to, by what is known here or else
    /// by feedback.
    pub fn copy_for(&mut self, i: Instr) -> Option<Internal<Code>> {
        let failed = [Reason::Callee, Reason::Shape, Reason::Bounds]
            .iter()
            .any(|&r| self.failed(r));
        if failed || i.c() == 0 {
            return None;
        }
        let (callee, callback) = (self.reg(i.b()), self.reg(i.b() + 2));
        let native = match self.constant_value(callee) {
            Some(f) => Some(f.as_object().filter(|f| f.kind() == Kind::NativeFunction)?),
            None => None,
        };
        let callback = self.known_code(callback);
        if let (Some(f), Some(callback)) = (native, callback) {
            return self.rt.find_copy(Method::of(f)?, f, callback);
        }
        let Callees::Closures(copy) = Callees::read(self.code().instructions[self.pc + 1]) else {
            return None;
        };
        let host = copy.host()?;
        let fits = native.is_none_or(|f| f == host.native)
            && callback.is_none_or(|code| code == host.callback);
        fits.then_some(copy)
    }

    /// Calls a method that has a copy for its callback.
    pub fn call_hosted(&mut self, i: Instr, copy: Internal<Code>) -> Built {
        let host = copy.host().expect("the caller has looked");
        let Some(analysis) = self.inlinable(copy, false, None) else {
            self.call_out(i, None, false);
            return Ok(());
        };
        let makes_array = host.method.makes_array();
        let species = makes_array.then(|| self.rt.default_species()).flatten();
        if makes_array && species.is_none() {
            self.call_out(i, None, false);
            return Ok(());
        }
        let (window, argc) = (i.b(), i.c());
        let callee = self.reg(window);
        self.check_function(callee, host.native.into());
        let array = self.reg(window + 1);
        let array = self.check_ty(array, Ty::ARRAY, Reason::Shape);
        let callback = self.reg(window + 2);
        self.check_code(callback, host.callback, Reason::Callee);
        // The same as `Runtime::can_host`.
        let length = self.array_length(array);
        let (_, elements) = self.elements(array);
        let dense = self.compare_ints(Cc::Eq, length, elements);
        if self.constant_of(dense) != Some(1) {
            let state = Some(self.state(Reason::Bounds));
            self.effect(Op::Guard(true), &[dense], state);
        }
        if let Some(species) = species {
            self.check_species(array, &species);
        }
        let mut start = 0;
        let second = if argc > 1 {
            self.reg(window + 3)
        } else if matches!(host.method, Method::Reduce | Method::ReduceRight) {
            start = 1;
            let first = if host.method == Method::Reduce {
                self.int(0)
            } else {
                // Below zero for an empty array, which fails as any index does.
                let one = self.int(1);
                self.int_op(IntOp::Sub, length, one)
            };
            self.element(array, first)
        } else {
            self.known(Value::UNDEFINED)
        };
        // Nothing can fail from here on.
        let start = self.int(start);
        let mut params = vec![second, start, length];
        if host.method.makes_array() {
            let leaf = Leaf {
                address: Address::of3(native::hosted_list),
                name: "hosted_list",
                pure: false,
            };
            let method = self.int(host.method as i32);
            let list = self.add(Op::CallLeaf(leaf), &[method, length], Repr::Word, Ty::ARRAY);
            params.push(list);
        }
        for (k, v) in params.into_iter().enumerate() {
            self.set_reg(window + 3 + k, v);
        }
        self.inline_refs(copy);
        let result = i.a();
        if let Some(v) = self.inline(
            copy,
            analysis,
            window as Reg,
            0,
            Value::UNDEFINED,
            result as Reg,
        )? {
            self.set_reg(result, v);
        }
        Ok(())
    }

    /// Makes sure that `map` of this array makes a plain one.
    fn check_species(&mut self, array: V, [constructor, species]: &[Found; 2]) {
        let (shape, _) = self.rt.root_shapes();
        let id = self.use_shape(shape);
        self.check_shape(array, id);
        self.check_epoch();
        self.check_slot(constructor);
        // The epoch is about prototypes only, and this is none.
        let class = species.holder.expect("the constructor");
        let id = self.use_shape(class.shape(self.rt));
        let v = self.known(class.into());
        self.check_shape(v, id);
        self.check_slot(species);
    }
    /// Makes sure that a slot still holds what it does now. That its object has
    /// it has been checked.
    pub fn check_slot(&mut self, found: &Found) {
        let holder = found.holder.expect("named");
        let now = holder.slot(holder.shape(self.rt), found.slot);
        let v = self.read_found(NO_VALUE, found);
        if self.constant_value(v) != Some(now) {
            // Kept alive, so that nothing else gets its address.
            let known = self.known(now);
            let word = self.convert(v, Repr::Word);
            let state = Some(self.state(Reason::Callee));
            self.effect(Op::CheckWord(now.0), &[word], state);
            self.env.facts.rename(v, known);
        }
    }

    /// `k in array` for an index. Returns false, with nothing done, if it is
    /// something else.
    pub fn index_in(&mut self, i: Instr) -> bool {
        let (key, object) = (self.reg(i.b()), self.reg(i.c()));
        let fits = self.value_ty(key).is(Ty::INT) && self.value_ty(object).may(Ty::ARRAY);
        if !fits || self.failed(Reason::Shape) || self.failed(Reason::Epoch) {
            return false;
        }
        let array = self.check_ty(object, Ty::ARRAY, Reason::Shape);
        let index = self.convert(key, Repr::I32);
        if !self.failed(Reason::Bounds) {
            self.element(array, index);
            let there = self.known(Value::TRUE);
            self.set_reg(i.a(), there);
            return true;
        }
        if self.f.values[index as usize].range.0 < 0 {
            if self.failed(Reason::Type) {
                return false;
            }
            let zero = self.int(0);
            let positive = self.compare_ints(Cc::Ge, index, zero);
            let state = Some(self.state(Reason::Type));
            self.effect(Op::Guard(true), &[positive], state);
        }
        let (elements, len) = self.dense_elements(array);
        let inside = self.add(Op::Cmp(Cc::Ult), &[index, len], Repr::Bool, Ty::BOOL);
        let (inside, outside) = self.split(inside);
        self.enter(inside);
        let op = Op::LoadIndexed(Width::B8, 8, at::ELEMENTS_DATA as i32);
        let v = self.add(op, &[elements, index], Repr::Word, Ty::ALL);
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let there = self.add(Op::CmpWord(Cc::Ne), &[v, empty], Repr::Bool, Ty::BOOL);
        self.set_reg(i.a(), there);
        let inside = self.leave();
        self.enter(outside);
        let not = self.known(Value::FALSE);
        self.set_reg(i.a(), not);
        let outside = self.leave();
        self.merge(vec![inside, outside], next_pc(&self.code(), self.pc));
        true
    }

    /// Appends to an array that nothing else has seen, whose length is that of
    /// its elements.
    pub fn array_push(&mut self, i: Instr) {
        let (array, value) = (self.reg(i.a()), self.reg(i.b()));
        let array = self.check_ty(array, Ty::ARRAY, Reason::Shape);
        let leaf = Leaf {
            address: Address::of3(native::push_new),
            name: "push_new",
            pure: false,
        };
        if i.a() == i.b() {
            let hole = self.constant(Repr::Word, Value::EMPTY.0);
            self.effect(Op::CallLeaf(leaf), &[array, hole], None);
            return self.array_changed(array);
        }
        let word = self.convert(value, Repr::Word);
        let (elements, len) = self.elements(array);
        let cap = self.add(
            Op::Load(Width::B4, at::ELEMENTS_CAP as i32),
            &[elements],
            Repr::I32,
            Ty::INT,
        );
        let room = self.add(Op::Cmp(Cc::Ult), &[len, cap], Repr::Bool, Ty::BOOL);
        let (room, full) = self.split(room);
        self.enter(room);
        let op = Op::StoreIndexed(Width::B8, 8, at::ELEMENTS_DATA as i32);
        self.effect(op, &[elements, len, word], None);
        let one = self.int(1);
        let more = self.int_op(IntOp::Add, len, one);
        let op = Op::Store(Width::B4, at::ELEMENTS_LEN as i32);
        self.effect(op, &[elements, more], None);
        let op = Op::Store(Width::B4, at::ARRAY_LENGTH as i32);
        self.effect(op, &[array, more], None);
        self.wrote(elements, Place::Element);
        self.wrote(elements, Place::ElementsLen);
        self.wrote(array, Place::Length);
        let room = self.leave();
        self.enter(full);
        self.effect(Op::CallLeaf(leaf), &[array, word], None);
        self.array_changed(array);
        let full = self.leave();
        self.merge(vec![room, full], next_pc(&self.code(), self.pc));
    }
}
