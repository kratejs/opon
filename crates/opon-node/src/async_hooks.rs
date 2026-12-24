//! The state behind `async_hooks`, and calls from the native side into
//! JavaScript: each runs in the asynchronous context of some resource, and
//! after the outermost one ticks and microtasks run.

use crate::env::{env, tick_field};
use crate::support::{
    Binding, Shared, methods, number_arg, numbers, set, set_number, symbol_key, throw_plain,
};
use opon_vm::cell::Kind;
use opon_vm::function::is_callable;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::promise::PromiseEvent;
use opon_vm::{Args, Object, Result, Runtime, Value};

/// Fields of `async_hook_fields`.
pub mod field {
    pub const INIT: usize = 0;
    pub const BEFORE: usize = 1;
    pub const AFTER: usize = 2;
    pub const DESTROY: usize = 3;
    pub const PROMISE_RESOLVE: usize = 4;
    pub const CHECK: usize = 6;
    pub const STACK_LENGTH: usize = 7;
    pub const USES_RESOURCE: usize = 8;
}
/// Fields of `async_id_fields`.
mod id_field {
    pub const EXECUTION: usize = 0;
    pub const TRIGGER: usize = 1;
    pub const COUNTER: usize = 2;
    pub const DEFAULT_TRIGGER: usize = 3;
}

/// The ids of a resource.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AsyncIds {
    pub id: f64,
    pub trigger: f64,
}

pub struct AsyncHooks {
    pub fields: Shared<u32>,
    pub ids: Shared<f64>,
    /// Pairs of ids; replaced by a longer one when it is full.
    pub stack: Shared<f64>,
    /// The array `execution_async_resources`.
    pub resources: Value,
    /// The binding, whose `async_ids_stack` must be the current one.
    binding: Value,
    init: Value,
    before: Value,
    after: Value,
    destroy: Value,
    trampoline: Value,
    /// Ids whose `destroy` hooks have yet to run.
    destroyed: Vec<f64>,
}

impl AsyncHooks {
    pub fn new(rt: &mut Runtime) -> AsyncHooks {
        let fields = Shared::uint32(rt, 9);
        let ids = Shared::float64(rt, 4);
        let stack = Shared::float64(rt, 32);
        let resources = rt.new_array().into();
        fields.set(field::CHECK, 1);
        ids.set(id_field::COUNTER, 1.0);
        ids.set(id_field::DEFAULT_TRIGGER, -1.0);
        let none = Value::UNDEFINED;
        AsyncHooks {
            fields,
            ids,
            stack,
            resources,
            binding: none,
            init: none,
            before: none,
            after: none,
            destroy: none,
            trampoline: none,
            destroyed: Vec::new(),
        }
    }
    pub fn trace(&self, marker: &mut Marker) {
        marker.values(&[
            self.fields.array,
            self.ids.array,
            self.stack.array,
            self.resources,
            self.binding,
            self.init,
            self.before,
            self.after,
            self.destroy,
            self.trampoline,
        ]);
    }

    pub fn new_id(&self) -> f64 {
        let id = self.ids.get(id_field::COUNTER) + 1.0;
        self.ids.set(id_field::COUNTER, id);
        id
    }
    pub fn execution_id(&self) -> f64 {
        self.ids.get(id_field::EXECUTION)
    }
    /// The trigger of a resource made now.
    pub fn default_trigger(&self) -> f64 {
        let id = self.ids.get(id_field::DEFAULT_TRIGGER);
        if id < 0.0 { self.execution_id() } else { id }
    }
}

/// Gives a new resource its ids and tells the `init` hooks about it.
pub fn new_resource(rt: &mut Runtime, resource: Object, provider: &str) -> AsyncIds {
    let env = env(rt);
    let ids = AsyncIds {
        id: env.async_hooks.new_id(),
        trigger: env.async_hooks.default_trigger(),
    };
    emit_init(rt, resource, provider, ids);
    ids
}
/// Makes resources in `f` that another one, by its id, is the reason for.
pub fn with_trigger<T>(rt: &mut Runtime, id: f64, f: impl FnOnce(&mut Runtime) -> T) -> T {
    let before = env(rt).async_hooks.ids.get(id_field::DEFAULT_TRIGGER);
    env(rt).async_hooks.ids.set(id_field::DEFAULT_TRIGGER, id);
    let result = f(rt);
    env(rt)
        .async_hooks
        .ids
        .set(id_field::DEFAULT_TRIGGER, before);
    result
}
pub fn emit_init(rt: &mut Runtime, resource: Object, provider: &str, ids: AsyncIds) {
    let env = env(rt);
    if env.async_hooks.fields.get(field::INIT) == 0 {
        return;
    }
    let provider = rt.string_value(provider);
    let args = [ids.id.into(), provider, ids.trigger.into(), resource.into()];
    let result = rt.call(env.async_hooks.init, Value::UNDEFINED, &args);
    crate::errors::report_if_failed(rt, result);
}

/// Has the `destroy` hooks run for a resource, soon.
pub fn emit_destroy(rt: &mut Runtime, id: f64) {
    let mut env = env(rt);
    if env.async_hooks.fields.get(field::DESTROY) == 0 {
        return;
    }
    if env.async_hooks.destroyed.is_empty() {
        env.event_loop
            .add_native_immediate(run_destroy_hooks, false);
    }
    env.async_hooks.destroyed.push(id);
}
pub fn run_destroy_hooks(rt: &mut Runtime) {
    let mut env = env(rt);
    while !env.async_hooks.destroyed.is_empty() {
        for id in std::mem::take(&mut env.async_hooks.destroyed) {
            let destroy = env.async_hooks.destroy;
            let result = rt.call(destroy, Value::UNDEFINED, &[id.into()]);
            crate::errors::report_if_failed(rt, result);
        }
    }
}

// ---------------------------------------------------------------------------
// The stack of contexts

pub fn push_context(rt: &mut Runtime, ids: AsyncIds, resource: Value) {
    let mut env = env(rt);
    let hooks = &mut env.async_hooks;
    let depth = hooks.fields.get(field::STACK_LENGTH) as usize;
    if (depth + 1) * 2 > hooks.stack.len() {
        let longer = Shared::float64(rt, hooks.stack.len() * 3);
        (0..hooks.stack.len()).for_each(|i| longer.set(i, hooks.stack.get(i)));
        hooks.stack = longer;
        if let Some(binding) = hooks.binding.as_object() {
            set(rt, binding, "async_ids_stack", hooks.stack.array);
        }
    }
    hooks
        .stack
        .set(depth * 2, hooks.ids.get(id_field::EXECUTION));
    hooks
        .stack
        .set(depth * 2 + 1, hooks.ids.get(id_field::TRIGGER));
    hooks.fields.set(field::STACK_LENGTH, depth as u32 + 1);
    hooks.ids.set(id_field::EXECUTION, ids.id);
    hooks.ids.set(id_field::TRIGGER, ids.trigger);
    if !resource.is_empty() {
        let resources = hooks.resources.as_object().expect("an array");
        let _ = rt.set_index(resources, depth as u64, resource);
    }
}

/// Returns whether contexts are left.
pub fn pop_context(rt: &mut Runtime, id: f64) -> bool {
    let env = env(rt);
    let hooks = &env.async_hooks;
    let depth = hooks.fields.get(field::STACK_LENGTH);
    // The stack was cleared by an uncaught exception.
    if depth == 0 {
        return false;
    }
    if hooks.fields.get(field::CHECK) > 0 && hooks.execution_id() != id {
        eprintln!(
            "Error: async hook stack has become corrupted (actual: {}, expected: {id})",
            hooks.execution_id()
        );
        crate::process::exit(rt, 1);
    }
    let depth = depth as usize - 1;
    hooks
        .ids
        .set(id_field::EXECUTION, hooks.stack.get(depth * 2));
    hooks
        .ids
        .set(id_field::TRIGGER, hooks.stack.get(depth * 2 + 1));
    hooks.fields.set(field::STACK_LENGTH, depth as u32);
    let resources = hooks.resources.as_object().expect("an array");
    if resources.array_length() as usize > depth {
        let length = rt.names.length;
        let _ = rt.set(resources, length, Value::from(depth));
    }
    depth > 0
}

pub fn clear_stack(rt: &mut Runtime) {
    let env = env(rt);
    let hooks = &env.async_hooks;
    hooks.ids.set(id_field::EXECUTION, 0.0);
    hooks.ids.set(id_field::TRIGGER, 0.0);
    hooks.fields.set(field::STACK_LENGTH, 0);
    let resources = hooks.resources.as_object().expect("an array");
    let length = rt.names.length;
    let _ = rt.set(resources, length, Value::ZERO);
}

// ---------------------------------------------------------------------------
// Calls into JavaScript

/// Runs `f` in the context of `resource`, then ticks and microtasks if this is
/// the outermost scope. After a failure nothing more runs: that is for whoever
/// deals with the exception.
pub fn in_scope(
    rt: &mut Runtime,
    resource: Value,
    ids: AsyncIds,
    f: impl FnOnce(&mut Runtime) -> Result,
) -> Result {
    let mut env = env(rt);
    env.scope_depth += 1;
    push_context(rt, ids, resource);
    let trampoline = env.async_hooks.trampoline;
    let hooked = ids.id != 0.0 && trampoline.is_undefined();
    if hooked && env.async_hooks.fields.get(field::BEFORE) > 0 {
        let result = rt.call(env.async_hooks.before, Value::UNDEFINED, &[ids.id.into()]);
        crate::errors::report_if_failed(rt, result);
    }
    let result = f(rt);
    if result.is_ok() && hooked && env.async_hooks.fields.get(field::AFTER) > 0 {
        let after = rt.call(env.async_hooks.after, Value::UNDEFINED, &[ids.id.into()]);
        crate::errors::report_if_failed(rt, after);
    }
    // An exception may have cleared the stack.
    if result.is_ok() || env.async_hooks.execution_id() == ids.id {
        pop_context(rt, ids.id);
    }
    env.scope_depth -= 1;
    let value = result?;
    if env.scope_depth == 0 {
        run_ticks(rt)?;
    }
    Ok(value)
}

/// `MakeCallback`: calls a function of a resource. Fails if the function did,
/// or a tick after it.
pub fn make_callback(
    rt: &mut Runtime,
    resource: Object,
    function: Value,
    args: &[Value],
    ids: AsyncIds,
) -> Result {
    let hooks = &env(rt).async_hooks;
    let fields = &hooks.fields;
    let trampoline = hooks.trampoline;
    // Without an id, it is there for domains.
    let use_trampoline = is_callable(trampoline)
        && (ids.id == 0.0
            || fields.get(field::BEFORE)
                + fields.get(field::AFTER)
                + fields.get(field::USES_RESOURCE)
                > 0);
    in_scope(rt, resource.into(), ids, |rt| {
        if !use_trampoline {
            return rt.call(function, resource.into(), args);
        }
        let mut list = opon_vm::List::from_slice(rt, &[ids.id.into(), resource.into(), function]);
        args.iter().for_each(|&arg| list.push(rt, arg));
        rt.call(trampoline, resource.into(), &list)
    })
}

/// `make_callback` from the event loop, which deals with exceptions as
/// uncaught ones. Inside of other JavaScript they go to that instead.
pub fn call_back(
    rt: &mut Runtime,
    resource: Object,
    function: Value,
    args: &[Value],
    ids: AsyncIds,
) -> Option<Value> {
    let result = make_callback(rt, resource, function, args, ids);
    match result {
        Ok(value) => Some(value),
        Err(_) => {
            crate::errors::report_uncaught(rt);
            None
        }
    }
}

/// `nextTick` callbacks, microtasks and unhandled rejections.
pub fn run_ticks(rt: &mut Runtime) -> Result<()> {
    let env = env(rt);
    let has_tick = |field| env.tick_info.get(field) != 0;
    if !has_tick(tick_field::HAS_TICK) {
        run_microtasks(rt);
    }
    if !has_tick(tick_field::HAS_TICK) && !has_tick(tick_field::HAS_REJECTION) {
        return Ok(());
    }
    rt.call(env.callbacks.tick, env.process.into(), &[])
        .map(drop)
}

/// Runs microtasks until there are none. An exception in one is an uncaught
/// one, and the others go on.
pub fn run_microtasks(rt: &mut Runtime) {
    loop {
        match rt.run_job() {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => crate::errors::report_uncaught(rt),
        }
    }
}

// ---------------------------------------------------------------------------
// The binding

pub static BINDING: Binding = Binding {
    name: "async_wrap",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("setupHooks", setup_hooks),
            ("setCallbackTrampoline", |rt, args| {
                let f = args.get(0);
                env(rt).async_hooks.trampoline = if is_callable(f) { f } else { Value::UNDEFINED };
                Ok(Value::UNDEFINED)
            }),
            ("pushAsyncContext", |rt, args| {
                let ids = AsyncIds {
                    id: number_arg(args, 0),
                    trigger: number_arg(args, 1),
                };
                push_context(rt, ids, Value::EMPTY);
                Ok(Value::UNDEFINED)
            }),
            ("popAsyncContext", |rt, args| {
                Ok(pop_context(rt, number_arg(args, 0)).into())
            }),
            ("executionAsyncResource", |rt, args| {
                let resources = env(rt).async_hooks.resources.as_object().expect("an array");
                rt.get_index(resources, number_arg(args, 0) as u64)
            }),
            ("clearAsyncIdStack", |rt, _| {
                clear_stack(rt);
                Ok(Value::UNDEFINED)
            }),
            ("queueDestroyAsyncId", |rt, args| {
                emit_destroy(rt, number_arg(args, 0));
                Ok(Value::UNDEFINED)
            }),
            ("setPromiseHooks", set_promise_hooks),
            ("getPromiseHooks", |rt, _| {
                let hooks = env(rt).callbacks.promise_hooks;
                Ok(rt.new_array_from(&hooks).into())
            }),
            ("registerDestroyHook", register_destroy_hook),
        ],
    );
    let mut env = env(rt);
    let hooks = &mut env.async_hooks;
    hooks.binding = target.into();
    set(rt, target, "async_hook_fields", hooks.fields.array);
    set(rt, target, "async_id_fields", hooks.ids.array);
    set(rt, target, "async_ids_stack", hooks.stack.array);
    set(rt, target, "execution_async_resources", hooks.resources);
    let constants = numbers(rt, crate::tables::ASYNC_WRAP);
    set(rt, target, "constants", constants.into());
    let providers = rt.new_object_with_proto(None);
    for (i, name) in crate::tables::PROVIDERS.iter().enumerate() {
        set_number(rt, providers, name, i as f64);
    }
    set(rt, target, "Providers", providers.into());
    Ok(())
}

fn setup_hooks(rt: &mut Runtime, args: &Args) -> Result {
    let Some(list) = args.get(0).as_object() else {
        return throw_plain(rt, "setupHooks takes an object");
    };
    let mut env = env(rt);
    env.async_hooks.init = rt.get_str(list, "init")?;
    env.async_hooks.before = rt.get_str(list, "before")?;
    env.async_hooks.after = rt.get_str(list, "after")?;
    env.async_hooks.destroy = rt.get_str(list, "destroy")?;
    Ok(Value::UNDEFINED)
}

fn set_promise_hooks(rt: &mut Runtime, args: &Args) -> Result {
    let hooks = [0, 1, 2, 3].map(|i| {
        Some(args.get(i))
            .filter(|f| is_callable(*f))
            .unwrap_or(Value::UNDEFINED)
    });
    env(rt).callbacks.promise_hooks = hooks;
    if hooks.iter().all(|f| f.is_undefined()) {
        rt.hooks.promise = None;
        return Ok(Value::UNDEFINED);
    }
    rt.hooks.promise = Some(Box::new(|rt, event, promise, parent| {
        let which = match event {
            PromiseEvent::Init => 0,
            PromiseEvent::Before => 1,
            PromiseEvent::After => 2,
            PromiseEvent::Resolve => 3,
        };
        let hook = env(rt).callbacks.promise_hooks[which];
        if !hook.is_undefined() {
            let result = rt.call(hook, Value::UNDEFINED, &[promise.into(), parent]);
            crate::errors::report_if_failed(rt, result);
        }
    }));
    Ok(Value::UNDEFINED)
}

/// Data of an object that lives as long as the resource it belongs to.
struct DestroyHook {
    id: f64,
    destroyed: Value,
}
impl NativeData for DestroyHook {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.destroyed);
    }
}

/// Has the `destroy` hooks run once `resource` is garbage, unless
/// `destroyed.destroyed` says that they have.
fn register_destroy_hook(rt: &mut Runtime, args: &Args) -> Result {
    let held = DestroyHook {
        id: number_arg(args, 1),
        destroyed: args.get(2),
    };
    let held = rt.new_internal(held).to_value();
    let callback = rt.new_native_closure(resource_died, 1, [Value::UNDEFINED; 2]);
    // One registry for all.
    let key = symbol_key(env(rt).symbol("resource_symbol"));
    let binding = env(rt)
        .async_hooks
        .binding
        .as_object()
        .expect("the binding exists");
    let registry = match rt.get(binding, key)?.as_object() {
        Some(registry) => registry,
        None => {
            let registry =
                crate::support::construct_global(rt, "FinalizationRegistry", &[callback.into()])?;
            rt.put_own(binding, key, registry.into(), 0);
            registry
        }
    };
    // Internal cells are no JavaScript values, so they travel in a function.
    let held = rt.new_native_closure(resource_died, 0, [held, Value::UNDEFINED]);
    let register = env(rt).primordials.as_object().expect("made before");
    let register = rt.get_str(register, "FinalizationRegistryPrototypeRegister")?;
    rt.call(
        register,
        Value::UNDEFINED,
        &[registry.into(), args.get(0), held.into()],
    )
}

fn resource_died(rt: &mut Runtime, args: &Args) -> Result {
    let Some(held) = args
        .get(0)
        .as_object()
        .filter(|f| f.kind() == Kind::NativeFunction)
    else {
        return Ok(Value::UNDEFINED);
    };
    let held = opon_vm::function::native(held).data[0];
    if let Some(hook) = opon_vm::object::Internal::<DestroyHook>::from_value(held) {
        let is_destroyed = match hook.destroyed.as_object() {
            Some(o) => opon_vm::convert::to_boolean(rt.get_str(o, "destroyed")?),
            None => false,
        };
        if !is_destroyed {
            emit_destroy(rt, hook.id);
        }
    }
    Ok(Value::UNDEFINED)
}
