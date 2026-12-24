//! Promises, jobs, and suspended functions (generators and async code).

use crate::cell::Kind;
use crate::code::Code;
use crate::function::{Args, is_callable};
use crate::heap::Marker;
use crate::object::{Internal, List, NativeData, Object};
use crate::realm::{Intrinsic, Realm};
use crate::runtime::{Result, Runtime};
use crate::shape::Sort;
use crate::value::Value;
use opon_bytecode::isa::resume;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

pub struct PromiseData {
    pub state: PromiseState,
    /// Result or reason.
    pub value: Value,
    pub(crate) reactions: Reactions,
    pub handled: bool,
    /// The number of the pair of resolving functions that may still settle
    /// the promise. Calling one of them uses the pair up; a promise never has
    /// two usable pairs at a time.
    resolvers: i32,
}
impl PromiseData {
    fn pending() -> PromiseData {
        PromiseData {
            state: PromiseState::Pending,
            value: Value::UNDEFINED,
            reactions: Reactions::None,
            handled: false,
            resolvers: 0,
        }
    }
}
impl NativeData for PromiseData {
    const KIND: Kind = Kind::Promise;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.value);
        self.reactions
            .as_slice()
            .iter()
            .for_each(|r| r.trace(marker));
    }
}

/// Most promises have one reaction, which then needs no allocation.
#[derive(Default)]
pub(crate) enum Reactions {
    #[default]
    None,
    One(Reaction),
    Many(Vec<Reaction>),
}
impl Reactions {
    fn as_slice(&self) -> &[Reaction] {
        match self {
            Reactions::None => &[],
            Reactions::One(r) => std::slice::from_ref(r),
            Reactions::Many(list) => list,
        }
    }
    fn push(&mut self, reaction: Reaction) {
        match self {
            Reactions::None => *self = Reactions::One(reaction),
            Reactions::One(first) => *self = Reactions::Many(vec![*first, reaction]),
            Reactions::Many(list) => list.push(reaction),
        }
    }
}

/// What a `Hooks::promise` hears about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromiseEvent {
    /// The promise was made.
    Init,
    /// A handler whose outcome settles the promise is about to run.
    Before,
    /// ... and has run.
    After,
    /// The promise was resolved or rejected.
    Resolve,
}
pub type PromiseHook = Box<dyn FnMut(&mut Runtime, PromiseEvent, Object, Value)>;

/// `PromiseCapability`
#[derive(Clone, Copy)]
pub struct Capability {
    pub promise: Value,
    pub resolve: Value,
    pub reject: Value,
}
impl Capability {
    pub fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.promise, self.resolve, self.reject]);
    }
}
impl NativeData for Capability {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        Capability::trace(self, marker);
    }
}

/// What happens when a promise settles.
#[derive(Clone, Copy)]
pub(crate) enum Reaction {
    /// `then(on_fulfilled, on_rejected)`; undefined handlers pass through.
    /// `derived` is what the outcome settles: undefined for nothing, a promise
    /// whose resolving functions nobody else has, or an
    /// `Internal<Capability>`.
    Then {
        fulfilled: Value,
        rejected: Value,
        derived: Value,
    },
    /// Resumes a function that awaits the promise.
    Await(Internal<Coroutine>),
    /// Settles another promise the same way. Used where the specification
    /// passes a capability's own functions as handlers unobservably.
    Rust {
        callback: fn(&mut Runtime, Value, Value, bool) -> Result<()>,
        data: Value,
    },
    /// Any of these, with what `Runtime::continuation` is to be.
    Continued(Internal<Continued>),
}
#[derive(Clone, Copy)]
pub(crate) struct Continued {
    reaction: Reaction,
    continuation: Value,
}
impl NativeData for Continued {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.reaction.trace(marker);
        marker.value(self.continuation);
    }
}
impl Reaction {
    fn trace(&self, marker: &mut Marker) {
        match self {
            Reaction::Then {
                fulfilled,
                rejected,
                derived,
            } => {
                marker.values(&[*fulfilled, *rejected, *derived]);
            }
            Reaction::Await(coroutine) => marker.mark(coroutine.as_cell()),
            Reaction::Rust { data, .. } => marker.value(*data),
            Reaction::Continued(continued) => marker.mark(continued.as_cell()),
        }
    }
}

pub enum Job {
    Reaction {
        reaction: ReactionJob,
        realm: Realm,
    },
    /// `NewPromiseResolveThenableJob`
    Thenable {
        promise: Object,
        thenable: Value,
        then: Value,
        realm: Realm,
    },
    /// Calls a function: `queueMicrotask` and hosts.
    Call {
        function: Value,
        args: Vec<Value>,
        realm: Realm,
    },
    /// Calls a function with a `this`.
    Method {
        function: Value,
        this: Value,
        args: Vec<Value>,
        realm: Realm,
    },
    /// Tells a `FinalizationRegistry` about dead targets.
    Cleanup(Object),
    /// Host work. Values it needs must be held by handles.
    Host(HostJob),
    /// Another job, with what `Runtime::continuation` is to be.
    Continued(Box<Job>, Value),
}
pub type HostJob = Box<dyn FnOnce(&mut Runtime) -> Result<()>>;
pub struct ReactionJob {
    reaction: Reaction,
    value: Value,
    rejected: bool,
}
impl Job {
    pub(crate) fn trace(&self, marker: &mut Marker) {
        match self {
            Job::Reaction { reaction, realm } => {
                reaction.reaction.trace(marker);
                marker.value(reaction.value);
                marker.mark(realm.as_cell());
            }
            Job::Thenable {
                promise,
                thenable,
                then,
                realm,
            } => {
                marker.values(&[(*promise).into(), *thenable, *then]);
                marker.mark(realm.as_cell());
            }
            Job::Call {
                function,
                args,
                realm,
            } => {
                marker.value(*function);
                marker.values(args);
                marker.mark(realm.as_cell());
            }
            Job::Method {
                function,
                this,
                args,
                realm,
            } => {
                marker.values(&[*function, *this]);
                marker.values(args);
                marker.mark(realm.as_cell());
            }
            Job::Cleanup(registry) => marker.value((*registry).into()),
            Job::Host(_) => {}
            Job::Continued(job, continuation) => {
                job.trace(marker);
                marker.value(*continuation);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Suspended functions

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)] // Machine code reads it.
pub enum CoroutineState {
    /// Before the first instruction of the body.
    Start,
    /// At a `yield`.
    Yielded,
    Awaiting,
    Running,
    /// An async generator that awaits the value of a `return` after it ended.
    Draining,
    Done,
}

/// How a run of a coroutine ended.
pub enum Outcome {
    Yielded(Value),
    Awaiting,
    Returned(Value),
    Threw(Value),
}

/// A function that can stop in the middle: its frame, kept on the heap.
pub struct Coroutine {
    pub state: CoroutineState,
    pub(crate) code: Internal<Code>,
    /// Index of the instruction to go on with.
    pub(crate) pc: u32,
    /// Callee, `this` and the frame's registers. Leftovers in unused registers
    /// may point at freed cells, so they are traced as guesses.
    pub(crate) registers: Box<[Value]>,
    pub(crate) new_target: Value,
    /// The arguments, if the code still needs them.
    pub(crate) args: Box<[Value]>,
    /// Where the instruction that stopped wants what it is resumed with.
    pub(crate) resume_register: u16,
    /// The stopped instruction handles a throw itself (`yield*`).
    pub(crate) raw_throw: bool,
    /// An async function's promise.
    pub(crate) promise: Value,
    /// Waiting `next`, `throw` and `return` calls of an async generator.
    pub queue: Queue,
    /// The value yielded is an iterator result object already.
    pub(crate) raw_result: bool,
}
/// The requests of an async generator. Other functions have none, so theirs is
/// one word.
#[derive(Default)]
#[allow(clippy::box_collection)] // It is the size that matters here.
pub struct Queue(Option<Box<VecDeque<Request>>>);
impl Queue {
    fn iter(&self) -> impl Iterator<Item = &Request> {
        self.0.iter().flat_map(|q| q.iter())
    }
    fn front(&self) -> Option<&Request> {
        self.0.as_ref()?.front()
    }
    fn pop_front(&mut self) -> Option<Request> {
        self.0.as_mut()?.pop_front()
    }
    fn push_back(&mut self, request: Request) {
        self.0.get_or_insert_default().push_back(request);
    }
}
#[derive(Clone, Copy)]
pub struct Request {
    pub mode: i32,
    pub value: Value,
    /// Only the generator settles it, so there are no resolving functions.
    pub promise: Object,
}
impl NativeData for Coroutine {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.code.as_cell());
        self.registers
            .iter()
            .chain(&self.args)
            .for_each(|v| marker.guess(v.0 as usize));
        marker.values(&[self.new_target, self.promise]);
        for request in self.queue.iter() {
            marker.values(&[request.value, request.promise.into()]);
        }
        marker.external += self.outside();
    }
}

impl Coroutine {
    /// The bytes it owns outside its cell.
    pub(crate) fn outside(&self) -> usize {
        size_of_val(&*self.registers) + size_of_val(&*self.args)
    }
    /// Notes that it will not run again. What its variables held must not live
    /// for as long as somebody has the generator. Returns how much was freed.
    pub(crate) fn finish(&mut self) -> usize {
        let freed = self.outside();
        self.state = CoroutineState::Done;
        (self.registers, self.args) = Default::default();
        freed
    }
    /// The function that awaits this one, if there is exactly one.
    pub(crate) fn awaited_by(&self) -> Option<Internal<Coroutine>> {
        let promise = match self.queue.front() {
            Some(request) => request.promise,
            None => self.promise.as_object()?,
        };
        match promise.data::<PromiseData>()?.reactions.as_slice() {
            [Reaction::Await(coroutine)] => Some(*coroutine),
            _ => None,
        }
    }
}

pub struct GeneratorData {
    pub coroutine: Internal<Coroutine>,
}
impl NativeData for GeneratorData {
    const KIND: Kind = Kind::Generator;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.coroutine.as_cell());
    }
}
pub struct AsyncGeneratorData {
    pub coroutine: Internal<Coroutine>,
}
impl NativeData for AsyncGeneratorData {
    const KIND: Kind = Kind::AsyncGenerator;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.coroutine.as_cell());
    }
}

// ---------------------------------------------------------------------------

/// A resolve or reject function. Its data are the promise, and the number of
/// the pair it belongs to with a low bit that tells the two apart.
fn resolving_function(rt: &mut Runtime, args: &Args) -> Result {
    let promise = args.data(0).as_object().expect("set when made");
    let mut data = promise.data::<PromiseData>().expect("a promise");
    let which = args.data(1).as_int();
    if data.resolvers != which >> 1 {
        // One of the pair was called before.
        if let Some(hook) = rt.hooks.resolved_again {
            hook(rt, promise, args.get(0), which & 1 == 0);
        }
        return Ok(Value::UNDEFINED);
    }
    data.resolvers = (data.resolvers + 1) & (i32::MAX >> 1);
    if which & 1 != 0 {
        rt.resolve_promise(promise, args.get(0));
        rt.check_terminated()?;
    } else {
        rt.reject_promise(promise, args.get(0));
    }
    Ok(Value::UNDEFINED)
}

/// `GetCapabilitiesExecutor`: stores what it is called with in itself.
fn capability_executor(rt: &mut Runtime, args: &Args) -> Result {
    if !args.data(0).is_undefined() || !args.data(1).is_undefined() {
        return rt
            .throw_type("Promise executor has already been invoked with non-undefined arguments");
    }
    args.set_data(0, args.get(0));
    args.set_data(1, args.get(1));
    Ok(Value::UNDEFINED)
}

impl Runtime {
    pub fn new_promise_with_proto(&mut self, proto: Object) -> Object {
        let promise = self.new_native(Some(proto), PromiseData::pending());
        if self.hooks.promise.is_some() {
            self.promise_event(PromiseEvent::Init, promise, Value::UNDEFINED);
        }
        promise
    }
    #[cold]
    #[inline(never)]
    fn promise_event(&mut self, event: PromiseEvent, promise: Object, parent: Value) {
        // Taken out: what the hook does is not reported to it.
        if let Some(mut hook) = self.hooks.promise.take() {
            hook(self, event, promise, parent);
            self.hooks.promise.get_or_insert(hook);
        }
    }

    /// A pending `%Promise%`.
    pub fn new_promise(&mut self) -> Object {
        let shape = match self.realm.promise_shape {
            Some(shape) => shape,
            None => {
                let proto = self.intrinsic(Intrinsic::PromisePrototype);
                let shape = self.root_shape_of(Sort::of(Kind::Promise), Some(proto), 0);
                let mut realm = self.realm;
                realm.promise_shape = Some(shape);
                shape
            }
        };
        self.new_native_with_shape(shape, PromiseData::pending())
    }

    /// A new promise resolved with `value`.
    pub(crate) fn promise_of(&mut self, value: Value) -> Object {
        let promise = self.new_promise();
        if value.is_object() || self.hooks.promise.is_some() {
            self.resolve_promise(promise, value);
        } else {
            // Nobody can have asked for it yet.
            let mut data = promise.data::<PromiseData>().expect("a promise");
            data.state = PromiseState::Fulfilled;
            data.value = value;
        }
        promise
    }

    /// `CreateResolvingFunctions`. Only for a promise that nothing else is
    /// going to settle.
    pub fn resolving_functions(&mut self, promise: Object) -> (Object, Object) {
        let pair = promise.data::<PromiseData>().expect("a promise").resolvers << 1;
        let mut make = |which: i32| {
            self.new_native_closure(resolving_function, 1, [promise.into(), Value::int(which)])
        };
        let resolve = make(pair | 1);
        (resolve, make(pair))
    }

    /// `NewPromiseCapability`
    pub fn new_capability(&mut self, constructor: Value) -> Result<Capability> {
        if constructor == self.intrinsic(Intrinsic::PromiseConstructor).into() {
            let promise = self.new_promise();
            let (resolve, reject) = self.resolving_functions(promise);
            return Ok(Capability {
                promise: promise.into(),
                resolve: resolve.into(),
                reject: reject.into(),
            });
        }
        if !crate::function::is_constructor(constructor) {
            return self.throw_type("Promise capability constructor is not a constructor");
        }
        let executor = self.new_native_closure(capability_executor, 2, [Value::UNDEFINED; 2]);
        let promise = self.construct(constructor, &[executor.into()], constructor)?;
        let [resolve, reject] = crate::function::native(executor).data;
        if !is_callable(resolve) || !is_callable(reject) {
            return self.throw_type("Promise resolve or reject function is not callable");
        }
        Ok(Capability {
            promise,
            resolve,
            reject,
        })
    }

    /// What a promise's resolve function does.
    pub fn resolve_promise(&mut self, promise: Object, value: Value) {
        if value == promise.into() {
            let error = self.new_error(
                crate::error::ErrorKind::Type,
                "Chaining cycle detected for promise",
            );
            return self.reject_promise(promise, error.into());
        }
        let Some(thenable) = value.as_object() else {
            return self.settle(promise, value, PromiseState::Fulfilled);
        };
        let then = self.get(thenable, self.names.then);
        match then {
            Err(_) if self.uncatchable => {}
            Err(_) => {
                let error = self.take_exception();
                self.reject_promise(promise, error);
            }
            Ok(then) if is_callable(then) => {
                let realm = self.realm;
                let mut job = Job::Thenable {
                    promise,
                    thenable: value,
                    then,
                    realm,
                };
                if !self.continuation.is_undefined() {
                    job = Job::Continued(Box::new(job), self.continuation);
                }
                self.jobs.push_back(job);
            }
            Ok(_) => self.settle(promise, value, PromiseState::Fulfilled),
        }
    }

    /// Fulfils a promise without looking for a `then`, for values that must not
    /// be shown to whatever a program has put on a prototype.
    pub fn fulfill_promise(&mut self, promise: Object, value: Value) {
        self.settle(promise, value, PromiseState::Fulfilled);
    }

    pub fn reject_promise(&mut self, promise: Object, reason: Value) {
        let handled = promise.data::<PromiseData>().expect("a promise").handled;
        self.settle(promise, reason, PromiseState::Rejected);
        if !handled {
            self.track_rejection(promise, reason, false);
        }
    }

    /// `HostPromiseRejectionTracker`
    fn track_rejection(&mut self, promise: Object, reason: Value, handled: bool) {
        if let Some(mut hook) = self.hooks.promise_rejection.take() {
            hook(self, promise, reason, handled);
            self.hooks.promise_rejection.get_or_insert(hook);
        }
    }

    fn settle(&mut self, promise: Object, value: Value, state: PromiseState) {
        let mut data = promise.data::<PromiseData>().expect("a promise");
        debug_assert_eq!(data.state, PromiseState::Pending);
        data.state = state;
        data.value = value;
        if self.hooks.promise.is_some() {
            self.promise_event(PromiseEvent::Resolve, promise, Value::UNDEFINED);
        }
        let realm = self.realm;
        let rejected = state == PromiseState::Rejected;
        for &reaction in std::mem::take(&mut data.reactions).as_slice() {
            let reaction = ReactionJob {
                reaction,
                value,
                rejected,
            };
            self.jobs.push_back(Job::Reaction { reaction, realm });
        }
    }

    /// `PerformPromiseThen`
    pub fn promise_then(
        &mut self,
        promise: Object,
        fulfilled: Value,
        rejected: Value,
        capability: Option<Capability>,
    ) {
        let derived = match capability {
            Some(capability) => self.new_internal(capability).to_value(),
            None => Value::UNDEFINED,
        };
        self.react_then(promise, fulfilled, rejected, derived);
    }

    fn react_then(&mut self, promise: Object, fulfilled: Value, rejected: Value, derived: Value) {
        let handler = |v| if is_callable(v) { v } else { Value::UNDEFINED };
        let (fulfilled, rejected) = (handler(fulfilled), handler(rejected));
        self.react(
            promise,
            Reaction::Then {
                fulfilled,
                rejected,
                derived,
            },
        );
    }

    /// `Promise.prototype.then` for a `%Promise%` whose species is
    /// `%Promise%`: the new promise needs no resolving functions, as nobody
    /// could get at them.
    pub fn promise_derive(&mut self, promise: Object, fulfilled: Value, rejected: Value) -> Object {
        let derived = if let Some(hook) = self.hooks.promise.take() {
            let derived = self.new_promise();
            self.hooks.promise = Some(hook);
            self.promise_event(PromiseEvent::Init, derived, promise.into());
            derived
        } else {
            self.new_promise()
        };
        self.react_then(promise, fulfilled, rejected, derived.into());
        derived
    }

    /// Counts a rejected promise as dealt with.
    pub fn promise_handled(&mut self, promise: Object) {
        let mut data = promise.data::<PromiseData>().expect("a promise");
        let (state, value) = (data.state, data.value);
        if !std::mem::replace(&mut data.handled, true) && state == PromiseState::Rejected {
            self.track_rejection(promise, value, true);
        }
    }

    /// Calls a Rust function when a promise settles: (runtime, data, value,
    /// rejected).
    pub fn promise_callback(
        &mut self,
        promise: Object,
        callback: fn(&mut Runtime, Value, Value, bool) -> Result<()>,
        data: Value,
    ) {
        self.react(promise, Reaction::Rust { callback, data });
    }

    pub(crate) fn react(&mut self, promise: Object, reaction: Reaction) {
        let reaction = self.continued(reaction);
        let mut data = promise.data::<PromiseData>().expect("a promise");
        let (state, value) = (data.state, data.value);
        if state == PromiseState::Pending {
            data.reactions.push(reaction);
        } else {
            let rejected = state == PromiseState::Rejected;
            if rejected && !data.handled {
                self.track_rejection(promise, value, true);
            }
            self.queue_reaction(reaction, value, rejected);
        }
        data.handled = true;
    }

    /// The reaction with what the host wants to find again when it runs.
    #[inline]
    fn continued(&mut self, reaction: Reaction) -> Reaction {
        if self.continuation.is_undefined() {
            return reaction;
        }
        let continued = Continued {
            reaction,
            continuation: self.continuation,
        };
        Reaction::Continued(self.new_internal(continued))
    }

    fn queue_reaction(&mut self, reaction: Reaction, value: Value, rejected: bool) {
        let realm = self.realm;
        let reaction = ReactionJob {
            reaction,
            value,
            rejected,
        };
        self.jobs.push_back(Job::Reaction { reaction, realm });
    }

    /// `PromiseResolve(%Promise%, value)`
    pub fn promise_resolve(&mut self, value: Value) -> Result<Object> {
        let constructor = self.intrinsic(Intrinsic::PromiseConstructor);
        if let Some(o) = value.as_object()
            && o.kind() == Kind::Promise
            && self.get_keyed(o, self.names.constructor)? == constructor.into()
        {
            return Ok(o);
        }
        let promise = self.new_promise();
        self.resolve_promise(promise, value);
        Ok(promise)
    }

    /// `resolve_promise` can run a `then` getter, which can be interrupted.
    /// That has nowhere to go in a promise, so callers ask here.
    #[inline]
    pub(crate) fn check_terminated(&mut self) -> Result<()> {
        if self.uncatchable && self.has_exception() {
            let exception = self.take_exception();
            return self.throw(exception);
        }
        Ok(())
    }

    // --- Jobs -----------------------------------------------------------------------

    pub fn enqueue(&mut self, job: Job) {
        self.jobs.push_back(job);
    }
    pub fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Runs one job. Returns false when there was none.
    pub fn run_job(&mut self) -> Result<bool> {
        let Some(job) = self.jobs.pop_front() else {
            // The script before may not have made any.
            self.clear_kept_objects();
            return Ok(false);
        };
        self.continuation = Value::UNDEFINED;
        let job = match job {
            Job::Continued(job, continuation) => {
                self.continuation = continuation;
                *job
            }
            job => job,
        };
        let result = self.enter(|rt| match job {
            Job::Reaction { reaction, realm } => rt.in_realm(realm, |rt| rt.run_reaction(reaction)),
            Job::Thenable {
                promise,
                thenable,
                then,
                realm,
            } => rt.in_realm(realm, |rt| {
                if then == rt.intrinsic(Intrinsic::PromiseThen).into()
                    && let Some(thenable) = thenable.as_object()
                    && thenable.kind() == Kind::Promise
                {
                    return rt.adopt(promise, thenable);
                }
                let (resolve, reject) = rt.resolving_functions(promise);
                let result = rt.call(then, thenable, &[resolve.into(), reject.into()]);
                if let Err(error) = rt.catch(result)? {
                    rt.call(reject.into(), Value::UNDEFINED, &[error])?;
                }
                Ok(())
            }),
            Job::Call {
                function,
                args,
                realm,
            } => {
                let args = List::from_unrooted(rt, args);
                rt.in_realm(realm, |rt| {
                    rt.call(function, Value::UNDEFINED, &args).map(drop)
                })
            }
            Job::Method {
                function,
                this,
                args,
                realm,
            } => {
                let args = List::from_slice(rt, &args);
                rt.in_realm(realm, |rt| rt.call(function, this, &args).map(drop))
            }
            Job::Cleanup(registry) => {
                let data = registry
                    .data::<crate::builtins::weak::RegistryData>()
                    .expect("a finalization registry");
                rt.in_realm(data.realm, |rt| {
                    // One at a time: a callback may unregister the next.
                    while let Some(entry) = { data }.pending.pop_front() {
                        let result = rt.call(data.cleanup, Value::UNDEFINED, &[entry.held]);
                        if result.is_err() && !data.pending.is_empty() {
                            rt.jobs.push_back(Job::Cleanup(registry));
                        }
                        result?;
                    }
                    Ok(())
                })
            }
            Job::Host(f) => f(rt),
            Job::Continued(..) => unreachable!("continued jobs do not nest"),
        });
        self.clear_kept_objects();
        result.map(|()| true)
    }

    /// Makes `promise` follow another promise, whose `then` is the original
    /// one. Usually nobody can see the functions that would be passed to it.
    fn adopt(&mut self, promise: Object, followed: Object) -> Result<()> {
        let result = match crate::builtins::promise::species(self, followed) {
            Ok(None) => {
                self.react_then(followed, Value::UNDEFINED, Value::UNDEFINED, promise.into());
                return Ok(());
            }
            Ok(Some(species)) => self.new_capability(species),
            Err(throw) => Err(throw),
        };
        match self.catch(result)? {
            Ok(capability) => {
                let (resolve, reject) = self.resolving_functions(promise);
                self.promise_then(followed, resolve.into(), reject.into(), Some(capability));
            }
            Err(error) => self.reject_promise(promise, error),
        }
        Ok(())
    }

    /// Runs jobs until there are none, and with them timers that are due and
    /// messages that have arrived (see `host_events`). Never waits. Stops at
    /// the first that fails, which only host jobs, callbacks and termination
    /// do.
    pub fn run_jobs(&mut self) -> Result<()> {
        loop {
            while self.run_job()? {}
            if !self.run_host_event()? {
                return Ok(());
            }
        }
    }

    fn run_reaction(&mut self, job: ReactionJob) -> Result<()> {
        let ReactionJob {
            reaction,
            value,
            rejected,
        } = job;
        match reaction {
            Reaction::Await(coroutine) => {
                let mode = if rejected {
                    resume::THROW
                } else {
                    resume::NEXT
                };
                let outcome = self.resume(coroutine, mode, value)?;
                self.after_run(coroutine, outcome)
            }
            Reaction::Rust { callback, data } => callback(self, data, value, rejected),
            Reaction::Continued(continued) => {
                self.continuation = continued.continuation;
                let reaction = continued.reaction;
                self.run_reaction(ReactionJob {
                    reaction,
                    value,
                    rejected,
                })
            }
            Reaction::Then {
                fulfilled,
                rejected: on_rejected,
                derived,
            } => {
                let handler = if rejected { on_rejected } else { fulfilled };
                let result = if !handler.is_undefined() {
                    let hooked = derived.as_object().filter(|_| self.hooks.promise.is_some());
                    if let Some(promise) = hooked {
                        self.promise_event(PromiseEvent::Before, promise, Value::UNDEFINED);
                    }
                    let result = self.call(handler, Value::UNDEFINED, &[value]);
                    if let Some(promise) = hooked {
                        self.promise_event(PromiseEvent::After, promise, Value::UNDEFINED);
                    }
                    self.catch(result)?
                } else if rejected {
                    Err(value)
                } else {
                    Ok(value)
                };
                if derived.is_undefined() {
                    return Ok(());
                }
                if let Some(promise) = derived.as_object() {
                    match result {
                        Ok(v) => self.resolve_promise(promise, v),
                        Err(e) => self.reject_promise(promise, e),
                    }
                    return self.check_terminated();
                }
                let capability =
                    *Internal::<Capability>::from_value(derived).expect("the only other case");
                match result {
                    Ok(v) => self.call(capability.resolve, Value::UNDEFINED, &[v])?,
                    Err(e) => self.call(capability.reject, Value::UNDEFINED, &[e])?,
                };
                Ok(())
            }
        }
    }

    // --- Async functions --------------------------------------------------------------

    /// Makes a stopped coroutine go on when `value` settles.
    pub(crate) fn await_value(
        &mut self,
        coroutine: Internal<Coroutine>,
        value: Value,
    ) -> Result<()> {
        let reaction = Reaction::Await(coroutine);
        if !value.is_object() && self.hooks.promise.is_none() {
            // Nobody would see the promise, which is fulfilled at once.
            let reaction = self.continued(reaction);
            self.queue_reaction(reaction, value, false);
            return Ok(());
        }
        let promise = self.promise_resolve(value)?;
        self.react(promise, reaction);
        Ok(())
    }

    /// Deals with how a run of async code ended.
    pub(crate) fn after_run(
        &mut self,
        coroutine: Internal<Coroutine>,
        outcome: Outcome,
    ) -> Result<()> {
        if coroutine.code.flags.is_generator {
            return self.async_generator_ran(coroutine, outcome);
        }
        let promise = coroutine
            .promise
            .as_object()
            .expect("async functions have a promise");
        match outcome {
            Outcome::Awaiting => {}
            Outcome::Returned(value) => self.resolve_promise(promise, value),
            Outcome::Threw(error) => self.reject_promise(promise, error),
            Outcome::Yielded(_) => unreachable!("async functions do not yield"),
        }
        self.check_terminated()
    }

    // --- Async generators ---------------------------------------------------------------

    /// `next`, `return` and `throw` of async generators.
    pub fn async_generator_request(&mut self, this: Value, mode: i32, value: Value) -> Result {
        let promise = self.new_promise();
        let generator = this
            .as_object()
            .and_then(|o| o.data::<AsyncGeneratorData>());
        let Some(generator) = generator else {
            let error = self.new_error(
                crate::error::ErrorKind::Type,
                "AsyncGenerator method called on an incompatible receiver",
            );
            self.reject_promise(promise, error.into());
            return Ok(promise.into());
        };
        let mut coroutine = generator.coroutine;
        coroutine.queue.push_back(Request {
            mode,
            value,
            promise,
        });
        if matches!(
            coroutine.state,
            CoroutineState::Start | CoroutineState::Yielded | CoroutineState::Done
        ) {
            self.async_generator_next(coroutine)?;
        }
        Ok(promise.into())
    }

    /// Serves queued requests until the generator stops for something else.
    fn async_generator_next(&mut self, mut coroutine: Internal<Coroutine>) -> Result<()> {
        while let Some(&request) = coroutine.queue.front() {
            if coroutine.state == CoroutineState::Start && request.mode != resume::NEXT {
                let freed = coroutine.finish();
                self.heap.sub_bytes(freed);
            }
            if coroutine.state == CoroutineState::Done {
                match request.mode {
                    resume::NEXT => self.finish_request(coroutine, Ok(Value::UNDEFINED), true)?,
                    resume::THROW => self.finish_request(coroutine, Err(request.value), true)?,
                    _ => {
                        // `AsyncGeneratorAwaitReturn`
                        coroutine.state = CoroutineState::Draining;
                        let promise = self.promise_resolve(request.value);
                        match self.catch(promise)? {
                            Ok(promise) => {
                                let data = coroutine.to_value();
                                self.promise_callback(promise, return_awaited, data);
                                return Ok(());
                            }
                            Err(error) => {
                                let freed = coroutine.finish();
                                self.heap.sub_bytes(freed);
                                self.finish_request(coroutine, Err(error), true)?;
                            }
                        }
                    }
                }
                continue;
            }
            let outcome = self.resume(coroutine, request.mode, request.value)?;
            if !self.settle_request(coroutine, outcome)? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Returns whether the generator can take the next request.
    fn settle_request(&mut self, coroutine: Internal<Coroutine>, outcome: Outcome) -> Result<bool> {
        match outcome {
            Outcome::Awaiting => return Ok(false),
            Outcome::Yielded(value) => self.finish_request(coroutine, Ok(value), false)?,
            Outcome::Returned(value) => self.finish_request(coroutine, Ok(value), true)?,
            Outcome::Threw(error) => self.finish_request(coroutine, Err(error), true)?,
        }
        Ok(true)
    }

    fn async_generator_ran(
        &mut self,
        coroutine: Internal<Coroutine>,
        outcome: Outcome,
    ) -> Result<()> {
        if self.settle_request(coroutine, outcome)? {
            self.async_generator_next(coroutine)?;
        }
        Ok(())
    }

    /// Settles the oldest request's promise.
    fn finish_request(
        &mut self,
        mut coroutine: Internal<Coroutine>,
        result: std::result::Result<Value, Value>,
        done: bool,
    ) -> Result<()> {
        let request = coroutine
            .queue
            .pop_front()
            .expect("a request is being served");
        // Resolving can run a `then` getter, and that can make requests. They
        // have to wait, as the generator counts as running until then.
        let state = std::mem::replace(&mut coroutine.state, CoroutineState::Draining);
        match result {
            Ok(value) => {
                let realm = coroutine.code.realm;
                let result = self.in_realm(realm, |rt| rt.iter_result(value, done));
                self.resolve_promise(request.promise, result.into());
            }
            Err(error) => self.reject_promise(request.promise, error),
        }
        coroutine.state = state;
        self.check_terminated()
    }
}

/// After the value of a `return` on a finished async generator was awaited.
fn return_awaited(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let mut coroutine = Internal::<Coroutine>::from_value(data).expect("made by the caller");
    let freed = coroutine.finish();
    rt.heap.sub_bytes(freed);
    let result = if rejected { Err(value) } else { Ok(value) };
    rt.finish_request(coroutine, result, true)?;
    rt.async_generator_next(coroutine)
}
