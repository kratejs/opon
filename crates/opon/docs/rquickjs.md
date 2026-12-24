# Porting from rquickjs

Every public item of rquickjs 0.15 and what became of it here. "Same" means
the same name, signature and behaviour. Engine-specific texts, such as error
messages, are V8's instead of QuickJS's.

Most of a port is `s/rquickjs/opon/`. The attributes in macros are still
called `#[qjs(...)]`.

## What behaves differently everywhere

- **Garbage collection.** QuickJS counts references, so values die at once.
  Here they die at some later collection, and Rust data in them is dropped
  then. `Runtime::run_gc` drops everything that is unreachable; `Ctx::run_gc`
  may miss values the native stack seems to refer to.
- **Panics** in Rust callbacks cannot be caught by JavaScript code. They end
  the script and go on where Rust called it.
- **Tail calls** in strict code are proper ones, as the specification says,
  and `eval` is strict by default: `const f = () => f(); f()` never ends
  instead of overflowing the stack.
- **Constructors** made from Rust functions must return an object.
- **`parallel`** asks that functions, futures, classes and user data are `Send`
  (rquickjs does not, and can be made to race). Values are, but panic when used
  in a thread that does not hold the runtime's lock.

## Runtime

| item | here |
|---|---|
| `Runtime::{new, weak, run_gc, is_job_pending, set_gc_threshold, set_info, set_loader, set_interrupt_handler, set_host_promise_rejection_tracker}`, `WeakRuntime` | same; also `info`, `execute_pending_job`, `run_event_loop`, `poll_event_loop`, `set_can_block`, `set_default_locale` |
| `Runtime::set_promise_hook`, `PromiseHook`, `PromiseHookType` | same, but `Before` and `After` are for handlers of `then` |
| `Runtime::set_memory_limit` | same; 0 means no limit |
| `Runtime::set_max_stack_size` | same; never more than the thread's stack has |
| `Runtime::memory_usage`, `MemoryUsage` | changed: other fields, for what this engine has |
| `Runtime::set_dump_flags`, features `dump-*` | missing: they print QuickJS's internals. See `Value::dump`, `MemoryUsage` |
| `Runtime::new_with_alloc`, `allocator`, feature `rust-alloc` | missing: all memory comes from Rust's global allocator, which can be replaced |
| `AsyncRuntime` with all methods, `AsyncWeakRuntime`, `DriveFuture` | same, but for the above |
| `JobError`, `UserDataError`, `UserDataGuard`, `RejectionTracker`, `InterruptHandler` | same |

## Context

| item | here |
|---|---|
| `Context::{base, custom, full, builder, runtime, with}`, `ContextBuilder` | same |
| `AsyncContext` with all methods, `async_with!` | same |
| `context::intrinsic::*` | same, also `Temporal`, `Intl`, `ShadowRealm`. Without `Eval`, `Ctx::eval` still works; `eval` and `Function` in JavaScript do not |
| `Context::{from_raw, as_raw, get_runtime_ptr}` | changed: `as_raw` gives the engine's handle; the others are missing. See `Ctx::raw_runtime` |
| `MultiWith` (feature `multi-ctx`, disabled there as unsound) | changed: always on, for tuples and slices of `&Context` |
| `Ctx::{eval, eval_promise, eval_with_options, eval_file, eval_file_with_options}` | same; also `eval_typescript` |
| `EvalOptions` | same, also `typescript` |
| `Ctx::{globals, catch, has_exception, throw, json_parse, json_stringify*, promise, drain_jobs, spawn, script_or_module_name, run_gc, store_userdata, remove_userdata, userdata}` | same |
| `Ctx::{from_raw, from_raw_invariant, as_raw}` | changed: other types |

## Values

| item | here |
|---|---|
| `Value` with all `is_*`, `as_*`, `into_*`, `try_into_*`, `ref_*`, `new_*`, comparisons, `Type` | same; also `dump`. `new_number` gives an int where it can. `is_exception` is always false |
| `Value::{as_raw, from_raw}` | changed: the engine's own type, and both are unsafe |
| `Object` with all methods, `Filter`, iterators, `Property`, `Accessor`, `AsProperty` | same; also `freeze`, `seal`, `prevent_extensions`, `is_extensible`, `get_own_property` |
| `PropertyFlags` | changed: other numbers |
| `Array`, `ArrayIter`, `Symbol`, `Proxy`, `ProxyHandler`, `ProxyTarget`, `ProxyProperty`, `ProxyReceiver` | same |
| `String` | same; also `len`, `from_utf16`, `from_latin1`, `to_utf16`, `to_latin1`, and `as_latin1`, `as_utf16`, `as_ascii` without a copy (unsafe) |
| `String::to_string_lossy` | changed: one U+FFFD for a lone surrogate, not three |
| `CString`, `CStringEncoding`, `Utf8`, `Wtf8` | same |
| `BigInt` | same; also `from_str`, `to_std_string` for any size |
| `Atom`, `PredefinedAtom` | same; also `as_index`, `is_symbol`, `ctx` |
| `Exception` | same |
| `Function::{new, call, call_arg, defer, defer_arg, set_name, with_name, set_length, with_length, prototype, is_constructor}` | same; also `new_traced` |
| `Function::{set_constructor, with_constructor}` | changed: only for functions made from Rust |
| `Constructor`, `Args`, `IntoArg`, `IntoArgs`, `Params`, `ParamsAccessor`, `ParamRequirement`, `FromParam`, `FromParams`, `IntoJsFunc` | same |
| `Func`, `This`, `FuncArg`, `Opt`, `Rest`, `Flat`, `Exhaustive`, `Async`, `MutFn`, `OnceFn`, `Null` | same |
| `function::{ArgsSlice, RustFunction}` | missing: internal |
| `Promise`, `PromiseFuture`, `Promised`, `PromiseState`, `MaybePromise`, `MaybePromiseFuture` | same |
| `Iterable`, `IterableFn`, `JsIterator`, `IteratorJs` | same; iterators have the prototype of their own context, whatever became of the global `Iterator` |
| `ArrayBuffer::{new, new_copy}` | changed: `T: TypedArrayItem` instead of `Copy`, which let uninitialised memory through |
| `ArrayBuffer::{from_source, from_source_shared, from_source_immutable}`, `ArrayBufferSource` | changed: memory not aligned to 8 bytes is copied, and so is shared memory (`Arc`, `Bytes`) unless the buffer is immutable. The trait has a constant `WRITABLE` |
| `ArrayBuffer`, the rest, `AsSliceError` | same |
| `TypedArray`, `U8Clamped` | same |
| `TypedArrayItem` | changed: an unsafe trait |
| `Persistent` | same, but may outlive its runtime. It compares by identity |
| `Undefined`, `Null`, `Uninitialized` | same |

## Conversions

| item | here |
|---|---|
| `FromJs`, `IntoJs`, `FromAtom`, `IntoAtom`, `FromIteratorJs`, `Coerced`, `List` and all their implementations | same; those for `hashbrown` need the feature of that name |
| `FromJs` for `i32` | as in the version after 0.15.0: numbers outside the range are an `Overflow` or `Underflow` error, as for all other integers. 0.15.0 clamps them. Take an `f64` and cast it to have that |
| features `either`, `indexmap`, `chrono`, `half`, `bytes`, `phf` | same |
| - | new: feature `serde`, `serde::{Serde, to_value, from_value}` |

## Classes

| item | here |
|---|---|
| `Class`, `JsClass`, `ClassKind`, `JsCell`, `Borrow`, `BorrowMut`, `OwnedBorrow`, `OwnedBorrowMut`, `Readable`, `Writable`, `Mutability`, exotic hooks, `PropertyDescriptor`, `PropertyName` | same |
| `Class::get_cell` | changed: returns a guard that derefs to the `JsCell` |
| `Trace`, `Tracer` | same. A wrong implementation cannot cause undefined behaviour. `Rc` and `Arc` are traced only while they are not shared |
| `Tracer::from_ffi` | missing: there is no C function to wrap |
| `JsLifetime` | same |

## Modules

| item | here |
|---|---|
| `Module::{declare, declare_def, evaluate, evaluate_def, eval, import, name, meta, namespace, get, write, into_declared}`, `ModuleDef`, `Declarations`, `Exports`, `Declared`, `Evaluated` | same; names that end in `.ts` or `.mts` are TypeScript; also `declare_typescript` |
| `Module::load`, `WriteOptions` | same, with this engine's format. Damaged data is an error. `WriteOptions::to_flag` is missing |
| `Resolver`, `Loader`, `ImportAttributes`, `FileResolver`, `BuiltinResolver`, `ScriptLoader`, `Compile` | same. `FileResolver` and `ScriptLoader` also take `mjs`, `ts` and `mts` by default |
| `BuiltinLoader`, `ModuleLoader` | same, but a module can be loaded into more than one context |
| `Bundle`, `HasByteCode`, `embed!` | same; data is `Bytecode`, whose constructor is unsafe, instead of any bytes |
| `NativeLoader`, `module_init!`, `ModuleLoadFn`, `Module::{from_load_fn, init_raw}`, feature `dyn-load` | missing: they load C libraries that use QuickJS's C interface |

## The rest

| item | here |
|---|---|
| `Error`, `Result`, `CaughtError`, `CaughtResult`, `CatchResultExt`, `ThrowResultExt`, `BorrowError` | same |
| `#[class]`, `#[methods]`, `#[function]`, `#[module]`, `#[exotic]`, `#[derive(Trace, JsLifetime, FromJs, IntoJs)]` | same |
| `prelude`, `markers::{Invariant, ParallelSend}` | same |
| `qjs` | missing: use `opon::vm` with `Ctx::raw_runtime` |
| feature `std` | changed: adds the JavaScript modules `std`, `os` and `bjson`, also as `qjs:std` and so on. A resolver is only asked for the short names. Timers run in `Runtime::run_event_loop`. Rust's `std` is always needed |
| - | new: features `jit`, `intl` (both on by default) and `intl-full` |
| features `bindgen`, `disable-assertions`, `compile-tests` | nothing to bind; Rust's own settings; same |

## From quickjs-ng

| there | here |
|---|---|
| `JS_WriteObject`, `JS_ReadObject` with values | `serialize::{write_object, read_object}` |
| ... with bytecode | `Module::{write, load}` |
| `JS_SetRuntimeOpaque`, `JS_SetContextOpaque` | `Ctx::store_userdata` |
| `JS_NewCFunctionData` | closures; `Function::new_traced` |
| `JS_GetOwnPropertyNames`, `JS_GetOwnProperty` | `Object::{own_keys, get_own_property}` |
| `JS_FreezeObject`, `JS_SealObject`, `JS_PreventExtensions` | `Object::{freeze, seal, prevent_extensions}` |
| `JS_SetCanBlock` | `Runtime::set_can_block` |
| `js_std_loop` | `Runtime::run_event_loop` |
| `JS_PrintValue` | `Value::dump` |
| `JS_NewClass` with exotic methods | `JsClass` with `ClassKind::Exotic`, `#[exotic]` |
| `JS_SetSharedArrayBufferFunctions`, workers | the memory of a `SharedArrayBuffer` can be shared between runtimes with `ArrayBuffer::from_source_shared` |
