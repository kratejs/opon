#[cfg(feature = "futures")]
use core::future::Future;

use alloc::{boxed::Box, vec::Vec};
use core::{any::Any, ptr::NonNull, result::Result as StdResult};
use std::{fs, path::Path, string::String as StdString};

use crate::{
    Atom, Error, FromJs, Function, IntoJs, JobError, JsLifetime, Object, Promise, Result, String,
    Value,
    markers::{Invariant, ParallelSend},
    runtime::{UserDataError, UserDataGuard, job_error, opaque::RuntimeOpaque},
};
use opon_vm::{
    self as vm,
    code::Source,
    embed::EvalSettings,
    host::{Handles, RealmHandle},
    realm::Realm,
};

/// Eval options.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct EvalOptions {
    /// Global code.
    pub global: bool,
    /// Force 'strict' mode.
    pub strict: bool,
    /// Don't include the stack frames before this eval in the Error() backtraces.
    pub backtrace_barrier: bool,
    /// Support top-level-await.
    pub promise: bool,
    /// Filename. `eval_file` uses the name of the file instead.
    pub filename: Option<StdString>,
    /// The source is TypeScript. `eval_file` goes by the file's name instead.
    pub typescript: bool,
}

impl Default for EvalOptions {
    fn default() -> Self {
        EvalOptions {
            global: true,
            strict: true,
            backtrace_barrier: false,
            promise: false,
            filename: None,
            typescript: false,
        }
    }
}

/// Context in use, passed to [`Context::with`](crate::Context::with).
///
/// While there is one, the runtime is locked by this thread.
#[derive(Debug)]
pub struct Ctx<'js> {
    ptr: NonNull<RealmHandle>,
    _marker: Invariant<'js>,
}

impl<'js> Clone for Ctx<'js> {
    #[inline(always)]
    fn clone(&self) -> Self {
        self.check_thread();
        self.handle().retain();
        Ctx {
            ptr: self.ptr,
            _marker: self._marker,
        }
    }
}

impl<'js> Drop for Ctx<'js> {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.is_owner() {
            // Leaked: the count is not for this thread to change.
            return;
        }
        // SAFETY: a `Ctx` owns a reference.
        unsafe { RealmHandle::release(self.ptr) };
    }
}

// SAFETY: whatever touches the runtime or the reference count checks first that
// this thread holds the runtime's lock. A context comes to another thread
// inside things that belong to the runtime, which are used under the lock.
#[cfg(feature = "parallel")]
unsafe impl Send for Ctx<'_> {}

#[cfg(feature = "parallel")]
#[cold]
fn wrong_thread() -> ! {
    panic!("a JavaScript value was used in a thread that does not hold the runtime's lock")
}

#[cold]
fn no_runtime() -> ! {
    panic!("the JavaScript runtime cannot be used here: it is collecting garbage, or gone")
}

impl<'js> Ctx<'js> {
    /// Takes over a reference to the handle.
    ///
    /// # Safety
    /// The lifetime does not outlast the lock on the runtime, and cannot be
    /// confused with that of another runtime.
    #[inline(always)]
    pub(crate) unsafe fn from_handle(ptr: NonNull<RealmHandle>) -> Self {
        Ctx {
            ptr,
            _marker: Invariant::new(),
        }
    }

    /// # Safety
    /// As `from_handle`, but makes a new reference.
    #[inline(always)]
    pub(crate) unsafe fn from_handle_dup(ptr: NonNull<RealmHandle>) -> Self {
        // SAFETY: by the contract.
        unsafe {
            ptr.as_ref().retain();
            Self::from_handle(ptr)
        }
    }

    /// Whether this thread may use the runtime. Always, unless runtimes can be
    /// shared.
    #[inline(always)]
    pub(crate) fn is_owner(&self) -> bool {
        #[cfg(feature = "parallel")]
        {
            let owner = self
                .handles()
                .owner
                .load(std::sync::atomic::Ordering::Relaxed);
            owner == crate::runtime::raw::thread_id()
        }
        #[cfg(not(feature = "parallel"))]
        true
    }
    #[inline(always)]
    pub(crate) fn check_thread(&self) {
        #[cfg(feature = "parallel")]
        if !self.is_owner() {
            wrong_thread();
        }
    }

    #[inline(always)]
    pub(crate) fn handle(&self) -> &RealmHandle {
        // SAFETY: alive as long as it has references.
        unsafe { self.ptr.as_ref() }
    }
    #[inline(always)]
    pub(crate) fn handles(&self) -> &Handles {
        self.handle().handles()
    }

    /// The runtime. Make no second reference while using this one, and do not
    /// hold it while calling code that may.
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub(crate) fn rt<'a>(&self) -> &'a mut vm::Runtime {
        self.check_thread();
        let rt = self.handles().runtime();
        if rt.is_null() {
            no_runtime();
        }
        // SAFETY: a `Ctx` exists only while the runtime is locked and entered.
        // Whoever called us gave up their reference for that time: see
        // `set_runtime`.
        unsafe { &mut *rt }
    }

    #[inline(always)]
    pub(crate) fn realm(&self) -> Realm {
        self.check_thread();
        match self.handle().realm() {
            Some(realm) => realm,
            None => self.dead_realm(),
        }
    }
    /// The context was collected, and this is its last user: the `drop` of
    /// data that was part of it. Any other realm will do.
    #[cold]
    fn dead_realm(&self) -> Realm {
        let rt = self.rt();
        match rt.any_realm() {
            Some(realm) => realm,
            None => rt.new_realm(),
        }
    }

    /// Runs `f` in this context's realm.
    #[inline(always)]
    pub(crate) fn in_realm<R>(&self, f: impl FnOnce(&mut vm::Runtime) -> R) -> R {
        let (rt, realm) = (self.rt(), self.realm());
        if rt.realm == realm {
            f(rt)
        } else {
            rt.in_realm(realm, f)
        }
    }

    /// Runs `f`, which makes something new, in this context's realm. Fails if
    /// the memory limit has been passed.
    #[inline(always)]
    pub(crate) fn make<R>(&self, f: impl FnOnce(&mut vm::Runtime) -> R) -> Result<R> {
        if self.rt().is_over_memory_limit() {
            self.run(|rt| rt.check_memory())?;
        }
        Ok(self.in_realm(f))
    }

    /// Runs `f` in this context's realm, and turns what it throws into
    /// `Error::Exception`.
    #[inline(always)]
    pub(crate) fn run<R>(&self, f: impl FnOnce(&mut vm::Runtime) -> vm::Result<R>) -> Result<R> {
        match self.in_realm(f) {
            Ok(value) => Ok(value),
            Err(_) => Err(self.raise_exception()),
        }
    }
    /// As `run`, for what returns a value.
    #[inline(always)]
    pub(crate) fn run_value(
        &self,
        f: impl FnOnce(&mut vm::Runtime) -> vm::Result<vm::Value>,
    ) -> Result<Value<'js>> {
        self.run(f)
            .map(|value| Value::from_js_value(self.clone(), value))
    }

    /// Evaluate a script in global context.
    pub fn eval<V: FromJs<'js>, S: Into<Vec<u8>>>(&self, source: S) -> Result<V> {
        self.eval_with_options(source, Default::default())
    }

    /// Evaluate a TypeScript script in global context: its types are erased,
    /// not checked.
    pub fn eval_typescript<V: FromJs<'js>, S: Into<Vec<u8>>>(&self, source: S) -> Result<V> {
        self.eval_with_options(
            source,
            EvalOptions {
                typescript: true,
                ..Default::default()
            },
        )
    }

    /// Evaluate a script in global context with top level await support.
    ///
    /// This function always returns a promise which resolves to the result of the evaluated
    /// expression, as the property `value` of an object.
    pub fn eval_promise<S: Into<Vec<u8>>>(&self, source: S) -> Result<Promise<'js>> {
        self.eval_with_options(
            source,
            EvalOptions {
                promise: true,
                ..Default::default()
            },
        )
    }

    /// Evaluate a script with the given options.
    ///
    /// A module (`global: false`) gives a promise for the end of its
    /// evaluation.
    pub fn eval_with_options<V: FromJs<'js>, S: Into<Vec<u8>>>(
        &self,
        source: S,
        options: EvalOptions,
    ) -> Result<V> {
        let name = options.filename.as_deref().unwrap_or("eval_script");
        let source = Source::new(name, source);
        let settings = EvalSettings {
            module: !options.global,
            strict: options.strict,
            is_async: options.promise,
            backtrace_barrier: options.backtrace_barrier,
            typescript: options.typescript,
        };
        V::from_js(self, self.run_value(|rt| rt.eval_with(&source, &settings))?)
    }

    /// Evaluate a script directly from a file.
    pub fn eval_file<V: FromJs<'js>, P: AsRef<Path>>(&self, path: P) -> Result<V> {
        self.eval_file_with_options(path, Default::default())
    }

    pub fn eval_file_with_options<V: FromJs<'js>, P: AsRef<Path>>(
        &self,
        path: P,
        mut options: EvalOptions,
    ) -> Result<V> {
        let path = path.as_ref();
        let buffer = fs::read(path)?;
        let name = path.file_name().unwrap_or(path.as_os_str());
        options.filename = Some(name.to_string_lossy().into_owned());
        options.typescript |= is_typescript(path);
        self.eval_with_options(buffer, options)
    }

    /// Returns the global object of this context.
    pub fn globals(&self) -> Object<'js> {
        Object::from_js_value(self.clone(), self.realm().global)
    }

    /// Returns the last raised JavaScript exception, if there is no exception the JavaScript value `null` is returned.
    ///
    /// # Usage
    /// ```
    /// # use opon::{Error, Context, Runtime};
    /// # let rt = Runtime::new().unwrap();
    /// # let ctx = Context::full(&rt).unwrap();
    /// # ctx.with(|ctx|{
    /// if let Err(Error::Exception) = ctx.eval::<(),_>("throw 3"){
    ///     assert_eq!(ctx.catch().as_int(),Some(3));
    /// # }else{
    /// #    panic!()
    /// }
    /// # });
    /// ```
    pub fn catch(&self) -> Value<'js> {
        let value = self.rt().catch_any().unwrap_or(vm::Value::NULL);
        Value::from_js_value(self.clone(), value)
    }

    /// Returns true if there is a pending JavaScript exception.
    pub fn has_exception(&self) -> bool {
        self.rt().has_exception()
    }

    /// Throws a JavaScript value as a new exception.
    /// Always returns `Error::Exception`;
    pub fn throw(&self, value: Value<'js>) -> Error {
        let _ = self.rt().throw::<()>(value.as_js_value());
        Error::Exception
    }

    /// Parse json into a JavaScript value.
    pub fn json_parse<S>(&self, json: S) -> Result<Value<'js>>
    where
        S: Into<Vec<u8>>,
    {
        let text = StdString::from_utf8(json.into())?;
        self.run_value(|rt| {
            let text = rt.new_string(&text);
            rt.parse_json(text)
        })
    }

    /// Stringify a JavaScript value into its JSON representation
    pub fn json_stringify<V>(&self, value: V) -> Result<Option<String<'js>>>
    where
        V: IntoJs<'js>,
    {
        self.json_stringify_inner(
            &value.into_js(self)?,
            vm::Value::UNDEFINED,
            vm::Value::UNDEFINED,
        )
    }

    /// Stringify a JavaScript value into its JSON representation with a possible replacer.
    ///
    /// The replacer is the same as the replacer argument for `JSON.stringify`.
    /// It is is a function that alters the behavior of the stringification process.
    pub fn json_stringify_replacer<V, R>(
        &self,
        value: V,
        replacer: R,
    ) -> Result<Option<String<'js>>>
    where
        V: IntoJs<'js>,
        R: IntoJs<'js>,
    {
        let replacer = replacer.into_js(self)?;
        let value = value.into_js(self)?;
        self.json_stringify_inner(&value, replacer.as_js_value(), vm::Value::UNDEFINED)
    }

    /// Stringify a JavaScript value into its JSON representation with a possible replacer and
    /// spaces
    ///
    /// The replacer is the same as the replacer argument for `JSON.stringify`.
    /// It is is a function that alters the behavior of the stringification process.
    ///
    /// Space is either a number or a string which is used to insert whitespace into the output
    /// string for readability purposes. This behaves the same as the space argument for
    /// `JSON.stringify`.
    pub fn json_stringify_replacer_space<V, R, S>(
        &self,
        value: V,
        replacer: R,
        space: S,
    ) -> Result<Option<String<'js>>>
    where
        V: IntoJs<'js>,
        R: IntoJs<'js>,
        S: IntoJs<'js>,
    {
        let replacer = replacer.into_js(self)?;
        let space = space.into_js(self)?;
        let value = value.into_js(self)?;
        self.json_stringify_inner(&value, replacer.as_js_value(), space.as_js_value())
    }

    // Inner non-generic version of json stringify>
    fn json_stringify_inner(
        &self,
        value: &Value<'js>,
        replacer: vm::Value,
        space: vm::Value,
    ) -> Result<Option<String<'js>>> {
        let v = self.run_value(|rt| rt.stringify_json(value.as_js_value(), replacer, space))?;
        Ok(v.into_string())
    }

    /// Creates javascipt promise along with its reject and resolve functions.
    pub fn promise(&self) -> Result<(Promise<'js>, Function<'js>, Function<'js>)> {
        let (promise, resolve, reject) = self.make(|rt| {
            let promise = rt.new_promise();
            let (resolve, reject) = rt.resolving_functions(promise);
            (promise, resolve, reject)
        })?;
        Ok((
            Promise::from_js_value(self.clone(), promise),
            Function::from_js_value(self.clone(), resolve),
            Function::from_js_value(self.clone(), reject),
        ))
    }

    /// Run pending jobs until the queue is empty.
    ///
    /// Stops at the first job that throws and returns its exception as a
    /// [`JobError`]; calling this again continues with the jobs left in the queue.
    /// Use [`JobError::into_value`](crate::JobError::into_value) to take the
    /// exception out of the runtime.
    /// A Rust panic raised inside a job is resumed at the failure site.
    pub fn drain_jobs(&self) -> StdResult<(), JobError> {
        while self.try_execute_pending_job()? {}
        Ok(())
    }

    /// Single job step, used by [`Promise::finish`](crate::Promise::finish).
    pub(crate) fn try_execute_pending_job(&self) -> StdResult<bool, JobError> {
        job_error::execute_pending_job(self.rt())
    }

    pub(crate) fn get_runtime_opaque<'a>(&'a self) -> &'a RuntimeOpaque<'js> {
        self.check_thread();
        let data = self.handles().data.get() as *const RuntimeOpaque<'js>;
        if data.is_null() {
            no_runtime();
        }
        // SAFETY: set while the runtime lives, and cleared when it goes; the
        // lifetime parameter is the runtime's own.
        unsafe { &*data }
    }

    /// Spawn future using configured async runtime
    #[cfg(feature = "futures")]
    pub fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + ParallelSend + 'js,
    {
        // SAFETY: futures are dropped before the runtime is.
        unsafe { self.get_runtime_opaque().push(future) }
    }

    /// Create a new `Ctx` from what [`Ctx::as_raw`] returned.
    ///
    /// # Safety
    /// User must ensure that a lock was acquired over the runtime, that this
    /// code is called from within [`Context::with`](crate::Context::with) or a
    /// callback, and that the lifetime is a unique one which can't be coerced
    /// to one outside the scope of the lock or of another runtime.
    pub unsafe fn from_raw(ptr: NonNull<RealmHandle>) -> Self {
        // SAFETY: by the contract.
        unsafe { Self::from_handle_dup(ptr) }
    }

    /// As [`Ctx::from_raw`], with the lifetime of `inv`.
    ///
    /// # Safety
    /// See [`Ctx::from_raw`].
    pub unsafe fn from_raw_invariant(ptr: NonNull<RealmHandle>, inv: Invariant<'js>) -> Self {
        let _ = inv;
        // SAFETY: by the contract.
        unsafe { Self::from_handle_dup(ptr) }
    }

    /// The engine's handle of this context.
    pub fn as_raw(&self) -> NonNull<RealmHandle> {
        self.ptr
    }

    /// The engine's runtime, for what this crate does not cover.
    ///
    /// # Safety
    /// Nothing else of this crate may be used while the reference is. Raw
    /// values must be kept on the stack, not in Rust's heap.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn raw_runtime(&self) -> &mut vm::Runtime {
        self.rt()
    }

    /// Returns the name of the current module or script that is running.
    ///
    /// It called from a javascript callback it will return the current running javascript script
    /// name.
    /// Otherwise it will return none.
    pub fn script_or_module_name(&self, stack_level: isize) -> Option<Atom<'js>> {
        let name = self.rt().script_name(usize::try_from(stack_level).ok()?)?;
        Atom::from_str(self.clone(), &name).ok()
    }

    /// Runs the garbage collector.
    pub fn run_gc(&self) {
        let rt = self.rt();
        rt.collect();
        rt.finish_collection();
    }

    /// Store a type in the runtime which can be retrieved later with `Ctx::userdata`.
    ///
    /// Returns the value from the argument if the userdata is currently being accessed and
    /// insertion is not possible.
    /// Otherwise returns the exising value for this type if it existed.
    pub fn store_userdata<U>(&self, data: U) -> StdResult<Option<Box<U>>, UserDataError<U>>
    where
        U: JsLifetime<'js> + ParallelSend,
        U::Changed<'static>: Any,
    {
        self.get_runtime_opaque().insert_userdata(data)
    }

    /// Remove the userdata of the given type from the userdata storage.
    ///
    /// Returns Err(()) if the userdata is currently being accessed and removing isn't possible.
    /// Returns Ok(None) if userdata of the given type wasn't inserted.
    pub fn remove_userdata<U>(&self) -> StdResult<Option<Box<U>>, UserDataError<()>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.get_runtime_opaque().remove_userdata()
    }

    /// Retrieves a borrow to the userdata of the given type from the userdata storage.
    ///
    /// Returns None if userdata of the given type wasn't inserted.
    pub fn userdata<U>(&self) -> Option<UserDataGuard<'_, U>>
    where
        U: JsLifetime<'js>,
        U::Changed<'static>: Any,
    {
        self.get_runtime_opaque().get_userdata()
    }
}

/// Whether a file's name says that it is TypeScript.
fn is_typescript(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e == "ts" || e == "mts" || e == "cts")
}

#[cfg(test)]
mod test {
    use crate::{CatchResultExt, JsLifetime};

    #[test]
    fn exports() {
        use crate::{Context, Function, Module, Promise, Runtime, context::intrinsic};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::custom::<(intrinsic::Promise, intrinsic::Eval)>(&runtime).unwrap();
        ctx.with(|ctx| {
            let (module, promise) = Module::declare(ctx, "test", "export default async () => 1;")
                .unwrap()
                .eval()
                .unwrap();
            promise.finish::<()>().unwrap();
            let func: Function = module.get("default").unwrap();
            func.call::<(), Promise>(()).unwrap();
        });
    }

    #[test]
    fn drain_jobs_clears_exception_from_failed_job() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            // Schedule a job that throws when it runs.
            ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('boom'); });")
                .unwrap();

            // The failing job's exception is caught into the runtime's
            // job-error table, so no stale exception is left pending for
            // unrelated code to trip over later.
            let _ = ctx.drain_jobs().unwrap_err();
            assert!(!ctx.has_exception());

            // The context must still be perfectly usable afterwards.
            let sum: i32 = ctx.eval("1 + 1").unwrap();
            assert_eq!(sum, 2);
        })
    }

    #[test]
    fn eval() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: String = ctx
                .eval(
                    r#"
                    function test() {
                        var foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                )
                .unwrap();

            assert_eq!("bar".to_string(), res);
        })
    }

    #[test]
    fn eval_minimal_test() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: i32 = ctx.eval(" 1 + 1 ").unwrap();
            assert_eq!(2, res);
        })
    }

    #[test]
    #[should_panic(expected = "foo is not defined")]
    fn eval_with_sloppy_code() {
        use crate::{CatchResultExt, Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let _: String = ctx
                .eval(
                    r#"
                    function test() {
                        foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                )
                .catch(&ctx)
                .unwrap();
        })
    }

    #[test]
    fn eval_with_options_no_strict_sloppy_code() {
        use crate::{Context, Runtime, context::EvalOptions};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: String = ctx
                .eval_with_options(
                    r#"
                    function test() {
                        foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                    EvalOptions {
                        strict: false,
                        ..Default::default()
                    },
                )
                .unwrap();

            assert_eq!("bar".to_string(), res);
        })
    }

    #[test]
    #[should_panic(expected = "foo is not defined")]
    fn eval_with_options_strict_sloppy_code() {
        use crate::{CatchResultExt, Context, Runtime, context::EvalOptions};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let _: String = ctx
                .eval_with_options(
                    r#"
                    function test() {
                        foo = "bar";
                        return foo;
                    }

                    test()
                "#,
                    EvalOptions {
                        strict: true,
                        ..Default::default()
                    },
                )
                .catch(&ctx)
                .unwrap();
        })
    }

    #[test]
    fn json_parse() {
        use crate::{Array, Context, Object, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let v = ctx
                .json_parse(r#"{ "a": { "b": 1, "c": true }, "d": [0,"foo"] }"#)
                .unwrap();
            let obj = v.into_object().unwrap();
            let inner_obj: Object = obj.get("a").unwrap();
            assert_eq!(inner_obj.get::<_, i32>("b").unwrap(), 1);
            assert!(inner_obj.get::<_, bool>("c").unwrap());
            let inner_array: Array = obj.get("d").unwrap();
            assert_eq!(inner_array.get::<i32>(0).unwrap(), 0);
            assert_eq!(inner_array.get::<String>(1).unwrap(), "foo".to_string());
        })
    }

    #[test]
    fn json_stringify() {
        use crate::{Array, Context, Object, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let obj_inner = Object::new(ctx.clone()).unwrap();
            obj_inner.set("b", 1).unwrap();
            obj_inner.set("c", true).unwrap();

            let array_inner = Array::new(ctx.clone()).unwrap();
            array_inner.set(0, 0).unwrap();
            array_inner.set(1, "foo").unwrap();

            let obj = Object::new(ctx.clone()).unwrap();
            obj.set("a", obj_inner).unwrap();
            obj.set("d", array_inner).unwrap();

            let str = ctx
                .json_stringify(obj)
                .unwrap()
                .unwrap()
                .to_string()
                .unwrap();

            assert_eq!(str, r#"{"a":{"b":1,"c":true},"d":[0,"foo"]}"#);
        })
    }

    #[test]
    fn userdata() {
        use crate::{Context, Function, Runtime};

        pub struct MyUserData<'js> {
            base: Function<'js>,
        }

        unsafe impl<'js> JsLifetime<'js> for MyUserData<'js> {
            type Changed<'to> = MyUserData<'to>;
        }

        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        ctx.with(|ctx| {
            let func = ctx.eval("() => 42").catch(&ctx).unwrap();
            ctx.store_userdata(MyUserData { base: func }).unwrap();
        });

        ctx.with(|ctx| {
            let userdata = ctx.userdata::<MyUserData>().unwrap();

            assert!(ctx.remove_userdata::<MyUserData>().is_err());

            let r: usize = userdata.base.call(()).unwrap();
            assert_eq!(r, 42)
        });

        ctx.with(|ctx| {
            ctx.remove_userdata::<MyUserData>().unwrap().unwrap();
        })
    }

    #[test]
    fn eval_null_byte() {
        use crate::{Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let res: String = ctx.eval("\"hi\0there\"").unwrap();
            assert_eq!(res, "hi\0there");
        })
    }
}
