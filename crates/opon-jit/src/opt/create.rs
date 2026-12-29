//! Objects, arrays, functions and scopes made in place: a cell from the free
//! list and stores. Everything written to a new cell is computed before the
//! cell is allocated, so the collector never sees it half made.

use super::build::*;
use super::bytecode::next_pc;
use super::env::*;
use super::ir::*;
use opon_bytecode::isa::{Instr, Op as Bc};
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::native::{self, layout as at};
use opon_vm::object::{OBJECT_HEADER, empty_elements, inline_array};
use opon_vm::shape::Shape;

/// The first word of a cell.
fn header(shape: u32, kind: Kind, flags: u16) -> u64 {
    shape as u64 | (kind as u64) << 32 | (flags as u64) << 48
}

/// Scopes with more variables are left to the runtime.
const MAX_SCOPE: usize = 16;

impl Builder<'_> {
    /// An object without properties whose shape is `shape`.
    pub fn new_plain_object(&mut self, shape: Shape) -> V {
        let id = self.use_shape(shape);
        let size = OBJECT_HEADER + shape.inline_cap() * 8;
        let v = self.new_cell(size, header(id, Kind::Object, 0), Ty::OTHER_OBJECT);
        self.no_slots(v);
        self.no_elements(v);
        self.env.facts.set_shape(v, id);
        v
    }

    fn new_cell(&mut self, size: usize, header: u64, ty: Ty) -> V {
        self.add(
            Op::Alloc {
                size: size as u32,
                header,
            },
            &[],
            Repr::Word,
            ty,
        )
    }
    /// Sets a field of a new cell to a word that later reads will find.
    fn init(&mut self, cell: V, offset: usize, place: Place, value: V) {
        let word = match self.f.repr(value) {
            Repr::Raw => value,
            _ => self.convert(value, Repr::Word),
        };
        self.effect(Op::Store(Width::B8, offset as i32), &[cell, word], None);
        self.env.facts.learn(cell, NO_VALUE, place, value);
    }
    fn no_slots(&mut self, v: V) {
        let null = self.constant(Repr::Raw, 0);
        self.init(v, at::OBJECT_SLOTS, Place::Slots, null);
    }
    fn no_elements(&mut self, v: V) {
        let empty = self.constant(Repr::Raw, empty_elements() as u64);
        self.init(v, at::OBJECT_ELEMENTS, Place::Elements, empty);
    }

    /// The values of registers as words, to be stored in a new cell.
    fn words(&mut self, from: usize, count: usize) -> Vec<(V, V)> {
        (from..from + count)
            .map(|r| {
                let v = self.reg(r);
                (v, self.convert(v, Repr::Word))
            })
            .collect()
    }

    pub fn new_object(&mut self, i: Instr) {
        let shape = self.rt.shape_of_new_object(i.b());
        let v = self.new_plain_object(shape);
        self.set_reg(i.a(), v);
    }

    pub fn new_literal(&mut self, i: Instr) {
        let code = self.code();
        let literal = &code.literals[i.index()];
        let Some(shape) = literal.shape else {
            if self.failed(Reason::Unseen) {
                return self.by_step();
            }
            return self.exit(Reason::Unseen);
        };
        let count = literal.keys.len();
        if count > shape.inline_cap() {
            return self.by_step();
        }
        let values = self.words(i.b(), count);
        let v = self.object_of(shape, values);
        self.set_reg(i.a(), v);
    }

    /// A plain object with the first properties of a shape, all inside it: each
    /// as a value and as the word that is stored.
    pub fn object_of(&mut self, shape: Shape, values: Vec<(V, V)>) -> V {
        let id = self.use_shape(shape);
        let size = OBJECT_HEADER + shape.inline_cap() * 8;
        let v = self.new_cell(size, header(id, Kind::Object, 0), Ty::OTHER_OBJECT);
        self.no_slots(v);
        self.no_elements(v);
        for (k, (value, word)) in values.into_iter().enumerate() {
            let offset = OBJECT_HEADER + k * 8;
            self.effect(Op::Store(Width::B8, offset as i32), &[v, word], None);
            self.env
                .facts
                .learn(v, NO_VALUE, Place::Inline(offset as u32), value);
        }
        self.env.facts.set_shape(v, id);
        v
    }

    pub fn new_array(&mut self, i: Instr) {
        let count = i.c();
        let (shape, _) = self.rt.root_shapes();
        let id = self.use_shape(shape);
        let head = header(id, Kind::Array, flag::EXOTIC);
        if count == 0 {
            let v = self.new_cell(at::ARRAY_SIZE, head, Ty::ARRAY);
            self.no_slots(v);
            self.no_elements(v);
            self.array_length_is(v, 0);
            self.env.facts.set_shape(v, id);
            return self.set_reg(i.a(), v);
        }
        if inline_array(count).is_none() {
            return self.by_step();
        }
        let values = self.words(i.b(), count);
        let v = self.array_of(values);
        self.set_reg(i.a(), v);
    }

    pub fn copy_array(&mut self, i: Instr) {
        let source = self.code().constants[i.imm() as usize]
            .as_object()
            .expect("an array");
        let elems = source.elements();
        if elems.is_empty() {
            let v = self.array_with(&[]);
            return self.set_reg(i.a(), v);
        }
        if inline_array(elems.len()).is_none() || elems.iter().any(|v| v.is_empty()) {
            return self.by_step();
        }
        let values: Vec<(V, V)> = elems
            .iter()
            .map(|&v| {
                let val = self.known(v);
                let word = self.convert(val, Repr::Word);
                (val, word)
            })
            .collect();
        let v = self.array_of(values);
        self.set_reg(i.a(), v);
    }

    /// A new array of a few values, or none.
    pub fn array_with(&mut self, values: &[V]) -> V {
        if !values.is_empty() {
            let values = values.iter().map(|&v| (v, self.convert(v, Repr::Word)));
            let values = values.collect();
            return self.array_of(values);
        }
        let (shape, _) = self.rt.root_shapes();
        let id = self.use_shape(shape);
        let v = self.new_cell(
            at::ARRAY_SIZE,
            header(id, Kind::Array, flag::EXOTIC),
            Ty::ARRAY,
        );
        self.no_slots(v);
        self.no_elements(v);
        self.array_length_is(v, 0);
        self.env.facts.set_shape(v, id);
        v
    }

    /// The elements of an array that was made here, if nothing is unknown.
    pub fn known_elements(&mut self, array: V) -> Option<Vec<V>> {
        let load = |b: &Self, v, index, place| b.env.facts.load(v, index, place);
        let length = load(self, array, NO_VALUE, Place::Length)?;
        let length = self.constant_of(length)? as usize;
        let elements = load(self, array, NO_VALUE, Place::Elements)?;
        if length == 0 {
            return Some(Vec::new());
        }
        let count = load(self, elements, NO_VALUE, Place::ElementsLen)?;
        if self.constant_of(count)? as usize != length || length > 8 {
            return None;
        }
        (0..length as i32)
            .map(|k| {
                let index = self.int(k);
                let v = load(self, elements, index, Place::Element)?;
                (!self.value_ty(v).may(Ty::INTERNAL)).then_some(v)
            })
            .collect()
    }

    /// `[...array, ...other]`, which ends up in the register of `array`.
    pub fn array_spread(&mut self, i: Instr) {
        let (array, other) = (self.reg(i.a()), self.reg(i.b()));
        let plain = self.value_ty(other).may(Ty::ARRAY) && !self.failed(Reason::Shape);
        if !plain {
            return self.by_step();
        }
        let (shape, _) = self.rt.root_shapes();
        let id = self.use_shape(shape);
        let other = self.check_shape(other, id);
        let state = Some(self.state(Reason::Shape));
        self.effect(Op::CheckRuntime8(at::RT_ITERATION as u32, 0), &[], state);
        let known = self.known_elements(array);
        let room = known.as_ref().map_or(0, |all| 8 - all.len());
        let more = self.elements_to_spread(i, other, room);
        if let (Some(mut all), Some(more)) = (known, more)
            && more.len() <= room
        {
            // Nobody has seen the array that is being made.
            all.extend(more);
            let v = self.array_with(&all);
            return self.set_reg(i.a(), v);
        }
        // `f(...other)`: the call only reads the copy, so it can do without.
        let code = self.code();
        let next = code.instructions[next_pc(&code, self.pc)];
        let is_new = self.known_elements(array).is_some_and(|all| all.is_empty());
        if is_new && next.op() == Bc::CallSpread && next.x() == 0 && next.b() + 2 == i.a() {
            return self.set_reg(i.a(), other);
        }
        let leaf = Leaf {
            address: Address::of3(native::spread_array),
            name: "spread_array",
            pure: false,
        };
        let args = [
            self.convert(array, Repr::Word),
            self.convert(other, Repr::Word),
        ];
        let done = self.add(Op::CallLeaf(leaf), &args, Repr::Bool, Ty::BOOL);
        let state = Some(self.state(Reason::Shape));
        self.effect(Op::Guard(true), &[done], state);
        self.array_changed(array);
    }

    /// The elements of a plain array that is to be spread: if it is not known
    /// how many there are, as many as there have always been, up to `room`.
    fn elements_to_spread(&mut self, i: Instr, array: V, room: usize) -> Option<Vec<V>> {
        if let Some(known) = self.known_elements(array) {
            return Some(known);
        }
        let count = native::spread_length(i.x()).filter(|&n| n <= room)?;
        if self.failed(Reason::Bounds) {
            return None;
        }
        let (len, wanted) = (self.array_length(array), self.int(count as i32));
        let same = self.compare_ints(Cc::Eq, len, wanted);
        let state = Some(self.state(Reason::Bounds));
        self.effect(Op::Guard(true), &[same], state);
        let load = |k| {
            let index = self.int(k);
            self.element(array, index)
        };
        Some((0..count as i32).map(load).collect())
    }

    /// An array of a few values, each also given as a word.
    pub fn array_of(&mut self, values: Vec<(V, V)>) -> V {
        let count = values.len();
        let (shape, _) = self.rt.root_shapes();
        let id = self.use_shape(shape);
        let head = header(id, Kind::Array, flag::EXOTIC);
        let layout = inline_array(count).expect("few");
        let v = self.new_cell(layout.size, head, Ty::ARRAY);
        self.no_slots(v);
        let elements = self.add(
            Op::AddRaw(layout.elements as i32),
            &[v],
            Repr::Raw,
            Ty::NONE,
        );
        self.init(v, at::OBJECT_ELEMENTS, Place::Elements, elements);
        self.array_length_is(v, count);
        let first = self.constant(Repr::Raw, layout.elements_header);
        self.effect(
            Op::Store(Width::B8, layout.elements as i32),
            &[v, first],
            None,
        );
        let lengths = count as u64 | (layout.cap as u64) << 32;
        let lengths = self.constant(Repr::Raw, lengths);
        let at_len = layout.elements + at::ELEMENTS_LEN;
        self.effect(Op::Store(Width::B8, at_len as i32), &[v, lengths], None);
        let len = self.int(count as i32);
        self.env
            .facts
            .learn(elements, NO_VALUE, Place::ElementsLen, len);
        for (k, (value, word)) in values.into_iter().enumerate() {
            let offset = layout.elements + at::ELEMENTS_DATA + k * 8;
            self.effect(Op::Store(Width::B8, offset as i32), &[v, word], None);
            let index = self.int(k as i32);
            self.env.facts.learn(elements, index, Place::Element, value);
        }
        self.env.facts.set_shape(v, id);
        self.env.facts.writable.push(v);
        self.env.facts.dense.push(elements);
        v
    }
    fn array_length_is(&mut self, array: V, n: usize) {
        // The rest of the word is not used.
        let raw = self.constant(Repr::Raw, n as u64);
        self.effect(
            Op::Store(Width::B8, at::ARRAY_LENGTH as i32),
            &[array, raw],
            None,
        );
        let n = self.int(n as i32);
        self.env.facts.learn(array, NO_VALUE, Place::Length, n);
    }

    pub fn new_closure(&mut self, i: Instr) {
        let code = self.code();
        let unit = code.unit.clone();
        let inner = self.rt.code_of(&unit, code.functions[i.index()]);
        if inner.prototype.is_some() || inner.realm != code.realm {
            return self.by_step();
        }
        let scope = self.reg(i.b());
        let scope = self.convert(scope, Repr::Word);
        let (_, shape) = self.rt.root_shapes();
        let id = self.use_shape(shape);
        let flags = flag::LAZY_FUNCTION | inner.function_flags;
        self.refs.values.push(inner.to_value());
        let v = self.new_cell(
            at::FUNCTION_SIZE,
            header(id, Kind::Function, flags),
            Ty::FUNCTION,
        );
        self.no_slots(v);
        self.no_elements(v);
        let address = self.constant(Repr::Raw, inner.to_value().0);
        self.init(
            v,
            at::FUNCTION_CODE,
            Place::Fixed(at::FUNCTION_CODE as u32),
            address,
        );
        self.init(
            v,
            at::FUNCTION_SCOPE,
            Place::Fixed(at::FUNCTION_SCOPE as u32),
            scope,
        );
        let undefined = self.constant(Repr::Word, Value::UNDEFINED.0);
        self.effect(
            Op::Store(Width::B8, at::FUNCTION_HOME as i32),
            &[v, undefined],
            None,
        );
        self.env.facts.set_shape(v, id);
        self.set_reg(i.a(), v);
    }

    pub fn new_scope(&mut self, i: Instr) {
        let code = self.code();
        let names = code.instructions[self.pc + 1].imm();
        if names != -1 || i.c() > MAX_SCOPE {
            return self.by_step(); // `eval` looks into it.
        }
        let parent = self.reg(i.b());
        let parent = self.convert(parent, Repr::Word);
        let fill = if i.x() == 1 {
            Value::EMPTY
        } else {
            Value::UNDEFINED
        };
        let fill = self.constant(Repr::Word, fill.0);
        let v = self.scope_cell(i.c(), parent);
        for k in 0..i.c() {
            let offset = at::SCOPE_DATA + k * 8;
            self.init(v, offset, Place::Scoped(offset as u32), fill);
        }
        self.scope_sizes.insert(v, i.c());
        self.set_reg(i.a(), v);
    }
    fn scope_cell(&mut self, slots: usize, parent: V) -> V {
        let size = at::SCOPE_DATA + slots * 8;
        let head = header(slots as u32, Kind::Scope, 0);
        let v = self.new_cell(size, head, Ty::INTERNAL);
        self.init(
            v,
            at::SCOPE_PARENT,
            Place::Fixed(at::SCOPE_PARENT as u32),
            parent,
        );
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        self.effect(
            Op::Store(Width::B8, at::SCOPE_INFO as i32),
            &[v, empty],
            None,
        );
        v
    }

    /// The size of the scope that the code before this makes in a register.
    fn scope_made_before(&self, r: usize) -> Option<usize> {
        let code = self.code();
        let (mut at, mut size) = (0, None);
        while at < self.pc {
            let i = code.instructions[at];
            if i.op() == Bc::NewScope && i.a() == r {
                let plain = code.instructions[at + 1].imm() == -1 && i.c() <= MAX_SCOPE;
                size = plain.then_some(i.c());
            }
            at = next_pc(&code, at);
        }
        size
    }

    /// Checks that a scope has this many variables, and no names to be found
    /// by. Where the size is in the header, objects have their shape.
    fn check_scope(&mut self, scope: V, count: usize) {
        let state = Some(self.state(Reason::Shape));
        let word = self.convert(scope, Repr::Word);
        let op = Op::CheckShape(count as u32);
        self.add_at(op, [word], Repr::Word, Ty::INTERNAL, state);
        let op = Op::Load(Width::B8, at::SCOPE_INFO as i32);
        let info = self.add(op, &[word], Repr::Word, Ty::ALL);
        self.effect(Op::CheckWord(Value::EMPTY.0), &[info], state);
    }

    /// The copy of a scope.
    pub fn copy_scope(&mut self, i: Instr) {
        let from = self.reg(i.b());
        let count = match self.scope_sizes.get(&self.origin(from)) {
            Some(&count) => count,
            None => match self.scope_made_before(i.b()) {
                Some(count) if !self.failed(Reason::Shape) => {
                    self.check_scope(from, count);
                    count
                }
                _ => return self.by_step(),
            },
        };
        let values: Vec<V> = (0..count)
            .map(|k| {
                let offset = at::SCOPE_DATA + k * 8;
                self.load(
                    from,
                    Place::Scoped(offset as u32),
                    Width::B8,
                    offset as i32,
                    Repr::Word,
                    Ty::ALL,
                )
            })
            .collect();
        let words: Vec<V> = values
            .iter()
            .map(|&v| self.convert(v, Repr::Word))
            .collect();
        let parent = self.scope_up(from, 1);
        let parent = self.convert(parent, Repr::Word);
        let v = self.scope_cell(count, parent);
        for (k, (value, word)) in values.into_iter().zip(words).enumerate() {
            let offset = at::SCOPE_DATA + k * 8;
            self.effect(Op::Store(Width::B8, offset as i32), &[v, word], None);
            self.env
                .facts
                .learn(v, NO_VALUE, Place::Scoped(offset as u32), value);
        }
        self.scope_sizes.insert(v, count);
        self.set_reg(i.a(), v);
    }
}
