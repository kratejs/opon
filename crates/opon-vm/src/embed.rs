//! What the public API needs beyond what the engine itself uses.

use crate::builtins::json;
use crate::cell::flag;
use crate::code::Source;
use crate::error::ErrorKind;
use crate::eval::ScriptOptions;
use crate::heap::Marker;
use crate::module::Module;
use crate::object::{Internal, NativeData, Object};
use crate::promise::{PromiseData, PromiseState};
use crate::realm::Realm;
use crate::runtime::{Result, Runtime, Throw};
use crate::string::JsString;
use crate::symbol::{Symbol, sym_flag};
use crate::value::Value;
use crate::{Args, cell::Kind};
use opon_bytecode::compile::UnitKind;
use opon_syntax::ParseOptions;
use opon_syntax::ast::SourceKind;
use std::rc::Rc;

/// How an embedder wants source text to be evaluated.
#[derive(Clone, Copy, Debug, Default)]
pub struct EvalSettings {
    /// As a module instead of a script. The result is a promise.
    pub module: bool,
    pub strict: bool,
    /// A script with top-level `await`. The result is a promise for an object
    /// with the completion value as `value`, as in QuickJS.
    pub is_async: bool,
    /// Errors made in the code do not show who called.
    pub backtrace_barrier: bool,
    pub typescript: bool,
}

/// A module that waits for its imports to be loaded.
struct Starting {
    module: Module,
    promise: Object,
}
impl NativeData for Starting {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.module.as_cell());
        marker.value(self.promise.into());
    }
}

impl Runtime {
    /// Evaluates source text in the current realm.
    pub fn eval_with(&mut self, source: &Rc<Source>, settings: &EvalSettings) -> Result {
        let barrier = self.trace_barrier;
        if settings.backtrace_barrier {
            self.trace_barrier = self.frame;
        }
        let result = self.enter(|rt| rt.eval_inner(source, settings));
        self.trace_barrier = barrier;
        result
    }

    fn eval_inner(&mut self, source: &Rc<Source>, settings: &EvalSettings) -> Result {
        if settings.module {
            let options = ScriptOptions {
                typescript: settings.typescript,
                transform_types: settings.typescript,
                ..ScriptOptions::default()
            };
            let module = self.compile_module(source, &options)?;
            return self.run_module(module).map(Value::from);
        }
        let parse = ParseOptions {
            kind: SourceKind::Script,
            typescript: settings.typescript,
            transform_types: settings.typescript,
            strict: settings.strict,
            top_level_await: settings.is_async,
            ..self.parse_options()
        };
        let unit = self.compile_source(source, &parse, UnitKind::Script)?;
        let awaits = unit.functions.head(0).flags.is_async;
        let referrer = self.string_value(&source.name);
        let code = self.load_unit(unit, source.clone(), referrer);
        let this = self.realm.global_this;
        let result = self.run_code(code, Value::NULL, this);
        if !settings.is_async {
            return result;
        }
        let promise = self.new_promise();
        if awaits {
            let result = result?.as_object().expect("async code returns a promise");
            self.promise_callback(result, script_done, promise.into());
        } else {
            match self.catch(result)? {
                Ok(value) => script_done(self, promise.into(), value, false)?,
                Err(error) => script_done(self, promise.into(), error, true)?,
            }
        }
        Ok(promise.into())
    }

    /// Loads what a module imports, links and evaluates it. Returns the
    /// promise for the end of its evaluation. Errors before that are thrown,
    /// unless the host loads sources asynchronously.
    pub fn run_module(&mut self, module: Module) -> Result<Object> {
        self.enter(|rt| {
            let loaded = rt.load_requested_modules(module)?;
            let data = loaded.data::<PromiseData>().expect("a promise");
            let (state, value) = (data.state, data.value);
            match state {
                PromiseState::Fulfilled => {
                    rt.link_module(module)?;
                    rt.evaluate_module(module)
                }
                PromiseState::Rejected => {
                    rt.promise_handled(loaded);
                    rt.throw(value)
                }
                PromiseState::Pending => {
                    let promise = rt.new_promise();
                    let starting = rt.new_internal(Starting { module, promise });
                    rt.promise_callback(loaded, module_loaded, starting.to_value());
                    Ok(promise)
                }
            }
        })
    }

    /// Any realm there is.
    pub fn any_realm(&self) -> Option<Realm> {
        self.all_realms().next().copied()
    }

    /// `JSON.stringify`, whatever scripts did to that property. Undefined for
    /// what has no JSON text.
    pub fn stringify_json(&mut self, value: Value, replacer: Value, space: Value) -> Result {
        let callee = self.intrinsic(crate::realm::Intrinsic::FunctionPrototype);
        let list = [value, replacer, space];
        let args = Args {
            this: Value::UNDEFINED,
            list: &list,
            new_target: Value::UNDEFINED,
            callee,
        };
        json::stringify::stringify(self, &args)
    }

    /// `Symbol.for`
    pub fn symbol_for(&mut self, key: JsString) -> Symbol {
        // Equal strings intern to the same one.
        let key = self.intern(key);
        if let Some(&symbol) = self.symbol_registry.get(&key) {
            return symbol;
        }
        let symbol = self.new_symbol(Some(key), sym_flag::REGISTERED);
        self.symbol_registry.insert(key, symbol);
        symbol
    }

    /// `Object.freeze` or `Object.seal`. False if it is not possible.
    pub fn set_integrity(&mut self, o: Object, frozen: bool) -> Result<bool> {
        crate::builtins::object::set_integrity(self, o, frozen)
    }

    /// The name of the source of the running JavaScript function `level` calls
    /// up: 0 and 1 are the innermost one, as native functions count in QuickJS
    /// but are not seen here.
    pub fn script_name(&self, level: usize) -> Option<String> {
        let mut frame = self.frame;
        let mut level = level.max(1);
        // SAFETY: frames up to the running one are initialised; the first has
        // no code.
        unsafe {
            while frame > self.frames.base() {
                if let Some(code) = (*frame).code.filter(|c| !c.is_hosted()) {
                    level -= 1;
                    if level == 0 {
                        return Some(code.unit.source.name.clone());
                    }
                }
                frame = frame.sub(1);
            }
        }
        None
    }

    // --- Exceptions ----------------------------------------------------------------

    /// Called when an exception reaches Rust code outside the engine, which
    /// may go on whatever it was. One that must not be caught is marked, so
    /// that throwing it again has the same effect.
    pub fn surface_exception(&mut self) {
        if !std::mem::take(&mut self.uncatchable) {
            return;
        }
        let object = match self.has_exception().then(|| self.take_exception()) {
            Some(value) if value.is_object() => value.as_object().expect("just checked"),
            _ => self.new_error(ErrorKind::Internal, "interrupted"),
        };
        object.set_flag(flag::UNCATCHABLE);
        let _ = self.throw::<()>(object.into());
    }

    /// Goes on with the exception that is still there.
    pub fn rethrow(&mut self) -> Throw {
        let value = if self.has_exception() {
            self.take_exception()
        } else {
            Value::UNDEFINED
        };
        self.uncatchable |= value
            .as_object()
            .is_some_and(|o| o.has_flag(flag::UNCATCHABLE));
        self.throw::<()>(value).unwrap_err()
    }
}

fn script_done(rt: &mut Runtime, promise: Value, value: Value, rejected: bool) -> Result<()> {
    let promise = promise.as_object().expect("made by `eval_inner`");
    if rejected {
        rt.reject_promise(promise, value);
    } else {
        let result = rt.new_object();
        rt.add_slot(result, rt.names.value, value, crate::shape::attr::ALL);
        rt.resolve_promise(promise, result.into());
    }
    rt.check_terminated()
}

fn module_loaded(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let starting = Internal::<Starting>::from_value(data).expect("made by `run_module`");
    let (module, promise) = (starting.module, starting.promise);
    if rejected {
        rt.reject_promise(promise, value);
        return Ok(());
    }
    let realm = module.realm;
    let started = rt.in_realm(realm, |rt| {
        rt.link_module(module)?;
        rt.evaluate_module(module)
    });
    match rt.catch(started)? {
        Ok(evaluated) => rt.resolve_promise(promise, evaluated.into()),
        Err(error) => rt.reject_promise(promise, error),
    }
    rt.check_terminated()
}

impl Runtime {
    /// A string from WTF-8 text: UTF-8 that may hold lone surrogates.
    pub fn new_wtf8(&mut self, text: &[u8]) -> JsString {
        if text.is_ascii() {
            return self.new_latin1(text);
        }
        self.new_utf16(&opon_syntax::names::wtf8_to_utf16(text))
    }
}

// ---------------------------------------------------------------------------
// Reading and making built-in objects

impl Runtime {
    /// The time value of a `Date`.
    pub fn date_value(&self, o: Object) -> Option<f64> {
        o.data::<crate::builtins::date::DateData>().map(|d| d.time)
    }
    /// The keys of a `Set`, or keys and values of a `Map`.
    pub fn collection_contents(&mut self, o: Object) -> Option<crate::List> {
        matches!(o.kind(), Kind::Map | Kind::Set)
            .then(|| crate::builtins::collections::contents(self, o))?
    }
    pub fn new_map(&mut self) -> Object {
        crate::builtins::collections::new_map(self)
    }
    pub fn new_set(&mut self) -> Object {
        crate::builtins::collections::new_set(self)
    }
    /// `Map.prototype.set` or, without a value, `Set.prototype.add`.
    pub fn collection_add(&mut self, o: Object, key: Value, value: Option<Value>) {
        crate::builtins::collections::insert(self, o, key, value);
    }
}

impl Runtime {
    /// Frees everything the last collection found dead, and drops the Rust
    /// data in it. Its `drop` may run any code.
    pub fn finish_collection(&mut self) {
        self.heap.sweep_all();
        self.drop_dead_hosts();
    }
}

impl Runtime {
    /// `Set(o, key, value, true)`, quick for a property that is there.
    #[inline]
    pub fn set_property(&mut self, o: Object, key: crate::PropertyKey, value: Value) -> Result<()> {
        use crate::shape::attr;
        // Changes to prototypes must be announced.
        let special = flag::EXOTIC | flag::LAZY_FUNCTION | flag::IS_PROTOTYPE;
        if o.flags() & special == 0 && !key.is_index() {
            let shape = o.shape(self);
            if let Some((slot, attrs)) = shape.lookup(key)
                && attrs & (attr::ACCESSOR | attr::WRITABLE) == attr::WRITABLE
            {
                o.set_slot(shape, slot, value);
                return Ok(());
            }
        }
        self.set(o, key, value)
    }
}
