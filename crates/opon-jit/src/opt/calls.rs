//! Calls: inlined, made directly, or left to the runtime.

use super::build::*;
use super::bytecode::*;
use super::env::*;
use super::ir::*;
use opon_bytecode::isa::Instr;
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::code::FnKind;
use opon_vm::code::{Callees, Code};
use opon_vm::function::js;
use opon_vm::hosted::Method;
use opon_vm::interp::frame_flag;
use opon_vm::native::{self, Builtin, Forwarding, Found};
use opon_vm::object::{Internal, Object};
use opon_vm::shape::attr;
use opon_vm::simple::Simple;
use opon_vm::symbol::PropertyKey;
use std::rc::Rc;

/// A call that is made, for the emitter.
#[derive(Clone, Copy)]
pub struct CallSite {
    pub context: u32,
    pub pc: usize,
    pub argc: usize,
    /// Register of the window, from the outermost frame's base.
    pub window: i32,
    /// The callee's code, if that has been checked.
    pub callee: Option<Internal<Code>>,
    pub is_new: bool,
    /// Not a call but `IterNext`; see `native::iterate_at`.
    pub iterates: bool,
}

/// How to build a `new` in place.
struct Construction {
    /// `new.target`
    target: Object,
    callee: Internal<Code>,
    analysis: Rc<Analysis>,
    /// The prototype of the new object; none for a derived class, whose
    /// parent makes it.
    proto: Option<Value>,
    /// When the constructor is a `this.<method>.apply(this, arguments)` wrapper,
    /// the initializer function to inline directly and the prototype/apply
    /// lookups to guard beforehand.
    forward: Option<ForwardInit>,
}

struct ForwardInit {
    init: Object,
    method: Found,
    apply: Found,
}

/// Recognizes a zero-parameter constructor whose entire body is
/// `this.<method>.apply(this, arguments)` followed by returning `undefined`.
fn forwards_this_method_apply(callee: Internal<Code>) -> Option<(PropertyKey, PropertyKey)> {
    use opon_bytecode::isa::Op::*;
    if callee.param_count != 0
        || callee.kind == FnKind::DerivedConstructor
        || callee.function_flags & flag::CLASS != 0
    {
        return None;
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Tag {
        None,
        This,
        Args,
        Method,
        Apply,
    }
    let mut tags = vec![Tag::None; callee.register_count as usize];
    let mut method_key = None;
    let mut apply_key = None;
    let mut called = false;
    let all = &callee.instructions;
    let mut pc = 0;
    while pc < all.len() {
        let i = all[pc];
        match i.op() {
            LoadSpecial => {
                for k in 0..=i.x() as usize {
                    if let Some(slot) = tags.get_mut(i.a() + k) {
                        *slot = Tag::None;
                    }
                }
            }
            CoerceThis => {}
            LoadThis => *tags.get_mut(i.a())? = Tag::This,
            LoadArguments if i.x() != 1 => *tags.get_mut(i.a())? = Tag::Args,
            Mov => {
                let t = *tags.get(i.b())?;
                *tags.get_mut(i.a())? = t;
            }
            GetProp if *tags.get(i.b())? == Tag::This && method_key.is_none() => {
                method_key = Some(callee.ics[i.index()].key);
                *tags.get_mut(i.a())? = Tag::Method;
            }
            GetMethod if *tags.get(i.b())? == Tag::Method && apply_key.is_none() => {
                apply_key = Some(callee.ics[i.index()].key);
                *tags.get_mut(i.a())? = Tag::Apply;
                *tags.get_mut(i.a() + 1)? = Tag::Method;
            }
            Call if !called
                && i.c() == 2
                && *tags.get(i.b())? == Tag::Apply
                && *tags.get(i.b() + 1)? == Tag::Method
                && *tags.get(i.b() + 2)? == Tag::This
                && *tags.get(i.b() + 3)? == Tag::Args =>
            {
                called = true;
                *tags.get_mut(i.a())? = Tag::None;
            }
            RetUndefined if called => return Some((method_key?, apply_key?)),
            _ => return None,
        }
        pc = next_pc(&callee, pc);
    }
    None
}

/// The callee was not even a closure of the code seen. That is a guess of its
/// own, for when only `Reason::Callee` failed: functions made again and again
/// inside others are the same code every time.
pub const CLOSURE: Reason = Reason::Overflow;

/// Functions of up to this many instructions are inlined.
pub const MAX_INLINE: usize = 70;
pub const MAX_DEPTH: u32 = 6;
/// No more is inlined into a function that has become this large.
const MAX_TOTAL: usize = 1500;

/// Whether a function needs its arguments for a rest parameter only, that
/// `argc` arguments leave few enough for, and makes it before anything that
/// could leave the code or be a call.
fn takes_rest(callee: Internal<Code>, argc: usize) -> bool {
    use opon_bytecode::isa::Op::*;
    let all = &callee.instructions;
    let mentions = |i: &Instr| matches!(i.op(), LoadArguments | LoadRest | CallEval);
    // Sloppy functions show their arguments to whoever asks, but for arrows and
    // methods.
    let shows = !callee.flags.strict && callee.function_flags & flag::CONSTRUCTOR != 0;
    if shows || all.iter().filter(|i| mentions(i)).count() != 1 {
        return false;
    }
    let mut pc = 0;
    while pc < all.len() {
        match all[pc].op() {
            LoadRest => return argc.saturating_sub(all[pc].b()) <= MAX_REST,
            Mov | LoadInt | LoadConst | LoadSpecial | LoadThis | LoadCallee | LoadScope
            | NewScope => pc = next_pc(&callee, pc),
            _ => return false,
        }
    }
    false
}
/// Longer lists of arguments are not looked into.
const MAX_REST: usize = 8;

impl Builder<'_> {
    pub fn coerce_this(&mut self) {
        let s = self.slot_of(0) - 1;
        let v = self.read(s);
        let ty = self.value_ty(v);
        if ty.is(Ty::NULLISH) {
            let global = self.known(self.code().realm.global_this);
            self.write(s, global);
        } else if !ty.is(Ty::OBJECT) {
            if self.failed(Reason::Type) {
                self.by_step();
            } else {
                self.check_ty(v, Ty::OBJECT, Reason::Type);
            }
        }
    }

    pub fn call(&mut self, i: Instr) -> Built {
        if let Some(copy) = self.copy_for(i) {
            return self.call_hosted(i, copy);
        }
        let code = self.code();
        let feedback = Callees::read(code.instructions[self.pc + 1]);
        let callee = self.reg(i.b());
        let unseen = feedback == Callees::None && self.known_callee(callee).is_none();
        if unseen && !self.failed(Reason::Unseen) {
            self.exit(Reason::Unseen);
            return Ok(());
        }
        let guess = !self.failed(Reason::Callee);
        let feedback = self.known_callee(callee).unwrap_or(feedback);
        match feedback {
            Callees::One(f) if guess && f.kind() == Kind::Function => {
                self.check_function(callee, f.into());
                return self.call_code(i, js(f).code);
            }
            Callees::One(f) if guess && native::forwards(f) => {
                self.check_function(callee, f.into());
                let args = (0..i.c()).map(|k| self.reg(i.b() + 2 + k)).collect();
                let this = self.reg(i.b() + 1);
                if let Some((i, target)) = self.forward(i, f, this, args) {
                    return self.call_code(i, target);
                }
            }
            Callees::One(f)
                if guess
                    && f.kind() == Kind::NativeFunction
                    && !native::forwards(f)
                    && Method::of(f).is_none()
                    && !native::is_generator_next(self.rt, f) =>
            {
                self.check_function(callee, f.into());
                if !self.intrinsic(i, f) {
                    self.call_native(i, f);
                }
                return Ok(());
            }
            Callees::Closures(code) if !self.failed(CLOSURE) && !code.is_hosted() => {
                self.check_code(callee, code, CLOSURE);
                return self.call_code(i, code);
            }
            Callees::One(f)
                if guess && native::is_generator_next(self.rt, f) && self.next_in_place(i)? =>
            {
                return Ok(());
            }
            _ => {}
        }
        self.call_out(i, None, false);
        Ok(())
    }

    /// A function that a value is known to be, whatever has been called here.
    fn known_callee(&self, v: V) -> Option<Callees> {
        if self.constant_of(v).is_none() {
            return self.known_code(v).map(Callees::Closures);
        }
        let f = self.constant_value(v)?.as_object()?;
        let known = matches!(f.kind(), Kind::Function | Kind::NativeFunction);
        (self.f.repr(v) == Repr::Word && known).then_some(Callees::One(f))
    }

    /// Makes sure a value is this very function.
    pub fn check_function(&mut self, v: V, f: Value) {
        if self.constant_value(v) == Some(f) {
            return;
        }
        let word = self.convert(v, Repr::Word);
        let state = Some(self.state(Reason::Callee));
        self.effect(Op::CheckWord(f.0), &[word], state);
        let known = self.known(f);
        self.replace(v, known);
    }
    /// Makes sure a value is a closure of this code.
    pub fn check_code(&mut self, v: V, code: Internal<Code>, reason: Reason) {
        let place = Place::Fixed(native::layout::FUNCTION_CODE as u32);
        self.refs.values.push(code.to_value());
        let wanted = self.constant(Repr::Raw, code.to_value().0);
        if self.env.facts.load(v, NO_VALUE, place) == Some(wanted) {
            return;
        }
        let word = self.convert(v, Repr::Word);
        let state = Some(self.state(reason));
        let op = Op::CheckCode(code.to_value().0);
        let new = self.add_at(op, [word], Repr::Word, Ty::FUNCTION, state);
        self.refine(v, new);
        self.env.facts.learn(new, NO_VALUE, place, wanted);
    }
    /// `known` is what `v` is; it needs no register of its own.
    pub fn replace(&mut self, v: V, known: V) {
        for slot in self.env.slots.iter_mut() {
            if slot.v == v {
                slot.v = known;
            }
        }
        self.env.facts.rename(v, known);
    }

    /// `return f(...)` in strict code: the callee takes over the frame.
    pub fn tail_call(&mut self, i: Instr) -> Built {
        // These keep the frame, and so does what is left to the runtime below.
        if let Some(copy) = self.copy_for(i) {
            return self.call_hosted(i, copy);
        }
        let code = self.code();
        let context = &self.contexts[self.context as usize];
        let (flags, base, call_pc) = (context.flags, context.base, context.call_pc);
        let result = context.result;
        let parent = context.parent;
        let feedback = Callees::read(code.instructions[self.pc + 1]);
        let callee = self.reg(i.b());
        let unseen = feedback == Callees::None && self.known_callee(callee).is_none();
        if unseen && !self.failed(Reason::Unseen) {
            self.exit(Reason::Unseen);
            return Ok(());
        }
        let guess = !self.failed(Reason::Callee);
        let feedback = self.known_callee(callee).unwrap_or(feedback);
        let known = match feedback {
            Callees::One(f) if guess && f.kind() == Kind::Function => {
                self.check_function(callee, f.into());
                Some(js(f).code)
            }
            Callees::Closures(code) if !self.failed(CLOSURE) && !code.is_hosted() => {
                self.check_code(callee, code, CLOSURE);
                Some(code)
            }
            Callees::One(f)
                if guess && f.kind() == Kind::NativeFunction && Method::of(f).is_some() =>
            {
                self.call_out(i, None, false);
                None
            }
            Callees::One(f) if guess && f.kind() == Kind::NativeFunction => {
                self.check_function(callee, f.into());
                if !self.intrinsic(i, f) {
                    self.call_native(i, f);
                }
                None
            }
            _ if self.is_outermost() => {
                self.tail_call_any(i);
                None
            }
            _ => {
                self.call_out(i, None, false);
                None
            }
        };
        let Some(callee) = known else {
            // The result is there; the instruction after this returns it.
            return Ok(());
        };
        let is_class = callee.function_flags & flag::CLASS != 0;
        let stays = frame_flag::CONSTRUCT | frame_flag::ITERATED;
        if is_class || flags & stays != 0 || code.flags.needs_arguments {
            // These frames stay.
            return self.call_code(i, callee);
        }
        let analysis = self.inlinable(callee, false, None);
        self.fill_arguments(i, callee);
        // The window moves down over the activation's own.
        let window = self.slot_of(i.b());
        let count = 2 + (i.c() as i32).max(callee.param_count as i32);
        let passed = 2 + i.c() as i32;
        let moved: Vec<V> = (0..count).map(|k| self.read(window + k)).collect();
        let pushable =
            !callee.flags.needs_arguments && callee.realm == code.realm && !callee.is_late();
        if self.is_outermost() {
            if !pushable {
                self.tail_call_any(i);
                return Ok(());
            }
            let state = Some(self.state(Reason::Unsupported));
            self.effect(Op::CheckTail(callee.register_count), &[], state);
            moved
                .into_iter()
                .enumerate()
                .for_each(|(k, v)| self.write(k as i32 - 2, v));
            self.inline_refs(callee);
            if let Some(analysis) = analysis {
                return self.inline_tail(callee, analysis);
            }
            (-2..count - 2).for_each(|s| self.save(s));
            let site = CallSite {
                context: self.context,
                pc: self.pc,
                argc: i.c(),
                window: -2,
                callee: Some(callee),
                is_new: false,
                iterates: false,
            };
            self.sites.push(site);
            self.effect(Op::TailCallJs(self.sites.len() as u32 - 1), &[], None);
            let block = self.cur.take().expect("reachable");
            self.f.blocks[block as usize].term = Term::Stop;
            return Ok(());
        }
        // The caller of this inlined activation calls the callee instead.
        moved
            .into_iter()
            .enumerate()
            .for_each(|(k, v)| self.write(base - 2 + k as i32, v));
        let (context, pc) = (self.context, self.pc);
        let parent = parent.expect("not the outermost");
        let window = base - 2 - self.contexts[parent as usize].base;
        self.env.slots.truncate((base + count) as usize);
        self.at_call(parent, call_pc as usize);
        let v = if let Some(analysis) = analysis {
            self.inline_refs(callee);
            self.inline(callee, analysis, window, 0, Value::UNDEFINED, result)?
        } else {
            let known = pushable.then_some(callee);
            if known.is_some() {
                self.inline_refs(callee);
            }
            Some(self.call_window(base - 2, passed as usize - 2, known, false))
        };
        self.at_call(context, pc);
        if let Some(v) = v {
            self.ret(v)?;
        }
        Ok(())
    }

    /// A tail call the runtime sorts out.
    fn tail_call_any(&mut self, i: Instr) {
        self.sync(&[]);
        let state = Some(self.here());
        let v = self.add_at(Op::TailCallAny, Args::NONE, Repr::Word, Ty::ANY, state);
        self.after_call(v, i.a());
    }

    /// Goes on building as if at a call in another activation.
    fn at_call(&mut self, context: u32, pc: usize) {
        self.context = context;
        self.move_to(pc);
    }

    /// Whether a call of `callee` can be built in place. With the number of
    /// arguments, which the caller then puts in `passing`, it may have a rest
    /// parameter.
    pub fn inlinable(
        &mut self,
        callee: Internal<Code>,
        constructs: bool,
        argc: Option<usize>,
    ) -> Option<Rc<Analysis>> {
        let class = callee.function_flags & flag::CLASS != 0;
        if !self.can_place(callee)
            || callee.flags.needs_arguments && !argc.is_some_and(|n| takes_rest(callee, n))
            || callee.flags.is_async
            || callee.flags.is_generator
            || class != constructs && class
        {
            return None;
        }
        self.analyse(callee)
    }
    /// The part of that which holds for every sort of function.
    pub fn can_place(&self, callee: Internal<Code>) -> bool {
        let size = callee.instructions.len();
        size <= MAX_INLINE
            && self.built <= MAX_TOTAL
            && self.depth() < MAX_DEPTH
            && callee.realm == self.code().realm
            && !callee.native.is_null()
            && self.is_active(callee) <= if size <= 24 { 2 } else { 0 }
            && !self.not_inlined(callee)
            && self.slot_of(0) + (self.code().register_count + callee.register_count) as i32
                <= native::SPARE_REGISTERS as i32
    }

    /// Calls a function whose code is known.
    fn call_code(&mut self, i: Instr, callee: Internal<Code>) -> Built {
        if callee.function_flags & flag::CLASS != 0 {
            self.call_out(i, None, false);
            return Ok(());
        }
        if let Some(analysis) = self.inlinable(callee, false, Some(i.c())) {
            self.pass(i);
            self.fill_arguments(i, callee);
            self.inline_refs(callee);
            if let Some(v) = self.inline(
                callee,
                analysis,
                i.b() as Reg,
                0,
                Value::UNDEFINED,
                i.a() as Reg,
            )? {
                self.set_reg(i.a(), v);
            }
            return Ok(());
        }
        let known = !callee.flags.needs_arguments
            && callee.realm == self.code().realm
            && !callee.entry.is_null()
            && !callee.is_late();
        if known {
            self.inline_refs(callee);
        }
        self.call_out(i, known.then_some(callee), false);
        Ok(())
    }
    pub fn inline_refs(&mut self, callee: Internal<Code>) {
        let value = callee.to_value();
        if !self.refs.values.contains(&value) {
            self.refs.values.push(value);
        }
    }

    /// Notes the arguments of a call that is going to be inlined.
    fn pass(&mut self, i: Instr) {
        self.passing = (0..i.c()).map(|k| self.reg(i.b() + 2 + k)).collect();
    }

    /// Parameters nothing was passed for are undefined.
    pub fn fill_arguments(&mut self, i: Instr, callee: Internal<Code>) {
        for missing in i.c()..callee.param_count as usize {
            let undefined = self.known(Value::UNDEFINED);
            self.set_reg(i.b() + 2 + missing, undefined);
        }
    }

    /// Makes a call that leaves this function.
    pub fn call_out(&mut self, i: Instr, callee: Option<Internal<Code>>, is_new: bool) {
        let window = self.slot_of(i.b());
        let v = self.call_window(window, i.c(), callee, is_new);
        self.set_reg(i.a(), v);
    }

    /// Calls what is in the window at a slot. The result is in no register of
    /// the frame yet.
    pub fn call_window(
        &mut self,
        window: i32,
        argc: usize,
        callee: Option<Internal<Code>>,
        is_new: bool,
    ) -> V {
        let passed: Vec<i32> = (window..window + 2 + argc as i32).collect();
        self.sync(&passed);
        let site = CallSite {
            context: self.context,
            pc: self.pc,
            argc,
            window,
            callee,
            is_new,
            iterates: false,
        };
        self.sites.push(site);
        let op = Op::CallJs(self.sites.len() as u32 - 1);
        let v = self.add(op, &[], Repr::Word, Ty::ANY);
        self.lose_registers();
        // The callee's registers were on top of the window and all above it.
        self.env.slots.truncate((window + 2) as usize);
        self.unsync();
        v
    }

    /// Steps the iterator of the `IterNext` this is at. Gives the value, or
    /// empty. Its registers in memory have been changed.
    pub fn call_iterator(&mut self) -> V {
        self.sync(&[]);
        self.sites.push(CallSite {
            context: self.context,
            pc: self.pc,
            argc: 0,
            window: self.slot_of(0),
            callee: None,
            is_new: false,
            iterates: true,
        });
        let op = Op::CallJs(self.sites.len() as u32 - 1);
        let v = self.add(op, &[], Repr::Word, Ty::ALL);
        self.lose_registers();
        self.unsync();
        v
    }

    /// Looks through `call`, `apply` and bound functions, as `native::forward`
    /// does. Returns a call of the function at the end that can be built in
    /// place, with its window past the registers.
    fn forward(
        &mut self,
        i: Instr,
        mut f: Object,
        mut this: V,
        mut args: Vec<V>,
    ) -> Option<(Instr, Internal<Code>)> {
        for _ in 0..4 {
            let undefined = self.known(Value::UNDEFINED);
            let callee = match native::forwarding(f)? {
                Forwarding::Call => {
                    let callee = this;
                    this = undefined;
                    if !args.is_empty() {
                        this = args.remove(0);
                    }
                    callee
                }
                Forwarding::Apply => {
                    let callee = this;
                    this = args.first().copied().unwrap_or(undefined);
                    args = match args.get(1) {
                        Some(&list) if !self.value_ty(list).is(Ty::NULLISH) => {
                            self.known_elements(list)?
                        }
                        _ => Vec::new(),
                    };
                    callee
                }
                Forwarding::Bound {
                    target,
                    this: bound,
                    args: first,
                } => {
                    this = self.known(bound);
                    let first: Vec<V> = first.into_iter().map(|v| self.known(v)).collect();
                    args.splice(0..0, first);
                    self.known(target.into())
                }
            };
            let target = match self.known_callee(callee) {
                Some(Callees::One(next)) if native::forwards(next) => {
                    f = next;
                    continue;
                }
                Some(Callees::One(next)) if next.kind() == Kind::Function => js(next).code,
                Some(Callees::Closures(code)) => code,
                Some(_) => return None,
                None => {
                    let code = self.code();
                    self.rt.forwarded_at(&code, self.pc)?
                }
            };
            return self.past_registers(i, callee, this, &args, target);
        }
        None
    }

    /// A call of `target`, which `callee` is checked to be a closure of, if that
    /// can be built in place.
    fn past_registers(
        &mut self,
        i: Instr,
        callee: V,
        this: V,
        args: &[V],
        target: Internal<Code>,
    ) -> Option<(Instr, Internal<Code>)> {
        if self.failed(CLOSURE)
            || target.is_hosted()
            || target.function_flags & flag::CLASS != 0
            || !self.has_room(args, target)
        {
            return None;
        }
        self.inlinable(target, false, Some(args.len()))?;
        self.check_code(callee, target, CLOSURE);
        let i = self.window_past_registers(i, &[callee, this], args);
        Some((i, target))
    }

    // --- Lists of arguments -----------------------------------------------------------------

    /// `f(...list)`, where the list may be known.
    pub fn call_spread(&mut self, i: Instr) -> Built {
        let (f, this) = (self.reg(i.b()), self.reg(i.b() + 1));
        if let Some(args) = self.spread_arguments(i) {
            let found = match self.known_callee(f) {
                Some(Callees::One(f)) if native::forwards(f) => self.forward(i, f, this, args),
                Some(Callees::One(next)) if next.kind() == Kind::Function => {
                    self.past_registers(i, f, this, &args, js(next).code)
                }
                Some(Callees::Closures(code)) => self.past_registers(i, f, this, &args, code),
                Some(_) => None,
                None => {
                    let code = self.code();
                    let target = self.rt.forwarded_at(&code, self.pc);
                    target.and_then(|t| self.past_registers(i, f, this, &args, t))
                }
            };
            if let Some((i, target)) = found {
                return self.call_code(i, target);
            }
        }
        let window = self.slot_of(i.b());
        let v = self.call_window(window, 1, None, false);
        self.set_reg(i.a(), v);
        Ok(())
    }

    /// What is in the array that a call takes its arguments from.
    fn spread_arguments(&mut self, i: Instr) -> Option<Vec<V>> {
        let list = self.reg(i.b() + 2);
        self.known_elements(list)
    }

    /// Whether `callee` fits past the registers with these arguments.
    pub fn has_room(&self, args: &[V], callee: Internal<Code>) -> bool {
        let window = self.code().register_count as usize;
        let count = args.len().max(callee.register_count as usize);
        self.slot_of(window) + 2 + count as i32 <= native::SPARE_REGISTERS as i32
    }
    /// Puts callee, `this` and arguments into a window past the registers, which
    /// have no room for more arguments than were written down. Returns the call
    /// with that window.
    pub fn window_past_registers(&mut self, i: Instr, first: &[V; 2], args: &[V]) -> Instr {
        let window = self.code().register_count as usize;
        for (k, &v) in first.iter().chain(args).enumerate() {
            self.set_reg(window + k, v);
        }
        let (a, b, c) = (i.a() as u16, window as u16, args.len() as u16);
        Instr::abc(i.op(), 0, a, b, c)
    }

    /// The rest parameter of an inlined function. Returns false if this is
    /// none.
    pub fn load_rest(&mut self, i: Instr) -> bool {
        let context = &self.contexts[self.context as usize];
        if context.parent.is_none() || context.replaces {
            return false;
        }
        let rest = context.args.get(i.b()..).unwrap_or(&[]).to_vec();
        let v = self.array_with(&rest);
        self.set_reg(i.a(), v);
        true
    }

    // --- Built-in functions -----------------------------------------------------------------

    /// Calls a native function, which has been checked: by a leaf if nobody could
    /// tell, else with everything where others may look at it.
    fn call_native(&mut self, i: Instr, f: Object) {
        let slow = |b: &mut Self| {
            b.by_helper(Address::of2(native::call_native), "call_native");
        };
        let asked = match native::builtin(f) {
            Some(Builtin::HasOwn) if i.c() == 2 => Some((2, 3)),
            Some(Builtin::HasOwnProperty) if i.c() == 1 => Some((1, 2)),
            _ => None,
        };
        if let Some((object, key)) = asked {
            let (object, key) = (self.reg(i.b() + object), self.reg(i.b() + key));
            if self.has_name(i.a(), object, key, true) {
                return;
            }
        }
        if i.c() == 2 && !self.failed(Reason::Type) {
            let (object, key) = (self.reg(i.b() + 2), self.reg(i.b() + 3));
            match native::builtin(f) {
                Some(Builtin::ReflectGet) if self.value_ty(object).may(Ty::OBJECT) => {
                    let object = self.check_ty(object, Ty::OBJECT, Reason::Type);
                    return self.get_by_name(i.a(), object, key, slow);
                }
                Some(Builtin::ReflectHas) => {
                    let has = (Address::of3(native::has_key), "has_key");
                    return self.ask_leaf(i.a(), [key, object], has, slow);
                }
                _ => {}
            }
        }
        let same_realm = opon_vm::function::native(f).realm == self.code().realm;
        let sort = opon_vm::simple::simple(f).filter(|_| same_realm);
        let Some(sort) = sort.filter(|_| i.c() <= opon_vm::simple::MAX_ARGS) else {
            return slow(self);
        };
        let window: Vec<V> = (0..i.c() + 2).map(|k| self.reg(i.b() + k)).collect();
        // Where an object is given that must not be one, it is of no use.
        let objects = |v: &V| self.value_ty(*v).is(Ty::OBJECT);
        if sort == Simple::Primitives && window[1..].iter().any(objects) {
            return slow(self);
        }
        let mut args = [self.constant(Repr::Word, Value::EMPTY.0); 5];
        for (arg, &v) in args.iter_mut().zip(&window) {
            *arg = self.convert(v, Repr::Word);
        }
        let (address, name) = opon_vm::simple::leaf(sort);
        let leaf = Leaf {
            address,
            name,
            pure: false,
        };
        // Nobody can tell equal primitives apart.
        let op = match sort {
            Simple::Primitives => Op::PureLeaf(leaf),
            _ => Op::CallLeaf(leaf),
        };
        let v = self.add(op, &args, Repr::Word, Ty::ALL);
        let empty = self.constant(Repr::Word, Value::EMPTY.0);
        let missed = self.add(Op::CmpWord(Cc::Eq), &[v, empty], Repr::Bool, Ty::BOOL);
        let (missed, found) = self.split(missed);
        self.enter(found);
        let v = self.add(Op::Refine, &[v], Repr::Word, Ty::ANY);
        self.set_reg(i.a(), v);
        let found = self.leave();
        self.missed(missed, found, slow);
    }

    /// The argument of a `DataView` method that says how the bytes are ordered,
    /// if that is known by now.
    fn little_endian(&mut self, i: Instr, at: usize) -> Option<bool> {
        if i.c() <= at {
            return Some(false);
        }
        let v = self.reg(i.b() + 2 + at);
        match self.constant_value(v)? {
            Value::TRUE => Some(true),
            Value::FALSE | Value::UNDEFINED => Some(false),
            _ => None,
        }
    }

    /// Does a call of a native function in place. Returns false, with nothing
    /// done but checks, if this is not one or not a usual use of it.
    fn intrinsic(&mut self, i: Instr, f: Object) -> bool {
        let Some(builtin) = native::builtin(f) else {
            return false;
        };
        let failed = [Reason::Type, Reason::Shape, Reason::Bounds]
            .iter()
            .any(|&r| self.failed(r));
        if failed {
            return false;
        }
        let args = i.b() + 2;
        let v = match (builtin, i.c()) {
            (Builtin::Random, _) => {
                let leaf = Leaf {
                    address: Address::of1(native::random),
                    name: "random",
                    pure: false,
                };
                self.add(Op::CallLeaf(leaf), &[], Repr::F64, Ty::DOUBLE)
            }
            (Builtin::Abs | Builtin::Floor | Builtin::Ceil | Builtin::Trunc | Builtin::Sqrt, 1) => {
                let v = self.reg(args);
                self.rounding(builtin, v)
            }
            (Builtin::Unary(address, name), 1) => {
                let v = self.reg(args);
                let v = self.checked(v, Repr::F64, Reason::Type);
                let leaf = Leaf {
                    address,
                    name,
                    pure: true,
                };
                self.add(Op::CallLeaf(leaf), &[v], Repr::F64, Ty::DOUBLE)
            }
            (Builtin::Binary(address, name), 2) => {
                let (x, y) = (self.reg(args), self.reg(args + 1));
                let x = self.checked(x, Repr::F64, Reason::Type);
                let y = self.checked(y, Repr::F64, Reason::Type);
                let leaf = Leaf {
                    address,
                    name,
                    pure: true,
                };
                self.add(Op::CallLeaf(leaf), &[x, y], Repr::F64, Ty::DOUBLE)
            }
            (Builtin::Min | Builtin::Max, 2) => {
                let (x, y) = (self.reg(args), self.reg(args + 1));
                self.extreme(builtin == Builtin::Max, x, y)
            }
            (Builtin::Imul, 2) => {
                let (x, y) = (self.reg(args), self.reg(args + 1));
                let (x, y) = (self.as_int32(x), self.as_int32(y));
                self.int_op(IntOp::Mul, x, y)
            }
            (Builtin::CharCodeAt | Builtin::CharAt, 1) => {
                let s = self.reg(i.b() + 1);
                let s = self.check_ty(s, Ty::STRING, Reason::Shape);
                let index = self.reg(args);
                let index = self.index(index);
                if builtin == Builtin::CharAt {
                    self.char_at(s, index)
                } else {
                    self.char_code_at(s, index)
                }
            }
            (Builtin::CodePointAt, 1) => {
                let s = self.reg(i.b() + 1);
                let s = self.check_ty(s, Ty::STRING, Reason::Shape);
                let index = self.reg(args);
                let index = self.index(index);
                let unit = self.char_code_at(s, index);
                // The first half of a pair needs the second.
                let (mask, half) = (self.int(0xFC00), self.int(0xD800));
                let high = self.int_op(IntOp::And, unit, mask);
                let whole = self.compare_ints(Cc::Ne, high, half);
                let state = Some(self.state(Reason::Bounds));
                self.effect(Op::Guard(true), &[whole], state);
                unit
            }
            (Builtin::Slice | Builtin::Substring, 1 | 2) => {
                let s = self.reg(i.b() + 1);
                let (from, to) = (self.reg(args), (i.c() == 2).then(|| self.reg(args + 1)));
                let to = to.filter(|&v| !self.value_ty(v).is(Ty::UNDEFINED));
                let ints = std::iter::once(from).chain(to);
                let fits = ints.clone().all(|v| self.value_ty(v).may(Ty::INT));
                if !fits || !self.value_ty(s).may(Ty::STRING) {
                    return false;
                }
                let s = self.check_ty(s, Ty::STRING, Reason::Shape);
                self.part_of(s, from, to, builtin == Builtin::Slice)
            }
            (Builtin::FromCharCode, 1) => {
                let unit = self.reg(args);
                let unit = self.as_int32(unit);
                let mask = self.int(0xFFFF);
                let unit = self.int_op(IntOp::And, unit, mask);
                self.char_string(unit)
            }
            (Builtin::ViewGet(element), 1 | 2) => {
                let Some(little) = self.little_endian(i, 1) else {
                    return false;
                };
                let (view, index) = (self.reg(i.b() + 1), self.reg(args));
                self.view_get(view, index, element, little)
            }
            (Builtin::ViewSet(element), 2 | 3) => {
                let Some(little) = self.little_endian(i, 2) else {
                    return false;
                };
                let (view, index) = (self.reg(i.b() + 1), self.reg(args));
                let value = self.reg(args + 1);
                self.view_set(view, index, value, element, little);
                self.known(Value::UNDEFINED)
            }
            (Builtin::ObjectCreate, 1) => {
                let proto = self.reg(args);
                let known = self.constant_value(proto).or_else(|| {
                    let code = self.code();
                    let guess = self.rt.prototype_at(&code, self.pc)?;
                    let word = self.convert(proto, Repr::Word);
                    let state = Some(self.state(Reason::Type));
                    self.effect(Op::CheckWord(guess.0), &[word], state);
                    let known = self.known(guess);
                    self.replace(proto, known);
                    Some(guess)
                });
                let Some(proto) = known.and_then(|p| p.as_object()) else {
                    return false;
                };
                // Every such object has made it a prototype already.
                let shape = self.rt.shape_of_instances(proto);
                self.new_plain_object(shape)
            }
            (Builtin::Push, 1) => {
                let array = self.reg(i.b() + 1);
                let array = self.check_ty(array, Ty::ARRAY, Reason::Shape);
                let value = self.reg(args);
                self.push(i.a(), array, value);
                return true;
            }
            (Builtin::Pop, 0) => {
                let array = self.reg(i.b() + 1);
                let array = self.check_ty(array, Ty::ARRAY, Reason::Shape);
                self.pop(array)
            }
            (Builtin::ArrayAt, 1) => {
                let array = self.reg(i.b() + 1);
                let array = self.check_ty(array, Ty::ARRAY, Reason::Shape);
                let index = self.reg(args);
                let index = self.index(index);
                let len = self.array_length(array);
                // Negative ones count from the end.
                let shift = self.int(31);
                let sign = self.int_op(IntOp::Sar, index, shift);
                let by = self.int_op(IntOp::And, sign, len);
                let index = self.int_op(IntOp::Add, index, by);
                self.element_or_undefined(array, index)
            }
            (Builtin::MapGet, 1) => {
                let v = self.collection("map_get", Address::of3(native::map_get), i);
                self.check_ty(v, Ty::ANY, Reason::Shape)
            }
            (Builtin::MapHas | Builtin::SetHas, 1) => {
                let (name, address) = if builtin == Builtin::MapHas {
                    ("map_has", Address::of3(native::map_has))
                } else {
                    ("set_has", Address::of3(native::set_has))
                };
                let v = self.collection(name, address, i);
                let v = self.add(Op::Low32, &[v], Repr::I32, Ty::INT);
                let other = self.int(2);
                let fine = self.add(Op::Cmp(Cc::Ne), &[v, other], Repr::Bool, Ty::BOOL);
                let state = Some(self.state(Reason::Shape));
                self.effect(Op::Guard(true), &[fine], state);
                let zero = self.int(0);
                self.add(Op::Cmp(Cc::Ne), &[v, zero], Repr::Bool, Ty::BOOL)
            }
            (Builtin::MapSet, 2) | (Builtin::SetAdd, 1) => {
                let (name, address) = if builtin == Builtin::MapSet {
                    ("map_set", Address::of4(native::map_set))
                } else {
                    ("set_add", Address::of3(native::set_add))
                };
                let v = self.collection(name, address, i);
                let v = self.add(Op::Low32, &[v], Repr::I32, Ty::INT);
                let zero = self.int(0);
                let fine = self.add(Op::Cmp(Cc::Ne), &[v, zero], Repr::Bool, Ty::BOOL);
                let state = Some(self.state(Reason::Shape));
                self.effect(Op::Guard(true), &[fine], state);
                self.reg(i.b() + 1)
            }
            _ => return false,
        };
        self.set_reg(i.a(), v);
        true
    }

    /// A method of a map or set with `this` and the arguments of the call. It
    /// does nothing, and says so, if `this` is something else.
    fn collection(&mut self, name: &'static str, address: Address, i: Instr) -> V {
        let args: Vec<V> = (0..=i.c())
            .map(|k| {
                let v = self.reg(i.b() + 1 + k);
                self.convert(v, Repr::Word)
            })
            .collect();
        let leaf = Leaf {
            address,
            name,
            pure: false,
        };
        let (repr, ty) = if name == "map_get" {
            (Repr::Word, Ty::ALL)
        } else {
            (Repr::Raw, Ty::NONE)
        };
        self.add(Op::CallLeaf(leaf), &args, repr, ty)
    }

    fn rounding(&mut self, builtin: Builtin, v: V) -> V {
        let int = self.value_ty(v).is(Ty::INT);
        if int && builtin != Builtin::Sqrt {
            let x = self.convert(v, Repr::I32);
            let range = self.f.values[x as usize].range;
            if builtin != Builtin::Abs || range.0 >= 0 {
                return x;
            }
            if range.0 > i32::MIN {
                // Flips all bits and adds one if the sign is set.
                let shift = self.int(31);
                let sign = self.int_op(IntOp::Sar, x, shift);
                let flipped = self.int_op(IntOp::Xor, x, sign);
                let v = self.int_op(IntOp::Sub, flipped, sign);
                self.f.values[v as usize].range = (0, i32::MAX);
                return v;
            }
        }
        let x = self.checked(v, Repr::F64, Reason::Type);
        let f = match builtin {
            Builtin::Abs => FloatFn::Abs,
            Builtin::Sqrt => FloatFn::Sqrt,
            Builtin::Floor => FloatFn::Floor,
            Builtin::Ceil => FloatFn::Ceil,
            _ => FloatFn::Trunc,
        };
        self.float_fn(f, x)
    }

    pub fn extreme(&mut self, max: bool, x: V, y: V) -> V {
        if self.value_ty(x).is(Ty::INT) && self.value_ty(y).is(Ty::INT) {
            let (x, y) = (self.convert(x, Repr::I32), self.convert(y, Repr::I32));
            let v = self.add(
                if max { Op::IntMax } else { Op::IntMin },
                &[x, y],
                Repr::I32,
                Ty::INT,
            );
            let (a, b) = (
                self.f.values[x as usize].range,
                self.f.values[y as usize].range,
            );
            self.f.values[v as usize].range = if max {
                (a.0.max(b.0), a.1.max(b.1))
            } else {
                (a.0.min(b.0), a.1.min(b.1))
            };
            return v;
        }
        let x = self.checked(x, Repr::F64, Reason::Type);
        let y = self.checked(y, Repr::F64, Reason::Type);
        self.add(
            if max { Op::FloatMax } else { Op::FloatMin },
            &[x, y],
            Repr::F64,
            Ty::DOUBLE,
        )
    }

    fn as_int32(&mut self, v: V) -> V {
        if self.value_ty(v).is(Ty::INT) {
            return self.convert(v, Repr::I32);
        }
        if self.f.repr(v) == Repr::Word && !self.value_ty(v).is(Ty::NUMBER) {
            return self.checked(v, Repr::I32, Reason::Type);
        }
        let v = self.checked(v, Repr::F64, Reason::Type);
        self.truncate(v)
    }

    // --- Construction ---------------------------------------------------------------------

    pub fn construct(&mut self, i: Instr) -> Built {
        let code = self.code();
        let feedback = Callees::read(code.instructions[self.pc + 1]);
        if feedback == Callees::None && !self.failed(Reason::Unseen) {
            self.exit(Reason::Unseen);
            return Ok(());
        }
        if let Callees::One(f) = feedback
            && !self.failed(Reason::Callee)
            && let Some(plan) = self.can_construct(f, f, i.c())
        {
            // The same value as a rule, which then is known already.
            for r in [i.b(), i.b() + 1] {
                let v = self.reg(r);
                self.check_function(v, f.into());
            }
            return self.construct_inline(i, plan);
        }
        self.call_out(i, None, true);
        Ok(())
    }

    /// Whether `new` with `f` can be built in place, for an object that is an
    /// instance of `target`.
    fn can_construct(&mut self, f: Object, target: Object, argc: usize) -> Option<Construction> {
        let usable = f.kind() == Kind::Function
            && f.has_flag(flag::CONSTRUCTOR)
            && target.kind() == Kind::Function
            && !target.has_flag(flag::LAZY_FUNCTION);
        if !usable {
            return None;
        }
        let callee = js(f).code;
        if let Some(analysis) = self.inlinable(callee, true, Some(argc)) {
            let derived = callee.kind == FnKind::DerivedConstructor;
            let proto = if derived {
                None
            } else {
                Some(self.constructor_prototype(target)?)
            };
            return Some(Construction {
                target,
                callee,
                analysis,
                proto,
                forward: None,
            });
        }
        self.can_construct_forward(callee, target, argc)
    }

    /// When a constructor is `this.<method>.apply(this, arguments)`, checks if
    /// we can guard `<method>` and `apply` and inline `<method>` directly.
    fn can_construct_forward(
        &mut self,
        callee: Internal<Code>,
        target: Object,
        argc: usize,
    ) -> Option<Construction> {
        if self.failed(Reason::Epoch) || self.failed(Reason::Shape) {
            return None;
        }
        let (method_key, apply_key) = forwards_this_method_apply(callee)?;
        let proto_val = self.constructor_prototype(target)?;
        let proto = proto_val.as_object()?;
        if !proto.has_flag(flag::IS_PROTOTYPE) {
            return None;
        }
        let mut method = self.rt.find_from(proto.shape(self.rt), method_key)??;
        if method.attrs & attr::ACCESSOR != 0 {
            return None;
        }
        let holder = method.holder.unwrap_or(proto);
        method.holder = Some(holder);
        let init = holder
            .slot(holder.shape(self.rt), method.slot)
            .as_object()?;
        if init.kind() != Kind::Function {
            return None;
        }
        let init_code = js(init).code;
        // Only inline if `init` returns `undefined` (so `CONSTRUCT` always
        // returns `this`, even after an exit to baseline).
        if init_code
            .instructions
            .iter()
            .any(|i| i.op() == opon_bytecode::isa::Op::Ret)
        {
            return None;
        }
        if init.has_flag(flag::LAZY_FUNCTION)
            && (apply_key == self.rt.names.length
                || apply_key == self.rt.names.name
                || apply_key == self.rt.names.prototype)
        {
            return None;
        }
        let mut apply = self.rt.find_from(init.shape(self.rt), apply_key)??;
        if apply.attrs & attr::ACCESSOR != 0 {
            return None;
        }
        let apply_holder = apply.holder.unwrap_or(init);
        if apply.holder.is_some() && !apply_holder.has_flag(flag::IS_PROTOTYPE) {
            return None;
        }
        apply.holder = Some(apply_holder);
        let apply_fn = apply_holder
            .slot(apply_holder.shape(self.rt), apply.slot)
            .as_object()?;
        if !matches!(native::forwarding(apply_fn), Some(Forwarding::Apply)) {
            return None;
        }
        let analysis = self.inlinable(init_code, false, Some(argc))?;
        Some(Construction {
            target,
            callee: init_code,
            analysis,
            proto: Some(proto_val),
            forward: Some(ForwardInit {
                init,
                method,
                apply,
            }),
        })
    }

    /// Runs a constructor, whose identity has been checked, on the window of
    /// the instruction. A derived one starts without `this`.
    fn construct_inline(&mut self, i: Instr, plan: Construction) -> Built {
        let Construction {
            target,
            callee,
            analysis,
            proto,
            forward,
        } = plan;
        if let Some(ref fwd) = forward {
            // Check prototype, method, and `apply` before allocating `this`.
            let proto_val = proto.expect("forwarded constructors have a prototype");
            self.check_prototype(target, proto_val);
            self.check_epoch();
            let init_v = self.read_shared(&fwd.method, true);
            let init_shape = self.use_shape(fwd.init.shape(self.rt));
            self.check_shape(init_v, init_shape);
            self.read_shared(&fwd.apply, true);
        }
        let (this, flags) = match proto {
            Some(proto) => (self.new_this(target, proto), frame_flag::CONSTRUCT),
            None => {
                let empty = self.constant(Repr::Word, Value::EMPTY.0);
                (empty, frame_flag::CONSTRUCT | frame_flag::DERIVED)
            }
        };
        let new_target = if let Some(fwd) = forward {
            let init_v = self.known(fwd.init.into());
            self.set_reg(i.b(), init_v);
            Value::UNDEFINED
        } else {
            target.into()
        };
        self.pass(i);
        self.set_reg(i.b() + 1, this);
        self.fill_arguments(i, callee);
        self.inline_refs(callee);
        let (window, result) = (i.b() as Reg, i.a() as Reg);
        if let Some(v) = self.inline(callee, analysis, window, flags, new_target, result)? {
            self.set_reg(i.a(), v);
        }
        Ok(())
    }

    // --- Classes that extend others ------------------------------------------------------------

    /// The function that is running, if it is known. The outermost one is taken
    /// to always be the one that is running now, which is checked.
    fn running_function(&mut self) -> Option<Object> {
        let s = self.slot_of(0) - 2;
        let v = self.read(s);
        if let Some(known) = self.constant_value(v) {
            return known.as_object();
        }
        if self.context != 0 || self.failed(Reason::Callee) {
            return None;
        }
        let f = self.rt.running_function();
        self.check_function(v, f.into());
        Some(f)
    }

    pub fn load_new_target(&mut self, i: Instr) {
        let context = &self.contexts[self.context as usize];
        if context.parent.is_none() || context.replaces {
            return self.by_step();
        }
        let v = self.known(context.new_target);
        self.set_reg(i.a(), v);
    }

    /// The parent class of the running constructor.
    pub fn load_super_constructor(&mut self, i: Instr) {
        // Mostly this is the running function.
        let f = self.reg(i.b());
        let s = self.slot_of(0) - 2;
        if self.origin(f) == self.origin(self.env.slot(s).v) {
            self.running_function();
        }
        let f = self.reg(i.b());
        let known = self.constant_value(f).and_then(|f| f.as_object());
        let parent = known.and_then(|f| Some((f, f.shape(self.rt).proto()?)));
        match parent {
            // An object's shape names its prototype.
            Some((class, parent)) if !self.failed(Reason::Shape) => {
                let id = self.use_shape(class.shape(self.rt));
                self.check_shape(f, id);
                let v = self.known(parent.into());
                self.set_reg(i.a(), v);
            }
            _ => self.by_step(),
        }
    }

    pub fn load_home(&mut self, i: Instr) {
        match self.running_function() {
            Some(f) if f.kind() == Kind::Function => {
                let v = self.known(js(f).home);
                self.set_reg(i.a(), v);
            }
            _ => self.by_step(),
        }
    }

    /// `super(...)`
    pub fn super_call(&mut self, i: Instr) -> Built {
        let (f, target) = (self.reg(i.b()), self.reg(i.b() + 1));
        let object = |b: &Self, v: V| b.constant_value(v).and_then(|v| v.as_object());
        if i.x() == 0
            && let (Some(f), Some(target)) = (object(self, f), object(self, target))
            && let Some(plan) = self.can_construct(f, target, i.c())
        {
            return self.construct_inline(i, plan);
        }
        if i.x() == 1
            && let (Some(known), Some(new)) = (object(self, f), object(self, target))
            && let Some(args) = self.spread_arguments(i)
            && let Some(plan) = self.can_construct(known, new, args.len())
            && self.has_room(&args, plan.callee)
        {
            let i = self.window_past_registers(i, &[f, target], &args);
            return self.construct_inline(i, plan);
        }
        if i.x() == 0 {
            self.call_out(i, None, true);
        } else {
            self.by_step();
        }
        Ok(())
    }

    /// `super[key]` with a method's own home object.
    pub fn get_super(&mut self, i: Instr) {
        let (base, key) = (self.reg(i.b() + 1), self.reg(i.c()));
        let known = |b: &Self, v: V| b.constant_value(v);
        if let (Some(base), Some(key)) = (known(self, base), known(self, key))
            && let Some(base) = base.as_object()
            && let Some(key) = key.as_string()
            && !self.failed(Reason::Callee)
        {
            let key = self.rt.string_key(key);
            let shape = base.shape(self.rt);
            // From the base itself on: it is a prototype, so the epoch tells
            // when any of this changes.
            if let Some(Some(mut found)) = self.rt.find_from(shape, key)
                && found.attrs & opon_vm::shape::attr::ACCESSOR == 0
                && base.has_flag(flag::IS_PROTOTYPE)
                && !key.is_index()
            {
                found.holder = found.holder.or(Some(base));
                self.check_epoch();
                let v = self.read_shared(&found, true);
                return self.set_reg(i.a(), v);
            }
        }
        self.by_step();
    }

    /// The object `new f` gives its instances as prototype, if `f` has it as
    /// a plain property.
    fn constructor_prototype(&mut self, f: Object) -> Option<Value> {
        let shape = f.shape(self.rt);
        let (slot, attrs) = shape.lookup(self.rt.names.prototype)?;
        let plain = attrs & opon_vm::shape::attr::ACCESSOR == 0;
        Some(f.slot(shape, slot)).filter(|p| plain && p.is_object())
    }

    /// Checks that `f.prototype` still is `proto`.
    pub fn check_prototype(&mut self, f: Object, proto: Value) {
        let shape = f.shape(self.rt);
        let key = self.rt.names.prototype;
        let found = self
            .rt
            .find_from(shape, key)
            .flatten()
            .expect("looked up before");
        let base = self.known(f.into());
        let id = self.use_shape(shape);
        self.check_shape(base, id);
        if found.attrs & opon_vm::shape::attr::WRITABLE != 0 {
            let v = self.read_found(base, &found);
            if self.constant_value(v) != Some(proto) {
                let word = self.convert(v, Repr::Word);
                let state = Some(self.state(Reason::Callee));
                self.effect(Op::CheckWord(proto.0), &[word], state);
                let known = self.known(proto);
                self.replace(v, known);
            }
        }
    }

    /// Allocates the object that a constructor starts with.
    fn new_this(&mut self, f: Object, proto: Value) -> V {
        self.check_prototype(f, proto);
        let object = proto.as_object().expect("checked by the caller");
        let shape = self.rt.shape_of_instances(object);
        self.new_plain_object(shape)
    }
}
