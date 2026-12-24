//! Iterators written in JavaScript, built into the loops that step them: a
//! user's `next`, and generators.
//!
//! A generator stays what it is for everybody else: its registers are read from
//! its coroutine where it goes on, and those that have changed are written back at
//! the next `yield`. In between it counts as running. An exit, or a call out of
//! its body, pushes the frame that a step would have had (`Runtime::push_inlined`).

use super::build::*;
use super::bytecode::*;
use super::calls::CLOSURE;
use super::env::*;
use super::ir::*;
use opon_bytecode::isa::{Instr, Op as Bc, resume};
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::code::Code;
use opon_vm::interp::frame_flag;
use opon_vm::machine::Address;
use opon_vm::native::{self, layout as at};
use opon_vm::object::Internal;
use opon_vm::realm::Intrinsic;
use opon_vm::shape::{Shape, attr};
use opon_vm::symbol::PropertyKey;

/// A generator with more places to go on at is stepped by calls.
const MAX_STOPS: usize = 6;

/// What is known of a generator that is being built in place.
pub struct Resumed {
    /// Its registers as they were read, which is what its coroutine still has.
    saved: Vec<(Reg, V)>,
    /// The `yield` that the coroutine has notes of.
    at: Option<usize>,
}

/// The `InitialYield` of a generator and every `yield`, unless there are too many
/// or some of a sort that is not built in place.
fn stops(code: &Code) -> Option<Vec<usize>> {
    let (mut stops, mut pc) = (Vec::new(), 0);
    while pc < code.instructions.len() {
        let i = code.instructions[pc];
        match i.op() {
            // `yield*` hands on result objects.
            Bc::Yield if i.x() & 2 != 0 => return None,
            Bc::IterResume | Bc::Await => return None,
            Bc::InitialYield | Bc::Yield => stops.push(pc),
            _ => {}
        }
        pc = next_pc(code, pc);
    }
    (stops.len() <= MAX_STOPS).then_some(stops)
}

impl Builder<'_> {
    /// `IterNext` of an iterator whose `next` is in JavaScript, with that built in
    /// place. The result object is looked into where it is returned (`end_step`),
    /// so mostly it is never made. Returns false, with nothing done, if it cannot
    /// be built.
    pub fn iterate_in_place(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) -> Built<bool> {
        let code = self.code();
        let Some(callee) = self.rt.forwarded_at(&code, self.pc) else {
            return Ok(false);
        };
        let target = jump_target(i, self.pc).expect("a jump");
        let analysis = self.contexts[self.context as usize].analysis.clone();
        // At the end, the value's register keeps what it had, which `inline` does
        // not know of. No code reads it there.
        if self.failed(CLOSURE)
            || self.failed(Reason::Type)
            || callee.is_hosted()
            || callee.function_flags & flag::CLASS != 0
            || !self.has_room(&[], callee)
            || analysis.live(target).has(i.a() as i32)
        {
            return Ok(false);
        }
        let Some(body) = self.inlinable(callee, false, Some(0)) else {
            return Ok(false);
        };
        // Undefined when it has ended, in a pattern with more elements.
        let iterator = self.reg(i.b());
        if !self.value_ty(iterator).may(Ty::OBJECT) {
            let edge = self.leave();
            out.push((analysis.block_at[target], edge));
            return Ok(true);
        }
        self.check_ty(iterator, Ty::OBJECT, Reason::Type);
        let next = self.reg(i.b() + 1);
        self.check_code(next, callee, CLOSURE);
        let (next, iterator) = (self.reg(i.b() + 1), self.reg(i.b()));
        let call = self.window_past_registers(i, &[next, iterator], &[]);
        self.fill_arguments(call, callee);
        self.inline_refs(callee);
        self.passing.clear();
        let window = call.b();
        self.finished.push(Vec::new());
        let v = self.inline(
            callee,
            body,
            window as Reg,
            frame_flag::ITERATED,
            Value::UNDEFINED,
            i.a() as Reg,
        )?;
        let finished = self.finished.pop().expect("pushed above");
        self.go_on_or_end(i, v, finished, window, out);
        Ok(true)
    }

    /// `next`, built in place, returns a result: the value goes to `place`, or the
    /// iteration ends.
    pub fn end_step(&mut self, result: V, place: i32) -> Built {
        let code = self.code();
        let refused = || Err(Refusal::Inlined(code));
        if self.f.repr(result) != Repr::Word
            || !self.value_ty(result).may(Ty::OBJECT)
            || self.failed(Reason::Shape)
        {
            return refused();
        }
        let shape = match self.env.facts.shape(result) {
            Some(id) => self.rt.cached_shape(id),
            None => self.rt.key_at(&code, self.pc).map(|seen| seen.0),
        };
        let Some(shape) = shape else {
            return refused();
        };
        let id = self.use_shape(shape);
        let result = self.check_shape(result, id);
        let (done, value) = (self.rt.names.done, self.rt.names.value);
        let Some(done) = self.read_plain(result, shape, done) else {
            return refused();
        };
        let done = self.truth(done);
        let (done, more) = match self.constant_of(done) {
            Some(0) => (None, Some(self.leave())),
            Some(_) => (Some(self.leave()), None),
            None => {
                let (done, more) = self.split(done);
                (Some(done), Some(more))
            }
        };
        if let Some(done) = done {
            self.finished.last_mut().expect("an iteration").push(done);
        }
        if let Some(more) = more {
            self.enter(more);
            let Some(v) = self.read_plain(result, shape, value) else {
                return refused();
            };
            self.write(place, v);
            let edge = self.leave();
            self.returns.last_mut().expect("an inlined call").push(edge);
        }
        Ok(())
    }

    /// A property of an object known to have a shape, unless reading it could run
    /// code.
    fn read_plain(&mut self, object: V, shape: Shape, key: PropertyKey) -> Option<V> {
        let Some(found) = self.rt.find_from(shape, key)? else {
            self.check_epoch();
            return Some(self.known(Value::UNDEFINED));
        };
        if found.attrs & attr::ACCESSOR != 0 {
            return None;
        }
        if found.holder.is_some() {
            self.check_epoch();
            return Some(self.read_shared(&found, false));
        }
        let v = self.read_found(object, &found);
        Some(self.visible(v))
    }

    /// After a step that was built in place: the loop goes on with the value, if
    /// it can, or ends. The callee's window was at register `window`.
    fn go_on_or_end(
        &mut self,
        i: Instr,
        value: Option<V>,
        finished: Vec<Edge>,
        window: usize,
        out: &mut Vec<(usize, Edge)>,
    ) {
        let own = (self.slot_of(window) + 2) as usize;
        let more = value.map(|v| {
            // Where the step left the value is no register of the caller. In code
            // with `eval` all count as needed, even those that it does not have.
            self.env.slots.truncate(own);
            self.set_reg(i.a(), v);
            self.leave()
        });
        for edge in finished {
            self.enter(edge);
            self.env.slots.truncate(own);
            self.iteration_ends(i, out);
        }
        if let Some(more) = more {
            self.enter(more);
        }
    }
    fn iteration_ends(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) {
        let undefined = self.known(Value::UNDEFINED);
        self.set_reg(i.b(), undefined);
        let target = jump_target(i, self.pc).expect("a jump");
        let block = self.contexts[self.context as usize].analysis.block_at[target];
        let edge = self.leave();
        out.push((block, edge));
    }

    // --- Generators -------------------------------------------------------------------------

    /// `IterNext` of a generator, with the code from where it goes on to the next
    /// `yield` built in place. Returns false, with nothing done, if that cannot be.
    pub fn iterate_generator(&mut self, i: Instr, out: &mut Vec<(usize, Edge)>) -> Built<bool> {
        let code = self.code();
        let Some(callee) = self.rt.forwarded_at(&code, self.pc) else {
            return Ok(false);
        };
        let target = jump_target(i, self.pc).expect("a jump");
        let analysis = self.contexts[self.context as usize].analysis.clone();
        // As for `iterate_in_place`.
        if analysis.live(target).has(i.a() as Reg) {
            return Ok(false);
        }
        let Some(ways) = self.ways_on(callee) else {
            return Ok(false);
        };

        // Undefined when it has ended, in a pattern with more elements.
        let iterator = self.reg(i.b());
        if !self.value_ty(iterator).may(Ty::OBJECT) {
            self.iteration_ends(i, out);
            return Ok(true);
        }
        let next = self.reg(i.b() + 1);
        let finished = self.step_generator(i, iterator, next, callee, ways, frame_flag::RESUMED)?;
        let value = self.cur.is_some().then(|| self.read(self.step_window()));
        self.go_on_or_end(i, value, finished, code.register_count as usize, out);
        Ok(true)
    }

    /// `next` of a generator, called directly. The result object is made here, if
    /// anybody needs it.
    pub fn next_in_place(&mut self, i: Instr) -> Built<bool> {
        let code = self.code();
        let Some(callee) = self.rt.forwarded_at(&code, self.pc) else {
            return Ok(false);
        };
        let Some(ways) = self.ways_on(callee) else {
            return Ok(false);
        };
        let (next, generator) = (self.reg(i.b()), self.reg(i.b() + 1));
        if !self.value_ty(generator).may(Ty::OBJECT) {
            return Ok(false);
        }
        let flags = frame_flag::RESUMED | frame_flag::BY_CALL;
        self.step_generator(i, generator, next, callee, ways, flags)?;
        if self.cur.is_none() {
            return Ok(true);
        }
        let window = self.step_window();
        let (value, done) = (self.read(window), self.read(window + 1));
        self.env.slots.truncate((window + 2) as usize);
        let values = [value, done].map(|v| (v, self.convert(v, Repr::Word)));
        let shape = self.rt.result_shape();
        let result = self.object_of(shape, values.into());
        self.set_reg(i.a(), result);
        Ok(true)
    }

    /// Where the callee's slot is of what is built in place at this instruction:
    /// past the registers. A step leaves its value there.
    fn step_window(&self) -> i32 {
        self.slot_of(self.code().register_count as usize)
    }

    /// The places where a generator can go on, and what is behind each of them.
    /// `None` if it cannot be built in place here.
    fn ways_on(&mut self, callee: Internal<Code>) -> Option<Vec<(usize, std::rc::Rc<Analysis>)>> {
        let given_up = [Reason::Shape, Reason::Callee, Reason::Type, CLOSURE];
        if given_up.into_iter().any(|reason| self.failed(reason))
            || !callee.flags.is_generator
            || callee.flags.is_async
            || callee.flags.needs_arguments
            || !self.can_place(callee)
            || !self.has_room(&[], callee)
        {
            return None;
        }
        let ways = stops(&callee)?.into_iter().map(|stop| {
            let body = self.analyse_from(callee, next_pc(&callee, stop))?;
            Some((stop, body))
        });
        ways.collect()
    }

    /// One step of a generator, up to the next `yield` or to its end. Its value is
    /// in the window's first slot then, and with `BY_CALL` whether it is done in the
    /// second. Without that, returns the ways on which it is.
    fn step_generator(
        &mut self,
        i: Instr,
        generator: V,
        next: V,
        callee: Internal<Code>,
        ways_on: Vec<(usize, std::rc::Rc<Analysis>)>,
        flags: u32,
    ) -> Built<Vec<Edge>> {
        let generator = self.check_kind(generator, Kind::Generator);
        let original = self.rt.intrinsic(Intrinsic::GeneratorNext);
        self.check_function(next, original.into());
        let coroutine = self.coroutine_of(generator);
        self.inline_refs(callee);
        let place = Place::Fixed(at::COROUTINE_CODE as u32);
        let wanted = self.constant(Repr::Raw, callee.to_value().0);
        if self.env.facts.load(coroutine, NO_VALUE, place) != Some(wanted) {
            let op = Op::Load(Width::B8, at::COROUTINE_CODE as i32);
            let has = self.add(op, &[coroutine], Repr::Raw, Ty::NONE);
            let same = self.add(Op::CmpWord(Cc::Eq), &[has, wanted], Repr::Bool, Ty::BOOL);
            let state = Some(self.state(CLOSURE));
            self.effect(Op::Guard(true), &[same], state);
            self.env.facts.learn(coroutine, NO_VALUE, place, wanted);
        }
        // Neither running nor done.
        let op = Op::Load(Width::U8, at::COROUTINE_STATE as i32);
        let has = self.add(op, &[coroutine], Repr::I32, Ty::INT);
        let last = self.int(at::YIELDED as i32);
        let stopped = self.compare_ints(Cc::Le, has, last);
        let state = Some(self.state(Reason::Type));
        self.effect(Op::Guard(true), &[stopped], state);

        let op = Op::Load(Width::B4, at::COROUTINE_PC as i32);
        let place = self.add(op, &[coroutine], Repr::I32, Ty::INT);
        let running = self.int(at::RUNNING as i32);
        let op = Op::Store(Width::U8, at::COROUTINE_STATE as i32);
        self.effect(op, &[coroutine, running], None);
        let base = self.step_window() + 2;
        self.keep_for_caller(self.pc, base, i.a() as Reg);
        self.env.slots.truncate(base as usize);
        // It is at one of these for certain. The start comes last.
        let mut ways = Vec::new();
        for (k, (stop, body)) in ways_on.into_iter().enumerate().rev() {
            if k == 0 {
                ways.push((stop, body, self.leave()));
                break;
            }
            let entry = self.int(next_pc(&callee, stop) as i32);
            let here = self.compare_ints(Cc::Eq, place, entry);
            let (here, elsewhere) = self.split(here);
            ways.push((stop, body, here));
            self.enter(elsewhere);
        }
        let (parent, pc) = (self.context, self.pc);
        self.returns.push(Vec::new());
        self.finished.push(Vec::new());
        for (stop, body, edge) in ways {
            self.resume_at(callee, stop, body, base, i, flags, edge)?;
            self.context = parent;
            self.move_to(pc);
        }
        let mut returns = self.returns.pop().expect("pushed above");
        let finished = self.finished.pop().expect("pushed above");
        self.cur = None;
        if !returns.is_empty() {
            let results = 1 + native::stepped_by(flags);
            for edge in &mut returns {
                edge.env.slots.truncate(base as usize + results);
            }
            self.merge_results(returns);
        }
        Ok(finished)
    }

    /// Builds what a generator does from one of its stops on.
    #[allow(clippy::too_many_arguments)]
    fn resume_at(
        &mut self,
        callee: Internal<Code>,
        stop: usize,
        analysis: std::rc::Rc<Analysis>,
        base: i32,
        i: Instr,
        flags: u32,
        edge: Edge,
    ) -> Built {
        let entry = next_pc(&callee, stop);
        let p = &self.contexts[self.context as usize];
        let context = Context {
            parent: Some(self.context),
            code: callee,
            analysis: analysis.clone(),
            base,
            call_pc: self.pc as u32,
            result: i.a() as Reg,
            flags,
            new_target: Value::UNDEFINED,
            replaces: false,
            args: Vec::new(),
            // Each way has loops of its own.
            path: path_of(p.path, self.pc, callee) ^ (stop as u64) << 8,
            depth: p.depth + 1,
        };
        self.enter(edge);
        let generator = self.reg(i.b() + native::stepped_by(flags));
        // What the `yield` evaluates to.
        let given = if flags & frame_flag::BY_CALL != 0 && i.c() > 0 {
            self.reg(i.b() + 2)
        } else {
            self.known(Value::UNDEFINED)
        };
        let coroutine = self.coroutine_of(generator);
        let registers = self.saved_registers(coroutine);
        self.contexts.push(context);
        self.context = self.contexts.len() as u32 - 1;
        self.inlined += 1;
        self.move_to(entry);
        let resumed = callee.instructions[stop];
        let is_start = resumed.op() == Bc::InitialYield;
        let is_given = |r: usize| !is_start && (r == resumed.a() || r == resumed.a() + 1);
        let mut saved = Vec::new();
        for r in -2..callee.register_count as Reg {
            if r >= 0 && (!analysis.live(entry).has(r) || is_given(r as usize)) {
                continue;
            }
            let op = Op::Load(Width::B8, (r + 2) * 8);
            let ty = if r == CALLEE { Ty::FUNCTION } else { Ty::ALL };
            let v = self.add(op, &[registers], Repr::Word, ty);
            self.write(base + r, v);
            saved.push((r, v));
        }
        if !is_start {
            self.set_reg(resumed.a(), given);
            let mode = self.int(resume::NEXT);
            self.set_reg(resumed.a() + 1, mode);
        }
        let at = (!is_start).then_some(stop);
        self.resumed.insert(self.context, Resumed { saved, at });
        let edge = self.leave();
        self.function(entry, edge)
    }

    /// Whether the activation is a generator's that was built in place.
    pub fn is_resumed(&self) -> bool {
        self.contexts[self.context as usize].flags & frame_flag::RESUMED != 0
    }
    fn coroutine_of(&mut self, generator: V) -> V {
        let offset = at::GENERATOR_COROUTINE;
        let place = Place::Fixed(offset as u32);
        self.load(
            generator,
            place,
            Width::B8,
            offset as i32,
            Repr::Raw,
            Ty::NONE,
        )
    }
    /// Where the registers of a coroutine are, which stay there until it ends.
    fn saved_registers(&mut self, coroutine: V) -> V {
        let offset = at::COROUTINE_REGISTERS;
        let place = Place::Fixed(offset as u32);
        self.load(
            coroutine,
            place,
            Width::B8,
            offset as i32,
            Repr::Raw,
            Ty::NONE,
        )
    }
    /// The coroutine of the generator that is being built in place.
    fn running_coroutine(&mut self) -> V {
        let context = &self.contexts[self.context as usize];
        let parent = &self.contexts[context.parent.expect("in place") as usize];
        let step = parent.code.instructions[context.call_pc as usize];
        let place = step.b() + native::stepped_by(context.flags);
        let iterator = parent.base + place as i32;
        let generator = self.read(iterator);
        self.coroutine_of(generator)
    }

    /// `yield` in a generator that was built in place.
    pub fn yield_in_place(&mut self, i: Instr) {
        let (pc, base) = (self.pc, self.slot_of(0));
        let analysis = self.contexts[self.context as usize].analysis.clone();
        let next = next_pc(&analysis.code, pc);
        let value = self.reg(i.b());
        let value = self.convert(value, Repr::Word);
        let coroutine = self.running_coroutine();
        let registers = self.saved_registers(coroutine);
        let resumed = &self.resumed[&self.context];
        let (saved, at) = (resumed.saved.clone(), resumed.at);
        for r in 0..analysis.code.register_count as Reg {
            // The next step gives these two.
            if !analysis.live(next).has(r) || r == i.a() as Reg || r == i.a() as Reg + 1 {
                continue;
            }
            let v = if self.env.slot(base + r).is_dead() {
                self.known(Value::UNDEFINED)
            } else {
                self.read(base + r)
            };
            let same = |s: &(Reg, V)| s.0 == r && self.origin(s.1) == self.origin(v);
            if saved.iter().any(same) {
                continue;
            }
            let word = self.convert(v, Repr::Word);
            let op = Op::Store(Width::B8, (r + 2) * 8);
            self.effect(op, &[registers, word], None);
        }
        let mut notes = vec![(Width::U8, at::COROUTINE_STATE, at::YIELDED as i32)];
        if at != Some(pc) {
            notes.extend([
                (Width::B4, at::COROUTINE_PC, next as i32),
                (Width::U16, at::COROUTINE_RESUME, i.a() as i32),
                (Width::U8, at::COROUTINE_RAW_THROW, (i.x() & 1) as i32),
                (Width::U8, at::COROUTINE_RAW_RESULT, 0),
            ]);
        }
        for (width, offset, note) in notes {
            let note = self.int(note);
            self.effect(Op::Store(width, offset as i32), &[coroutine, note], None);
        }
        self.write(base - 2, value);
        if self.contexts[self.context as usize].flags & frame_flag::BY_CALL != 0 {
            let done = self.known(Value::FALSE);
            self.write(base - 1, done);
        }
        let edge = self.leave();
        self.returns.last_mut().expect("in place").push(edge);
    }

    /// A generator that was built in place returns.
    pub fn end_generator(&mut self, value: V) -> Built {
        let coroutine = self.running_coroutine();
        let leaf = Leaf {
            address: Address::of2(native::finish_generator),
            name: "finish_generator",
            pure: false,
        };
        let value = self.convert(value, Repr::Word);
        self.add(Op::CallLeaf(leaf), &[coroutine], Repr::Raw, Ty::NONE);
        if self.contexts[self.context as usize].flags & frame_flag::BY_CALL != 0 {
            // It is a result like any other.
            let (window, done) = (self.slot_of(0) - 2, self.known(Value::TRUE));
            self.write(window, value);
            self.write(window + 1, done);
            let edge = self.leave();
            self.returns.last_mut().expect("in place").push(edge);
            return Ok(());
        }
        let edge = self.leave();
        self.finished.last_mut().expect("in place").push(edge);
        Ok(())
    }
}
