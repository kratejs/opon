//! What each bytecode instruction becomes: arithmetic, tests, jumps and moves.
//! Properties and variables are in `access`, calls in `calls`.

use super::build::*;
use super::bytecode::*;
use super::env::Place;
use super::ir::*;
use opon_bytecode::isa::{Instr, Op as Bc, RuntimeFn, method_flag, seen};
use opon_vm::Value;
use opon_vm::native;
use opon_vm::shape::{Shape, attr};

/// Doubles are exact integers up to here.
const EXACT: f64 = 9007199254740992.0;

/// An operand of arithmetic was no int32. It may still be a number, unlike when
/// `Reason::Type` is given.
const NO_INT: Reason = Reason::Shape;

impl Builder<'_> {
    /// Builds the instruction at `pc`. Jumps add their edge to `out`.
    pub fn instruction(&mut self, out: &mut Vec<(usize, Edge)>) -> Built {
        let code = self.code();
        let i = code.instructions[self.pc];
        let (a, b, c) = (i.a(), i.b(), i.c());
        match i.op() {
            Bc::Mov => {
                let v = self.reg(b);
                self.set_reg(a, v);
            }
            Bc::LoadInt => {
                let v = self.int(i.imm());
                self.set_reg(a, v);
            }
            Bc::LoadConst => {
                let v = self.known(code.constants[i.imm() as usize]);
                self.set_reg(a, v);
            }
            Bc::LoadSpecial => {
                let v = self.known(Value(i.imm() as u64));
                (0..=i.x() as usize).for_each(|k| self.set_reg(a + k, v));
            }
            Bc::LoadThis => {
                let s = self.slot_of(0) - 1;
                let v = self.read(s);
                self.set_reg(a, v);
            }
            Bc::CoerceThis => self.coerce_this(),
            Bc::LoadCallee => {
                let s = self.slot_of(0) - 2;
                let v = self.read(s);
                self.set_reg(a, v);
            }
            Bc::LoadScope => self.load_scope(a),

            Bc::Add | Bc::AddI => self.add_op(i),
            Bc::Sub | Bc::SubI | Bc::Mul | Bc::MulI | Bc::Div | Bc::Mod | Bc::Exp => {
                let (x, y) = self.operands(i);
                self.arithmetic(i, x, y);
            }
            Bc::Inc | Bc::Dec => {
                let x = self.reg(b);
                let one = self.int(1);
                self.arithmetic(i, x, one);
            }
            Bc::Neg => self.negate(i),
            Bc::BitAnd | Bc::BitAndI => self.bitwise(i, IntOp::And),
            Bc::BitOr | Bc::BitOrI => self.bitwise(i, IntOp::Or),
            Bc::BitXor => self.bitwise(i, IntOp::Xor),
            Bc::Shl | Bc::ShlI => self.bitwise(i, IntOp::Shl),
            Bc::Shr | Bc::ShrI => self.bitwise(i, IntOp::Sar),
            Bc::UShr | Bc::UShrI => self.bitwise(i, IntOp::Shr),
            Bc::BitNot => {
                let x = self.reg(b);
                if let Some(x) = self.int32_of(x, i.x()) {
                    let ones = self.int(-1);
                    let v = self.int_op(IntOp::Xor, x, ones);
                    self.set_reg(a, v);
                }
            }
            Bc::ToNumber | Bc::ToNumeric => {
                let v = self.reg(b);
                if self.value_ty(v).is(Ty::NUMBER) {
                    self.set_reg(a, v);
                } else if self.failed(Reason::Type) || !self.value_ty(v).may(Ty::NUMBER) {
                    self.by_step();
                } else {
                    let v = self.check_ty(v, Ty::NUMBER, Reason::Type);
                    self.set_reg(a, v);
                }
            }

            Bc::ToKey => self.property_key(i),
            Bc::ToString => {
                let v = self.reg(b);
                let primitive = Ty(Ty::ANY.0 & !(Ty::OBJECT.0 | Ty::OTHER_CELL.0));
                if !self.value_ty(v).is(primitive) && self.failed(Reason::Type) {
                    self.by_helper(Address::of2(native::operate), "operate");
                } else {
                    // `Concat` converts primitives.
                    let v = self.check_ty(v, primitive, Reason::Type);
                    self.set_reg(a, v);
                }
            }
            Bc::Runtime
                if self.field_initializer(i)
                    || self.copy_properties(i)
                    || self.regexp_literal(i) => {}
            Bc::In if self.index_in(i) => {}
            Bc::In if self.key_in(i) => {}
            Bc::InstanceOf if self.instance_of(i) => {}
            Bc::In | Bc::InstanceOf => self.ask(i),
            Bc::ArrayPush => self.array_push(i),
            Bc::Concat if self.concat_parts(i) => {}
            Bc::Runtime | Bc::Concat | Bc::ToObject | Bc::LoadArguments => {
                self.by_helper(Address::of2(native::operate), "operate");
            }
            Bc::LoadRest => {
                if !self.load_rest(i) {
                    self.by_helper(Address::of2(native::operate), "operate");
                }
            }

            Bc::Typeof => {
                let v = self.reg(b);
                let v = self.convert(v, Repr::Word);
                let leaf = Leaf {
                    address: Address::of2(native::type_of),
                    name: "type_of",
                    pure: false,
                };
                let v = self.add(Op::PureLeaf(leaf), &[v], Repr::Word, Ty::STRING);
                self.set_reg(a, v);
            }
            Bc::Not => {
                let v = self.reg(b);
                let v = self.truth(v);
                let v = self.not(v);
                self.set_reg(a, v);
            }
            Bc::StrictEq | Bc::StrictNe => {
                let (x, y) = (self.reg(b), self.reg(c));
                let v = self.strict_equal(x, y);
                let v = if i.op() == Bc::StrictNe {
                    self.not(v)
                } else {
                    v
                };
                self.set_reg(a, v);
            }
            Bc::Lt | Bc::Le | Bc::Gt | Bc::Ge | Bc::Eq | Bc::Ne => {
                let (x, y) = (self.reg(b), self.reg(c));
                match self.comparison(i.op(), i.x(), x, y) {
                    Some(v) => self.set_reg(a, v),
                    None if self.cur.is_some() => self.by_step(),
                    None => {}
                }
            }

            Bc::Jmp => {
                let analysis = self.contexts[self.context as usize].analysis.clone();
                let target = jump_target(i, self.pc).expect("a jump");
                let edge = self.leave();
                out.push((analysis.block_at[target], edge));
            }
            Bc::JTrue | Bc::JFalse => {
                let v = self.reg(a);
                let v = self.truth(v);
                self.jump(i, v, i.op() == Bc::JTrue, out);
            }
            Bc::JNullish | Bc::JNotNullish => {
                let v = self.reg(a);
                let v = self.is_ty(v, Ty::NULLISH);
                self.jump(i, v, i.op() == Bc::JNullish, out);
            }
            Bc::JUndefined | Bc::JNotUndefined => {
                let v = self.reg(a);
                let v = self.is_ty(v, Ty::UNDEFINED);
                self.jump(i, v, i.op() == Bc::JUndefined, out);
            }
            Bc::JStrictEq | Bc::JStrictNe | Bc::JStrictEqI | Bc::JStrictNeI => {
                let x = self.reg(a);
                let y = if matches!(i.op(), Bc::JStrictEqI | Bc::JStrictNeI) {
                    self.int(i.b_signed())
                } else {
                    self.reg(b)
                };
                let v = match self.case_of_switch(i, x, y) {
                    Some(v) => v,
                    None => self.strict_equal(x, y),
                };
                self.jump(i, v, matches!(i.op(), Bc::JStrictEq | Bc::JStrictEqI), out);
            }
            op if (Bc::JLt as u8..=Bc::JNotGeI as u8).contains(&(op as u8)) => {
                self.compare_and_jump(i, out);
            }
            Bc::Switch => self.switch(i, out),

            Bc::GetScoped | Bc::GetScopedCheck => self.get_scoped(i),
            Bc::PutScoped => self.put_scoped(i),
            Bc::ScopeUp => {
                let v = self.reg(b);
                let v = self.scope_up(v, c);
                self.set_reg(a, v);
            }
            Bc::CheckInit | Bc::CheckThis => {
                let v = self.reg(a);
                self.check_ty(v, Ty::ANY, Reason::Type);
            }
            Bc::GetProp if self.inline_getter(i)? => {}
            Bc::GetProp | Bc::GetMethod => self.get_property(i),
            Bc::PutProp if self.inline_setter(i)? => {}
            Bc::PutProp => self.put_property(i),
            Bc::DefineProp => self.define_property(i),
            Bc::GetGlobal => self.get_global(i),
            Bc::PutGlobal => self.put_global(i),
            Bc::GetIndex => self.get_index(i),
            Bc::GetPrivate => self.get_private(i),
            Bc::PutPrivate | Bc::DefinePrivate => self.put_private(i),
            Bc::PutIndex => self.put_index(i),

            Bc::NewObject => self.new_object(i),
            Bc::NewObjectLiteral => self.new_literal(i),
            Bc::NewArray => self.new_array(i),
            Bc::CopyArray => self.copy_array(i),
            Bc::NewClosure => self.new_closure(i),
            Bc::NewScope => self.new_scope(i),
            Bc::CopyScope => self.copy_scope(i),

            Bc::Call => self.call(i)?,
            Bc::CallSpread if i.x() == 0 => self.call_spread(i)?,
            Bc::ArraySpread => self.array_spread(i),
            Bc::New => self.construct(i)?,
            Bc::TailCall => self.tail_call(i)?,
            Bc::SuperCall => self.super_call(i)?,
            Bc::GetSuper => self.get_super(i),
            Bc::LoadNewTarget => self.load_new_target(i),
            Bc::LoadSuperConstructor => self.load_super_constructor(i),
            Bc::LoadHome => self.load_home(i),
            Bc::CheckThisUnset => {
                let v = self.reg(a);
                if self.constant_value(v) != Some(Value::EMPTY) {
                    self.by_step();
                }
            }
            Bc::Ret => {
                let v = self.reg(a);
                self.ret(v)?;
            }
            Bc::RetUndefined => {
                let v = self.known(Value::UNDEFINED);
                self.ret(v)?;
            }
            Bc::Throw if let Some((next, caught)) = caught_at(&code, self.pc) => {
                // Nobody but the handler sees the exception.
                let v = self.reg(a);
                self.set_reg(caught as usize, v);
                let analysis = self.contexts[self.context as usize].analysis.clone();
                let edge = self.leave();
                out.push((analysis.block_at[next], edge));
            }
            Bc::Throw | Bc::ThrowError => {
                self.by_step();
                let block = self.cur.take().expect("reachable");
                self.f.blocks[block as usize].cold = true;
                self.f.blocks[block as usize].term = Term::Stop;
            }
            Bc::Debugger => {}
            // These end or suspend the activation, or look at registers in
            // ways not worth following.
            Bc::Yield if self.is_resumed() => self.yield_in_place(i),
            Bc::InitialYield | Bc::Yield | Bc::Await | Bc::CallEval | Bc::Catch => {
                self.leave_for_good()?;
            }
            Bc::GetIterator => self.get_iterator(i),
            Bc::IterNext | Bc::ForInNext => self.iterate(i, out)?,
            Bc::IterClose => {
                let next = self.reg(a + 1);
                if self.constant_value(next) == Some(Value::EMPTY) {
                    // An array: there is nothing to close.
                    let v = self.known(Value::UNDEFINED);
                    self.set_reg(a, v);
                } else {
                    self.by_step();
                }
            }
            Bc::IterDone => {
                let v = self.known(Value::UNDEFINED);
                self.set_reg(a, v);
            }
            op if op.jumps_by_c() || op.jumps_by_imm() => self.leave_for_good()?,
            _ => {
                let registers = operands(&code, self.pc, &mut |_, _| {});
                if !registers {
                    return self.leave_for_good();
                }
                self.by_step();
            }
        }
        Ok(())
    }

    /// Goes on in baseline code, for something this tier does not do. If that
    /// is on the way of every call, compiling is pointless.
    pub fn leave_for_good(&mut self) -> Built {
        if self.context != 0 {
            return Err(Refusal::Inlined(self.code()));
        }
        self.exit(Reason::Unsupported);
        Ok(())
    }

    // --- Arithmetic --------------------------------------------------------------------

    /// The operands of a binary operation, the second one maybe immediate.
    fn operands(&mut self, i: Instr) -> (V, V) {
        let immediate = matches!(
            i.op(),
            Bc::AddI
                | Bc::SubI
                | Bc::MulI
                | Bc::BitAndI
                | Bc::BitOrI
                | Bc::ShlI
                | Bc::ShrI
                | Bc::UShrI
        );
        let x = self.reg(i.b());
        let y = if immediate {
            self.int(i.c_signed())
        } else {
            self.reg(i.c())
        };
        (x, y)
    }

    pub fn range(&self, v: V) -> (i32, i32) {
        self.f.values[v as usize].range
    }
    pub fn int_op(&mut self, op: IntOp, x: V, y: V) -> V {
        if let (Some(x), Some(y)) = (self.constant_of(x), self.constant_of(y)) {
            return self.int(eval_int(op, x as i32, y as i32));
        }
        let range = int_range(op, self.range(x), self.range(y));
        // Things that change nothing.
        let same = match (op, self.constant_of(y).map(|y| y as i32)) {
            (IntOp::Or | IntOp::Xor | IntOp::Add | IntOp::Sub, Some(0)) => true,
            (IntOp::Shl | IntOp::Sar | IntOp::Shr, Some(n)) => n & 31 == 0,
            (IntOp::Mul, Some(1)) | (IntOp::And, Some(-1)) => true,
            (IntOp::And, Some(mask)) if mask >= 0 && (mask as u32 + 1).is_power_of_two() => {
                self.range(x).0 >= 0 && self.range(x).1 <= mask
            }
            _ => false,
        };
        if same {
            return x;
        }
        let v = self.add(Op::Int(op), &[x, y], Repr::I32, Ty::INT);
        self.f.values[v as usize].range = range;
        v
    }

    /// An int as an unsigned comparison would see it is not below zero.
    fn guard(&mut self, condition: V, reason: Reason) {
        match self.constant_of(condition) {
            Some(1) => {}
            _ => {
                let state = Some(self.state(reason));
                self.effect(Op::Guard(true), &[condition], state);
            }
        }
    }

    pub fn compare_ints(&mut self, cc: Cc, x: V, y: V) -> V {
        let (rx, ry) = (self.range(x), self.range(y));
        let decided = match cc {
            Cc::Lt if rx.1 < ry.0 => Some(true),
            Cc::Lt if rx.0 >= ry.1 => Some(false),
            Cc::Le if rx.1 <= ry.0 => Some(true),
            Cc::Le if rx.0 > ry.1 => Some(false),
            Cc::Gt if rx.0 > ry.1 => Some(true),
            Cc::Gt if rx.1 <= ry.0 => Some(false),
            Cc::Ge if rx.0 >= ry.1 => Some(true),
            Cc::Ge if rx.1 < ry.0 => Some(false),
            Cc::Eq | Cc::Ne if rx.1 < ry.0 || rx.0 > ry.1 => Some(cc == Cc::Ne),
            Cc::Eq | Cc::Ne if rx.0 == rx.1 && rx == ry => Some(cc == Cc::Eq),
            _ => None,
        };
        match decided {
            Some(holds) => self.constant(Repr::Bool, holds as u64),
            None => self.add(Op::Cmp(cc), &[x, y], Repr::Bool, Ty::BOOL),
        }
    }

    fn add_op(&mut self, i: Instr) {
        let (x, y) = self.operands(i);
        let (tx, ty) = (self.value_ty(x), self.value_ty(y));
        let numeric = tx.is(Ty::NUMBER) && ty.is(Ty::NUMBER);
        if numeric || i.x() & (seen::STRING | seen::OTHER) == 0 && !self.failed(Reason::Type) {
            return self.arithmetic(i, x, y);
        }
        let strings = tx.is(Ty::STRING) && ty.is(Ty::STRING)
            || i.x() & !seen::STRING == 0 && !self.failed(Reason::Type);
        if strings {
            let x = self.check_ty(x, Ty::STRING, Reason::Type);
            let y = self.check_ty(y, Ty::STRING, Reason::Type);
            return self.concat(i.a(), x, y);
        }
        // A string and an int are seen as something else. Which is which has to
        // follow from the one whose type is known.
        let mixed = i.x() & !seen::STRING == seen::OTHER && !self.failed(Reason::Type);
        let one_int = tx.is(Ty::INT) && ty.may(Ty::STRING) || ty.is(Ty::INT) && tx.may(Ty::STRING);
        let one_string =
            tx.is(Ty::STRING) && ty.may(Ty::INT) || ty.is(Ty::STRING) && tx.may(Ty::INT);
        if mixed && one_int {
            let is = |t: Ty| if t.is(Ty::INT) { Ty::INT } else { Ty::STRING };
            let x = self.check_ty(x, is(tx), Reason::Type);
            let y = self.check_ty(y, is(ty), Reason::Type);
            return self.join(i.a(), &[x, y]);
        }
        if mixed && one_string && !self.failed(NO_INT) {
            let is = |t: Ty| {
                if t.is(Ty::STRING) {
                    Ty::STRING
                } else {
                    Ty::INT
                }
            };
            let x = self.check_ty(x, is(tx), NO_INT);
            let y = self.check_ty(y, is(ty), NO_INT);
            return self.join(i.a(), &[x, y]);
        }
        self.by_helper(Address::of2(native::operate), "operate");
    }

    /// `FieldInitializer` for a class that is known, whose shape is checked.
    fn field_initializer(&mut self, i: Instr) -> bool {
        if i.x() != RuntimeFn::FieldInitializer as u8 || self.failed(Reason::Shape) {
            return false;
        }
        let class = self.reg(i.b());
        let known = self.constant_value(class).and_then(|c| c.as_object());
        let parts = known.and_then(|c| {
            let (fields, methods) = self.rt.instance_parts(c)?;
            Some((c, fields, methods.to_vec()))
        });
        let Some((object, fields, methods)) = parts else {
            return false;
        };
        let id = self.use_shape(object.shape(self.rt));
        self.check_shape(class, id);
        let this = self.reg(i.b() + 1);
        if !self.add_methods(this, &methods) {
            self.by_helper(Address::of2(native::operate), "operate");
        }
        let fields = self.known(fields);
        self.set_reg(i.a(), fields);
        true
    }

    /// Adds private methods to a new object in place. Returns false, with nothing
    /// done, if they are not only that, or its shape is not known.
    fn add_methods(&mut self, this: V, methods: &[(Value, Value, u8)]) -> bool {
        use opon_vm::symbol::PropertyKey;
        if methods.is_empty() {
            return true;
        }
        let Some(id) = self.env.facts.shape(this) else {
            return false;
        };
        let Some(before) = self.rt.cached_shape(id) else {
            return false;
        };
        let count = before.count();
        let plain = |m: &(Value, Value, u8)| {
            !matches!(
                m.2,
                method_flag::FIELD | method_flag::GETTER | method_flag::SETTER
            ) && before.lookup(PropertyKey(m.0.0)).is_none()
        };
        if before.is_dictionary()
            || !before.is_settled()
            || count + methods.len() > before.inline_cap()
            || !methods.iter().all(plain)
        {
            return false;
        }
        let mut after = before;
        for m in methods {
            after = self
                .rt
                .shape_after_add(after, PropertyKey(m.0.0), attr::NONE);
            if after.is_dictionary() {
                return false;
            }
        }
        let to = self.use_shape(after);
        let values: Vec<V> = methods.iter().map(|m| self.known(m.1)).collect();
        self.effect(Op::StoreImm32(0, to), &[this], None);
        self.left_shape(id);
        self.env.facts.set_shape(this, to);
        for (k, v) in values.into_iter().enumerate() {
            let (inline, offset) = opon_vm::access::place(after, count + k);
            self.write_slot(this, inline, offset, v);
        }
        true
    }

    /// `{...source}`, by a leaf where that is copying slots. The result is the
    /// new object.
    fn copy_properties(&mut self, i: Instr) -> bool {
        let is_copy = i.x() == RuntimeFn::CopyDataProperties as u8 && i.c() == 2;
        if !is_copy {
            return false;
        }
        let args = [self.reg(i.b()), self.reg(i.b() + 1)].map(|v| self.convert(v, Repr::Word));
        let leaf = Leaf {
            address: Address::of3(native::copy_plain),
            name: "copy_plain",
            pure: false,
        };
        let done = self.add(Op::CallLeaf(leaf), &args, Repr::Bool, Ty::BOOL);
        let (found, missed) = self.split(done);
        self.enter(found);
        // The target has another shape, and all its places are written.
        self.clobber();
        let target = self.reg(i.b());
        self.set_reg(i.a(), target);
        let found = self.leave();
        self.missed(missed, found, |b| {
            b.by_helper(Address::of2(native::operate), "operate");
        });
        true
    }

    /// A regular expression literal, which makes a new object each time.
    fn regexp_literal(&mut self, i: Instr) -> bool {
        if i.x() != RuntimeFn::NewRegExp as u8 {
            return false;
        }
        let args = [self.reg(i.b()), self.reg(i.b() + 1)].map(|v| self.convert(v, Repr::Word));
        let leaf = Leaf {
            address: Address::of3(native::regexp_literal),
            name: "regexp_literal",
            pure: false,
        };
        let v = self.add(Op::CallLeaf(leaf), &args, Repr::Word, Ty::ALL);
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let missed = self.add(Op::CmpWord(Cc::Eq), &[v, empty], Repr::Bool, Ty::BOOL);
        let (missed, found) = self.split(missed);
        self.enter(found);
        let v = self.add(Op::Refine, &[v], Repr::Word, Ty::OTHER_OBJECT);
        self.set_reg(i.a(), v);
        let found = self.leave();
        self.missed(missed, found, |b| {
            b.by_helper(Address::of2(native::operate), "operate");
        });
        true
    }

    /// `in` and `instanceof`, by a leaf that knows when it can tell.
    fn ask(&mut self, i: Instr) {
        let leaf = if i.op() == Bc::In {
            (Address::of3(native::has_key), "has_key")
        } else {
            (Address::of3(native::instance_of), "instance_of")
        };
        let args = [self.reg(i.b()), self.reg(i.c())];
        self.ask_leaf(i.a(), args, leaf, |b| {
            b.by_helper(Address::of2(native::operate), "operate");
        });
    }
    /// `x instanceof F` for the constructor and the shapes that have been seen.
    /// Returns false, with nothing done, if they do not tell.
    fn instance_of(&mut self, i: Instr) -> bool {
        if [Reason::Shape, Reason::Callee, Reason::Epoch].map(|r| self.failed(r)) != [false; 3] {
            return false;
        }
        let code = self.code();
        let Some((f, shapes)) = self.rt.asked_at(&code, self.pc) else {
            return false;
        };
        let (value, constructor) = (self.reg(i.b()), self.reg(i.c()));
        let Some(f) = f.as_object() else {
            return false;
        };
        let known = self.constant_value(constructor);
        let Some(proto) = self.rt.instances_have(f) else {
            return false;
        };
        if known.is_some_and(|k| k != f.into()) {
            return false;
        }
        let answers = self.answers(value, shapes, |b, shape| b.rt.shape_inherits(shape, proto));
        let Some(answers) = answers else {
            return false;
        };
        self.check_function(constructor, f.into());
        self.check_epoch();
        self.check_prototype(f, proto.into());
        self.answer(i.a(), value, &answers);
        true
    }
    /// `"name" in o` in the same way.
    fn key_in(&mut self, i: Instr) -> bool {
        let (key, object) = (self.reg(i.b()), self.reg(i.c()));
        self.has_name(i.a(), object, key, false)
    }
    /// Whether an object has a property of a name that has always been the same,
    /// or one of its own.
    pub fn has_name(&mut self, dst: usize, object: V, key: V, own: bool) -> bool {
        use opon_vm::symbol::PropertyKey;
        if [Reason::Shape, Reason::Callee, Reason::Epoch].map(|r| self.failed(r)) != [false; 3] {
            return false;
        }
        let code = self.code();
        let Some((name, shapes)) = self.rt.asked_at(&code, self.pc) else {
            return false;
        };
        // What was at this address before may have asked for something else.
        if !name.is_string() {
            return false;
        }
        // A constant with the same text may be another string.
        let known = self.constant_value(key);
        let is_name = |k: Value| k.as_string().and_then(|s| s.known_interned());
        let same = known.map(|k| is_name(k).is_some_and(|s| Value::from(s) == name));
        if same == Some(false) {
            return false;
        }
        let ask = |b: &Self, shape| b.rt.shape_has(shape, PropertyKey(name.0), own);
        let Some(answers) = self.answers(object, shapes, ask) else {
            return false;
        };
        if same.is_none() {
            self.check_function(key, name);
        }
        self.check_epoch();
        self.answer(dst, object, &answers);
        true
    }

    /// The answers for the shapes that an object has been seen to have, or for
    /// the one it is known to have. `None` if there are none, or one is unknown.
    fn answers(
        &mut self,
        object: V,
        seen: Vec<Shape>,
        ask: impl Fn(&Self, Shape) -> Option<bool>,
    ) -> Option<Vec<(Shape, bool)>> {
        if !self.value_ty(object).may(Ty::OBJECT) {
            return None;
        }
        let known = self.env.facts.shape(object);
        let shapes = match known.and_then(|id| self.rt.cached_shape(id)) {
            Some(shape) => vec![shape],
            None => seen,
        };
        let answers = shapes.iter().map(|&s| Some((s, ask(self, s)?)));
        let answers: Vec<_> = answers.collect::<Option<_>>()?;
        (!answers.is_empty()).then_some(answers)
    }
    /// Puts the answer for the shape of an object into a register. Leaves if it
    /// has another one. All else has been checked.
    fn answer(&mut self, dst: usize, object: V, answers: &[(Shape, bool)]) {
        let next = next_pc(&self.code(), self.pc);
        let (&(last, is), others) = answers.split_last().expect("at least one");
        let mut object = object;
        let mut ends = Vec::new();
        if !others.is_empty() {
            object = self.check_ty(object, Ty::OBJECT, Reason::Shape);
        }
        for &(shape, is) in others {
            let id = self.use_shape(shape);
            let same = self.add(Op::HasShape(id), &[object], Repr::Bool, Ty::BOOL);
            let (yes, no) = self.split(same);
            self.enter(yes);
            let v = self.constant(Repr::Bool, is as u64);
            self.set_reg(dst, v);
            ends.push(self.leave());
            self.enter(no);
        }
        let id = self.use_shape(last);
        self.check_shape(object, id);
        let v = self.constant(Repr::Bool, is as u64);
        self.set_reg(dst, v);
        if !ends.is_empty() {
            ends.push(self.leave());
            self.merge(ends, next);
        }
    }

    /// Puts the answer of a leaf, which is 0 or 1, into a register. If it is 2,
    /// `slow` does the instruction.
    pub fn ask_leaf(
        &mut self,
        dst: usize,
        args: [V; 2],
        (address, name): (Address, &'static str),
        slow: impl FnOnce(&mut Self),
    ) {
        let args = args.map(|v| self.convert(v, Repr::Word));
        let leaf = Leaf {
            address,
            name,
            pure: false,
        };
        let v = self.add(Op::CallLeaf(leaf), &args, Repr::I32, Ty::INT);
        self.f.values[v as usize].range = (0, 2);
        let two = self.int(2);
        let unknown = self.compare_ints(Cc::Eq, v, two);
        let (unknown, known) = self.split(unknown);
        self.enter(known);
        let one = self.int(1);
        let v = self.compare_ints(Cc::Eq, v, one);
        self.set_reg(dst, v);
        let known = self.leave();
        self.missed(unknown, known, slow);
    }

    /// `ToPropertyKey`: strings and ints that are no less than 0 stay as they
    /// are. There is no feedback, so ints are tried first, then strings.
    fn property_key(&mut self, i: Instr) {
        let (v, object) = (self.reg(i.b()), self.reg(i.c()));
        let some = Ty(Ty::ANY.0 & !Ty::NULLISH.0);
        let ty = self.value_ty(v);
        let string = ty.is(Ty::STRING) || !ty.may(Ty::INT) || self.failed(Reason::Type);
        let hopeless = if string {
            !ty.may(Ty::STRING) || self.failed(Reason::Shape)
        } else {
            self.failed(Reason::Bounds)
        };
        let nullish = i.b() != i.c() && !self.value_ty(object).is(some);
        if hopeless || nullish && self.failed(Reason::Callee) {
            return self.by_helper(Address::of2(native::operate), "operate");
        }
        if nullish {
            self.check_ty(object, some, Reason::Callee);
        }
        let v = self.reg(i.b());
        let key = if string {
            self.check_ty(v, Ty::STRING, Reason::Shape)
        } else {
            let v = self.checked(v, Repr::I32, Reason::Type);
            if self.range(v).0 < 0 {
                let zero = self.int(0);
                let positive = self.compare_ints(Cc::Ge, v, zero);
                self.guard(positive, Reason::Bounds);
            }
            v
        };
        self.set_reg(i.a(), key);
    }

    /// A template of a few primitive values. Returns false, with nothing done,
    /// if it is another one.
    fn concat_parts(&mut self, i: Instr) -> bool {
        if !(1..=native::MAX_PARTS).contains(&i.c()) || self.failed(Reason::Type) {
            return false;
        }
        // Without symbols, which are no strings, and BigInts.
        let primitive = Ty(Ty::ANY.0 & !(Ty::OBJECT.0 | Ty::OTHER_CELL.0));
        let parts: Vec<V> = (0..i.c()).map(|k| self.reg(i.b() + k)).collect();
        if parts.iter().any(|&v| !self.value_ty(v).may(primitive)) {
            return false;
        }
        let parts: Vec<V> = parts
            .into_iter()
            .map(|v| self.check_ty(v, primitive, Reason::Type))
            .collect();
        self.join(i.a(), &parts);
        true
    }
    /// Primitive values as one string.
    fn join(&mut self, a: usize, parts: &[V]) {
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let mut words = [empty; native::MAX_PARTS];
        for (word, &part) in words.iter_mut().zip(parts) {
            *word = self.convert(part, Repr::Word);
        }
        let leaf = Leaf {
            address: Address::of6(native::concat_parts),
            name: "concat_parts",
            pure: false,
        };
        let ty = Ty::STRING.or(Ty::INTERNAL);
        let v = self.add(Op::CallLeaf(leaf), &words, Repr::Word, ty);
        let v = self.check_ty(v, Ty::STRING, Reason::Bounds);
        self.set_reg(a, v);
    }

    /// `x + y` of two strings.
    fn concat(&mut self, a: usize, x: V, y: V) {
        let v = self.add(Op::Concat, &[x, y], Repr::Word, Ty::STRING.or(Ty::INTERNAL));
        // Empty when the result would be too long.
        let v = self.check_ty(v, Ty::STRING, Reason::Bounds);
        self.set_reg(a, v);
    }

    /// Arithmetic on numbers, as ints if that is what has been seen.
    pub fn arithmetic(&mut self, i: Instr, x: V, y: V) {
        let (tx, ty) = (self.value_ty(x), self.value_ty(y));
        let numeric = tx.is(Ty::NUMBER) && ty.is(Ty::NUMBER);
        let ints = tx.is(Ty::INT) && ty.is(Ty::INT);
        let x_seen = i.x();
        if !numeric {
            if x_seen == 0 && !self.failed(Reason::Unseen) {
                return self.exit(Reason::Unseen);
            }
            if x_seen & (seen::OTHER | seen::STRING) != 0 || self.failed(Reason::Type) {
                return self.by_step();
            }
        }
        let inc_dec = matches!(i.op(), Bc::Inc | Bc::Dec);
        let double_int = inc_dec
            && x_seen & seen::DOUBLE != 0
            && !self.failed(Reason::Bounds)
            && !self.failed(Reason::Overflow);
        // A word that is no int by feedback still may be one: that is where
        // doubles come in.
        let only_ints = ints
            || double_int
            || x_seen & seen::DOUBLE == 0
                && !tx.is(Ty::DOUBLE)
                && !ty.is(Ty::DOUBLE)
                && !self.failed(NO_INT);
        let overflows = x_seen & seen::OVERFLOW != 0 || self.failed(Reason::Overflow);
        if only_ints && i.op() != Bc::Exp {
            if let Some(v) = self.int_arithmetic(i, x, y, overflows, double_int) {
                self.set_reg(i.a(), v);
                return;
            }
            if self.cur.is_none() {
                return;
            }
        }
        // What was checked above may be known better now.
        let (x, y) = match i.op() {
            Bc::Inc | Bc::Dec => (self.reg(i.b()), y),
            _ => self.operands(i),
        };
        let x = self.checked(x, Repr::F64, Reason::Type);
        let y = self.checked(y, Repr::F64, Reason::Type);
        let v = match i.op() {
            Bc::Add | Bc::AddI | Bc::Inc => self.float_op(FloatOp::Add, x, y),
            Bc::Sub | Bc::SubI | Bc::Dec => self.float_op(FloatOp::Sub, x, y),
            Bc::Mul | Bc::MulI => self.float_op(FloatOp::Mul, x, y),
            Bc::Div => self.float_op(FloatOp::Div, x, y),
            Bc::Mod => {
                let leaf = Leaf {
                    address: Address::of2(native::remainder),
                    name: "fmod",
                    pure: true,
                };
                self.add(Op::CallLeaf(leaf), &[x, y], Repr::F64, Ty::DOUBLE)
            }
            _ => {
                let leaf = Leaf {
                    address: Address::of2(native::power),
                    name: "pow",
                    pure: true,
                };
                self.add(Op::CallLeaf(leaf), &[x, y], Repr::F64, Ty::DOUBLE)
            }
        };
        self.set_reg(i.a(), v);
    }

    pub fn float_op(&mut self, op: FloatOp, x: V, y: V) -> V {
        if let (Some(x), Some(y)) = (self.constant_of(x), self.constant_of(y)) {
            let (x, y) = (f64::from_bits(x), f64::from_bits(y));
            return self.float(match op {
                FloatOp::Add => x + y,
                FloatOp::Sub => x - y,
                FloatOp::Mul => x * y,
                FloatOp::Div => x / y,
            });
        }
        self.add(Op::Float(op), &[x, y], Repr::F64, Ty::DOUBLE)
    }

    /// Int arithmetic with checks where the result may be no int. `None`
    /// means that doubles have to do it.
    fn int_arithmetic(
        &mut self,
        i: Instr,
        x: V,
        y: V,
        overflows: bool,
        double_int: bool,
    ) -> Option<V> {
        let op = match i.op() {
            Bc::Add | Bc::AddI | Bc::Inc => IntOp::Add,
            Bc::Sub | Bc::SubI | Bc::Dec => IntOp::Sub,
            Bc::Mul | Bc::MulI => IntOp::Mul,
            Bc::Div => {
                if overflows {
                    return None;
                }
                let x = self.checked(x, Repr::I32, NO_INT);
                let y = self.checked(y, Repr::I32, NO_INT);
                let state = Some(self.state(Reason::Overflow));
                let v = self.add_at(Op::IntDivExact, [x, y], Repr::I32, Ty::INT, state);
                return Some(v);
            }
            Bc::Mod => return self.int_mod(x, y, overflows),
            _ => return None,
        };
        let known = |b: &Self, v: V| b.value_ty(v).is(Ty::INT) && b.f.repr(v) == Repr::I32;
        if overflows && !(known(self, x) && known(self, y)) {
            return None;
        }
        let x = if double_int && !self.value_ty(x).is(Ty::INT) {
            let state = Some(self.state(Reason::Bounds));
            self.add_at(
                Op::CheckInt { zero_sign: false },
                [x],
                Repr::I32,
                Ty::INT,
                state,
            )
        } else {
            self.checked(x, Repr::I32, NO_INT)
        };
        let y = self.checked(y, Repr::I32, NO_INT);
        let (rx, ry) = (self.range(x), self.range(y));
        let (lo, hi) = wide_range(op, rx, ry);
        let fits = lo >= i32::MIN as i64 && hi <= i32::MAX as i64;
        // A zero product is -0 when a factor is negative.
        let zero_sign = op == IntOp::Mul
            && (rx.0 < 0 && ry.0 <= 0 && ry.1 >= 0 || ry.0 < 0 && rx.0 <= 0 && rx.1 >= 0);
        if fits && !zero_sign {
            return Some(self.int_op(op, x, y));
        }
        if overflows {
            return None;
        }
        let state = Some(self.state(Reason::Overflow));
        let v = self.add_at(Op::IntChecked(op), [x, y], Repr::I32, Ty::INT, state);
        let clamp = |n: i64| n.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        self.f.values[v as usize].range = (clamp(lo), clamp(hi));
        Some(v)
    }

    fn int_mod(&mut self, x: V, y: V, overflows: bool) -> Option<V> {
        let known = |b: &Self, v: V| b.value_ty(v).is(Ty::INT) && b.f.repr(v) == Repr::I32;
        let sure = known(self, x) && known(self, y) && self.range(x).0 >= 0 && self.range(y).0 > 0;
        if overflows && !sure {
            return None;
        }
        let x = self.checked(x, Repr::I32, NO_INT);
        let y = self.checked(y, Repr::I32, NO_INT);
        let zero = self.int(0);
        // A negative dividend can give -0.
        let positive = self.compare_ints(Cc::Ge, x, zero);
        self.guard(positive, Reason::Overflow);
        let positive = self.compare_ints(Cc::Gt, y, zero);
        self.guard(positive, Reason::Overflow);
        if let Some(n) = self.constant_of(y).map(|n| n as u32)
            && n.is_power_of_two()
        {
            let mask = self.int(n as i32 - 1);
            let v = self.int_op(IntOp::And, x, mask);
            return Some(v);
        }
        let hi = self
            .range(y)
            .1
            .saturating_sub(1)
            .min(self.range(x).1)
            .max(0);
        let v = self.add(Op::IntMod, &[x, y], Repr::I32, Ty::INT);
        self.f.values[v as usize].range = (0, hi);
        Some(v)
    }

    fn negate(&mut self, i: Instr) {
        let v = self.reg(i.b());
        let ty = self.value_ty(v);
        if !ty.is(Ty::NUMBER) {
            if i.x() == 0 && !self.failed(Reason::Unseen) {
                return self.exit(Reason::Unseen);
            }
            if i.x() & seen::OTHER != 0 || i.x() == 0 || self.failed(Reason::Type) {
                return self.by_step();
            }
        }
        let int = ty.is(Ty::INT)
            || i.x() & seen::DOUBLE == 0 && !ty.is(Ty::DOUBLE) && !self.failed(NO_INT);
        if int {
            let x = self.checked(v, Repr::I32, NO_INT);
            let (lo, hi) = self.range(x);
            let zero = self.int(0);
            let sure = (lo > 0 || hi < 0) && lo > i32::MIN;
            if sure || !self.failed(Reason::Overflow) {
                if !sure {
                    let nonzero = self.compare_ints(Cc::Ne, x, zero);
                    self.guard(nonzero, Reason::Overflow);
                }
                let v = if lo > i32::MIN {
                    self.int_op(IntOp::Sub, zero, x)
                } else {
                    let state = Some(self.state(Reason::Overflow));
                    self.add_at(
                        Op::IntChecked(IntOp::Sub),
                        [zero, x],
                        Repr::I32,
                        Ty::INT,
                        state,
                    )
                };
                return self.set_reg(i.a(), v);
            }
        }
        let v = self.reg(i.b());
        let x = self.checked(v, Repr::F64, Reason::Type);
        let v = self.float_fn(FloatFn::Neg, x);
        self.set_reg(i.a(), v);
    }
    pub fn float_fn(&mut self, f: FloatFn, x: V) -> V {
        self.add(Op::FloatFn(f), &[x], Repr::F64, Ty::DOUBLE)
    }

    /// `ToInt32` of an operand of a bitwise operation with this feedback.
    /// `None` after leaving or when only the helper can do it.
    fn int32_of(&mut self, v: V, x: u8) -> Option<V> {
        let ty = self.value_ty(v);
        if ty.is(Ty::INT) {
            return Some(self.convert(v, Repr::I32));
        }
        if self.f.repr(v) == Repr::F64 {
            return Some(self.truncate(v));
        }
        if ty.is(Ty::BOOL) {
            let bit = self.convert(v, Repr::Bool);
            let v = self.add(Op::BoolToInt, &[bit], Repr::I32, Ty::INT);
            self.f.values[v as usize].range = (0, 1);
            return Some(v);
        }
        if ty.is(Ty::NUMBER) {
            let v = self.convert(v, Repr::F64);
            return Some(self.truncate(v));
        }
        if x == 0 && !self.failed(Reason::Unseen) {
            self.exit(Reason::Unseen);
            return None;
        }
        if x & seen::OTHER != 0 || x == 0 || self.failed(Reason::Type) {
            self.by_step();
            return None;
        }
        if x & seen::DOUBLE != 0 {
            let v = self.checked(v, Repr::F64, Reason::Type);
            return Some(self.truncate(v));
        }
        Some(self.checked(v, Repr::I32, Reason::Type))
    }

    /// `ToInt32` of a double. If it was computed from ints without rounding,
    /// ints that wrap around give the same.
    pub fn truncate(&mut self, v: V) -> V {
        if self.exact(v, 0).is_some() {
            return self.wrapped(v);
        }
        self.add(Op::TruncF64, &[v], Repr::I32, Ty::INT)
    }
    /// Bounds of a double that is an integer computed without rounding.
    fn exact(&self, v: V, depth: usize) -> Option<(f64, f64)> {
        if depth > 6 {
            return None;
        }
        let (op, args) = self.defs.get(v)?;
        let bounds = match op {
            Op::Const(bits) => {
                let n = f64::from_bits(*bits);
                (n.trunc() == n).then_some((n, n))
            }
            Op::ToF64 if self.f.repr(args[0]) == Repr::I32 => {
                let (lo, hi) = self.range(args[0]);
                Some((lo as f64, hi as f64))
            }
            Op::U32ToF64 => Some((0.0, u32::MAX as f64)),
            Op::Float(op) if *op != FloatOp::Div => {
                let (a, b) = (
                    self.exact(args[0], depth + 1)?,
                    self.exact(args[1], depth + 1)?,
                );
                Some(match op {
                    FloatOp::Add => (a.0 + b.0, a.1 + b.1),
                    FloatOp::Sub => (a.0 - b.1, a.1 - b.0),
                    _ => {
                        let all = [a.0 * b.0, a.0 * b.1, a.1 * b.0, a.1 * b.1];
                        (
                            all.into_iter().fold(f64::MAX, f64::min),
                            all.into_iter().fold(f64::MIN, f64::max),
                        )
                    }
                })
            }
            _ => None,
        };
        bounds.filter(|b| b.0 >= -EXACT && b.1 <= EXACT)
    }
    fn wrapped(&mut self, v: V) -> V {
        let (op, args) = self.defs.get(v).cloned().expect("looked at before");
        match op {
            Op::Const(bits) => self.int(opon_vm::convert::double_to_int32(f64::from_bits(bits))),
            Op::ToF64 | Op::U32ToF64 => args[0],
            Op::Float(op) => {
                let (x, y) = (self.wrapped(args[0]), self.wrapped(args[1]));
                let op = match op {
                    FloatOp::Add => IntOp::Add,
                    FloatOp::Sub => IntOp::Sub,
                    _ => IntOp::Mul,
                };
                self.int_op(op, x, y)
            }
            _ => unreachable!("`exact` accepted it"),
        }
    }

    fn bitwise(&mut self, i: Instr, op: IntOp) {
        let (x, _) = self.operands(i);
        let Some(x) = self.int32_of(x, i.x()) else {
            return;
        };
        let (_, y) = self.operands(i);
        let Some(y) = self.int32_of(y, i.x()) else {
            return;
        };
        let v = self.int_op(op, x, y);
        if op != IntOp::Shr || self.range(v).0 >= 0 && !self.may_be_unsigned(x, y) {
            return self.set_reg(i.a(), v);
        }
        // The result is unsigned.
        if self.failed(Reason::Overflow) {
            let v = self.add(Op::U32ToF64, &[v], Repr::F64, Ty::DOUBLE);
            return self.set_reg(i.a(), v);
        }
        let zero = self.int(0);
        let v = if self.constant_of(v).is_none() && v == x {
            // Not to be narrowed in place of the operand.
            self.add(Op::Refine, &[v], Repr::I32, Ty::INT)
        } else {
            v
        };
        let positive = self.compare_ints(Cc::Ge, v, zero);
        self.guard(positive, Reason::Overflow);
        let known = self.add(Op::Refine, &[v], Repr::I32, Ty::INT);
        self.f.values[known as usize].range = (0, i32::MAX);
        self.set_reg(i.a(), known);
    }
    /// Whether `x >>> y` can have the highest bit set.
    fn may_be_unsigned(&self, x: V, y: V) -> bool {
        let shifts = self.constant_of(y).is_some_and(|n| n & 31 != 0);
        !shifts && self.range(x).0 < 0
    }

    // --- Tests ---------------------------------------------------------------------------

    pub fn not(&mut self, v: V) -> V {
        if let Some(bit) = self.constant_of(v) {
            return self.constant(Repr::Bool, bit ^ 1);
        }
        self.add(Op::Not, &[v], Repr::Bool, Ty::BOOL)
    }

    pub fn is_ty(&mut self, v: V, ty: Ty) -> V {
        let has = self.value_ty(v);
        if has.is(ty) || !has.may(ty) {
            return self.constant(Repr::Bool, has.is(ty) as u64);
        }
        debug_assert_eq!(
            self.f.repr(v),
            Repr::Word,
            "other representations have one type"
        );
        self.add(Op::IsTy(ty), &[v], Repr::Bool, Ty::BOOL)
    }

    /// The truth of a value.
    pub fn truth(&mut self, v: V) -> V {
        let ty = self.value_ty(v);
        match self.f.repr(v) {
            Repr::Bool => return v,
            Repr::I32 => {
                let zero = self.int(0);
                return self.compare_ints(Cc::Ne, v, zero);
            }
            Repr::F64 => {
                // True for `x < 0 || x > 0`, which NaN is not.
                let v = self.float_fn(FloatFn::Abs, v);
                let zero = self.float(0.0);
                return self.add(Op::CmpFloat(FloatCc::Gt), &[v, zero], Repr::Bool, Ty::BOOL);
            }
            _ => {}
        }
        if ty.is(Ty::BOOL) {
            return self.convert(v, Repr::Bool);
        }
        if ty.is(Ty::NULLISH) {
            return self.constant(Repr::Bool, 0);
        }
        self.add(Op::Truthy, &[v], Repr::Bool, Ty::BOOL)
    }

    /// `typeof x === "string"` and the like.
    fn typeof_is(&mut self, x: V, name: V) -> Option<V> {
        let name = self.constant_value(name)?;
        let names = &self.rt.names;
        let known = [
            (names.string, Ty::STRING),
            (names.number, Ty::NUMBER),
            (names.boolean, Ty::BOOL),
            (names.undefined, Ty::UNDEFINED),
            (names.function, Ty::FUNCTION),
            (
                names.object,
                Ty(Ty::OBJECT.0 & !Ty::FUNCTION.0 | Ty::NULL.0),
            ),
        ];
        let ty = known.into_iter().find(|n| n.0.to_value(self.rt) == name)?.1;
        let (op, args) = self.defs.get(self.origin(x))?;
        let is = matches!(op, Op::PureLeaf(leaf) if leaf.address == Address::of2(native::type_of));
        let v = is.then(|| args[0])?;
        if ty.may(Ty::OBJECT.or(Ty::UNDEFINED)) && self.value_ty(v).may(Ty::OBJECT) {
            // But for objects that say they are undefined. With the first of
            // them the epoch changes.
            if self.rt.has_html_dda() || self.failed(Reason::Epoch) {
                return None;
            }
            self.check_epoch();
        }
        Some(self.is_ty(v, ty))
    }

    /// The code units that two strings of one unit each are made of, which
    /// compare as the strings do. Then the strings need not be there.
    fn both_units(&mut self, x: V, y: V) -> Option<(V, V)> {
        let made = |b: &Self, v: V| match b.defs.get(b.origin(v)) {
            Some((Op::CharString, args)) => Some(args[0]),
            _ => None,
        };
        let known = |b: &mut Self, v: V| {
            let s = b.constant_value(v)?.as_string()?;
            (s.len() == 1).then(|| b.int(s.text().at(0) as i32))
        };
        match (made(self, x), made(self, y)) {
            (Some(x), Some(y)) => Some((x, y)),
            (Some(x), None) => Some((x, known(self, y)?)),
            (None, Some(y)) => Some((known(self, x)?, y)),
            _ => None,
        }
    }

    /// A comparison of a string with one name after another, as `switch` makes
    /// them. Names are interned, and if the string is, too, it is one of them
    /// only if it is the same cell. So that is checked, once for all.
    fn case_of_switch(&mut self, i: Instr, x: V, y: V) -> Option<V> {
        use opon_vm::string::str_flag::INTERNED;
        const ENOUGH: usize = 3;
        let place = Place::Fixed(u32::MAX);
        let name = self.constant_value(y)?.as_string()?;
        if name.flags() & INTERNED == 0 {
            return None;
        }
        if self.env.facts.load(x, NO_VALUE, place).is_none() {
            let code = self.code();
            let same =
                |j: &Instr| matches!(j.op(), Bc::JStrictEq | Bc::JStrictNe) && j.a() == i.a();
            let rest = &code.instructions[self.pc..];
            let cases = rest.iter().take(3 * ENOUGH).filter(|j| same(j)).count();
            let hopeless = !self.value_ty(x).may(Ty::STRING) || self.constant_of(x).is_some();
            if cases < ENOUGH || hopeless || self.failed(Reason::Shape) {
                return None;
            }
            let x = self.check_ty(x, Ty::STRING, Reason::Shape);
            let state = Some(self.state(Reason::Shape));
            let flag = (INTERNED as u32) << 16;
            self.effect(Op::CheckHeader(flag, flag), &[x], state);
            self.env.facts.learn(x, NO_VALUE, place, x);
        }
        let x = self.reg(i.a());
        Some(self.add(Op::CmpWord(Cc::Eq), &[x, y], Repr::Bool, Ty::BOOL))
    }

    fn strict_equal(&mut self, x: V, y: V) -> V {
        if let Some(v) = self.typeof_is(x, y).or_else(|| self.typeof_is(y, x)) {
            return v;
        }
        if let Some((x, y)) = self.both_units(x, y) {
            return self.compare_ints(Cc::Eq, x, y);
        }
        let (tx, ty) = (self.value_ty(x), self.value_ty(y));
        if tx.is(Ty::INT) && ty.is(Ty::INT) {
            let (x, y) = (self.convert(x, Repr::I32), self.convert(y, Repr::I32));
            return self.compare_ints(Cc::Eq, x, y);
        }
        if tx.is(Ty::NUMBER) && ty.is(Ty::NUMBER) {
            let (x, y) = (self.convert(x, Repr::F64), self.convert(y, Repr::F64));
            return self.add(Op::CmpFloat(FloatCc::Eq), &[x, y], Repr::Bool, Ty::BOOL);
        }
        let numbers = tx.may(Ty::NUMBER) && ty.may(Ty::NUMBER);
        let same_kind = |t: Ty| tx.may(t) && ty.may(t);
        if !numbers && !(0..11).any(|bit| same_kind(Ty(1 << bit))) {
            return self.constant(Repr::Bool, 0);
        }
        let (x, y) = (self.convert(x, Repr::Word), self.convert(y, Repr::Word));
        if !numbers && !same_kind(Ty::STRING) && !same_kind(Ty::OTHER_CELL) {
            // One word per value.
            return self.add(Op::CmpWord(Cc::Eq), &[x, y], Repr::Bool, Ty::BOOL);
        }
        self.add(Op::StrictEq, &[x, y], Repr::Bool, Ty::BOOL)
    }

    /// `None` if only a helper can do it, or after leaving.
    fn comparison(&mut self, op: Bc, x_seen: u8, x: V, y: V) -> Option<V> {
        if matches!(op, Bc::Eq | Bc::Ne) {
            let (tx, ty) = (self.value_ty(x), self.value_ty(y));
            let alike = [Ty::NUMBER, Ty::BOOL, Ty::STRING, Ty::OBJECT];
            let v = if alike.iter().any(|&t| tx.is(t) && ty.is(t)) {
                self.strict_equal(x, y)
            } else if tx.is(Ty::NULLISH) {
                if ty.may(Ty::OTHER_OBJECT) {
                    if self.rt.has_html_dda() || self.failed(Reason::Epoch) {
                        return None;
                    }
                    self.check_epoch();
                }
                self.is_ty(y, Ty::NULLISH)
            } else if ty.is(Ty::NULLISH) {
                if tx.may(Ty::OTHER_OBJECT) {
                    if self.rt.has_html_dda() || self.failed(Reason::Epoch) {
                        return None;
                    }
                    self.check_epoch();
                }
                self.is_ty(x, Ty::NULLISH)
            } else {
                if x_seen == 0 && !self.failed(Reason::Unseen) {
                    self.exit(Reason::Unseen);
                    return None;
                }
                if x_seen == 0 || x_seen & seen::OTHER != 0 || self.failed(Reason::Type) {
                    return None;
                }
                if x_seen == seen::INT
                    && !tx.is(Ty::DOUBLE)
                    && !ty.is(Ty::DOUBLE)
                    && !self.failed(NO_INT)
                {
                    let x = self.checked(x, Repr::I32, NO_INT);
                    let y = self.checked(y, Repr::I32, NO_INT);
                    self.compare_ints(Cc::Eq, x, y)
                } else if x_seen & !(seen::INT | seen::DOUBLE) == 0 {
                    let x = self.checked(x, Repr::F64, Reason::Type);
                    let y = self.checked(y, Repr::F64, Reason::Type);
                    self.add(Op::CmpFloat(FloatCc::Eq), &[x, y], Repr::Bool, Ty::BOOL)
                } else if x_seen == seen::STRING {
                    let x = self.check_ty(x, Ty::STRING, Reason::Type);
                    let y = self.check_ty(y, Ty::STRING, Reason::Type);
                    self.strict_equal(x, y)
                } else if x_seen == seen::OBJECT {
                    let x = self.check_ty(x, Ty::OBJECT, Reason::Type);
                    let y = self.check_ty(y, Ty::OBJECT, Reason::Type);
                    self.strict_equal(x, y)
                } else {
                    return None;
                }
            };
            return Some(if op == Bc::Ne { self.not(v) } else { v });
        }
        let (cc, float) = match op {
            Bc::Lt => (Cc::Lt, FloatCc::Lt),
            Bc::Le => (Cc::Le, FloatCc::Le),
            Bc::Gt => (Cc::Gt, FloatCc::Gt),
            _ => (Cc::Ge, FloatCc::Ge),
        };
        let (tx, ty) = (self.value_ty(x), self.value_ty(y));
        if tx.is(Ty::INT) && ty.is(Ty::INT) {
            let (x, y) = (self.convert(x, Repr::I32), self.convert(y, Repr::I32));
            return Some(self.compare_ints(cc, x, y));
        }
        if let Some((x, y)) = self.both_units(x, y) {
            return Some(self.compare_ints(cc, x, y));
        }
        let strings = tx.is(Ty::STRING) && ty.is(Ty::STRING)
            || x_seen == seen::STRING && !self.failed(Reason::Type);
        if strings {
            let x = self.check_ty(x, Ty::STRING, Reason::Type);
            let y = self.check_ty(y, Ty::STRING, Reason::Type);
            let leaf = Leaf {
                address: Address::of2(native::string_order),
                name: "string_order",
                pure: true,
            };
            let order = self.add(Op::CallLeaf(leaf), &[x, y], Repr::I32, Ty::INT);
            self.f.values[order as usize].range = (-1, 1);
            let zero = self.int(0);
            return Some(self.compare_ints(cc, order, zero));
        }
        if !(tx.is(Ty::NUMBER) && ty.is(Ty::NUMBER)) {
            if x_seen == 0 && !self.failed(Reason::Unseen) {
                self.exit(Reason::Unseen);
                return None;
            }
            if x_seen & (seen::OTHER | seen::STRING) != 0
                || x_seen == 0
                || self.failed(Reason::Type)
            {
                return None;
            }
            if x_seen & seen::DOUBLE == 0
                && !tx.is(Ty::DOUBLE)
                && !ty.is(Ty::DOUBLE)
                && !self.failed(NO_INT)
            {
                let x = self.checked(x, Repr::I32, NO_INT);
                let y = self.checked(y, Repr::I32, NO_INT);
                return Some(self.compare_ints(cc, x, y));
            }
        }
        let x = self.checked(x, Repr::F64, Reason::Type);
        let y = self.checked(y, Repr::F64, Reason::Type);
        Some(self.add(Op::CmpFloat(float), &[x, y], Repr::Bool, Ty::BOOL))
    }

    pub fn jump(&mut self, i: Instr, condition: V, when: bool, out: &mut Vec<(usize, Edge)>) {
        let target = jump_target(i, self.pc).expect("a jump");
        self.jump_if(condition, when, target, out);
    }

    fn compare_and_jump(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) {
        use Bc::*;
        let (op, when) = match i.op() {
            JLt | JLtI => (Lt, true),
            JLe | JLeI => (Le, true),
            JGt | JGtI => (Gt, true),
            JGe | JGeI => (Ge, true),
            JNotLt | JNotLtI => (Lt, false),
            JNotLe | JNotLeI => (Le, false),
            JNotGt | JNotGtI => (Gt, false),
            JNotGe | JNotGeI => (Ge, false),
            JEq => (Eq, true),
            _ => (Eq, false),
        };
        let x = self.reg(i.a());
        let y = if i.op() as u8 >= JLtI as u8 {
            self.int(i.b_signed())
        } else {
            self.reg(i.b())
        };
        let v = match self.comparison(op, i.x(), x, y) {
            Some(v) => v,
            None if self.cur.is_none() => return,
            None => {
                // The helper compares and says how it came out.
                self.sync(&[]);
                let op = Op::CallTest(Address::of2(native::compare), "compare");
                let state = Some(self.here());
                let v = self.add_at(op, Args::NONE, Repr::Bool, Ty::BOOL, state);
                self.unsync();
                self.clobber();
                v
            }
        };
        self.jump(i, v, when, out);
    }

    /// Finds the case by halves. What no case fits goes on after this.
    fn switch(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) {
        use opon_bytecode::unit::Constant;
        let code = self.code();
        let Constant::JumpTable { min, offsets } = &code.function().constants[i.imm() as usize]
        else {
            unreachable!("checked by the compiler");
        };
        // Neighbours that go to the same place, by their first and last value.
        let mut runs: Vec<(i32, i32, usize)> = Vec::new();
        for (k, &offset) in offsets.iter().enumerate().filter(|o| *o.1 != 0) {
            let n = min.wrapping_add(k as i32);
            let mut target = (self.pc as i64 + 1 + offset as i64) as usize;
            let jump = code.instructions[target];
            if jump.op() == Bc::Jmp && jump.imm() > 0 {
                target = jump_target(jump, target).expect("a jump");
            }
            match runs.last_mut() {
                Some(last) if last.2 == target && last.1 == n - 1 => last.1 = n,
                _ => runs.push((n, n, target)),
            }
        }
        if runs.len() > MAX_CASES {
            return self.exit(Reason::Unsupported);
        }
        let next = next_pc(&code, self.pc);
        let mut v = self.reg(i.a());
        if !self.value_ty(v).is(Ty::INT) && self.failed(Reason::Type) {
            // No number, and so no case. Doubles are rare enough to leave for.
            let number = self.is_ty(v, Ty::NUMBER);
            self.jump_if(number, false, next, out);
            if self.cur.is_none() {
                return;
            }
            v = self.reg(i.a());
            if !self.value_ty(v).may(Ty::INT) {
                return self.exit(Reason::Unsupported);
            }
            self.check_ty(v, Ty::INT, Reason::Unsupported);
            v = self.reg(i.a());
        }
        let v = self.checked(v, Repr::I32, Reason::Type);
        self.find_case(v, &runs, next, out);
    }

    fn find_case(
        &mut self,
        v: V,
        runs: &[(i32, i32, usize)],
        next: usize,
        out: &mut Vec<(usize, Edge)>,
    ) {
        if runs.len() > 3 {
            let (low, high) = runs.split_at(runs.len() / 2);
            let first = self.int(high[0].0);
            let is_low = self.compare_ints(Cc::Lt, v, first);
            if let Some(bits) = self.constant_of(is_low) {
                return self.find_case(v, if bits != 0 { low } else { high }, next, out);
            }
            let (yes, no) = self.split(is_low);
            self.enter(yes);
            self.find_case(v, low, next, out);
            self.enter(no);
            return self.find_case(v, high, next, out);
        }
        for &(from, to, target) in runs {
            let from_value = self.int(from);
            let fits = if from == to {
                self.compare_ints(Cc::Eq, v, from_value)
            } else {
                // Below it there are only smaller cases, which did not fit.
                let below = self.compare_ints(Cc::Lt, v, from_value);
                self.jump_if(below, true, next, out);
                if self.cur.is_none() {
                    return;
                }
                let to = self.int(to);
                self.compare_ints(Cc::Le, v, to)
            };
            self.jump_if(fits, true, target, out);
            if self.cur.is_none() {
                return;
            }
        }
        let always = self.constant(Repr::Bool, 1);
        self.jump_if(always, true, next, out);
    }
}

/// A `switch` with more is left to baseline code, which has a table for it.
const MAX_CASES: usize = 500;

pub fn eval_int(op: IntOp, x: i32, y: i32) -> i32 {
    match op {
        IntOp::Add => x.wrapping_add(y),
        IntOp::Sub => x.wrapping_sub(y),
        IntOp::Mul => x.wrapping_mul(y),
        IntOp::And => x & y,
        IntOp::Or => x | y,
        IntOp::Xor => x ^ y,
        IntOp::Shl => x.wrapping_shl(y as u32),
        IntOp::Sar => x.wrapping_shr(y as u32),
        IntOp::Shr => (x as u32).wrapping_shr(y as u32) as i32,
    }
}

/// Bounds of the exact result of an addition, subtraction or multiplication.
fn wide_range(op: IntOp, x: (i32, i32), y: (i32, i32)) -> (i64, i64) {
    let (x, y) = ((x.0 as i64, x.1 as i64), (y.0 as i64, y.1 as i64));
    match op {
        IntOp::Add => (x.0 + y.0, x.1 + y.1),
        IntOp::Sub => (x.0 - y.1, x.1 - y.0),
        _ => {
            let all = [x.0 * y.0, x.0 * y.1, x.1 * y.0, x.1 * y.1];
            (*all.iter().min().unwrap(), *all.iter().max().unwrap())
        }
    }
}

/// Bounds of a wrapping operation.
fn int_range(op: IntOp, x: (i32, i32), y: (i32, i32)) -> (i32, i32) {
    let shift = (y.0 == y.1).then_some(y.0 as u32 & 31);
    match op {
        IntOp::Add | IntOp::Sub | IntOp::Mul => {
            let (lo, hi) = wide_range(op, x, y);
            match (i32::try_from(lo), i32::try_from(hi)) {
                (Ok(lo), Ok(hi)) => (lo, hi),
                _ => FULL,
            }
        }
        // A mask that is not negative bounds the result.
        IntOp::And => match (x.0 >= 0, y.0 >= 0) {
            (true, true) => (0, x.1.min(y.1)),
            (true, false) => (0, x.1),
            (false, true) => (0, y.1),
            _ => FULL,
        },
        IntOp::Or | IntOp::Xor if x.0 >= 0 && y.0 >= 0 => {
            let top = (x.1 | y.1) as u32;
            (
                0,
                (top.checked_next_power_of_two()
                    .map_or(u32::MAX >> 1, |p| p.wrapping_mul(2).wrapping_sub(1))
                    >> 1)
                    .max(top) as i32,
            )
        }
        IntOp::Sar => match shift {
            Some(n) => (x.0 >> n, x.1 >> n),
            None => (x.0.min(0), x.1.max(-1).max(if x.0 < 0 { -1 } else { 0 })),
        },
        IntOp::Shr => match shift {
            Some(n) if n > 0 && x.0 >= 0 => (x.0 >> n, x.1 >> n),
            Some(n) if n > 0 => (0, (u32::MAX >> n) as i32),
            _ if x.0 >= 0 => (0, x.1),
            _ => FULL,
        },
        IntOp::Shl => match shift {
            Some(n) if x.0 >= 0 && (x.1 as i64) << n <= i32::MAX as i64 => (x.0 << n, x.1 << n),
            _ => FULL,
        },
        _ => FULL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_hold_all_results() {
        const POINTS: [i32; 13] = [
            i32::MIN,
            i32::MIN + 1,
            -65536,
            -33,
            -2,
            -1,
            0,
            1,
            7,
            31,
            65535,
            i32::MAX - 1,
            i32::MAX,
        ];
        use IntOp::*;
        for op in [Add, Sub, Mul, And, Or, Xor, Shl, Sar, Shr] {
            for (i, &a) in POINTS.iter().enumerate() {
                for &b in &POINTS[i..] {
                    for (j, &c) in POINTS.iter().enumerate() {
                        for &d in &POINTS[j..] {
                            let (lo, hi) = int_range(op, (a, b), (c, d));
                            for x in POINTS.into_iter().filter(|x| (a..=b).contains(x)) {
                                for y in POINTS.into_iter().filter(|y| (c..=d).contains(y)) {
                                    let r = eval_int(op, x, y);
                                    assert!(
                                        (lo..=hi).contains(&r),
                                        "{op:?} {x} {y} = {r}, not in {lo}..{hi} from {:?}",
                                        ((a, b), (c, d))
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
