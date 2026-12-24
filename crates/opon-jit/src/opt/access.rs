//! Properties, elements, scopes and globals.

use super::build::*;
use super::bytecode::*;
use super::env::*;
use super::ir::*;
use opon_bytecode::isa::{Instr, Op as Bc, seen_index};
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::code::{Ic, IcKind};
use opon_vm::iterate::Stepper;
use opon_vm::native::{self, Found, layout as at};
use opon_vm::object::Object;
use opon_vm::shape::{SHAPE_STRING, Shape, attr};
use opon_vm::symbol::PropertyKey;
use opon_vm::typed_array::Element;

/// Of `CELL_KIND` read as 32 bits: the kind, and the flags.
const KIND_MASK: u32 = 0xFF;
const FLAGS_SHIFT: u32 = 16;

impl Builder<'_> {
    // --- Shapes ------------------------------------------------------------------------------

    /// Keeps a shape alive and its id its own for as long as the code exists.
    pub fn use_shape(&mut self, shape: Shape) -> u32 {
        if !self.refs.shapes.contains(&shape) {
            self.refs.shapes.push(shape);
        }
        shape.pin()
    }

    /// Makes sure an object has a shape. Returns it, known to be a cell.
    pub fn check_shape(&mut self, v: V, id: u32) -> V {
        if self.env.facts.shape(v) == Some(id) {
            return v;
        }
        let word = self.convert(v, Repr::Word);
        let state = Some(self.state(Reason::Shape));
        let ty = if id == SHAPE_STRING {
            Ty::STRING
        } else {
            Ty::OBJECT
        };
        let ty = self.value_ty(word).and(ty);
        let new = self.add_at(Op::CheckShape(id), [word], Repr::Word, ty, state);
        if self.constant_of(v).is_some() {
            // Nothing is better known than a constant.
            self.env.facts.set_shape(v, id);
            return v;
        }
        self.refine(v, new);
        self.env.facts.set_shape(new, id);
        new
    }

    /// An inline cache whose knowledge can be used now.
    fn usable(&self, ic: &Ic) -> Option<Option<Shape>> {
        if ic.kind == IcKind::Empty || self.failed(Reason::Shape) {
            return None;
        }
        if ic.shape == SHAPE_STRING {
            return Some(None);
        }
        self.rt.cached_shape(ic.shape).map(Some)
    }

    fn ic(&self, i: Instr) -> Ic {
        self.code().ics[i.index()]
    }

    /// Whether an access has never been made. Leaves then.
    fn unseen(&mut self, ic: &Ic) -> bool {
        let unseen = ic.kind == IcKind::Empty && ic.misses == 0 && !self.failed(Reason::Unseen);
        if unseen {
            self.exit(Reason::Unseen);
        }
        unseen
    }

    /// Reads a data property of `object` or of a prototype.
    pub fn read_found(&mut self, object: V, found: &Found) -> V {
        let base = match found.holder {
            Some(holder) => self.known(holder.into()),
            None => object,
        };
        if found.inline {
            return self.load(
                base,
                Place::Inline(found.offset),
                Width::B8,
                found.offset as i32,
                Repr::Word,
                Ty::ALL,
            );
        }
        let slots = self.load(
            base,
            Place::Slots,
            Width::B8,
            at::OBJECT_SLOTS as i32,
            Repr::Raw,
            Ty::NONE,
        );
        self.load(
            slots,
            Place::Far(found.offset),
            Width::B8,
            found.offset as i32,
            Repr::Word,
            Ty::ALL,
        )
    }

    /// Properties hold what JavaScript can see.
    pub fn visible(&mut self, v: V) -> V {
        if self.value_ty(v).may(Ty::INTERNAL) && self.f.repr(v) == Repr::Word {
            let known = self.add(Op::Refine, &[v], Repr::Word, self.value_ty(v).and(Ty::ANY));
            self.env.facts.rename(v, known);
            return known;
        }
        v
    }

    /// `object[ic.key]` through what the cache knows; `None` if it does not
    /// help. All checks come before anything is changed.
    fn get_cached(&mut self, object: V, ic: &Ic, method: bool) -> Option<V> {
        let shape = self.usable(ic)?;
        if ic.kind == IcKind::ArrayLength {
            let array = self.check_ty(object, Ty::ARRAY, Reason::Shape);
            return Some(self.array_length(array));
        }
        let Some(shape) = shape else {
            let found = self.string_method(ic)?;
            self.check_ty(object, Ty::STRING, Reason::Shape);
            self.check_epoch();
            return Some(self.read_shared(&found, method));
        };
        let found = self.rt.find_from(shape, ic.key)?;
        let Some(found) = found else {
            if ic.kind != IcKind::Absent {
                return None;
            }
            let id = self.use_shape(shape);
            self.check_shape(object, id);
            self.check_epoch();
            return Some(self.known(Value::UNDEFINED));
        };
        if found.attrs & attr::ACCESSOR != 0 {
            return self.typed_array_length(object, shape, &found);
        }
        // Objects of some kinds have properties their shape does not tell of;
        // the cache was not filled from such a one.
        let own = matches!(ic.kind, IcKind::Inline | IcKind::Slots);
        if own != found.holder.is_none() || matches!(ic.kind, IcKind::Getter | IcKind::Absent) {
            return None;
        }
        let id = self.use_shape(shape);
        let object = self.check_shape(object, id);
        if !own {
            self.check_epoch();
            return Some(self.read_shared(&found, method));
        }
        let v = self.read_found(object, &found);
        Some(self.visible(v))
    }

    /// What strings have by this name, which starts at their prototype.
    fn string_method(&self, ic: &Ic) -> Option<Found> {
        let proto = opon_vm::realm::Intrinsic::StringPrototype;
        self.primitive_method(ic, self.rt.realm.try_get(proto)?)
    }
    fn number_method(&mut self, ic: &Ic) -> Option<Found> {
        // First, as it may move the properties.
        let proto = self.rt.prototype_of_numbers()?;
        self.primitive_method(ic, proto)
    }
    fn primitive_method(&self, ic: &Ic, proto: Object) -> Option<Found> {
        if !proto.has_flag(flag::IS_PROTOTYPE) {
            // The epoch would not tell of its changes.
            return None;
        }
        let mut found = self.rt.find_from(proto.shape(self.rt), ic.key)??;
        found.holder = found.holder.or(Some(proto));
        (found.attrs & attr::ACCESSOR == 0).then_some(found)
    }

    /// Reads a property of a prototype. Methods hardly ever change, so one is
    /// taken to be what it is now, which is checked.
    pub fn read_shared(&mut self, found: &Found, method: bool) -> V {
        let holder = found.holder.expect("a prototype");
        let v = self.read_found(NO_VALUE, found);
        let now = holder.slot(holder.shape(self.rt), found.slot);
        let function = now.as_object().is_some_and(|f| f.is_callable());
        if !method || !function || self.failed(Reason::Callee) {
            return self.visible(v);
        }
        if self.constant_value(v) == Some(now) {
            return v;
        }
        let word = self.convert(v, Repr::Word);
        let state = Some(self.state(Reason::Callee));
        self.effect(Op::CheckWord(now.0), &[word], state);
        let known = self.known(now);
        self.replace(v, known);
        known
    }

    pub fn array_length(&mut self, array: V) -> V {
        if let Some(v) = self.env.facts.load(array, NO_VALUE, Place::Length) {
            return v;
        }
        let v = self.add(
            Op::Load(Width::B4, at::ARRAY_LENGTH as i32),
            &[array],
            Repr::I32,
            Ty::INT,
        );
        // Longer ones are no int32.
        let v = self.not_negative(v);
        self.env.facts.learn(array, NO_VALUE, Place::Length, v);
        v
    }
    fn not_negative(&mut self, v: V) -> V {
        if self.f.values[v as usize].range.0 >= 0 {
            return v;
        }
        let zero = self.int(0);
        let positive = self.compare_ints(Cc::Ge, v, zero);
        let state = Some(self.state(Reason::Bounds));
        self.effect(Op::Guard(true), &[positive], state);
        let known = self.add(Op::Refine, &[v], Repr::I32, Ty::INT);
        self.f.values[known as usize].range = (0, self.f.values[v as usize].range.1);
        known
    }

    /// `length` of a typed array, an accessor.
    fn typed_array_length(&mut self, object: V, shape: Shape, found: &Found) -> Option<V> {
        let getter = self.getter_of(found)?;
        let length = self
            .rt
            .intrinsic(opon_vm::realm::Intrinsic::TypedArrayLength);
        if getter != length.into() {
            return None;
        }
        let object = self.check_getter(object, shape, found);
        let object = self.check_kind(object, Kind::TypedArray);
        let n = self.load(
            object,
            Place::Typed(8),
            Width::B8,
            at::VIEW as i32 + 8,
            Repr::Raw,
            Ty::NONE,
        );
        // Zero may mean that the length has to be looked up.
        let limit = self.constant(Repr::Raw, 1 << 31);
        let zero = self.constant(Repr::Raw, 0);
        let state = Some(self.state(Reason::Bounds));
        for (cc, bound) in [(Cc::Ne, zero), (Cc::Ult, limit)] {
            let fine = self.add(Op::CmpWord(cc), &[n, bound], Repr::Bool, Ty::BOOL);
            self.effect(Op::Guard(true), &[fine], state);
        }
        let v = self.add(Op::Low32, &[n], Repr::I32, Ty::INT);
        self.f.values[v as usize].range = (1, i32::MAX);
        Some(v)
    }

    /// The getter that a prototype has for a property now.
    fn getter_of(&self, found: &Found) -> Option<Value> {
        if self.failed(Reason::Callee) {
            return None;
        }
        let holder = found.holder?;
        let slot = holder.slot(holder.shape(self.rt), found.slot);
        // SAFETY: the attribute says what the slot holds.
        Some(unsafe { opon_vm::object::Accessor::from_slot(slot) }.get())
    }

    /// Checks that reading the property of `object` still calls `getter_of`.
    /// The pair never changes, but the slot can get another one without the
    /// epoch telling.
    fn check_getter(&mut self, object: V, shape: Shape, found: &Found) -> V {
        let id = self.use_shape(shape);
        let object = self.check_shape(object, id);
        self.check_epoch();
        self.check_slot(found);
        object
    }

    /// Builds a getter of a prototype in place, if it is a small JavaScript
    /// function. Returns false, with nothing done, if not.
    pub fn inline_getter(&mut self, i: Instr) -> Built<bool> {
        let object = self.reg(i.b());
        Ok(
            match self.inline_accessor(i, IcKind::Getter, object, None)? {
                Some(v) => {
                    if let Some(v) = v {
                        self.set_reg(i.a(), v);
                    }
                    true
                }
                None => false,
            },
        )
    }
    /// The same for a setter.
    pub fn inline_setter(&mut self, i: Instr) -> Built<bool> {
        let (object, value) = (self.reg(i.a()), self.reg(i.b()));
        let done = self.inline_accessor(i, IcKind::Setter, object, Some(value))?;
        Ok(done.is_some())
    }

    /// Builds an accessor in place. Returns what it returns, if it does, or
    /// `None` when there is nothing to build.
    fn inline_accessor(
        &mut self,
        i: Instr,
        sort: IcKind,
        object: V,
        value: Option<V>,
    ) -> Built<Option<Option<V>>> {
        let ic = self.ic(i);
        if ic.kind != sort || !ic.others().is_empty() || self.failed(Reason::Callee) {
            return Ok(None);
        }
        let Some(Some(shape)) = self.usable(&ic) else {
            return Ok(None);
        };
        let Some(Some(found)) = self.rt.find_from(shape, ic.key) else {
            return Ok(None);
        };
        let Some(holder) = found.holder.filter(|_| found.attrs & attr::ACCESSOR != 0) else {
            return Ok(None);
        };
        let slot = holder.slot(holder.shape(self.rt), found.slot);
        // SAFETY: the attribute says what the slot holds.
        let pair = unsafe { opon_vm::object::Accessor::from_slot(slot) };
        let accessor = if value.is_some() {
            pair.set()
        } else {
            pair.get()
        };
        let function = |f: &opon_vm::object::Object| f.kind() == Kind::Function;
        let Some(accessor) = accessor.as_object().filter(function) else {
            return Ok(None);
        };
        let callee = opon_vm::function::js(accessor).code;
        let Some(analysis) = self.inlinable(callee, false, None) else {
            return Ok(None);
        };
        // The window goes past the registers, which have no room for one.
        let window = self.code().register_count as usize;
        let end = self.slot_of(window) + 2 + callee.register_count as i32;
        if end > native::SPARE_REGISTERS as i32 {
            return Ok(None);
        }
        let object = self.check_getter(object, shape, &found);
        let accessor = self.known(accessor.into());
        self.set_reg(window, accessor);
        self.set_reg(window + 1, object);
        let undefined = self.known(Value::UNDEFINED);
        for k in 0..callee.param_count as usize {
            let v = value.filter(|_| k == 0).unwrap_or(undefined);
            self.set_reg(window + 2 + k, v);
        }
        self.inline_refs(callee);
        // What a setter returns goes to a register that nothing uses.
        let result = if value.is_some() {
            window as Reg
        } else {
            i.a() as Reg
        };
        let v = self.inline(callee, analysis, window as Reg, 0, Value::UNDEFINED, result)?;
        Ok(Some(v))
    }

    pub fn get_property(&mut self, i: Instr) {
        let ic = self.ic(i);
        let object = self.reg(i.b());
        if i.op() == Bc::GetMethod
            && self.value_ty(object).is(Ty::NUMBER)
            && let Some(found) = self.number_method(&ic)
        {
            // Numbers have no shape, and so no cache.
            self.check_epoch();
            let v = self.read_shared(&found, true);
            return self.got_property(i, v);
        }
        if self.unseen(&ic) {
            return;
        }
        if ic.key == self.rt.names.length
            && (self.value_ty(object).is(Ty::STRING) || ic.kind == IcKind::Empty)
            && self.value_ty(object).may(Ty::STRING)
            && i.op() == Bc::GetProp
            && !self.failed(Reason::Shape)
        {
            let s = self.check_ty(object, Ty::STRING, Reason::Shape);
            let v = self.string_length(s);
            return self.set_reg(i.a(), v);
        }
        if self.simple_getter(i, &ic, object) {
            return;
        }
        let ways = self.ways(&ic, object);
        if ways.is_empty() && self.many_shapes(&ic) {
            return self.get_shared(i, object, ic.key.0);
        }
        if ways.len() > 1 {
            let next = next_pc(&self.code(), self.pc);
            let ends = self.per_shape(object, &ways, |b, object, way| {
                let v = b.get_cached(object, way, i.op() == Bc::GetMethod);
                b.got_property(i, v.expect("looked at before"));
            });
            return self.merge(ends, next);
        }
        let ic = ways.first().copied().unwrap_or(ic);
        match self.get_cached(object, &ic, i.op() == Bc::GetMethod) {
            Some(v) => self.got_property(i, v),
            None => self.by_helper(Address::of2(native::named), "named"),
        }
    }
    /// A getter of a prototype that is a built-in which nobody sees called, such
    /// as the size of a map.
    fn simple_getter(&mut self, i: Instr, ic: &Ic, object: V) -> bool {
        if ic.kind != IcKind::Getter || !ic.others().is_empty() || i.op() != Bc::GetProp {
            return false;
        }
        let Some(Some(shape)) = self.usable(ic) else {
            return false;
        };
        let found = self.rt.find_from(shape, ic.key).flatten();
        let Some(found) = found.filter(|f| f.attrs & attr::ACCESSOR != 0) else {
            return false;
        };
        let getter = self.getter_of(&found).and_then(|g| g.as_object());
        let native = |g: &opon_vm::object::Object| {
            g.kind() == Kind::NativeFunction
                && opon_vm::simple::simple(*g) == Some(opon_vm::simple::Simple::Any)
        };
        let Some(getter) = getter.filter(native) else {
            return false;
        };
        let object = self.check_getter(object, shape, &found);
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let args = [
            self.known(getter.into()),
            self.convert(object, Repr::Word),
            empty,
            empty,
            empty,
        ];
        let (address, name) = opon_vm::simple::leaf(opon_vm::simple::Simple::Any);
        let leaf = Leaf {
            address,
            name,
            pure: false,
        };
        let v = self.add(Op::CallLeaf(leaf), &args, Repr::Word, Ty::ALL);
        let v = self.check_ty(v, Ty::ANY, Reason::Shape);
        self.set_reg(i.a(), v);
        true
    }

    /// Whether objects of so many shapes, or such changing ones, come here that
    /// the shared table is the best guess.
    fn many_shapes(&self, ic: &Ic) -> bool {
        ic.kind != IcKind::Getter && (ic.misses >= Ic::MANY || self.failed(Reason::Shape))
    }

    /// Reads a property through the shared table, and where that does not know
    /// it, by the helper. A key of 0 stands for the instruction's operand.
    fn get_shared(&mut self, i: Instr, object: V, key: u64) {
        let mut args = vec![self.convert(object, Repr::Word)];
        if key == 0 {
            let key = self.reg(i.c());
            args.push(self.convert(key, Repr::Word));
        }
        let v = self.add(Op::GetShared(key), &args, Repr::Word, Ty::ALL);
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let missed = self.add(Op::CmpWord(Cc::Eq), &[v, empty], Repr::Bool, Ty::BOOL);
        let (missed, found) = self.split(missed);
        self.enter(found);
        let v = self.add(Op::Refine, &[v], Repr::Word, Ty::ANY);
        self.got_property(i, v);
        let found = self.leave();
        self.missed(missed, found, by(key == 0));
    }

    /// Puts `object[key]` into a register if the table knows it, for a key that
    /// may be known. Else `slow` does the instruction.
    pub fn get_by_name(&mut self, dst: usize, object: V, key: V, slow: impl FnOnce(&mut Self)) {
        let name = self.constant_value(key).and_then(|k| match k.as_string() {
            Some(s) => {
                // Only the constant itself is kept alive.
                let s = s.known_interned().filter(|s| !s.is_index_name())?;
                Some(s.addr()).filter(|&at| at == k.0)
            }
            None => k.is_symbol().then_some(k.0),
        });
        let mut args = vec![self.convert(object, Repr::Word)];
        if name.is_none() {
            args.push(self.convert(key, Repr::Word));
        }
        let op = Op::GetShared(name.unwrap_or(0));
        let v = self.add(op, &args, Repr::Word, Ty::ALL);
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let missed = self.add(Op::CmpWord(Cc::Eq), &[v, empty], Repr::Bool, Ty::BOOL);
        let (missed, found) = self.split(missed);
        self.enter(found);
        let v = self.add(Op::Refine, &[v], Repr::Word, Ty::ANY);
        self.set_reg(dst, v);
        let found = self.leave();
        self.missed(missed, found, slow);
    }

    /// Does the instruction in the slow way where the quick one, which got to
    /// `found`, could not.
    pub fn missed(&mut self, missed: Edge, found: Edge, slow: impl FnOnce(&mut Self)) {
        self.f.blocks[missed.from as usize].cold = true;
        self.enter(missed);
        slow(self);
        let missed = self.leave();
        let next = next_pc(&self.code(), self.pc);
        self.merge(vec![found, missed], next);
    }

    /// Assigns a property likewise. The object may get another shape.
    fn put_shared(&mut self, object: V, value: V, known: u64, key: Option<V>) {
        let args: Vec<V> = [Some(object), Some(value), key]
            .into_iter()
            .flatten()
            .map(|v| self.convert(v, Repr::Word))
            .collect();
        let op = Op::PutShared(known | opon_vm::shared::WRITE);
        let done = self.add(op, &args, Repr::Bool, Ty::BOOL);
        // There is no telling which object or property it was.
        self.clobber();
        let (found, missed) = self.split(done);
        self.missed(missed, found, by(key.is_some()));
    }

    fn got_property(&mut self, i: Instr, v: V) {
        if i.op() == Bc::GetMethod {
            let object = self.reg(i.b());
            self.set_reg(i.a() + 1, object);
        }
        self.set_reg(i.a(), v);
    }

    /// What a cache knows about the shapes an object may have here. Empty if
    /// the cache is of no use.
    fn ways(&mut self, ic: &Ic, object: V) -> Vec<Ic> {
        if self.failed(Reason::Shape) {
            return Vec::new();
        }
        let known = self.env.facts.shape(object).is_some();
        if ic.misses >= Ic::MANY && !known {
            return Vec::new(); // There are more than it holds.
        }
        let all = std::iter::once(ic).chain(ic.others()).copied();
        let all: Vec<Ic> = all.filter(|way| self.can_get(way)).collect();
        // If the shape is known already, only that way is left, even if this
        // place has not seen it yet.
        match self.env.facts.shape(object) {
            Some(id) if id != SHAPE_STRING && ic.kind != IcKind::ArrayLength => {
                let known = all.into_iter().find(|way| way.shape == id);
                known
                    .or_else(|| self.way_from(id, ic))
                    .into_iter()
                    .collect()
            }
            Some(id) => all.into_iter().filter(|way| way.shape == id).collect(),
            None => all,
        }
    }

    /// What a cache would learn about a shape.
    fn way_from(&mut self, id: u32, ic: &Ic) -> Option<Ic> {
        let special = [
            self.rt.names.length,
            self.rt.names.prototype,
            self.rt.names.name,
        ];
        if special.contains(&ic.key) {
            return None; // Objects of some kinds have these in other places.
        }
        let shape = self.rt.cached_shape(id)?;
        let kind = match self.rt.find_from(shape, ic.key)? {
            Some(found) if found.holder.is_some() => IcKind::HolderInline,
            Some(_) => IcKind::Inline,
            None => IcKind::Absent,
        };
        let way = Ic {
            shape: id,
            kind,
            others: None,
            ..*ic
        };
        self.can_get(&way).then_some(way)
    }

    /// Whether `get_cached` can use what a cache holds.
    fn can_get(&mut self, ic: &Ic) -> bool {
        let Some(shape) = self.usable(ic) else {
            return false;
        };
        let Some(shape) = shape else {
            return self.string_method(ic).is_some();
        };
        let found = self.rt.find_from(shape, ic.key);
        match ic.kind {
            IcKind::Inline | IcKind::Slots => {
                matches!(found, Some(Some(f)) if f.holder.is_none() && f.attrs & attr::ACCESSOR == 0)
            }
            IcKind::HolderInline | IcKind::HolderSlots => {
                matches!(found, Some(Some(f)) if f.holder.is_some() && f.attrs & attr::ACCESSOR == 0)
            }
            IcKind::Absent => matches!(found, Some(None)),
            _ => false,
        }
    }

    /// Builds something once for each shape an object may have, or leaves.
    /// Returns where each way ends.
    pub fn per_shape(
        &mut self,
        object: V,
        ways: &[Ic],
        mut build: impl FnMut(&mut Self, V, &Ic),
    ) -> Vec<Edge> {
        self.try_per_shape(object, ways, |b, object, way| {
            build(b, object, way);
            Ok(())
        })
        .expect("nothing here fails")
    }
    /// The same for what may turn out not to be possible.
    fn try_per_shape(
        &mut self,
        object: V,
        ways: &[Ic],
        mut build: impl FnMut(&mut Self, V, &Ic) -> Built,
    ) -> Built<Vec<Edge>> {
        let cell = self.check_ty(object, Ty::CELL, Reason::Shape);
        let mut ends = Vec::new();
        for (k, way) in ways.iter().enumerate() {
            let mut rest = None;
            if k + 1 < ways.len() {
                let is = self.add(Op::HasShape(way.shape), &[cell], Repr::Bool, Ty::BOOL);
                let (yes, no) = self.split(is);
                self.enter(yes);
                self.env.facts.set_shape(cell, way.shape);
                rest = Some(no);
            }
            // After an error this may be in the middle of a callee.
            build(self, cell, way)?;
            if self.cur.is_some() {
                ends.push(self.leave());
            }
            if let Some(rest) = rest {
                self.enter(rest);
            }
        }
        Ok(ends)
    }

    /// A method call on objects of several shapes, from looking the method up
    /// to the call at `call`: built once for each shape, so that each calls a
    /// function that is known. Returns false if this is not one.
    pub fn split_method_call(&mut self, i: Instr, call: usize) -> Built<bool> {
        let ic = self.ic(i);
        let object = self.reg(i.b());
        let ways = self.ways(&ic, object);
        if ways.len() < 2 {
            return Ok(false);
        }
        let code = self.code();
        let pc = self.pc;
        let ends = self.try_per_shape(object, &ways, |b, object, way| {
            b.move_to(pc);
            let v = b.get_cached(object, way, true).expect("looked at before");
            b.got_property(i, v);
            let mut at = next_pc(&code, pc);
            while at <= call && b.cur.is_some() {
                b.move_to(at);
                b.built += 1;
                b.instruction(&mut Vec::new())?;
                at = next_pc(&code, at);
            }
            Ok(())
        })?;
        self.move_to(call);
        if !ends.is_empty() {
            self.merge(ends, next_pc(&code, call));
        }
        Ok(true)
    }
    pub fn string_length(&mut self, s: V) -> V {
        let v = self.load(s, Place::Fixed(8), Width::B4, 8, Repr::I32, Ty::INT);
        self.f.values[v as usize].range = (0, opon_vm::string::MAX_LENGTH as i32);
        v
    }

    /// Stores into a slot whose shape has been checked.
    pub fn write_slot(&mut self, object: V, inline: bool, offset: u32, value: V) {
        let value_word = self.convert(value, Repr::Word);
        if inline {
            let place = Place::Inline(offset);
            self.effect(
                Op::Store(Width::B8, offset as i32),
                &[object, value_word],
                None,
            );
            self.wrote(object, place);
            self.env.facts.learn(object, NO_VALUE, place, value);
        } else {
            let slots = self.load(
                object,
                Place::Slots,
                Width::B8,
                at::OBJECT_SLOTS as i32,
                Repr::Raw,
                Ty::NONE,
            );
            self.effect(
                Op::Store(Width::B8, offset as i32),
                &[slots, value_word],
                None,
            );
            self.wrote(slots, Place::Far(offset));
            self.env
                .facts
                .learn(slots, NO_VALUE, Place::Far(offset), value);
        }
    }

    pub fn put_property(&mut self, i: Instr) {
        let ic = self.ic(i);
        if self.unseen(&ic) {
            return;
        }
        let object = self.reg(i.a());
        let mut ways: Vec<Ic> = Vec::new();
        let known = self.env.facts.shape(object).is_some();
        if !self.failed(Reason::Shape) && (known || ic.misses < Ic::MANY) {
            let all = std::iter::once(&ic).chain(ic.others()).copied();
            ways = all.filter(|way| self.can_put(way, i)).collect();
            if let Some(id) = self.env.facts.shape(object) {
                ways.retain(|way| way.shape == id);
            }
        }
        match ways.len() {
            0 if self.many_shapes(&ic) && i.op() == Bc::PutProp => {
                let value = self.reg(i.b());
                self.put_shared(object, value, ic.key.0, None);
            }
            0 => self.by_helper(Address::of2(native::named), "named"),
            1 => self.put_cached(object, i, &ways[0]),
            _ => {
                let next = next_pc(&self.code(), self.pc);
                let ends = self.per_shape(object, &ways, |b, object, way| {
                    b.put_cached(object, i, way);
                });
                self.merge(ends, next);
            }
        }
    }

    /// Whether `put_cached` can use what a cache holds.
    fn can_put(&mut self, ic: &Ic, i: Instr) -> bool {
        let Some(Some(shape)) = self.usable(ic) else {
            return false;
        };
        match ic.kind {
            IcKind::Inline | IcKind::Slots => {
                let writable = |f: Found| {
                    f.attrs & (attr::ACCESSOR | attr::WRITABLE) == attr::WRITABLE
                        && f.holder.is_none()
                };
                self.rt
                    .find_from(shape, ic.key)
                    .flatten()
                    .is_some_and(writable)
            }
            IcKind::AddInline => self.can_add(shape, i, ic),
            _ => false,
        }
    }

    fn put_cached(&mut self, object: V, i: Instr, ic: &Ic) {
        let shape = self.usable(ic).flatten().expect("looked at before");
        if ic.kind == IcKind::AddInline {
            return self.add_property(object, shape, i, ic);
        }
        let found = self
            .rt
            .find_from(shape, ic.key)
            .flatten()
            .expect("looked at before");
        let id = self.use_shape(shape);
        let object = self.check_shape(object, id);
        let value = self.reg(i.b());
        self.write_slot(object, found.inline, found.offset, value);
    }

    /// Whether adding a property still goes as when the cache was filled.
    fn can_add(&mut self, shape: Shape, i: Instr, ic: &Ic) -> bool {
        // Nothing on the way may object.
        let allowed = match self.rt.find_from(shape, ic.key) {
            Some(None) => true,
            Some(Some(f)) => {
                f.holder.is_some() && f.attrs & (attr::ACCESSOR | attr::WRITABLE) == attr::WRITABLE
            }
            None => false,
        };
        let Some(after) = self.rt.cached_shape(ic.new_shape) else {
            return false;
        };
        let slot = after.lookup(ic.key).map(|p| p.0);
        let plain = !shape.is_dictionary() && !after.is_dictionary();
        plain
            && (allowed || i.op() != Bc::PutProp)
            && slot == Some(shape.count())
            && shape.count() < shape.inline_cap()
    }

    /// Adds a property inside the object, as the cache has seen it done.
    fn add_property(&mut self, object: V, shape: Shape, i: Instr, ic: &Ic) {
        let after = self
            .rt
            .cached_shape(ic.new_shape)
            .expect("looked at before");
        let (from, to) = (self.use_shape(shape), self.use_shape(after));
        let object = self.check_shape(object, from);
        self.check_epoch();
        let value = self.reg(i.b());
        // A word before the shape changes: the slot must not be seen unset.
        self.convert(value, Repr::Word);
        self.effect(Op::StoreImm32(0, to), &[object], None);
        self.left_shape(from);
        self.env.facts.set_shape(object, to);
        self.write_slot(object, true, ic.offset, value);
    }

    /// Like an assignment, but for what the caches have been filled with: they
    /// know nothing of setters.
    pub fn define_property(&mut self, i: Instr) {
        self.put_property(i);
    }

    // --- Private elements ----------------------------------------------------------------------

    /// The cache of an access to a private element, and its former contents, as
    /// far as they are of use. All are for one symbol, which is checked.
    fn private_ways(&mut self, object: V, key: V) -> Option<Vec<Ic>> {
        let code = self.code();
        let ic = code.ics[code.instructions[self.pc + 1].imm() as usize];
        if self.unseen(&ic) {
            return None;
        }
        if self.failed(Reason::Shape) || self.failed(Reason::Callee) || ic.misses >= Ic::MANY {
            return Some(Vec::new());
        }
        let known = self.env.facts.shape(object);
        let all = std::iter::once(&ic).chain(ic.others()).copied();
        let ways: Vec<Ic> = all
            .filter(|way| {
                way.holder == ic.holder
                    && way.holder.is_symbol()
                    && self.rt.cached_shape(way.shape).is_some()
                    && known.is_none_or(|id| id == way.shape)
            })
            .collect();
        if !ways.is_empty() {
            self.check_function(key, ic.holder);
        }
        Some(ways)
    }

    /// `a = b.#c`
    pub fn get_private(&mut self, i: Instr) {
        let (object, key) = (self.reg(i.b()), self.reg(i.c()));
        let Some(ways) = self.private_ways(object, key) else {
            return;
        };
        if ways.is_empty() {
            return self.by_helper(Address::of2(native::private), "private");
        }
        let next = next_pc(&self.code(), self.pc);
        let ends = self.per_shape(object, &ways, |b, object, way| {
            let object = b.check_way(object, way);
            let v = b.read_found(object, &place_of(way));
            let v = b.visible(v);
            b.set_reg(i.a(), v);
        });
        self.merge(ends, next);
    }

    /// `a.#b = c`, and the same as a definition, which adds the element.
    pub fn put_private(&mut self, i: Instr) {
        let (object, key) = (self.reg(i.a()), self.reg(i.b()));
        let Some(mut ways) = self.private_ways(object, key) else {
            return;
        };
        ways.retain(|way| {
            way.kind != IcKind::AddInline || self.rt.cached_shape(way.new_shape).is_some()
        });
        if ways.is_empty() {
            return self.by_helper(Address::of2(native::private), "private");
        }
        let next = next_pc(&self.code(), self.pc);
        let ends = self.per_shape(object, &ways, |b, object, way| {
            let object = b.check_way(object, way);
            let value = b.reg(i.c());
            if way.kind == IcKind::AddInline {
                let after = b.rt.cached_shape(way.new_shape).expect("looked at before");
                let to = b.use_shape(after);
                // A word before the shape changes: the slot must not be seen
                // unset.
                b.convert(value, Repr::Word);
                b.effect(Op::StoreImm32(0, to), &[object], None);
                b.left_shape(way.shape);
                b.env.facts.set_shape(object, to);
            }
            let place = place_of(way);
            b.write_slot(object, place.inline, place.offset, value);
        });
        self.merge(ends, next);
    }

    fn check_way(&mut self, object: V, way: &Ic) -> V {
        let shape = self.rt.cached_shape(way.shape).expect("looked at before");
        let id = self.use_shape(shape);
        self.check_shape(object, id)
    }

    // --- Globals ------------------------------------------------------------------------------

    /// Checks that a global variable is where the cache says.
    fn global_place(&mut self, ic: &Ic) -> Option<(V, Found)> {
        let shape = self.usable(ic)??;
        let holder = ic.holder.as_object()?;
        if holder.shape(self.rt) != shape {
            return None;
        }
        let (slot, attrs) = shape.lookup(ic.key)?;
        let inline = slot < shape.inline_cap();
        if attrs & attr::ACCESSOR != 0 {
            return None;
        }
        let base = self.known(holder.into());
        let id = self.use_shape(shape);
        self.check_shape(base, id);
        self.check_epoch();
        Some((
            base,
            Found {
                holder: None,
                inline,
                offset: ic.offset,
                slot,
                attrs,
            },
        ))
    }

    pub fn get_global(&mut self, i: Instr) {
        let ic = self.ic(i);
        if ic.kind == IcKind::Empty && !self.failed(Reason::Unseen) {
            return self.exit(Reason::Unseen);
        }
        let Some((base, found)) = self.global_place(&ic) else {
            return self.by_helper(Address::of2(native::named), "named");
        };
        let v = self.read_found(base, &found);
        // Empty before its declaration has run.
        let v = self.check_ty(v, Ty::ANY, Reason::Bounds);
        self.set_reg(i.a(), v);
    }

    pub fn put_global(&mut self, i: Instr) {
        let ic = self.ic(i);
        if ic.kind == IcKind::Empty && !self.failed(Reason::Unseen) {
            return self.exit(Reason::Unseen);
        }
        match self.global_place(&ic) {
            Some((base, found)) if found.attrs & attr::WRITABLE != 0 => {
                let value = self.reg(i.a());
                self.write_slot(base, found.inline, found.offset, value);
            }
            _ => self.by_helper(Address::of2(native::named), "named"),
        }
    }

    // --- Scopes --------------------------------------------------------------------------------

    pub fn load_scope(&mut self, a: usize) {
        let s = self.slot_of(0) - 2;
        let f = self.read(s);
        let v = match self.constant_value(f).map(|f| f.as_object()) {
            Some(Some(f)) => self.known(opon_vm::function::js(f).scope),
            _ => self.load(
                f,
                Place::Fixed(at::FUNCTION_SCOPE as u32),
                Width::B8,
                at::FUNCTION_SCOPE as i32,
                Repr::Word,
                Ty::INTERNAL.or(Ty::NULL),
            ),
        };
        self.set_reg(a, v);
    }

    pub fn scope_up(&mut self, mut scope: V, levels: usize) -> V {
        for _ in 0..levels {
            scope = match self.constant_value(scope) {
                // SAFETY: scope registers hold scopes, as deep as counted.
                Some(known) => {
                    let parent = unsafe { opon_vm::scope::Scope::from_value(known) }.parent();
                    self.known(parent.map_or(Value::NULL, |p| p.to_value()))
                }
                None => {
                    let offset = at::SCOPE_PARENT;
                    self.load(
                        scope,
                        Place::Fixed(offset as u32),
                        Width::B8,
                        offset as i32,
                        Repr::Word,
                        Ty::INTERNAL.or(Ty::NULL),
                    )
                }
            };
        }
        scope
    }

    pub fn get_scoped(&mut self, i: Instr) {
        let scope = self.reg(i.b());
        let scope = self.scope_up(scope, i.x() as usize);
        let offset = (at::SCOPE_DATA + i.c() * 8) as u32;
        let v = self.load(
            scope,
            Place::Scoped(offset),
            Width::B8,
            offset as i32,
            Repr::Word,
            Ty::ALL,
        );
        let v = if i.op() == Bc::GetScopedCheck {
            self.check_ty(v, Ty::ANY, Reason::Bounds)
        } else {
            v
        };
        self.set_reg(i.a(), v);
    }

    pub fn put_scoped(&mut self, i: Instr) {
        let scope = self.reg(i.b());
        let scope = self.scope_up(scope, i.x() as usize);
        let value = self.reg(i.a());
        let word = self.convert(value, Repr::Word);
        let offset = (at::SCOPE_DATA + i.c() * 8) as u32;
        self.effect(Op::Store(Width::B8, offset as i32), &[scope, word], None);
        self.wrote(scope, Place::Scoped(offset));
        self.env
            .facts
            .learn(scope, NO_VALUE, Place::Scoped(offset), value);
    }

    // --- Elements ---------------------------------------------------------------------------------

    /// Makes sure a value is an object of a kind that no `Ty` stands for.
    pub fn check_kind(&mut self, v: V, kind: Kind) -> V {
        let place = Place::Fixed(at::CELL_KIND as u32);
        let wanted = self.constant(Repr::Raw, kind as u64);
        if self.env.facts.load(v, NO_VALUE, place) == Some(wanted) {
            return v;
        }
        let object = self.check_ty(v, Ty::OBJECT, Reason::Shape);
        let state = Some(self.state(Reason::Shape));
        self.effect(Op::CheckHeader(KIND_MASK, kind as u32), &[object], state);
        self.env.facts.learn(object, NO_VALUE, place, wanted);
        object
    }

    /// An index as an int. A double that is one will do, and so will -0, which
    /// is why `v` itself is not known to be the int then.
    pub fn index(&mut self, v: V) -> V {
        let word = self.f.repr(v) == Repr::Word && !self.failed(Reason::Type);
        if self.value_ty(v).is(Ty::INT) || word {
            return self.checked(v, Repr::I32, Reason::Type);
        }
        let state = Some(self.state(Reason::Bounds));
        self.add_at(
            Op::CheckInt { zero_sign: false },
            [v],
            Repr::I32,
            Ty::INT,
            state,
        )
    }

    /// Whether to use the way for a sort of access: it is the only one seen.
    fn only(&self, x: u8, of: u8) -> bool {
        x != 0 && x & !of == 0 && !self.failed(Reason::Shape)
    }

    pub fn get_index(&mut self, i: Instr) {
        let x = i.x();
        if x == 0 && !self.failed(Reason::Unseen) {
            return self.exit(Reason::Unseen);
        }
        let (object, key) = (self.reg(i.b()), self.reg(i.c()));
        if self.only(x, seen_index::ARRAY | seen_index::HOLE) {
            let array = self.check_ty(object, Ty::ARRAY, Reason::Shape);
            let index = self.index(key);
            let v = if x & seen_index::HOLE != 0 || self.failed(Reason::Bounds) {
                self.element_or_undefined(array, index)
            } else {
                self.element(array, index)
            };
            return self.set_reg(i.a(), v);
        }
        if self.only(x, seen_index::STRING) && !self.failed(Reason::Bounds) {
            let s = self.check_ty(object, Ty::STRING, Reason::Shape);
            let index = self.index(key);
            let v = self.char_at(s, index);
            return self.set_reg(i.a(), v);
        }
        if self.only(x, 0xF0)
            && !self.failed(Reason::Bounds)
            && let Some(element) = element_of(x)
        {
            let (object, index) = self.typed_index(object, key, element, 8);
            let v = self.typed_load(object, index, element);
            return self.set_reg(i.a(), v);
        }
        if x == seen_index::NAMED << seen_index::TYPED_SHIFT {
            if let Some((object, found)) = self.known_place(object, key) {
                let v = self.read_found(object, &found);
                let v = self.visible(v);
                return self.set_reg(i.a(), v);
            }
            return self.get_shared(i, object, 0);
        }
        if x == seen_index::ARGUMENTS << seen_index::TYPED_SHIFT
            && !self.failed(Reason::Shape)
            && !self.failed(Reason::Bounds)
        {
            let object = self.check_ty(object, Ty::OBJECT, Reason::Shape);
            let state = Some(self.state(Reason::Shape));
            // Then integer keys are elements and nothing else.
            let mask = (flag::EXOTIC as u32) << FLAGS_SHIFT;
            self.effect(Op::CheckHeader(mask, 0), &[object], state);
            let index = self.index(key);
            let v = self.element(object, index);
            return self.set_reg(i.a(), v);
        }
        self.by_helper(Address::of2(native::indexed), "indexed");
    }

    /// The character at an index, which must be inside the string.
    pub fn char_at(&mut self, s: V, index: V) -> V {
        let unit = self.char_code_at(s, index);
        self.char_string(unit)
    }
    /// The code unit at an index, which must be inside the string.
    pub fn char_code_at(&mut self, s: V, index: V) -> V {
        let len = self.string_length(s);
        self.check_index(index, len);
        let v = self.add(Op::CharCode, &[s, index], Repr::I32, Ty::INT);
        self.f.values[v as usize].range = (0, 0xFFFF);
        v
    }
    /// The string of one code unit.
    pub fn char_string(&mut self, unit: V) -> V {
        match self.constant_of(unit) {
            Some(bits) => {
                let s = self.rt.char_string(bits as u16);
                self.known(s.into())
            }
            None => self.add(Op::CharString, &[unit], Repr::Word, Ty::STRING),
        }
    }

    pub fn elements(&mut self, array: V) -> (V, V) {
        let elements = self.load(
            array,
            Place::Elements,
            Width::B8,
            at::OBJECT_ELEMENTS as i32,
            Repr::Raw,
            Ty::NONE,
        );
        let len = self.load(
            elements,
            Place::ElementsLen,
            Width::B4,
            at::ELEMENTS_LEN as i32,
            Repr::I32,
            Ty::INT,
        );
        if self.constant_of(len).is_none() {
            self.f.values[len as usize].range = (0, 1 << 28);
        }
        (elements, len)
    }
    fn check_index(&mut self, index: V, len: V) {
        if !self.env.facts.in_bounds.contains(&(index, len)) {
            let state = Some(self.state(Reason::Bounds));
            self.effect(Op::CheckIndex, &[index, len], state);
            self.env.facts.in_bounds.push((index, len));
        }
    }

    /// An element that exists.
    pub fn element(&mut self, array: V, index: V) -> V {
        let (elements, len) = self.elements(array);
        self.check_index(index, len);
        if let Some(v) = self.env.facts.load(elements, index, Place::Element) {
            return self.check_ty(v, Ty::ANY, Reason::Bounds);
        }
        let op = Op::LoadIndexed(Width::B8, 8, at::ELEMENTS_DATA as i32);
        let v = self.add(op, &[elements, index], Repr::Word, Ty::ALL);
        self.env.facts.learn(elements, index, Place::Element, v);
        self.check_ty(v, Ty::ANY, Reason::Bounds)
    }

    /// An element, or undefined for a hole or past the end.
    pub fn element_or_undefined(&mut self, array: V, index: V) -> V {
        // Negative indexes are other properties.
        let index = self.not_negative(index);
        // What was put into a new array just before, such as an entry.
        if let Some(elements) = self.env.facts.load(array, NO_VALUE, Place::Elements)
            && let Some(v) = self.env.facts.load(elements, index, Place::Element)
            && !self.value_ty(v).may(Ty::INTERNAL)
        {
            return v;
        }
        let (elements, len) = self.dense_elements(array);
        self.add(
            Op::ElementOrUndefined,
            &[elements, index, len],
            Repr::Word,
            Ty::ANY,
        )
    }

    /// The elements of an array for looking at what may not be there: it has
    /// no others, and nor has any prototype.
    pub fn dense_elements(&mut self, array: V) -> (V, V) {
        let (elements, len) = self.elements(array);
        self.no_indexed_prototypes();
        if !self.env.facts.dense.contains(&elements) {
            let state = Some(self.state(Reason::Shape));
            self.effect(
                Op::CheckHeader(KIND_MASK, Kind::Elements as u32),
                &[elements],
                state,
            );
            self.env.facts.dense.push(elements);
        }
        (elements, len)
    }

    fn no_indexed_prototypes(&mut self) {
        if !self.env.facts.no_indexed {
            let state = Some(self.state(Reason::Epoch));
            self.effect(Op::CheckRuntime8(at::RT_INDEXED as u32, 0), &[], state);
            self.env.facts.no_indexed = true;
        }
    }

    /// Where `o[key]` finds an own property, if it has always been the same name
    /// in the same shape. Checks both.
    fn known_place(&mut self, object: V, key: V) -> Option<(V, Found)> {
        if self.failed(Reason::Shape) || self.failed(Reason::Callee) {
            return None;
        }
        let code = self.code();
        let (shape, name) = self.rt.key_at(&code, self.pc)?;
        let found = self.rt.find_from(shape, PropertyKey(name.0)).flatten()?;
        if found.holder.is_some() || found.attrs & attr::ACCESSOR != 0 {
            return None;
        }
        self.check_function(key, name);
        let id = self.use_shape(shape);
        Some((self.check_shape(object, id), found))
    }

    pub fn put_index(&mut self, i: Instr) {
        let x = i.x();
        if x == 0 && !self.failed(Reason::Unseen) {
            return self.exit(Reason::Unseen);
        }
        let (object, key) = (self.reg(i.a()), self.reg(i.b()));
        if self.only(x, seen_index::ARRAY | seen_index::HOLE) && !self.failed(Reason::Bounds) {
            let array = self.check_ty(object, Ty::ARRAY, Reason::Shape);
            let index = self.index(key);
            self.check_writable(array);
            let value = self.reg(i.c());
            if x & seen_index::HOLE != 0 {
                // Nobody has a say in what a hole becomes.
                self.no_indexed_prototypes();
                self.put_or_append(array, index, value);
            } else {
                self.put_element(array, index, value);
            }
            return;
        }
        if self.only(x, 0xF0)
            && !self.failed(Reason::Bounds)
            && let Some(element) = element_of(x)
        {
            let value = self.reg(i.c());
            if self.value_ty(value).is(Ty::NUMBER) || !self.failed(Reason::Type) {
                let value = self.typed_value(value, element);
                let (object, index) = self.typed_index(object, key, element, 16);
                let ptr = self.typed_ptr(object);
                let size = element.size() as u8;
                self.effect(
                    Op::StoreIndexed(width_of(element), size, 0),
                    &[ptr, index, value],
                    None,
                );
                return;
            }
        }
        if x == seen_index::NAMED << seen_index::TYPED_SHIFT {
            let value = self.reg(i.c());
            if let Some((object, found)) = self.known_place(object, key)
                && found.attrs & attr::WRITABLE != 0
            {
                return self.write_slot(object, found.inline, found.offset, value);
            }
            return self.put_shared(object, value, 0, Some(key));
        }
        self.by_helper(Address::of2(native::indexed), "indexed");
    }

    fn put_element(&mut self, array: V, index: V, value: V) {
        let (elements, len) = self.elements(array);
        self.check_index(index, len);
        // Filling a hole may have to ask the prototypes.
        let old = self.element(array, index);
        debug_assert!(!self.value_ty(old).may(Ty::INTERNAL));
        self.store_element(elements, index, value);
    }
    fn store_element(&mut self, elements: V, index: V, value: V) {
        let word = self.convert(value, Repr::Word);
        let op = Op::StoreIndexed(Width::B8, 8, at::ELEMENTS_DATA as i32);
        self.effect(op, &[elements, index, word], None);
        self.wrote(elements, Place::Element);
        self.env.facts.learn(elements, index, Place::Element, value);
    }

    /// Makes sure that an array takes new elements and lets the ones it has be
    /// written.
    fn check_writable(&mut self, array: V) {
        if !self.env.facts.writable.contains(&array) {
            let state = Some(self.state(Reason::Shape));
            let refuses = flag::ELEMENTS_READONLY | flag::NON_EXTENSIBLE | flag::LENGTH_READONLY;
            let mask = (refuses as u32) << FLAGS_SHIFT;
            self.effect(Op::CheckHeader(mask, 0), &[array], state);
            self.env.facts.writable.push(array);
        }
    }

    /// The dense elements of an array that has no more places than these, and
    /// their number.
    fn full_elements(&mut self, array: V) -> (V, V) {
        self.check_writable(array);
        let (elements, len) = self.elements(array);
        let length = self.array_length(array);
        let state = Some(self.state(Reason::Bounds));
        let same = self.compare_ints(Cc::Eq, len, length);
        self.effect(Op::Guard(true), &[same], state);
        (elements, len)
    }
    /// Changes how many elements an array has, all of them dense, and its length.
    fn resize(&mut self, array: V, elements: V, len: V, length: V) {
        let word = |offset: usize| Op::Store(Width::B4, offset as i32);
        self.effect(word(at::ELEMENTS_LEN), &[elements, len], None);
        self.effect(word(at::ARRAY_LENGTH), &[array, length], None);
        let places = [
            (elements, Place::ElementsLen, len),
            (array, Place::Length, length),
        ];
        for (base, place, n) in places {
            self.wrote(base, place);
            self.env.facts.learn(base, NO_VALUE, place, n);
        }
    }

    /// `array.pop()` of an array that is not empty.
    pub fn pop(&mut self, array: V) -> V {
        let (elements, len) = self.full_elements(array);
        let zero = self.int(0);
        let state = Some(self.state(Reason::Bounds));
        let some = self.compare_ints(Cc::Gt, len, zero);
        self.effect(Op::Guard(true), &[some], state);
        let one = self.int(1);
        let last = self.int_op(IntOp::Sub, len, one);
        self.set_range(last, (0, i32::MAX - 1));
        let op = Op::LoadIndexed(Width::B8, 8, at::ELEMENTS_DATA as i32);
        let v = self.add(op, &[elements, last], Repr::Word, Ty::ALL);
        let v = self.check_ty(v, Ty::ANY, Reason::Bounds);
        // Nothing is left behind for the collector to find.
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let op = Op::StoreIndexed(Width::B8, 8, at::ELEMENTS_DATA as i32);
        self.effect(op, &[elements, last, empty], None);
        self.wrote(elements, Place::Element);
        self.resize(array, elements, last, last);
        v
    }

    /// `array.push(value)`, whose result goes to `dst`: here if there is room.
    pub fn push(&mut self, dst: usize, array: V, value: V) {
        self.no_indexed_prototypes();
        let (elements, len) = self.full_elements(array);
        let value_word = self.convert(value, Repr::Word);
        let op = Op::Load(Width::B4, at::ELEMENTS_CAP as i32);
        let cap = self.add(op, &[elements], Repr::I32, Ty::INT);
        let room = self.add(Op::Cmp(Cc::Ult), &[len, cap], Repr::Bool, Ty::BOOL);
        let (room, full) = self.split(room);
        self.enter(full);
        let leaf = Leaf {
            address: Address::of3(native::push),
            name: "push",
            pure: false,
        };
        let n = self.add(Op::CallLeaf(leaf), &[array, value_word], Repr::I32, Ty::INT);
        let zero = self.int(0);
        let done = self.add(Op::Cmp(Cc::Ne), &[n, zero], Repr::Bool, Ty::BOOL);
        let state = Some(self.state(Reason::Bounds));
        self.effect(Op::Guard(true), &[done], state);
        self.f.values[n as usize].range = (0, i32::MAX);
        self.array_changed(array);
        self.set_reg(dst, n);
        let full = self.leave();
        self.enter(room);
        self.store_element(elements, len, value);
        let one = self.int(1);
        let n = self.int_op(IntOp::Add, len, one);
        self.set_range(n, (1, i32::MAX));
        self.resize(array, elements, n, n);
        self.set_reg(dst, n);
        let room = self.leave();
        let next = next_pc(&self.code(), self.pc);
        self.merge(vec![room, full], next);
    }

    /// Stores an element, also where a hole is, or appends it when it is the next
    /// one. The array takes new elements, and no prototype has any.
    fn put_or_append(&mut self, array: V, index: V, value: V) {
        let (elements, len) = self.elements(array);
        let inside = self.add(Op::Cmp(Cc::Ult), &[index, len], Repr::Bool, Ty::BOOL);
        let (inside, outside) = self.split(inside);
        self.enter(inside);
        self.store_element(elements, index, value);
        let mut ends = vec![self.leave()];
        self.enter(outside);
        // The next one, if the elements have room for it.
        let op = Op::Load(Width::B4, at::ELEMENTS_CAP as i32);
        let cap = self.add(op, &[elements], Repr::I32, Ty::INT);
        let room = self.add(Op::Cmp(Cc::Ult), &[index, cap], Repr::Bool, Ty::BOOL);
        let (room, full) = self.split(room);
        self.enter(room);
        let next_one = self.compare_ints(Cc::Eq, index, len);
        let (next_one, beyond) = self.split(next_one);
        self.enter(next_one);
        let length = self.array_length(array);
        let one = self.int(1);
        let count = self.int_op(IntOp::Add, len, one);
        self.store_element(elements, len, value);
        // `new Array(n)` has a length before it has elements.
        let length = self.extreme(true, length, count);
        self.resize(array, elements, count, length);
        ends.push(self.leave());
        self.enter(beyond);
        // Holes in between are left to the runtime.
        let beyond = self.leave();
        self.merge(vec![full, beyond], self.pc);
        let leaf = Leaf {
            address: Address::of4(native::append),
            name: "append",
            pure: false,
        };
        let word = self.convert(value, Repr::Word);
        let done = self.add(
            Op::CallLeaf(leaf),
            &[array, index, word],
            Repr::Bool,
            Ty::BOOL,
        );
        let state = Some(self.state(Reason::Bounds));
        self.effect(Op::Guard(true), &[done], state);
        self.array_changed(array);
        ends.push(self.leave());
        let next = next_pc(&self.code(), self.pc);
        self.merge(ends, next);
    }

    // --- Iteration ---------------------------------------------------------------------------

    /// Taken to be over an array that nothing has been done to, whose elements
    /// can be read directly.
    pub fn get_iterator(&mut self, i: Instr) {
        let v = self.reg(i.b());
        let array = i.x() == 0 && self.value_ty(v).may(Ty::ARRAY) && !self.failed(Reason::Shape);
        if !array {
            return self.by_step();
        }
        let v = self.check_ty(v, Ty::ARRAY, Reason::Shape);
        let (shape, _) = self.rt.root_shapes();
        let id = self.use_shape(shape);
        let array = self.check_shape(v, id);
        let state = Some(self.state(Reason::Shape));
        self.effect(Op::CheckRuntime8(at::RT_ITERATION as u32, 0), &[], state);
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let zero = self.int(0);
        self.set_reg(i.a(), array);
        self.set_reg(i.a() + 1, empty);
        self.set_reg(i.a() + 2, zero);
    }

    /// `IterNext`, and `ForInNext`, which jump when there is no more.
    pub fn iterate(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) -> Built {
        let array = self.reg(i.b());
        let direct = i.op() == Bc::IterNext && self.value_ty(array).is(Ty::ARRAY) && {
            let next = self.reg(i.b() + 1);
            self.constant_value(next) == Some(Value::EMPTY)
        };
        if !direct && i.op() == Bc::IterNext {
            use native::iterated::*;
            if i.x() & GENERATOR != 0 {
                if i.x() & USER != 0 || !self.iterate_generator(i, out)? {
                    self.iterate_by_call(i, out);
                }
                return Ok(());
            }
            let (seen, sort) = (i.x() & (15 | USER), i.x() >> SORT & 3);
            if seen & USER != 0 {
                if seen != USER || !self.iterate_in_place(i, out)? {
                    self.iterate_by_call(i, out);
                }
                return Ok(());
            }
            if matches!(seen, SINGLE | PAIRS)
                && !self.failed(Reason::Shape)
                && !self.failed(Reason::Callee)
            {
                let stepper = Stepper::ALL[sort as usize];
                self.iterate_builtin(i, stepper, seen == PAIRS, out);
                return Ok(());
            }
        }
        if i.op() == Bc::ForInNext && !self.failed(Reason::Shape) {
            self.next_name(i, out);
            return Ok(());
        }
        if !direct {
            self.sync(&[]);
            let state = Some(self.here());
            let op = Op::CallTest(Address::of2(native::iterate), "iterate");
            let done = self.add_at(op, Args::NONE, Repr::Bool, Ty::BOOL, state);
            self.unsync();
            self.clobber();
            for r in [i.a(), i.b()] {
                let s = self.slot_of(r);
                self.env.set(s, Slot::in_memory(Ty::ALL));
            }
            if i.op() == Bc::IterNext {
                let s = self.slot_of(i.b() + 2);
                self.env.set(s, Slot::in_memory(Ty::ALL));
            }
            self.jump(i, done, true, out);
            return Ok(());
        }
        let at = self.reg(i.b() + 2);
        let at = self.checked(at, Repr::I32, Reason::Type);
        let len = self.array_length(array);
        let more = self.compare_ints(Cc::Lt, at, len);
        // Known for a literal, say.
        let known = self.constant_of(more).map(|bits| bits != 0);
        let more = if known == Some(true) {
            None
        } else if known == Some(false) {
            let edge = self.leave();
            Some((None, edge))
        } else {
            let (more, done) = self.split(more);
            Some((Some(more), done))
        };
        if let Some((more, done)) = more {
            self.enter(done);
            let undefined = self.known(Value::UNDEFINED);
            self.set_reg(i.b(), undefined);
            let target = jump_target(i, self.pc).expect("a jump");
            let block = self.contexts[self.context as usize].analysis.block_at[target];
            let edge = self.leave();
            out.push((block, edge));
            let Some(more) = more else { return Ok(()) };
            self.enter(more);
        }
        let v = self.element_or_undefined(array, at);
        let one = self.int(1);
        let next = self.int_op(IntOp::Add, at, one);
        // It is no more than the length.
        let range = (self.f.values[at as usize].range.0.max(0), i32::MAX);
        self.set_range(next, (range.0.saturating_add(1).max(1), i32::MAX));
        self.set_reg(i.b() + 2, next);
        self.set_reg(i.a(), v);
        Ok(())
    }

    /// `ForInNext` while the object has the shape that the names are from.
    fn next_name(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) {
        use opon_vm::interp::for_in;
        let state = self.reg(i.b());
        let state = self.convert(state, Repr::Word);
        let mut load = |of: V, width, at: usize, repr, ty| {
            self.add(Op::Load(width, at as i32), &[of], repr, ty)
        };
        let object = load(state, Width::B8, for_in::OBJECT, Repr::Word, Ty::OBJECT);
        let shape = load(object, Width::B4, 0, Repr::I32, Ty::INT);
        let wanted = load(state, Width::B4, for_in::SHAPE_ID, Repr::I32, Ty::INT);
        let keys = load(state, Width::B8, for_in::KEYS, Repr::Raw, Ty::NONE);
        let count = load(keys, Width::B4, at::ELEMENTS_LEN, Repr::I32, Ty::INT);
        let at = load(state, Width::B4, for_in::AT, Repr::I32, Ty::INT);
        let same = self.compare_ints(Cc::Eq, shape, wanted);
        let left = Some(self.state(Reason::Shape));
        self.effect(Op::Guard(true), &[same], left);
        let more = self.compare_ints(Cc::Lt, at, count);
        let (more, done) = self.split(more);
        let target = jump_target(i, self.pc).expect("a jump");
        let block = self.contexts[self.context as usize].analysis.block_at[target];
        out.push((block, done));
        self.enter(more);
        let op = Op::LoadIndexed(Width::B8, 8, at::ELEMENTS_DATA as i32);
        let name = self.add(op, &[keys, at], Repr::Word, Ty::ANY);
        let one = self.int(1);
        let next = self.int_op(IntOp::Add, at, one);
        // The upper half stays zero.
        let op = Op::Store(Width::B4, for_in::AT as i32);
        self.effect(op, &[state, next], None);
        self.set_reg(i.a(), name);
    }

    /// `IterNext` of a map, a set, a plain array or a string, by an iterator
    /// that has nothing unusual about it.
    fn iterate_builtin(
        &mut self,
        i: Instr,
        stepper: Stepper,
        pairs: bool,
        out: &mut Vec<(usize, Edge)>,
    ) {
        let next = self.reg(i.b() + 1);
        let original = self.rt.intrinsic(stepper.next());
        self.check_function(next, original.into());
        let iterator = self.reg(i.b());
        let args = [self.convert(iterator, Repr::Word), self.int(pairs as i32)];
        // The entries of a set are pairs that it does not have.
        let of_map = stepper == Stepper::Map;
        let at = if of_map || stepper == Stepper::Set && !pairs {
            let op = Op::StepTable { of_map, pairs };
            self.add(op, &args[..1], Repr::Raw, Ty::NONE)
        } else {
            let (address, name) = native::stepper(stepper);
            let leaf = Leaf {
                address,
                name,
                pure: false,
            };
            self.add(Op::CallLeaf(leaf), &args, Repr::Raw, Ty::NONE)
        };
        let (zero, one) = (self.constant(Repr::Raw, 0), self.constant(Repr::Raw, 1));
        let fine = self.add(Op::CmpWord(Cc::Ne), &[at, zero], Repr::Bool, Ty::BOOL);
        let state = Some(self.state(Reason::Shape));
        self.effect(Op::Guard(true), &[fine], state);
        let done = self.add(Op::CmpWord(Cc::Eq), &[at, one], Repr::Bool, Ty::BOOL);
        let (done, more) = self.split(done);
        self.enter(done);
        let undefined = self.known(Value::UNDEFINED);
        self.set_reg(i.b(), undefined);
        let target = jump_target(i, self.pc).expect("a jump");
        let block = self.contexts[self.context as usize].analysis.block_at[target];
        let edge = self.leave();
        out.push((block, edge));
        self.enter(more);
        let first = self.add(Op::Load(Width::B8, 0), &[at], Repr::Word, Ty::ANY);
        let v = if pairs {
            let second = self.add(Op::Load(Width::B8, 8), &[at], Repr::Word, Ty::ANY);
            self.array_of(vec![(first, first), (second, second)])
        } else {
            first
        };
        self.set_reg(i.a(), v);
    }

    /// `IterNext` where generators, or many a user's `next`, have been seen: they
    /// run on frames of their own, as callees do.
    fn iterate_by_call(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) {
        let v = self.call_iterator();
        let (value, iterator) = (self.slot_of(i.a()), self.slot_of(i.b()));
        for s in [iterator, iterator + 2] {
            self.env.set(s, Slot::in_memory(Ty::ALL));
        }
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let done = self.add(Op::CmpWord(Cc::Eq), &[v, empty], Repr::Bool, Ty::BOOL);
        // At the end, the value's register keeps what it had.
        let (done, more) = self.split(done);
        self.enter(done);
        let target = jump_target(i, self.pc).expect("a jump");
        let block = self.contexts[self.context as usize].analysis.block_at[target];
        let edge = self.leave();
        out.push((block, edge));
        self.enter(more);
        let v = self.add(Op::Refine, &[v], Repr::Word, Ty::ANY);
        let slot = Slot {
            v,
            clean: true,
            ty: Ty::ANY,
        };
        self.env.set(value, slot);
    }

    /// An array got longer or shorter.
    pub fn array_changed(&mut self, array: V) {
        for place in [
            Place::Elements,
            Place::Length,
            Place::ElementsLen,
            Place::Element,
        ] {
            self.wrote(array, place);
        }
    }

    // --- Typed arrays ------------------------------------------------------------------------------

    /// Checks a typed array of a known element type and an index into it.
    /// `limit` is the field of the view that bounds the index.
    fn typed_index(&mut self, object: V, key: V, element: Element, limit: u32) -> (V, V) {
        let object = self.check_kind(object, Kind::TypedArray);
        let offset = at::VIEW as u32 + 24;
        let wanted = self.constant(Repr::Raw, element as u64);
        if self.env.facts.load(object, NO_VALUE, Place::Fixed(offset)) != Some(wanted) {
            let has = self.add(
                Op::Load(Width::U8, offset as i32),
                &[object],
                Repr::I32,
                Ty::INT,
            );
            let same = self.int(element as i32);
            let same = self.compare_ints(Cc::Eq, has, same);
            let state = Some(self.state(Reason::Shape));
            self.effect(Op::Guard(true), &[same], state);
            self.env
                .facts
                .learn(object, NO_VALUE, Place::Fixed(offset), wanted);
        }
        let index = self.index(key);
        let index = self.not_negative(index);
        let len = self.load(
            object,
            Place::Typed(limit),
            Width::B8,
            (at::VIEW as u32 + limit) as i32,
            Repr::Raw,
            Ty::NONE,
        );
        self.check_index(index, len);
        (object, index)
    }
    fn typed_ptr(&mut self, object: V) -> V {
        self.load(
            object,
            Place::Typed(0),
            Width::B8,
            at::VIEW as i32,
            Repr::Raw,
            Ty::NONE,
        )
    }
    fn typed_load(&mut self, object: V, index: V, element: Element) -> V {
        let ptr = self.typed_ptr(object);
        self.load_typed(ptr, index, element.size() as u8, element)
    }
    /// The element at `index * scale` bytes from an address.
    fn load_typed(&mut self, ptr: V, index: V, scale: u8, element: Element) -> V {
        let op = Op::LoadIndexed(width_of(element), scale, 0);
        if matches!(element, Element::Float32 | Element::Float64) {
            return self.add(op, &[ptr, index], Repr::F64, Ty::DOUBLE);
        }
        let v = self.add(op, &[ptr, index], Repr::I32, Ty::INT);
        self.int_element(v, element)
    }
    /// What is known of an int that is an element of this type.
    fn int_element(&mut self, v: V, element: Element) -> V {
        self.f.values[v as usize].range = match element {
            Element::Int8 => (-128, 127),
            Element::Uint8 | Element::Uint8Clamped => (0, 255),
            Element::Int16 => (-32768, 32767),
            Element::Uint16 => (0, 65535),
            _ => FULL,
        };
        if element == Element::Uint32 {
            return self.add(Op::U32ToF64, &[v], Repr::F64, Ty::DOUBLE);
        }
        v
    }
    /// Checks a `DataView` and that an element at this place is inside it.
    /// `limit` as in `typed_index`; the element type of these is bytes.
    fn view_index(&mut self, view: V, index: V, element: Element, limit: u32) -> (V, V) {
        let view = self.check_kind(view, Kind::DataView);
        let index = self.index(index);
        let index = self.not_negative(index);
        let len = self.load(
            view,
            Place::Typed(limit),
            Width::B8,
            (at::VIEW as u32 + limit) as i32,
            Repr::Raw,
            Ty::NONE,
        );
        // The last byte. Lengths have 64 bits and ints count as unsigned there,
        // so it does not matter if this gets negative.
        let more = self.int(element.size() as i32 - 1);
        let last = self.int_op(IntOp::Add, index, more);
        self.check_index(last, len);
        (view, index)
    }
    pub fn view_get(&mut self, view: V, index: V, element: Element, little: bool) -> V {
        let (view, index) = self.view_index(view, index, element, 8);
        let ptr = self.typed_ptr(view);
        if little || element.size() == 1 {
            return self.load_typed(ptr, index, 1, element);
        }
        let width = width_of(element);
        let (narrow, repr) = match width {
            Width::F64 => (Width::B8, Repr::Raw),
            Width::I16 | Width::U16 => (Width::U16, Repr::I32),
            _ => (Width::B4, Repr::I32),
        };
        let ty = if repr == Repr::Raw { Ty::NONE } else { Ty::INT };
        let bits = self.add(Op::LoadIndexed(narrow, 1, 0), &[ptr, index], repr, ty);
        let op = Op::FromSwapped(width);
        if matches!(width, Width::F64 | Width::F32) {
            return self.add(op, &[bits], Repr::F64, Ty::DOUBLE);
        }
        let v = self.add(op, &[bits], Repr::I32, Ty::INT);
        self.int_element(v, element)
    }
    pub fn view_set(&mut self, view: V, index: V, value: V, element: Element, little: bool) {
        let (view, index) = self.view_index(view, index, element, 16);
        let mut value = self.typed_value(value, element);
        let ptr = self.typed_ptr(view);
        let mut width = width_of(element);
        if !little && element.size() > 1 {
            let wide = width == Width::F64;
            let (repr, ty) = if wide {
                (Repr::Raw, Ty::NONE)
            } else {
                (Repr::I32, Ty::INT)
            };
            value = self.add(Op::ToSwapped(width), &[value], repr, ty);
            width = match width {
                Width::F64 => Width::B8,
                Width::F32 => Width::B4,
                same => same,
            };
        }
        self.effect(Op::StoreIndexed(width, 1, 0), &[ptr, index, value], None);
    }

    /// A value as a typed array stores it.
    fn typed_value(&mut self, v: V, element: Element) -> V {
        let float = matches!(element, Element::Float32 | Element::Float64);
        if float {
            return self.checked(v, Repr::F64, Reason::Type);
        }
        if self.value_ty(v).is(Ty::INT) {
            let v = self.convert(v, Repr::I32);
            let small = self.f.values[v as usize].range;
            if element != Element::Uint8Clamped || small.0 >= 0 && small.1 <= 255 {
                return v;
            }
            return self.add(Op::ClampU8, &[v], Repr::I32, Ty::INT);
        }
        if element == Element::Uint8Clamped {
            let v = self.checked(v, Repr::F64, Reason::Type);
            let (low, high) = (self.float(0.0), self.float(255.0));
            let v = self.add(Op::FloatMin, &[v, high], Repr::F64, Ty::DOUBLE);
            let v = self.add(Op::FloatMax, &[v, low], Repr::F64, Ty::DOUBLE);
            // To the nearest integer, or the even one of two: there are no
            // fractions from here on. NaN is still that, and ends as 0.
            let large = self.float((1u64 << 52) as f64);
            let v = self.float_op(FloatOp::Add, v, large);
            let v = self.float_op(FloatOp::Sub, v, large);
            return self.truncate(v);
        }
        let v = self.checked(v, Repr::F64, Reason::Type);
        self.truncate(v)
    }
}

/// The helper for accesses by index or by name.
fn by(indexed: bool) -> impl FnOnce(&mut Builder<'_>) {
    move |b| {
        if indexed {
            b.by_helper(Address::of2(native::indexed), "indexed");
        } else {
            b.by_helper(Address::of2(native::named), "named");
        }
    }
}

/// Where a cache for private elements says that one is.
fn place_of(way: &Ic) -> Found {
    Found {
        holder: None,
        inline: way.kind != IcKind::Slots,
        offset: way.offset,
        slot: 0,
        attrs: 0,
    }
}

/// The element type feedback names, if this tier handles it.
fn element_of(x: u8) -> Option<Element> {
    let n = (x >> seen_index::TYPED_SHIFT).checked_sub(1)?;
    let element = *Element::ALL.get(n as usize)?;
    let rare = matches!(
        element,
        Element::BigInt64 | Element::BigUint64 | Element::Float16
    );
    (!rare).then_some(element)
}

fn width_of(element: Element) -> Width {
    match element {
        Element::Int8 => Width::I8,
        Element::Uint8 | Element::Uint8Clamped => Width::U8,
        Element::Int16 => Width::I16,
        Element::Uint16 => Width::U16,
        Element::Float32 => Width::F32,
        Element::Float64 => Width::F64,
        _ => Width::B4,
    }
}
