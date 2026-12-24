//! Safe code that tries to get at freed memory, or to break the engine's
//! assumptions. Run these with `OPON_GC_STRESS=1` too.

// These share `Rc`s with the runtime, which `parallel` does not allow.
#![cfg(not(feature = "parallel"))]

use opon::{
    CatchResultExt, Class, Context, Ctx, Error, Function, JsLifetime, Object, Persistent, Runtime,
    String as JsString, Value,
    class::{JsClass, Trace, Tracer, Writable},
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
};

fn context() -> (Runtime, Context) {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    (rt, ctx)
}

/// A class that holds values, and reports them as a closure says.
type Report = for<'a, 'js> fn(&Node<'js>, Tracer<'a, 'js>);
type OnDrop<'js> = Box<dyn Fn(&[Value<'js>]) + 'js>;
struct Node<'js> {
    values: Vec<Value<'js>>,
    on_drop: Option<OnDrop<'js>>,
    report: Report,
}
impl<'js> Trace<'js> for Node<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        (self.report)(self, tracer);
    }
}
impl Drop for Node<'_> {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.take() {
            f(&self.values);
        }
    }
}
// SAFETY: only the lifetime changes.
unsafe impl<'js> JsLifetime<'js> for Node<'js> {
    type Changed<'to> = Node<'to>;
}
impl<'js> JsClass<'js> for Node<'js> {
    const NAME: &'static str = "Node";
    type Mutable = Writable;
    fn constructor(_: &Ctx<'js>) -> opon::Result<Option<opon::Constructor<'js>>> {
        Ok(None)
    }
}

fn honest<'a, 'js>(node: &Node<'js>, tracer: Tracer<'a, 'js>) {
    node.values.trace(tracer);
}
fn node<'js>(ctx: &Ctx<'js>, values: Vec<Value<'js>>, report: Report) -> Class<'js, Node<'js>> {
    Class::instance(
        ctx.clone(),
        Node {
            values,
            on_drop: None,
            report,
        },
    )
    .unwrap()
}

fn stress() -> bool {
    std::env::var_os("OPON_GC_STRESS").is_some()
}

/// Makes garbage and collects it, so that freed memory is used again.
fn churn(ctx: &Ctx<'_>) {
    ctx.run_gc();
    ctx.eval::<(), _>("for (let i = 0; i < 300; i++) ({ i, s: 'x' + i, a: [i], f() {} })")
        .unwrap();
    ctx.run_gc();
}

#[test]
fn values_live_in_any_collection() {
    let (_rt, ctx) = context();
    ctx.with(|ctx| {
        let mut list = Vec::new();
        let mut map = HashMap::new();
        for i in 0..500 {
            let object: Object = ctx
                .eval(format!("({{ i: {i}, s: 'text' + {i} }})"))
                .unwrap();
            map.insert(i, Box::new(object.clone()));
            list.push(object.get::<_, JsString>("s").unwrap());
            if i % 3 == 0 {
                map.remove(&(i / 2));
            }
        }
        churn(&ctx);
        for (i, object) in &map {
            assert_eq!(object.get::<_, i32>("i").unwrap(), *i);
        }
        for (i, s) in list.iter().enumerate() {
            assert_eq!(s.to_string().unwrap(), format!("text{i}"));
        }
    });
}

/// Reports that claim more than there is make values die early. That must not
/// be more than a wrong value.
#[test]
fn wrong_reports_are_harmless() {
    fn twice<'a, 'js>(node: &Node<'js>, tracer: Tracer<'a, 'js>) {
        node.values.trace(tracer);
        node.values.trace(tracer);
    }
    fn copies<'a, 'js>(node: &Node<'js>, tracer: Tracer<'a, 'js>) {
        let copies: Vec<_> = (0..5).flat_map(|_| node.values.clone()).collect();
        copies.trace(tracer);
    }
    fn only_once<'a, 'js>(node: &Node<'js>, tracer: Tracer<'a, 'js>) {
        // Tells the counting pass, but not the marking one.
        thread_local!(static CALLS: Cell<u32> = const { Cell::new(0) });
        if CALLS.replace(CALLS.get() + 1).is_multiple_of(2) {
            node.values.trace(tracer);
        }
    }
    for report in [twice as Report, copies, only_once] {
        let (rt, ctx) = context();
        ctx.with(|ctx| {
            let sources = [
                "({ a: 1 })",
                "'long enough ' + Math.random()",
                "(x) => x",
                "Symbol('s')",
                "2n ** 99n",
                "[1, 2]",
                "new Map([[1, 2]])",
                "new Uint8Array(9)",
                "new Promise(() => {})",
                "new Proxy({}, {})",
                "new Date()",
                "/x/g",
                "new Error('e')",
                "new ArrayBuffer(8)",
            ];
            let values: Vec<Value> = sources.iter().map(|s| ctx.eval(*s).unwrap()).collect();
            let inner = node(&ctx, Vec::new(), honest);
            inner
                .borrow_mut()
                .values
                .push(Value::new_int(ctx.clone(), 7));
            let mut held = values.clone();
            held.push(inner.clone().into_value());
            // A borrow of something that a wrong report kills.
            let borrow = inner.borrow();
            let _garbage = node(&ctx, held, report);
            for _ in 0..3 {
                churn(&ctx);
            }
            assert_eq!(borrow.values[0].as_int(), Some(7));
            drop(borrow);
            for value in &values {
                let _ = format!("{value:?} {}", value.dump(3));
                if let Some(object) = value.as_object() {
                    let _ = object.get::<_, Value>("x");
                    let _ = object.set("x", 1);
                    let _ = object.keys::<Value>().count();
                }
                if let Some(f) = value.as_function() {
                    let _ = f.call::<_, Value>((1,));
                }
                if let Some(array) = value.as_array() {
                    let _ = (array.len(), array.get::<Value>(0), array.set(9, 1));
                }
                if let Some(promise) = value.as_promise() {
                    let _ = (promise.state(), promise.result::<Value>());
                }
                if let Some(proxy) = value.as_proxy() {
                    let _ = (proxy.target(), proxy.handler());
                }
                if let Ok(array) = opon::TypedArray::<u8>::from_value(value.clone()) {
                    let _ = (array.len(), array.arraybuffer());
                }
                ctx.catch();
            }
            let _ = catch_unwind(AssertUnwindSafe(|| inner.borrow().values.len()));
        });
        rt.run_gc();
    }
}

/// The collector calls `trace`, which must not get to use the runtime.
#[test]
fn trace_cannot_run_code() {
    fn evil<'a, 'js>(node: &Node<'js>, _: Tracer<'a, 'js>) {
        // Once: under GC stress the next collection comes soon.
        thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
        if !DONE.replace(true) {
            let _ = node.values[0].ctx().eval::<Value, _>("({})");
        }
    }
    let (_rt, ctx) = context();
    let result = catch_unwind(AssertUnwindSafe(|| {
        ctx.with(|ctx| {
            let value: Value = ctx.eval("({})").unwrap();
            let _node = node(&ctx, vec![value], evil);
            ctx.run_gc();
        });
    }));
    let message = *result
        .unwrap_err()
        .downcast::<String>()
        .or_else(|p| p.downcast::<&str>().map(|s| Box::new(s.to_string())))
        .unwrap();
    assert!(message.contains("collecting garbage"), "{message}");
    // The runtime has survived.
    ctx.with(|ctx| assert_eq!(ctx.eval::<i32, _>("1 + 1").unwrap(), 2));
}

/// `drop` may do anything, whenever it runs.
#[test]
fn drop_can_run_code() {
    let count = Rc::new(Cell::new(0));
    let (rt, ctx) = context();
    ctx.with(|ctx| {
        for i in 0..50 {
            let f: Value = ctx
                .eval("(a) => { globalThis.n = (globalThis.n ?? 0) + a.length }")
                .unwrap();
            let instance = node(&ctx, vec![f], honest);
            // Half of them refer to themselves.
            if i % 2 == 0 {
                let me = instance.clone().into_value();
                instance.borrow_mut().values.push(me);
            }
            let count = count.clone();
            instance.borrow_mut().on_drop = Some(Box::new(move |values| {
                count.set(count.get() + 1);
                let ctx = values[0].ctx();
                if let Some(f) = values[0].as_function() {
                    let _ = f.call::<_, ()>((vec![1, 2, 3],));
                }
                let _ = ctx.eval::<Value, _>("throw new Error('from drop')");
                // Another one, which dies in its turn.
                let _ = Class::instance(
                    ctx.clone(),
                    Node {
                        values: vec![],
                        on_drop: None,
                        report: honest,
                    },
                );
            }));
            if i % 10 == 0 {
                churn(&ctx);
            }
        }
        // A loop without calls into Rust drops them too.
        ctx.eval::<(), _>("for (let i = 0; i < 1e5; i++) ({ i })")
            .unwrap();
    });
    rt.run_gc();
    assert!(count.get() >= 49, "{} were dropped", count.get());
    drop((rt, ctx));
    assert_eq!(count.get(), 50);
}

/// Cycles through traced data are collected, and so are contexts in them.
#[test]
fn cycles_are_collected() {
    let rt = Runtime::new().unwrap();
    let main = Context::full(&rt).unwrap();
    let cycle = |ctx: &Context| {
        ctx.with(|ctx| {
            let instance = node(&ctx, Vec::new(), honest);
            ctx.globals().set("instance", instance.clone()).unwrap();
            let globals = ctx.globals().into_value();
            instance.borrow_mut().values.push(globals);
            let get = Function::new_traced(ctx.clone(), ctx.globals(), |g: &Object| {
                g.get::<_, i32>("n")
            });
            ctx.globals().set("get", get.unwrap()).unwrap();
            assert_eq!(ctx.eval::<i32, _>("globalThis.n = 5; get()").unwrap(), 5);
        });
    };
    let mut before = 0;
    for i in 0..12 {
        let ctx = Context::full(&rt).unwrap();
        cycle(&ctx);
        drop(ctx);
        rt.run_gc();
        if i == 2 {
            before = rt.memory_usage().objects;
        }
    }
    let after = rt.memory_usage();
    assert!(
        after.objects <= before + 50,
        "{before} objects became {after:?}"
    );
    drop(main);
}

#[test]
fn persistent_outlives_everything() {
    let (rt, ctx) = context();
    let saved: Vec<Persistent<Value<'static>>> = ctx.with(|ctx| {
        let sources = [
            "({})",
            "'a string of some length'",
            "1",
            "() => 1",
            "Symbol()",
            "1n",
        ];
        sources
            .iter()
            .map(|s| Persistent::<Value>::save(&ctx, ctx.eval(*s).unwrap()))
            .collect()
    });
    let copy = saved.clone();
    drop(ctx);
    rt.run_gc();
    let other = Context::full(&rt).unwrap();
    other.with(|ctx| {
        for value in &saved {
            value.clone().restore(&ctx).unwrap();
        }
    });
    drop((rt, other));
    let (_rt, ctx) = context();
    ctx.with(|ctx| {
        let error = saved[0].clone().restore(&ctx).unwrap_err();
        assert!(matches!(error, Error::UnrelatedRuntime));
    });
    drop(copy);
    drop(saved);
}

#[test]
fn panics_pass_through_javascript() {
    let (rt, ctx) = context();
    ctx.with(|ctx| {
        ctx.globals().set("boom", Func::from(|| -> i32 { panic!("boom") })).unwrap();
        ctx.eval::<(), _>("function deep(n) { try { return n ? deep(n - 1) : [1].map(boom) } finally { globalThis.ran = 1 } }")
            .unwrap();
    });
    for _ in 0..3 {
        let result = catch_unwind(AssertUnwindSafe(|| {
            ctx.with(|ctx| {
                ctx.eval::<Coerced<String>, _>("try { deep(20) } catch { 'caught' }")
                    .map(|_| ())
            })
        }));
        assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"boom"));
        rt.run_gc();
        ctx.with(|ctx| {
            assert!(!ctx.has_exception());
            assert_eq!(
                ctx.eval::<i32, _>("try { throw 1 } catch (e) { e + 1 }")
                    .unwrap(),
                2
            );
            assert!(
                ctx.eval::<Value, _>("globalThis.ran")
                    .unwrap()
                    .is_undefined()
            );
        });
    }
    // In the handler of interrupts, and in `with` itself.
    rt.set_interrupt_handler(Some(Box::new(|| panic!("tick"))));
    let result = catch_unwind(AssertUnwindSafe(|| {
        ctx.with(|ctx| ctx.eval::<(), _>("while (true) {}"))
    }));
    assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"tick"));
    rt.set_interrupt_handler(None);
    let result = catch_unwind(AssertUnwindSafe(|| ctx.with(|_| panic!("outside"))));
    result.unwrap_err();
    ctx.with(|ctx| assert_eq!(ctx.eval::<i32, _>("3").unwrap(), 3));
}

#[test]
fn borrows_are_checked() {
    let (_rt, ctx) = context();
    ctx.with(|ctx| {
        let instance = node(&ctx, vec![], honest);
        let first = instance.borrow();
        assert!(instance.try_borrow_mut().is_err());
        drop(first);
        let write = instance.borrow_mut();
        assert!(instance.try_borrow().is_err());
        // Collecting while it is borrowed mutably cannot look inside.
        ctx.run_gc();
        drop(write);

        // A closure that calls itself.
        let slot: Rc<RefCell<Option<Function>>> = Rc::default();
        let inner = slot.clone();
        let mut depth = 0;
        let f = Function::new(
            ctx.clone(),
            MutFn::from(move || -> opon::Result<()> {
                depth += 1;
                assert_eq!(depth, 1);
                inner.borrow().as_ref().unwrap().call(())
            }),
        )
        .unwrap();
        *slot.borrow_mut() = Some(f.clone());
        f.call::<_, ()>(()).unwrap_err();
        ctx.catch();
        // Break the cycle that a closure makes.
        slot.borrow_mut().take();
    });
}

#[test]
fn deep_recursion_is_an_error() {
    let (rt, ctx) = context();
    // Each of them is traced at every allocation in a stress run.
    let depth = if stress() { 2_000 } else { 1_000_000 };
    for size in [0, 64 << 10, 4 << 20, usize::MAX] {
        rt.set_max_stack_size(size);
        ctx.with(|ctx| {
            let call = Function::new(ctx.clone(), |f: Function| f.call::<_, ()>(())).unwrap();
            ctx.globals().set("call", call).unwrap();
            let name: String = ctx
                .eval("{ const f = () => call(f); try { f() } catch (e) { e.name } }")
                .catch(&ctx)
                .unwrap();
            assert_eq!(name, "RangeError");
            let json: String = ctx
                .eval(format!("{{ let a = []; for (let i = 0; i < {depth}; i++) a = [a]; try {{ JSON.stringify(a) }} catch (e) {{ e.name }} }}"))
                .unwrap();
            assert!(json == "RangeError" || stress());
        });
    }
}

#[test]
fn constructors_must_make_objects() {
    let (_rt, ctx) = context();
    ctx.with(|ctx| {
        let f = Function::new(ctx.clone(), || 1)
            .unwrap()
            .with_constructor(true);
        ctx.globals().set("F", f).unwrap();
        for source in [
            "new F",
            "new class extends F {}",
            "Reflect.construct(F, [], Array)",
        ] {
            let error = ctx.eval::<Value, _>(source).catch(&ctx).unwrap_err();
            assert!(error.is_exception(), "{source}");
        }
        // Making other functions constructors would confuse the engine.
        let max: Function = ctx.eval("Math.max").unwrap();
        max.set_constructor(true);
        assert!(!max.is_constructor());
    });
}

#[test]
fn strings_do_not_change_under_a_borrow() {
    let (_rt, ctx) = context();
    ctx.with(|ctx| {
        let s: JsString = ctx.eval("'abc'.repeat(20) + 'property'").unwrap();
        let text = s.to_latin1().unwrap();
        // Being used as a key changes how the engine holds the string.
        let object = Object::new(ctx.clone()).unwrap();
        object.set(s.clone(), 1).unwrap();
        churn(&ctx);
        assert_eq!(s.to_latin1().unwrap(), text);
        assert_eq!(object.get::<_, i32>(s).unwrap(), 1);
    });
}

#[test]
fn this_and_arguments_can_be_kept() {
    let (_rt, ctx) = context();
    ctx.with(|ctx| {
        let kept: Rc<RefCell<Vec<Value>>> = Rc::default();
        let keep = kept.clone();
        let f = Function::new(ctx.clone(), KeepAll(keep)).unwrap();
        ctx.globals().set("keep", f).unwrap();
        ctx.eval::<(), _>("for (let i = 0; i < 100; i++) keep.call({ i }, [i], 'str' + i)")
            .unwrap();
        churn(&ctx);
        assert_eq!(kept.borrow().len(), 300);
        for (i, values) in kept.borrow().chunks(3).enumerate() {
            let this = values[0].as_object().unwrap();
            assert_eq!(this.get::<_, usize>("i").unwrap(), i);
            assert_eq!(values[1].as_array().unwrap().get::<usize>(0).unwrap(), i);
            assert_eq!(values[2].get::<String>().unwrap(), format!("str{i}"));
        }
        kept.borrow_mut().clear();
    });
}

/// Keeps `this` and all arguments.
struct KeepAll<'js>(Rc<RefCell<Vec<Value<'js>>>>);
impl<'js> opon::function::IntoJsFunc<'js, ()> for KeepAll<'js> {
    fn param_requirements() -> opon::function::ParamRequirement {
        opon::function::ParamRequirement::any()
    }
    fn call<'a>(&self, params: opon::function::Params<'a, 'js>) -> opon::Result<Value<'js>> {
        let mut kept = self.0.borrow_mut();
        kept.push(params.this());
        kept.extend((0..params.len()).filter_map(|i| params.arg(i)));
        Ok(Value::new_undefined(params.ctx().clone()))
    }
}

/// Threads with little stack, used from close to its end.
#[test]
fn small_stacks() {
    for size in [192 << 10, 300 << 10, 2 << 20] {
        let thread = std::thread::Builder::new().stack_size(size).spawn(|| {
            let (rt, ctx) = context();
            ctx.with(|ctx| churn(&ctx));
            rt.run_gc();
            ctx.with(|ctx| {
                let source = "const f = (n) => 1 + f(n + 1); try { f(0) } catch (e) { e.name }";
                assert_eq!(ctx.eval::<String, _>(source).unwrap(), "RangeError");
            });
        });
        thread.unwrap().join().unwrap();
    }
}

/// Whatever the embedder's code does when an error is made an exception.
#[test]
fn errors_that_panic_when_shown() {
    #[derive(Debug)]
    struct Bad;
    impl std::fmt::Display for Bad {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            panic!("shown")
        }
    }
    impl std::error::Error for Bad {}
    let (_rt, ctx) = context();
    let result = catch_unwind(AssertUnwindSafe(|| {
        ctx.with(|ctx| {
            let fail = || -> opon::Result<()> { Err(std::io::Error::other(Bad).into()) };
            ctx.globals().set("fail", Func::from(fail)).unwrap();
            ctx.eval::<(), _>("try { [1].forEach(() => fail()) } catch {}")
        })
    }));
    assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"shown"));
    ctx.with(|ctx| assert_eq!(ctx.eval::<i32, _>("1 + 1").unwrap(), 2));
}

/// A `Ctx` inside a `Persistent` is dropped after its runtime.
#[test]
fn contexts_outlive_the_runtime() {
    type Use = for<'js> fn(&Ctx<'js>);
    struct Late<'js>(Ctx<'js>, Use, Rc<Cell<u32>>);
    impl Clone for Late<'_> {
        fn clone(&self) -> Self {
            Late(self.0.clone(), self.1, self.2.clone())
        }
    }
    impl Drop for Late<'_> {
        fn drop(&mut self) {
            let used = catch_unwind(AssertUnwindSafe(|| (self.1)(&self.0)));
            self.2.set(self.2.get() + used.is_err() as u32);
        }
    }
    // SAFETY: only the lifetime changes.
    unsafe impl<'js> JsLifetime<'js> for Late<'js> {
        type Changed<'to> = Late<'to>;
    }
    struct Number(#[allow(dead_code)] u32);
    // SAFETY: there is no lifetime.
    unsafe impl<'js> JsLifetime<'js> for Number {
        type Changed<'to> = Number;
    }
    let uses: [Use; 6] = [
        |ctx| drop(ctx.userdata::<Number>()),
        |ctx| drop(ctx.store_userdata(Number(1))),
        |ctx| drop(ctx.globals()),
        |ctx| drop(ctx.eval::<Value, _>("({})")),
        |ctx| drop(Class::<Node>::prototype(ctx)),
        |ctx| drop(Object::new(ctx.clone())),
    ];
    let refused = Rc::new(Cell::new(0));
    let (rt, ctx) = context();
    let saved: Vec<_> = ctx.with(|ctx| {
        ctx.store_userdata(Number(0)).unwrap();
        uses.iter()
            .map(|f| Persistent::save(&ctx, Late(ctx.clone(), *f, refused.clone())))
            .collect()
    });
    drop((rt, ctx));
    drop(saved);
    assert_eq!(refused.get(), uses.len() as u32);
}

/// What a panic carries can panic itself when it is dropped.
#[test]
fn panics_that_panic() {
    struct Bomb;
    impl Drop for Bomb {
        fn drop(&mut self) {
            panic!("again")
        }
    }
    fn evil<'a, 'js>(_: &Node<'js>, _: Tracer<'a, 'js>) {
        std::panic::panic_any(Bomb)
    }
    let (_rt, ctx) = context();
    let result = catch_unwind(AssertUnwindSafe(|| {
        ctx.with(|ctx| {
            let nodes = [(); 3].map(|()| node(&ctx, vec![], evil));
            ctx.run_gc();
            drop(nodes);
        })
    }));
    // Leaked, or it would go off here.
    let bomb = result.unwrap_err();
    assert!(bomb.is::<Bomb>());
    std::mem::forget(bomb);
}

/// An error or a panic while a prototype is made does not spoil the class.
#[test]
fn prototypes_can_be_made_again() {
    thread_local!(static TRIES: Cell<u32> = const { Cell::new(0) });
    struct Slow;
    impl<'js> Trace<'js> for Slow {
        fn trace<'a>(&self, _: Tracer<'a, 'js>) {}
    }
    // SAFETY: there is no lifetime.
    unsafe impl<'js> JsLifetime<'js> for Slow {
        type Changed<'to> = Slow;
    }
    impl<'js> JsClass<'js> for Slow {
        const NAME: &'static str = "Slow";
        type Mutable = Writable;
        fn prototype(ctx: &Ctx<'js>) -> opon::Result<Option<Object<'js>>> {
            match TRIES.replace(TRIES.get() + 1) {
                0 => panic!("not yet"),
                1 => Err(Error::Unknown),
                2 => Class::<Slow>::prototype(ctx),
                _ => Object::new(ctx.clone()).map(Some),
            }
        }
        fn constructor(_: &Ctx<'js>) -> opon::Result<Option<opon::Constructor<'js>>> {
            Ok(None)
        }
    }
    let (_rt, ctx) = context();
    ctx.with(|ctx| {
        let make = || Class::instance(ctx.clone(), Slow);
        catch_unwind(AssertUnwindSafe(make)).err().unwrap();
        assert!(matches!(make(), Err(Error::Unknown)));
        assert!(matches!(make(), Err(Error::RecursivePrototype)));
        make().unwrap();
        make().unwrap();
        assert_eq!(TRIES.get(), 4);
    });
}
