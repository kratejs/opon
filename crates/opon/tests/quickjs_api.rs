//! The parts of quickjs-ng's `api-test.c` that this crate has something for,
//! and what it offers beyond rquickjs.

// These share `Rc`s with the runtime, which `parallel` does not allow.
#![cfg(not(feature = "parallel"))]

use opon::{
    AsyncContext, AsyncRuntime, CatchResultExt, Context, Ctx, Exception, Function, Module, Object,
    Promise, Runtime, String as JsString, Type, Value, WriteOptions,
    context::{EvalOptions, MultiWith, intrinsic},
    loader::{ImportAttributes, Loader, Resolver},
    module::{Declarations, Declared, Exports, ModuleDef},
    prelude::*,
    promise::{PromiseHookType, PromiseState},
    serialize,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn with<R>(f: impl FnOnce(Ctx) -> R) -> R {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(f)
}

fn options(change: impl FnOnce(&mut EvalOptions)) -> EvalOptions {
    let mut options = EvalOptions::default();
    change(&mut options);
    options
}

/// An interrupt in a built-in function that compiled code calls directly, by a
/// handler that says so only once.
#[test]
fn interrupts_in_built_ins() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    let armed = Arc::new(AtomicUsize::new(0));
    let (once, arm) = (armed.clone(), armed.clone());
    rt.set_interrupt_handler(Some(Box::new(move || once.swap(0, Ordering::Relaxed) == 1)));
    ctx.with(|ctx| {
        let arm = Function::new(ctx.clone(), move || arm.store(1, Ordering::Relaxed)).unwrap();
        ctx.globals().set("arm", arm).unwrap();
        for call in [
            "/^(a+)+$/.test(s)",
            "s.replace(/^(a+)+$/, '')",
            "s.search(/^(a+)+$/)",
        ] {
            let source = format!(
                "function slow(s) {{ try {{ return {call} }} catch {{ return 'caught' }} }}
                for (let i = 0; i < 20000; i++) slow('aab');
                arm(); slow('a'.repeat(40) + 'b')"
            );
            ctx.eval::<Value, _>(source).unwrap_err();
            assert!(ctx.catch().is_uncatchable_error());
            // Nothing is left of it.
            let after = "try { throw 1 } catch (e) { slow('b') === undefined ? 0 : e }";
            assert_eq!(ctx.eval::<i32, _>(after).unwrap(), 1);
        }
    });
}

/// `sync_call`, `async_call`: an interrupt cannot be caught.
#[test]
fn interrupts() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    let ticks = Arc::new(AtomicUsize::new(0));
    let counter = ticks.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        counter.fetch_add(1, Ordering::Relaxed) >= 5
    })));
    ctx.with(|ctx| {
        for source in [
            "(function() { try { while (true) {} } catch (e) {} finally { globalThis.x = 1 } })()",
            "for (;;) { try { [1].forEach(() => { for (;;) ; }) } catch {} }",
        ] {
            ticks.store(0, Ordering::Relaxed);
            ctx.eval::<Value, _>(source).unwrap_err();
            let error = ctx.catch();
            assert!(error.is_uncatchable_error());
            assert_eq!(
                error.as_exception().unwrap().message().unwrap(),
                "interrupted"
            );
            assert!(!ctx.has_exception());
        }
        assert!(ctx.globals().get::<_, Value>("x").unwrap().is_undefined());

        // In a job.
        ticks.store(0, Ordering::Relaxed);
        ctx.eval::<(), _>("(async () => { try { await 1; while (true) {} } catch (e) {} })()")
            .unwrap();
        assert!(ctx.drain_jobs().is_err());

        // A callback that passes the error on does not make it catchable.
        ticks.store(0, Ordering::Relaxed);
        let run = Function::new(ctx.clone(), |ctx: Ctx, s: String| ctx.eval::<(), _>(s)).unwrap();
        ctx.globals().set("run", run).unwrap();
        ctx.eval::<Value, _>("try { run('for(;;);') } catch {} 1")
            .unwrap_err();
        assert!(ctx.catch().is_uncatchable_error());
        // One that deals with it goes on.
        ticks.store(0, Ordering::Relaxed);
        let run = |ctx: Ctx, s: String| ctx.eval::<(), _>(s).catch(&ctx).is_err();
        ctx.globals().set("attempt", Func::from(run)).unwrap();
        ticks.store(0, Ordering::Relaxed);
        assert!(ctx.eval::<bool, _>("attempt('for(;;);')").unwrap());
    });
}

/// `async_call_stack_overflow`. (Without the `1 +` it is a tail call, which goes on forever.)
#[test]
fn stack_overflow_in_a_job() {
    with(|ctx| {
        let source = "(async () => { const f = () => 1 + f(); try { await 0; f() } catch (e) { globalThis.e = e } })()";
        ctx.eval::<(), _>(source).unwrap();
        ctx.drain_jobs().unwrap();
        assert!(ctx.eval::<bool, _>("e instanceof RangeError").unwrap());
    });
}

/// `is_array`
#[test]
fn types() {
    with(|ctx| {
        for (source, expected) in [
            ("[]", Type::Array),
            ("({})", Type::Object),
            ("() => 1", Type::Function),
            ("(function() {})", Type::Constructor),
            ("class A {}; A", Type::Constructor),
            ("Promise.resolve()", Type::Promise),
            ("new Proxy([], {})", Type::Proxy),
            ("new TypeError", Type::Exception),
            ("1n", Type::BigInt),
            ("Symbol()", Type::Symbol),
            ("1", Type::Int),
            ("1.5", Type::Float),
            ("-0", Type::Float),
            ("null", Type::Null),
            ("void 0", Type::Undefined),
            ("true", Type::Bool),
            ("''", Type::String),
        ] {
            assert_eq!(
                ctx.eval::<Value, _>(source).unwrap().type_of(),
                expected,
                "{source}"
            );
        }
    });
}

/// `module_pending_await`, `module_unhandled_rejection`
#[test]
fn module_evaluation() {
    let rt = Runtime::new().unwrap();
    let rejections = Rc::new(RefCell::new(Vec::new()));
    let log = rejections.clone();
    rt.set_host_promise_rejection_tracker(Some(Box::new(move |_, _, reason, handled| {
        let reason = reason.get::<Coerced<String>>().map_or("?".into(), |s| s.0);
        log.borrow_mut().push((reason, handled));
    })));
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        let promise = Module::evaluate(ctx.clone(), "a", "await new Promise(() => {})").unwrap();
        ctx.drain_jobs().unwrap();
        assert_eq!(promise.state(), PromiseState::Pending);
        assert!(matches!(
            promise.finish::<()>(),
            Err(opon::Error::WouldBlock)
        ));

        let promise = Module::evaluate(ctx.clone(), "b", "throw 'gone'").unwrap();
        assert_eq!(promise.state(), PromiseState::Rejected);
        assert_eq!(*rejections.borrow(), [("gone".to_string(), false)]);
        promise.finish::<()>().unwrap_err();
        assert_eq!(
            rejections.borrow().last().unwrap(),
            &("gone".to_string(), true)
        );
        ctx.catch();

        let bad = Module::declare(ctx.clone(), "c", "import { x } from 'a'")
            .unwrap()
            .eval();
        assert!(bad.catch(&ctx).unwrap_err().to_string().contains('x'));
    });
}

/// `module_serde`
#[test]
fn module_bytecode() {
    let bytes = with(|ctx| {
        let source = "import { two } from 'lib'; export const n = two + 1;
            export function f() { return new Error('here').stack } export default class { m() { return n } }";
        Module::declare(ctx.clone(), "lib", "export const two = 2").unwrap();
        let module = Module::declare(ctx.clone(), "main.js", source).unwrap();
        let native = Module::declare_def::<Native, _>(ctx.clone(), "native").unwrap();
        assert!(native.write(WriteOptions::default()).catch(&ctx).is_err());
        let full = module.write(WriteOptions::default()).unwrap();
        let options = WriteOptions {
            strip_debug: true,
            ..Default::default()
        };
        let stripped = module.write(options).unwrap();
        assert!(stripped.len() < full.len());
        [full, stripped]
    });
    for (bytes, position) in bytes.iter().zip([true, false]) {
        with(|ctx| {
            Module::declare(ctx.clone(), "lib", "export const two = 20").unwrap();
            // SAFETY: written by `write`.
            let module = unsafe { Module::load(ctx.clone(), bytes) }
                .catch(&ctx)
                .unwrap();
            assert_eq!(module.name::<String>().unwrap(), "main.js");
            let (module, promise) = module.eval().unwrap();
            promise.finish::<()>().unwrap();
            assert_eq!(module.get::<_, i32>("n").unwrap(), 21);
            let stack: String = module.get::<_, Function>("f").unwrap().call(()).unwrap();
            assert_eq!(stack.contains("main.js:2:"), position, "{stack}");
            let class: Object = module.get("default").unwrap();
            ctx.globals().set("C", class).unwrap();
            assert_eq!(ctx.eval::<i32, _>("new C().m()").unwrap(), 21);
        });
    }
    with(|ctx| {
        for bad in [
            &b""[..],
            b"garbage",
            &bytes[0][..100],
            &[&bytes[0][..], b"x"].concat(),
        ] {
            // SAFETY: refused before anything runs.
            let error = unsafe { Module::load(ctx.clone(), bad) }
                .catch(&ctx)
                .unwrap_err();
            assert!(error.is_exception());
        }
    });
}

struct Native;
impl ModuleDef for Native {
    fn declare(decl: &Declarations) -> opon::Result<()> {
        decl.declare("a")?.declare("b")?.declare("default")?;
        Ok(())
    }
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> opon::Result<()> {
        exports
            .export("a", 1)?
            .export("b", Object::new(ctx.clone())?)?
            .export("default", "d")?;
        assert!(exports.export("missing", 1).is_err());
        Ok(())
    }
}

#[test]
fn native_modules() {
    with(|ctx| {
        Module::declare_def::<Native, _>(ctx.clone(), "native").unwrap();
        let source = "import d, * as ns from 'native'; export const s = d + ns.a + typeof ns.b;
            export const meta = import.meta; export { a as again } from 'native'";
        let (module, promise) = Module::declare(ctx.clone(), "m", source)
            .unwrap()
            .eval()
            .unwrap();
        promise.finish::<()>().catch(&ctx).unwrap();
        assert_eq!(module.get::<_, String>("s").unwrap(), "d1object");
        assert_eq!(module.get::<_, i32>("again").unwrap(), 1);
        assert_eq!(
            module.get::<_, Object>("meta").unwrap(),
            module.meta().unwrap()
        );
    });
}

/// `promise_mark_as_handled`, `promise_then`
#[test]
fn promises() {
    with(|ctx| {
        let (promise, resolve, _) = Promise::new(&ctx).unwrap();
        let seen = Rc::new(Cell::new(0));
        let see = seen.clone();
        let then = Function::new(ctx.clone(), move |n: i32| see.set(n)).unwrap();
        promise
            .then()
            .unwrap()
            .call::<_, ()>((This(promise.clone()), then))
            .unwrap();
        assert!(promise.result::<i32>().is_none());
        resolve.call::<_, ()>((42,)).unwrap();
        assert_eq!((promise.state(), seen.get()), (PromiseState::Resolved, 0));
        ctx.drain_jobs().unwrap();
        assert_eq!(seen.get(), 42);
        assert_eq!(promise.result::<i32>().unwrap().unwrap(), 42);

        let promise: Promise = ctx.eval("(async () => { await 1; return 'x' })()").unwrap();
        assert_eq!(promise.finish::<String>().unwrap(), "x");
        let promise = ctx.eval_promise("await 1; 5").unwrap();
        let result: Object = promise.finish().unwrap();
        assert_eq!(result.get::<_, i32>("value").unwrap(), 5);
        let promise = ctx.eval_promise("throw new TypeError('t')").unwrap();
        let error = promise.finish::<()>().catch(&ctx).unwrap_err();
        assert!(error.to_string().contains("TypeError"));
    });
}

/// `promise_hook`
#[test]
fn promise_hook() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    let log = Rc::new(RefCell::new(Vec::new()));
    let events = log.clone();
    rt.set_promise_hook(Some(Box::new(move |_, kind, promise, parent| {
        assert!(promise.is_promise());
        events.borrow_mut().push((kind, parent.is_promise()));
    })));
    use PromiseHookType::*;
    ctx.with(|ctx| {
        ctx.eval::<(), _>("var p = new Promise(r => r())").unwrap();
        assert_eq!(log.take(), [(Init, false), (Resolve, false)]);
        ctx.eval::<(), _>("var q = p.then(() => 1)").unwrap();
        assert_eq!(log.take(), [(Init, true)]);
        ctx.drain_jobs().unwrap();
        assert_eq!(
            log.take(),
            [(Before, false), (After, false), (Resolve, false)]
        );
    });
    rt.set_promise_hook(None);
    ctx.with(|ctx| ctx.eval::<(), _>("Promise.resolve(1)").unwrap());
    assert!(log.take().is_empty());
}

/// `weak_map_gc_check`
#[test]
fn weak_maps() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        ctx.eval::<(), _>(
            "const map = new WeakMap; function add() { const k = {}; map.set(k, { k }) }",
        )
        .unwrap();
    });
    let count = |n: usize| {
        ctx.with(|ctx| {
            ctx.eval::<(), _>(format!("for (let i = 0; i < {n}; i++) add()"))
                .unwrap()
        });
        rt.run_gc();
        rt.memory_usage().objects
    };
    let few = count(1);
    let many = count(10_000);
    assert!(many <= few + 20, "{few} objects became {many}");
}

/// `dump_memory_usage`, `new_context_creates_no_atoms`
#[test]
fn memory_usage() {
    let rt = Runtime::new().unwrap();
    let first = Context::full(&rt).unwrap();
    let before = rt.memory_usage();
    let second = Context::full(&rt).unwrap();
    let with_second = rt.memory_usage();
    assert!(with_second.objects > before.objects && with_second.used > 0);
    drop(second);
    rt.run_gc();
    let after = rt.memory_usage();
    assert!(
        after.objects <= before.objects + 10,
        "{before:?}\n{after:?}"
    );
    drop(first);
}

#[test]
fn memory_limit() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    rt.set_memory_limit(16 << 20);
    ctx.with(|ctx| {
        for source in [
            "const a = []; while (true) a.push({ a: 1 })",
            "let s = 'x'; while (true) s = [s, s].join('')",
            "const list = []; while (true) list.push(new Uint8Array(1e6))",
        ] {
            // Millions of allocations take too long with a collection for each.
            if std::env::var_os("OPON_GC_STRESS").is_some() && !source.contains("1e6") {
                continue;
            }
            let error = ctx.eval::<(), _>(source).catch(&ctx).unwrap_err();
            assert!(error.is_js_error(), "{source}: {error}");
            // It can be caught by code too.
            let caught =
                format!("try {{ (() => {{ {source} }})() }} catch (e) {{ typeof e.message }}");
            assert_eq!(
                ctx.eval::<String, _>(caught).catch(&ctx).unwrap(),
                "string",
                "{source}"
            );
        }
        assert_eq!(ctx.eval::<i32, _>("1 + 1").unwrap(), 2);
    });
}

/// `new_errors`, `backtrace_*`
#[test]
fn errors() {
    with(|ctx| {
        type Throw = fn(&Ctx, &str) -> opon::Error;
        for (name, throw) in [
            ("Error", (|c, m| Exception::throw_message(c, m)) as Throw),
            ("InternalError", |c, m| Exception::throw_internal(c, m)),
            ("RangeError", |c, m| Exception::throw_range(c, m)),
            ("ReferenceError", |c, m| Exception::throw_reference(c, m)),
            ("SyntaxError", |c, m| Exception::throw_syntax(c, m)),
            ("TypeError", |c, m| Exception::throw_type(c, m)),
        ] {
            assert!(throw(&ctx, "the needle").is_exception());
            let error = ctx.catch();
            assert!(error.is_error());
            let text = error.get::<Coerced<String>>().unwrap().0;
            assert_eq!(text, format!("{name}: the needle"));
            assert!(
                error
                    .as_exception()
                    .unwrap()
                    .stack()
                    .unwrap()
                    .starts_with(&text)
            );
        }
        // Who called an `eval` with a barrier does not show.
        let inner = |ctx: Ctx, barrier: bool| {
            ctx.eval_with_options::<String, _>(
                "new Error('x').stack",
                options(|o| {
                    o.backtrace_barrier = barrier;
                    o.filename = Some("inner.js".into());
                }),
            )
        };
        ctx.globals().set("inner", Func::from(inner)).unwrap();
        for barrier in [false, true] {
            let source = format!("function outer() {{ return inner({barrier}) }} outer()");
            let stack: String = ctx.eval(source).unwrap();
            assert!(stack.contains("inner.js:1:1"), "{stack}");
            assert_eq!(stack.contains("outer"), !barrier, "{stack}");
        }
    });
}

/// `slice_string_tocstring`, `two_byte_string`
#[test]
fn strings() {
    with(|ctx| {
        let s: JsString = ctx.eval("'.'.repeat(16384).slice(1, -1)").unwrap();
        assert_eq!(s.clone().to_cstring().unwrap().len(), 16382);
        assert_eq!(s.len(), 16382);
        for text in ["", "a", "ä", "日本", "a\u{1F600}b", "nul\0nul"] {
            let s = JsString::from_str(ctx.clone(), text).unwrap();
            assert_eq!(s.to_string().unwrap(), text);
            assert_eq!(s.len(), text.encode_utf16().count());
            assert_eq!(s.to_utf16(), text.encode_utf16().collect::<Vec<_>>());
            assert!(s == *text);
        }
        let lone = JsString::from_utf16(ctx.clone(), &[0x61, 0xD800]).unwrap();
        assert!(lone.to_string().is_err());
        assert_eq!(lone.to_string_lossy().unwrap(), "a\u{FFFD}");
        assert_eq!(lone.to_cstring().unwrap().as_bytes(), b"a\xED\xA0\x80");
        let latin1 = JsString::from_latin1(ctx.clone(), b"\xE4").unwrap();
        assert_eq!(latin1.to_string().unwrap(), "ä");
        assert_eq!(latin1.to_latin1().unwrap(), b"\xE4");
    });
}

/// `dynamic_code_hooks`: code from strings can be forbidden.
#[test]
fn contexts_without_eval() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::custom::<(intrinsic::Json, intrinsic::Promise)>(&rt).unwrap();
    ctx.with(|ctx| {
        assert_eq!(ctx.eval::<i32, _>("1 + 1").unwrap(), 2);
        for source in [
            "Function('return 1')()",
            "(() => {}).constructor('return 1')()",
            "(async () => {}).constructor('')",
        ] {
            let error = ctx
                .eval::<Value, _>(source)
                .catch(&ctx)
                .unwrap_err()
                .to_string();
            assert!(error.contains("disallowed"), "{source}: {error}");
        }
        for (name, there) in [
            ("JSON", true),
            ("Promise", true),
            ("Object", true),
            ("Date", false),
            ("Map", false),
            ("RegExp", false),
            ("Uint8Array", false),
            ("eval", false),
            ("WeakRef", false),
        ] {
            assert_eq!(ctx.globals().contains_key(name).unwrap(), there, "{name}");
        }
    });
}

/// `map_across_contexts`
#[test]
fn values_across_contexts() {
    let rt = Runtime::new().unwrap();
    let (a, b) = (Context::full(&rt).unwrap(), Context::full(&rt).unwrap());
    (&a, &b).with(|(a, b)| {
        let map: Value = a.eval("new Map([[1, 'one']])").unwrap();
        b.globals().set("map", map).unwrap();
        assert!(!b.eval::<bool, _>("map instanceof Map").unwrap());
        assert_eq!(
            b.eval::<String, _>("Map.prototype.get.call(map, 1)")
                .unwrap(),
            "one"
        );
        // Errors come from the context that was asked.
        let error: Value = {
            b.eval::<Value, _>("null.x").unwrap_err();
            b.catch()
        };
        b.globals().set("error", error).unwrap();
        assert!(b.eval::<bool, _>("error instanceof TypeError").unwrap());
    });
    drop(a);
    b.with(|b| assert_eq!(b.eval::<i32, _>("map.size").unwrap(), 1));
}

/// `new_symbol`, `get_class_name` and friends
#[test]
fn symbols_and_atoms() {
    use opon::{Atom, Symbol};
    with(|ctx| {
        let local = Symbol::with_description(ctx.clone(), "d").unwrap();
        assert_eq!(local.description().unwrap().get::<String>().unwrap(), "d");
        let global = Symbol::new_global(ctx.clone(), "g").unwrap();
        assert_eq!(global, ctx.eval::<Symbol, _>("Symbol.for('g')").unwrap());
        let object = Object::new(ctx.clone()).unwrap();
        object.set(local.as_atom(), 1).unwrap();
        object.set(4294967294u32, 2).unwrap();
        object.set("name", 3).unwrap();
        assert_eq!(object.get::<_, i32>(local).unwrap(), 1);
        assert_eq!(object.get::<_, i32>("4294967294").unwrap(), 2);
        assert_eq!(
            Atom::from_str(ctx.clone(), "7").unwrap().as_index(),
            Some(7)
        );
        assert_eq!(
            Atom::from_u32(ctx.clone(), u32::MAX).unwrap().as_index(),
            None
        );
        assert_eq!(
            object
                .own_keys::<Atom>(opon::Filter::new().symbol())
                .count(),
            1
        );
        assert_eq!(
            object
                .keys::<String>()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            ["4294967294", "name"]
        );
    });
}

/// `dynamic_import_*`
#[test]
fn dynamic_import() {
    struct Files;
    impl Resolver for Files {
        fn resolve<'js>(
            &mut self,
            _: &Ctx<'js>,
            base: &str,
            name: &str,
            _: Option<ImportAttributes<'js>>,
        ) -> opon::Result<String> {
            Ok(format!(
                "{}{name}",
                base.rsplit_once('/')
                    .map_or(String::new(), |b| format!("{}/", b.0))
            ))
        }
    }
    impl Loader for Files {
        fn load<'js>(
            &mut self,
            ctx: &Ctx<'js>,
            name: &str,
            attributes: Option<ImportAttributes<'js>>,
        ) -> opon::Result<Module<'js, Declared>> {
            if name.ends_with("missing") {
                return Err(opon::Error::new_loading(name));
            }
            let kind = attributes.map_or(Ok(None), |a| a.get_type())?;
            // The loader may run code, as long as that does not import.
            let n: i32 = ctx.eval("20 + 1")?;
            Module::declare(
                ctx.clone(),
                name,
                format!("export default [{n}, '{name}', '{kind:?}']"),
            )
        }
    }
    let rt = Runtime::new().unwrap();
    rt.set_loader(Files, Files);
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        let source = "const ns = await import('x', { with: { type: 't' } }); ns.default.join()";
        let options = options(|o| {
            o.promise = true;
            o.filename = Some("dir/main.js".into());
        });
        let promise: Promise = ctx.eval_with_options(source, options).unwrap();
        let result: Object = promise.finish().catch(&ctx).unwrap();
        assert_eq!(
            result.get::<_, String>("value").unwrap(),
            "21,dir/x,Some(\"t\")"
        );
        let promise = ctx.eval_promise("await import('missing')").unwrap();
        let error = promise.finish::<()>().catch(&ctx).unwrap_err().to_string();
        assert!(error.contains("missing"), "{error}");
        let namespace: Object = Module::import(&ctx, "y").unwrap().finish().unwrap();
        assert!(namespace.contains_key("default").unwrap());
    });
}

/// TypeScript, which QuickJS does not have.
#[test]
fn typescript() {
    with(|ctx| {
        let source = "enum E { A = 1, B } interface I { x: number } const f = <T,>(x: T): T => x;
            class P { constructor(public n: number) {} } f<number>(new P(E.B).n) as number satisfies number";
        assert_eq!(
            ctx.eval_typescript::<i32, _>(source).catch(&ctx).unwrap(),
            2
        );
        ctx.eval::<Value, _>("let x: number = 1").unwrap_err();
        ctx.catch();
        let (module, promise) = Module::declare(ctx.clone(), "m.ts", "export const n: number = 3!")
            .catch(&ctx)
            .unwrap()
            .eval()
            .unwrap();
        promise.finish::<()>().unwrap();
        assert_eq!(module.get::<_, i32>("n").unwrap(), 3);
    });
}

#[test]
fn objects() {
    with(|ctx| {
        let object: Object = ctx.eval("({ a: 1, get b() { return 2 } })").unwrap();
        let a = object.get_own_property("a").unwrap().unwrap();
        assert!(a.writable && a.enumerable && !a.is_getset);
        assert!(
            object
                .get_own_property("b")
                .unwrap()
                .unwrap()
                .getter
                .is_function()
        );
        assert!(object.get_own_property("c").unwrap().is_none());
        object.freeze().unwrap();
        assert!(!object.is_extensible().unwrap());
        assert!(object.set("a", 2).is_err());
        ctx.catch();
        assert_eq!(
            object.clone().into_value().dump(2),
            "{ a: 1, b: [Accessor] }"
        );
        let cycle: Value = ctx
            .eval("const o = { s: 'x', l: [1, , -0] }; o.o = o; o")
            .unwrap();
        assert_eq!(cycle.dump(3), "{ s: \"x\", l: [ 1, -0 ], o: [Circular] }");
    });
}

/// The structured copy works between runtimes.
#[test]
fn serialized_values_move_between_runtimes() {
    let bytes = with(|ctx| {
        let value: Value = ctx
            .eval("({ list: [1, 'two', new Date(3)], map: new Map([[{}, 4n]]) })")
            .unwrap();
        serialize::write_object(&ctx, &value).unwrap()
    });
    with(|ctx| {
        let copy = serialize::read_object(&ctx, &bytes).unwrap();
        ctx.globals().set("copy", copy).unwrap();
        let check = "copy.list[2] instanceof Date && [...copy.map.values()][0] === 4n";
        assert!(ctx.eval::<bool, _>(check).unwrap());
    });
}

#[test]
fn futures_that_are_given_up() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        for _ in 0..3 {
            let work = ctx.async_with(async |ctx| {
                let object: Object = ctx.eval("({ big: 'x'.repeat(1000) })").unwrap();
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                object.get::<_, String>("big").unwrap()
            });
            let limit = std::time::Duration::from_millis(5);
            assert!(tokio::time::timeout(limit, work).await.is_err());
            rt.run_gc().await;
        }
        // Spawned futures that never end are dropped with the runtime.
        ctx.with(|ctx| {
            let value: Value = ctx.eval("({})").unwrap();
            ctx.spawn(async move {
                std::future::pending::<()>().await;
                drop(value);
            });
        })
        .await;
    });
}
