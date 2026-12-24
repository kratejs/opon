//! What Node keeps per environment: a runtime that runs its library.

use crate::async_hooks::AsyncHooks;
use crate::event_loop::EventLoop;
use crate::options::Options;
use crate::support::Shared;
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::{Internal, NativeData};
use opon_vm::symbol::Symbol;
use opon_vm::{Object, Runtime, Value};
use std::time::Instant;

/// Fields of `process[exit_info_private_symbol]`.
pub mod exit_field {
    pub const EXITING: usize = 0;
    pub const CODE: usize = 1;
    pub const HAS_CODE: usize = 2;
}
/// Fields of `tickInfo`.
pub mod tick_field {
    pub const HAS_TICK: usize = 0;
    pub const HAS_REJECTION: usize = 1;
}
/// Fields of `immediateInfo`.
pub mod immediate_field {
    pub const COUNT: usize = 0;
    pub const REF_COUNT: usize = 1;
    pub const HAS_OUTSTANDING: usize = 2;
}

/// Functions the library hands to the native side, empty until it does.
#[derive(Clone, Copy)]
pub struct Callbacks {
    pub tick: Value,
    pub promise_reject: Value,
    pub process_immediate: Value,
    pub process_timers: Value,
    pub prepare_stack_trace: Value,
    pub source_map_error_source: Value,
    pub cache_source_map: Value,
    pub enhance_before_inspector: Value,
    pub enhance_after_inspector: Value,
    pub emit_warning_sync: Value,
    /// init, before, after, settled
    pub promise_hooks: [Value; 4],
    pub import_dynamically: Value,
    pub import_meta: Value,
    pub deserialize_object: Value,
    pub trace_state: Value,
}
impl Default for Callbacks {
    fn default() -> Callbacks {
        let none = Value::UNDEFINED;
        Callbacks {
            tick: none,
            promise_reject: none,
            process_immediate: none,
            process_timers: none,
            prepare_stack_trace: none,
            source_map_error_source: none,
            cache_source_map: none,
            enhance_before_inspector: none,
            enhance_after_inspector: none,
            emit_warning_sync: none,
            promise_hooks: [none; 4],
            import_dynamically: none,
            import_meta: none,
            deserialize_object: none,
            trace_state: none,
        }
    }
}
impl Callbacks {
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[
            self.tick,
            self.promise_reject,
            self.process_immediate,
            self.process_timers,
            self.prepare_stack_trace,
            self.source_map_error_source,
            self.cache_source_map,
            self.enhance_before_inspector,
            self.enhance_after_inspector,
            self.emit_warning_sync,
            self.import_dynamically,
            self.import_meta,
            self.deserialize_object,
            self.trace_state,
        ]);
        marker.values(&self.promise_hooks);
    }
}

pub struct Env {
    pub options: Options,
    pub process: Object,
    pub primordials: Value,
    /// `internalBinding` and `require` of the library.
    pub internal_binding: Value,
    pub require: Value,
    pub buffer_prototype: Value,
    /// By their names in the `util` and `symbols` bindings.
    pub private_symbols: Vec<(&'static str, Symbol)>,
    pub symbols: Vec<(&'static str, Symbol)>,
    pub callbacks: Callbacks,
    pub async_hooks: AsyncHooks,
    pub tick_info: Shared<u8>,
    pub exit_info: Shared<i32>,
    pub immediate_info: Shared<u32>,
    pub timeout_info: Shared<i32>,
    /// Nesting of callback scopes.
    pub scope_depth: u32,
    /// `--enable-source-maps` or `process.setSourceMapsEnabled(true)`.
    pub source_maps: bool,
    /// DEP0104 was emitted.
    pub warned_env_type: bool,
    pub event_loop: EventLoop,
    /// When the process started, for `performance.timeOrigin`.
    pub started: Instant,
    pub started_unix_ms: f64,
}

impl NativeData for Env {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[
            self.process.into(),
            self.primordials,
            self.internal_binding,
            self.require,
            self.buffer_prototype,
            self.tick_info.array,
            self.exit_info.array,
            self.immediate_info.array,
            self.timeout_info.array,
        ]);
        for (_, symbol) in self.private_symbols.iter().chain(&self.symbols) {
            marker.value((*symbol).into());
        }
        self.callbacks.trace(marker);
        self.async_hooks.trace(marker);
        self.event_loop.trace(marker);
    }
}

/// The runtime's environment. It is there from the start of `bootstrap`.
#[inline]
pub fn env(rt: &Runtime) -> Internal<Env> {
    rt.extension::<Env>().expect("the environment is set up")
}

impl Env {
    pub fn private(&self, name: &str) -> Symbol {
        find(&self.private_symbols, name)
    }
    pub fn symbol(&self, name: &str) -> Symbol {
        find(&self.symbols, name)
    }
}
fn find(list: &[(&'static str, Symbol)], name: &str) -> Symbol {
    list.iter()
        .find(|s| s.0 == name)
        .unwrap_or_else(|| panic!("no symbol {name}"))
        .1
}

pub fn new(rt: &mut Runtime, options: Options, process: Object, started: Instant) -> Internal<Env> {
    let private_symbols = crate::tables::PRIVATE_SYMBOLS
        .iter()
        .map(|&(name, description)| {
            let description = rt.new_string(description);
            (
                name,
                rt.new_symbol(Some(description), opon_vm::symbol::sym_flag::PRIVATE),
            )
        })
        .collect::<Vec<_>>();
    // Only this list refers to the symbols until the environment exists.
    let mut roots = opon_vm::List::new(rt);
    private_symbols
        .iter()
        .for_each(|s| roots.push(rt, s.1.into()));
    let mut symbols = Vec::new();
    for &name in crate::tables::SYMBOLS {
        let description = rt.new_string(name);
        let symbol = rt.new_symbol(Some(description), 0);
        roots.push(rt, symbol.into());
        symbols.push((name, symbol));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let started_unix_ms = (now.as_secs_f64() - started.elapsed().as_secs_f64()) * 1000.0;
    let tick_info = Shared::uint8(rt, 2);
    let exit_info = Shared::int32(rt, 3);
    let immediate_info = Shared::uint32(rt, 3);
    let timeout_info = Shared::int32(rt, 1);
    let async_hooks = AsyncHooks::new(rt);
    let env = Env {
        options,
        process,
        primordials: Value::UNDEFINED,
        internal_binding: Value::UNDEFINED,
        require: Value::UNDEFINED,
        buffer_prototype: Value::UNDEFINED,
        private_symbols,
        symbols,
        callbacks: Callbacks::default(),
        async_hooks,
        tick_info,
        exit_info,
        immediate_info,
        timeout_info,
        scope_depth: 0,
        source_maps: false,
        warned_env_type: false,
        event_loop: EventLoop::new(started),
        started,
        started_unix_ms,
    };
    let env = rt.set_extension(env);
    // The arrays in it were on nobody's list while they were made.
    let _ = roots.len();
    env
}
