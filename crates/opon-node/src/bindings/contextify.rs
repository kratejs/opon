//! `contextify`: `node:vm`, and the function around CommonJS modules.
//!
//! A context is a realm of the engine whose global object stands for the
//! object the program gave: names are looked up there first, then among the
//! realm's own globals, and all that is written goes there.

use crate::compile::{self, cjs_params, decorate_pending, magic_value, text_of};
use crate::env::env;
use crate::support::{
    Binding, bool_arg, int_arg, methods, new_target_prototype, number_arg, set, set_number,
    slice_of, symbol_key, throw_code,
};
use opon_vm::cell::Kind;
use opon_vm::code::{Code, Source};
use opon_vm::error::ErrorKind;
use opon_vm::heap::Marker;
use opon_vm::host::{ExoticOps, HostHeader, HostVTable, Tracer};
use opon_vm::object::{Internal, NativeData};
use opon_vm::props::{Descriptor, KeyFilter};
use opon_vm::realm::Realm;
use opon_vm::shape::attr;
use opon_vm::{Args, List, Object, Result, Runtime, Value};
use std::any::TypeId;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub static BINDING: Binding = Binding {
    name: "contextify",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("makeContext", make_context),
            ("compileFunction", compile_function),
            ("compileFunctionForCJSLoader", compile_for_cjs),
            ("containsModuleSyntax", |rt, args| {
                let Some(text) = args.get(0).as_string() else {
                    return rt.throw_type("code must be a string");
                };
                Ok(compile::needs_module(&text_of(text), !args.get(3).is_undefined()).into())
            }),
            ("startSigintWatchdog", |rt, _| {
                crate::signals::watch(rt, libc::SIGINT, true);
                Ok(Value::UNDEFINED)
            }),
            ("stopSigintWatchdog", |rt, _| {
                crate::signals::watch(rt, libc::SIGINT, false);
                Ok(crate::signals::take(libc::SIGINT).into())
            }),
            ("watchdogHasPendingSigint", |_, _| {
                Ok(crate::signals::is_pending(libc::SIGINT).into())
            }),
            ("measureMemory", measure_memory),
        ],
    );
    let class = crate::support::class(
        rt,
        "ContextifyScript",
        None,
        new_script,
        &[
            ("createCachedData", |rt, args| {
                let script = this_script(rt, args)?;
                Ok(cached_data(rt, &script.source.text)?.into())
            }),
            ("runInContext", run_in_context),
        ],
    );
    set(rt, target, "ContextifyScript", class.into());
    let constants = rt.new_object();
    let measure = rt.new_object();
    for (part, names) in [
        ("mode", ["SUMMARY", "DETAILED"]),
        ("execution", ["DEFAULT", "EAGER"]),
    ] {
        let object = rt.new_object();
        for (i, name) in names.iter().enumerate() {
            set_number(rt, object, name, i as f64);
        }
        set(rt, measure, part, object.into());
    }
    set(rt, constants, "measureMemory", measure.into());
    set(rt, target, "constants", constants.into());
    Ok(())
}

// ---------------------------------------------------------------------------
// Contexts

/// Data of the object that a context's sandbox refers to privately.
pub struct Context {
    pub realm: Realm,
    /// The object the program sees as global.
    pub sandbox: Object,
    /// Microtasks run after each evaluation: `microtaskMode: 'afterEvaluate'`.
    runs_microtasks: bool,
}
impl NativeData for Context {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.realm.as_cell());
        marker.value(self.sandbox.into());
    }
}

/// The context of an object that `makeContext` was given, if it was.
pub fn context_of(rt: &mut Runtime, sandbox: Object) -> Option<opon_vm::object::Data<Context>> {
    let key = symbol_key(env(rt).private("contextify_context_private_symbol"));
    rt.ordinary_property(sandbox, key)?
        .value
        .as_object()?
        .data::<Context>()
}

/// The realm of an argument that is a context's object or nothing.
pub fn realm_arg(rt: &mut Runtime, value: Value) -> Result<Realm> {
    match value.as_object() {
        Some(sandbox) => match context_of(rt, sandbox) {
            Some(context) => Ok(context.realm),
            None => rt.throw_type("the object is not a context"),
        },
        None => Ok(rt.realm),
    }
}

/// (object or symbol, name, origin, strings, wasm, microtaskQueue, id)
fn make_context(rt: &mut Runtime, args: &Args) -> Result {
    let outer = rt.realm;
    let mut realm = rt.new_realm();
    realm.no_eval = !bool_arg(args, 3);
    realm.stack_trace_limit = outer.stack_trace_limit;
    let sandbox = match args.get(0).as_object() {
        Some(sandbox) => {
            let global = new_global(rt, sandbox, realm.global);
            // Its own `globalThis` is the new one.
            let key = rt.key("globalThis");
            rt.put_own(realm.global, key, global.into(), attr::HIDDEN);
            realm.global = global;
            realm.global_this = global.into();
            sandbox
        }
        // `vm.constants.DONT_CONTEXTIFY`: an ordinary global object.
        None => realm.global,
    };
    // Things in it keep it alive from now on.
    rt.release_realm(realm);
    let context = Context {
        realm,
        sandbox,
        runs_microtasks: bool_arg(args, 5),
    };
    let context = rt.new_native(None, context);
    let env = env(rt);
    let key = symbol_key(env.private("contextify_context_private_symbol"));
    rt.put_own(sandbox, key, context.into(), attr::ALL);
    let key = symbol_key(env.private("host_defined_option_symbol"));
    rt.put_own(sandbox, key, args.get(6), attr::ALL);
    Ok(sandbox.into())
}

/// The global object of a context.
#[repr(C)]
struct Global {
    header: HostHeader,
    sandbox: NonNull<opon_vm::host::Slot>,
    inner: NonNull<opon_vm::host::Slot>,
    handles: Rc<opon_vm::host::Handles>,
}
impl Drop for Global {
    fn drop(&mut self) {
        // SAFETY: both were made by these handles and are released once.
        unsafe {
            self.handles.release(self.sandbox);
            self.handles.release(self.inner);
        }
    }
}
unsafe fn trace_global(host: NonNull<HostHeader>, tracer: &mut Tracer) {
    // SAFETY: the table belongs to this type; its slots live as long as it.
    unsafe {
        let global = host.cast::<Global>().as_ref();
        tracer.slot(global.sandbox.as_ref());
        tracer.slot(global.inner.as_ref());
    }
}
static VTABLE: HostVTable = HostVTable {
    type_id: TypeId::of::<Global>,
    trace: Some(trace_global),
    // SAFETY: made by `Box::leak` in `new_global`, and dropped once.
    drop: |host| drop(unsafe { Box::from_raw(host.cast::<Global>().as_ptr()) }),
    in_use: |_| false,
    exotic: Some(&OPS),
    size: size_of::<Global>(),
};

fn new_global(rt: &mut Runtime, sandbox: Object, inner: Object) -> Object {
    let proto = rt.get_prototype_of(inner).ok().flatten();
    let handles = rt.handles.clone();
    let global = Global {
        header: HostHeader::new(&VTABLE),
        sandbox: handles.alloc(sandbox.into()),
        inner: handles.alloc(inner.into()),
        handles,
    };
    let global = Box::leak(Box::new(global));
    // SAFETY: just made, starts with the header, and has a fitting table.
    unsafe { rt.new_host_object(proto, NonNull::from(global).cast()) }
}

/// The sandbox and the realm's own global object.
fn parts(global: Object) -> (Object, Object) {
    let host = opon_vm::host::host_of(global).expect("it has data while it lives");
    // SAFETY: only objects of `new_global` have these operations.
    let global = unsafe { host.cast::<Global>().as_ref() };
    // SAFETY: the slots live as long as the data.
    let value = |slot: NonNull<opon_vm::host::Slot>| unsafe { slot.as_ref() }.value();
    let object = |slot| value(slot).as_object().expect("it holds an object");
    (object(global.sandbox), object(global.inner))
}

static OPS: ExoticOps = ExoticOps {
    get_own: |rt, o, key| {
        let (sandbox, inner) = parts(o);
        if let Some(property) = rt.get_own_property(sandbox, key)? {
            return Ok(Some(property.descriptor()));
        }
        // What the object's prototypes have counts as well, by value.
        if rt.has_property(sandbox, key)? {
            let value = rt.get(sandbox, key)?;
            return Ok(Some(Descriptor::data(value, attr::ALL)));
        }
        Ok(rt.get_own_property(inner, key)?.map(|p| p.descriptor()))
    },
    has: |rt, o, key| {
        let (sandbox, inner) = parts(o);
        Ok(rt.has_property(sandbox, key)? || rt.has_property(inner, key)?)
    },
    get: |rt, o, key, receiver| {
        let (sandbox, inner) = parts(o);
        if rt.has_property(sandbox, key)? {
            return rt.get(sandbox, key);
        }
        rt.get_with_receiver(
            inner,
            key,
            if receiver == o.into() {
                inner.into()
            } else {
                receiver
            },
        )
    },
    set: |rt, o, key, value, _| {
        let (sandbox, inner) = parts(o);
        // A constant of the realm stays one, unless the sandbox has it too.
        let own = rt.get_own_property(sandbox, key)?;
        let of_realm = rt.get_own_property(inner, key)?;
        let is_read_only = |p: Option<opon_vm::props::Property>| {
            p.is_some_and(|p| p.accessor().is_none() && !p.is_writable())
        };
        if is_read_only(own) || own.is_none() && is_read_only(of_realm) {
            return Ok(false);
        }
        rt.set_with_receiver(sandbox, key, value, sandbox.into())
    },
    delete: |rt, o, key| {
        let (sandbox, inner) = parts(o);
        Ok(rt.delete_property(sandbox, key)? && rt.delete_property(inner, key)?)
    },
    define: Some(|rt, o, key, descriptor| {
        let (sandbox, inner) = parts(o);
        if rt
            .get_own_property(inner, key)?
            .is_some_and(|p| !p.is_configurable() && !p.is_writable())
        {
            return Ok(false);
        }
        rt.define_own_property(sandbox, key, descriptor)
    }),
    keys: |rt, o, out: &mut List, only_enumerable| {
        let (sandbox, inner) = parts(o);
        for object in [sandbox, inner] {
            for &key in rt.own_keys(object, KeyFilter::All)?.iter() {
                if out.contains(&key) {
                    continue;
                }
                let property = rt.to_property_key(key)?;
                if !only_enumerable
                    || rt
                        .get_own_property(object, property)?
                        .is_some_and(|p| p.is_enumerable())
                {
                    out.push(rt, key);
                }
            }
        }
        Ok(())
    },
};

// ---------------------------------------------------------------------------
// Scripts

struct Script {
    source: Rc<Source>,
    id: Value,
    /// Code for the realms it has run in; it belongs to one each.
    code: Vec<(Realm, Internal<Code>)>,
}
impl NativeData for Script {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.id);
        for (realm, code) in &self.code {
            marker.mark(realm.as_cell());
            marker.mark(code.as_cell());
        }
    }
}
fn this_script(rt: &mut Runtime, args: &Args) -> Result<opon_vm::object::Data<Script>> {
    match args.this.as_object().and_then(|o| o.data::<Script>()) {
        Some(script) => Ok(script),
        None => rt.throw_type("Illegal invocation"),
    }
}

/// What stands for compiled code outside: a hash of the text and the version.
/// Compiling is fast, so there is nothing else worth keeping.
fn cached_data(rt: &mut Runtime, text: &[u8]) -> Result<Object> {
    let bytes = data_for(text);
    crate::support::new_buffer(rt, &bytes)
}
fn data_for(text: &[u8]) -> Vec<u8> {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for &b in crate::process::VERSION.as_bytes().iter().chain(text) {
        hash = (hash ^ b as u64).wrapping_mul(0x100_0000_01B3);
    }
    let mut bytes = b"opon".to_vec();
    bytes.extend_from_slice(&hash.to_le_bytes());
    bytes
}
/// Whether cached data does not fit; undefined without any.
fn is_rejected(value: Value, text: &[u8]) -> Value {
    match slice_of(value) {
        Some(bytes) => (*bytes != data_for(text)[..]).into(),
        None => Value::UNDEFINED,
    }
}

/// (code, filename, lineOffset, columnOffset, cachedData, produceCachedData,
/// parsingContext, id)
fn new_script(rt: &mut Runtime, args: &Args) -> Result {
    let Some(text) = args.get(0).as_string() else {
        return rt.throw_type("code must be a string");
    };
    let text = text_of(text);
    let name = rt.to_string(args.get(1))?.to_rust_string();
    let offset = (int_arg(args, 2), int_arg(args, 3));
    let realm = realm_arg(rt, args.get(6))?;
    let id = match args.get(7) {
        Value::UNDEFINED => {
            let description = rt.new_string(&name);
            rt.new_symbol(Some(description), 0).into()
        }
        id => id,
    };
    let source = Source::with_offset(name, text, 0, offset);
    let code = rt.in_realm(realm, |rt| compile::script(rt, &source, id));
    let code = match code {
        Ok(code) => code,
        Err(throw) => {
            decorate_pending(rt, true);
            return Err(throw);
        }
    };
    let proto = new_target_prototype(rt, args)?;
    let script = Script {
        source: source.clone(),
        id,
        code: vec![(realm, code)],
    };
    let object = rt.new_native(Some(proto), script);
    let key = symbol_key(env(rt).private("host_defined_option_symbol"));
    rt.put_own(object, key, id, attr::ALL);
    let rejected = is_rejected(args.get(4), &source.text);
    if !rejected.is_undefined() {
        set(rt, object, "cachedDataRejected", rejected);
    } else if bool_arg(args, 5) {
        let data = cached_data(rt, &source.text)?;
        set(rt, object, "cachedData", data.into());
        set(rt, object, "cachedDataProduced", true.into());
    }
    for (name, comment) in [
        ("sourceURL", "sourceURL"),
        ("sourceMapURL", "sourceMappingURL"),
    ] {
        let value = magic_value(rt, &source.text, comment);
        set(rt, object, name, value);
    }
    Ok(object.into())
}

/// (context or null, timeout, displayErrors, breakOnSigint, breakOnFirstLine)
fn run_in_context(rt: &mut Runtime, args: &Args) -> Result {
    let mut script = this_script(rt, args)?;
    let context = args
        .get(0)
        .as_object()
        .and_then(|sandbox| context_of(rt, sandbox));
    let realm = context.map_or(rt.realm, |c| c.realm);
    let known = script
        .code
        .iter()
        .find(|(r, _)| *r == realm)
        .map(|(_, code)| *code);
    let code = match known {
        Some(code) => code,
        None => {
            let (source, id) = (script.source.clone(), script.id);
            let code = rt.in_realm(realm, |rt| compile::script(rt, &source, id))?;
            script.code.push((realm, code));
            code
        }
    };
    let limits = Limits {
        timeout: number_arg(args, 1),
        sigint: bool_arg(args, 3),
    };
    let result = with_limits(rt, limits, |rt| {
        let result = rt.in_realm(realm, |rt| {
            let this = rt.realm.global_this;
            rt.run_code(code, Value::NULL, this)
        });
        if result.is_ok() && context.is_some_and(|c| c.runs_microtasks) {
            // Those count for the timeout too.
            while rt.run_job()? {}
        }
        result
    });
    if result.is_err() && bool_arg(args, 2) {
        decorate_pending(rt, true);
    }
    result
}

/// What ends a run early.
#[derive(Clone, Copy)]
pub struct Limits {
    /// In milliseconds; none if negative.
    pub timeout: f64,
    pub sigint: bool,
}
pub fn with_limits(
    rt: &mut Runtime,
    limits: Limits,
    f: impl FnOnce(&mut Runtime) -> Result,
) -> Result {
    if limits.timeout < 0.0 && !limits.sigint {
        return f(rt);
    }
    let deadline = (limits.timeout >= 0.0)
        .then(|| Instant::now() + Duration::from_secs_f64(limits.timeout / 1000.0));
    if limits.sigint {
        crate::signals::watch(rt, libc::SIGINT, true);
    }
    let mut outer = rt.hooks.interrupt.take();
    // `Atomics.wait` and the like do not look at it, as in Node.
    let sigint = limits.sigint;
    rt.hooks.interrupt = Some(Box::new(move || {
        sigint && crate::signals::is_pending(libc::SIGINT)
            || deadline.is_some_and(|d| Instant::now() >= d)
            || outer.as_mut().is_some_and(|outer| outer())
    }));
    let result = f(rt);
    rt.hooks.interrupt = None;
    let interrupted = sigint && crate::signals::take(libc::SIGINT);
    if limits.sigint {
        crate::signals::watch(rt, libc::SIGINT, false);
    }
    if result.is_ok() || !rt.is_uncatchable() {
        return result;
    }
    rt.catch_any();
    if interrupted {
        let message = "Script execution was interrupted by `SIGINT`";
        return throw_code(
            rt,
            ErrorKind::Error,
            "ERR_SCRIPT_EXECUTION_INTERRUPTED",
            message,
        );
    }
    let message = format!("Script execution timed out after {}ms", limits.timeout);
    throw_code(
        rt,
        ErrorKind::Error,
        "ERR_SCRIPT_EXECUTION_TIMEOUT",
        &message,
    )
}

// ---------------------------------------------------------------------------
// Functions

/// (code, filename, lineOffset, columnOffset, cachedData, produceCachedData,
/// parsingContext, contextExtensions, params, id)
fn compile_function(rt: &mut Runtime, args: &Args) -> Result {
    let Some(text) = args.get(0).as_string() else {
        return rt.throw_type("code must be a string");
    };
    let text = text_of(text);
    let name = rt.to_string(args.get(1))?.to_rust_string();
    let offset = (int_arg(args, 2), int_arg(args, 3));
    let realm = realm_arg(rt, args.get(6))?;
    let list = |rt: &mut Runtime, i: usize| match args.get(i) {
        value if value.is_object() => rt.list_from_array_like(value),
        _ => Ok(List::new(rt)),
    };
    let extensions = list(rt, 7)?;
    let mut params = Vec::new();
    for &param in list(rt, 8)?.iter() {
        params.push(rt.to_string(param)?.to_rust_string());
    }
    if extensions.iter().any(|e| e.is_object()) {
        return crate::support::not_implemented(
            rt,
            "The option contextExtensions of vm.compileFunction",
        );
    }
    let id = match args.get(9) {
        Value::UNDEFINED => env(rt).symbol("vm_dynamic_import_no_callback").into(),
        id => id,
    };
    let function = rt.in_realm(realm, |rt| {
        compile::function(rt, &text, &name, offset, &params, id)
    });
    let function = match function {
        Ok(function) => function,
        Err(throw) => {
            decorate_pending(rt, true);
            return Err(throw);
        }
    };
    let key = symbol_key(env(rt).private("host_defined_option_symbol"));
    rt.put_own(function, key, id, attr::ALL);
    let result = rt.new_object_with_proto(None);
    set(rt, result, "function", function.into());
    let source_url = match magic_value(rt, &text, "sourceURL") {
        Value::UNDEFINED => rt.string_value(&name),
        url => url,
    };
    set(rt, result, "sourceURL", source_url);
    let map = magic_value(rt, &text, "sourceMappingURL");
    set(rt, result, "sourceMapURL", map);
    set(
        rt,
        result,
        "cachedDataRejected",
        is_rejected(args.get(4), &text),
    );
    if bool_arg(args, 5) {
        let data = cached_data(rt, &text)?;
        set(rt, result, "cachedDataProduced", true.into());
        set(rt, result, "cachedData", data.into());
    }
    Ok(result.into())
}

/// (content, filename, isSeaMain, shouldDetectModule)
fn compile_for_cjs(rt: &mut Runtime, args: &Args) -> Result {
    let Some(text) = args.get(0).as_string() else {
        return rt.throw_type("content must be a string");
    };
    let text = text_of(text);
    let name = rt.to_string(args.get(1))?.to_rust_string();
    let id = env(rt).symbol("vm_dynamic_import_default_internal").into();
    let compiled = compile::function(rt, &text, &name, (0, 0), &cjs_params(), id);
    let mut is_module = false;
    let function = match compiled {
        Ok(function) => function.into(),
        Err(throw) => {
            if rt.is_uncatchable() {
                return Err(throw);
            }
            is_module = compile::needs_module(&text, false);
            if !is_module || !bool_arg(args, 3) {
                decorate_pending(rt, true);
                return Err(throw);
            }
            rt.take_exception();
            Value::UNDEFINED
        }
    };
    let result = rt.new_object_with_proto(None);
    set(rt, result, "cachedDataRejected", false.into());
    let (mut map, mut url) = (Value::UNDEFINED, Value::UNDEFINED);
    if !is_module {
        map = magic_value(rt, &text, "sourceMappingURL");
        url = match magic_value(rt, &text, "sourceURL") {
            Value::UNDEFINED => args.get(1),
            url => url,
        };
    }
    set(rt, result, "sourceMapURL", map);
    set(rt, result, "sourceURL", url);
    set(rt, result, "function", function);
    set(rt, result, "canParseAsESM", is_module.into());
    Ok(result.into())
}

/// (mode, execution): a promise for how much memory contexts use. All of them
/// share one heap here.
fn measure_memory(rt: &mut Runtime, args: &Args) -> Result {
    let used = rt.memory_used() as f64;
    let estimate = |rt: &mut Runtime| {
        let object = rt.new_object();
        set_number(rt, object, "jsMemoryEstimate", used);
        let range = rt.new_array_from(&[used.into(), used.into()]);
        set(rt, object, "jsMemoryRange", range.into());
        object
    };
    let result = rt.new_object();
    let total = estimate(rt);
    set(rt, result, "total", total.into());
    if int_arg(args, 0) == 1 {
        let current = estimate(rt);
        set(rt, result, "current", current.into());
        let other = rt.new_array();
        set(rt, result, "other", other.into());
    }
    let promise = rt.new_promise();
    rt.resolve_promise(promise, result.into());
    Ok(promise.into())
}
