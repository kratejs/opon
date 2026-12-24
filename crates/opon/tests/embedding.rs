//! What programs that embed the engine ran into.
#![cfg(feature = "loader")]

use opon::{CatchResultExt, Context, Function, Module, Runtime, WriteOptions};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn env() -> (Runtime, Context) {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    (rt, ctx)
}

/// Writes a module, reads it in another runtime and calls its `f`, whose
/// result is a string.
fn call_f(source: &str, options: WriteOptions) -> String {
    let (_rt, ctx) = env();
    let code = ctx.with(|ctx| {
        let module = Module::declare(ctx, "m", source).unwrap();
        module.write(options).unwrap()
    });
    let (_rt, ctx) = env();
    ctx.with(|ctx| {
        // SAFETY: written above by the same engine.
        let module = unsafe { Module::load(ctx.clone(), &code) }.unwrap();
        let (module, promise) = module.eval().unwrap();
        promise.finish::<()>().unwrap();
        let f: Function = module.get("f").unwrap();
        f.call::<_, String>(()).catch(&ctx).unwrap()
    })
}

fn stripped() -> WriteOptions {
    WriteOptions {
        strip_source: true,
        ..Default::default()
    }
}

#[test]
fn positions_outlive_the_source() {
    // Text of one, two, three and four bytes before the errors, and every line
    // end there is.
    let source = "const wide = 'é€😀'; let first; try { null.x } catch (e) { first = e.stack }\r\n\
        let second; /* 😀é */ try { null.x } catch (e) { second = e.stack }\r\
        // comment\u{2028}let third; try { null.x } catch (e) { third = e.stack }\n\n\
        export function f() {\n  try { undefined.y } catch (e) { return [first, second, third, e.stack].join('|') }\n}";
    let whole = call_f(source, WriteOptions::default());
    assert!(whole.contains("m:1:") && whole.contains("m:7:"), "{whole}");
    assert_eq!(call_f(source, stripped()), whole);
}

#[test]
fn a_function_without_source_has_a_text() {
    let source = "function g(a) { return a }\nexport function f() { return String(g) }";
    assert_eq!(
        call_f(source, WriteOptions::default()),
        "function g(a) { return a }"
    );
    let text = call_f(source, stripped());
    assert!(
        text.starts_with("function g(") && text.contains("[native code]"),
        "{text}"
    );
    let class = "class A { static m() {} }\nexport function f() { return String(A) + A.m }";
    assert!(call_f(class, stripped()).contains("[native code]"));
}

/// Starts something that takes for ever and stops it after 50 ms. Returns how
/// long it ran.
fn interrupt(body: &str) -> Duration {
    let (rt, ctx) = env();
    let source = format!(
        "const a = Array.from({{length: 1e6}}, (_, i) => -i), t = Int32Array.from(a), \
         s = 'a'.repeat(3e6); start(); for (;;) {body}"
    );
    // Shared in a way that the feature `parallel` allows.
    let started = Arc::new(Mutex::new(None::<Instant>));
    let since = started.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        let since = *since.lock().unwrap();
        since.is_some_and(|start| start.elapsed() > Duration::from_millis(50))
    })));
    ctx.with(|ctx| {
        let begin = started.clone();
        let start = Function::new(ctx.clone(), move || {
            *begin.lock().unwrap() = Some(Instant::now());
        });
        ctx.globals().set("start", start.unwrap()).unwrap();
        assert!(ctx.eval::<(), _>(source).is_err());
    });
    let started = *started.lock().unwrap();
    started.expect("the loop was reached").elapsed()
}

#[test]
fn bulk_work_can_be_interrupted() {
    // One call at most, and a slow machine.
    const LIMIT: Duration = Duration::from_secs(5);
    let mut failed = Vec::new();
    for body in [
        "a.slice().sort()",
        // Expressions: once interpreted, and as machine code.
        "/(a+)+b/.test('a'.repeat(40))",
        "/(я+)+b/.test('я'.repeat(40))",
        "/(a+)+b/.test(s)",
        "/a*a*a*a*b/.test(s.slice(0, 1e4))",
        "/(?:a|a?)+?b/.test(s.slice(0, 1e4))",
        "try { /^(?:a|b|ab)*c/.test(s) } catch {}",
        // Generators, whose steps run without a call into Rust.
        "for (const x of (function* () { for (;;) yield 1; })());",
        "{ const g = (function* () { for (;;) yield 1; })(); for (;;) g.next(); }",
        "for (const x of (function* () { for (;;) yield* [1, 2]; })());",
        "for (let i = 0; ; i++) (function* () { yield i; })();",
        "s.match(/a/g)",
        "s.match(/a(?=(a*))/g)",
        "s.match(/(?<=(a*))a/g)",
        "s.replace(/a/g, 'bc')",
        "s.replace(/a/g, '[$&]')",
        "s.split(/a/)",
        "s.split(/(?:)/)",
        "a.slice().sort((x, y) => x - y)",
        "a.toSorted()",
        "a.indexOf(1)",
        "a.lastIndexOf(1)",
        "a.includes(1)",
        "a.slice()",
        "a.concat(a)",
        "a.reverse()",
        "a.fill(3)",
        "a.copyWithin(1, 0)",
        "a.join()",
        "[...a]",
        "a.splice(0, 1, 2)",
        "Array.from(a)",
        "new Set(a)",
        "new Map(a.slice(0, 1e5).map(k => [k, k]))",
        "Int32Array.from(a)",
        "new Int32Array(a)",
        "new Int32Array(t)",
        "Object.keys(a)",
        "Object.assign({}, a.slice(0, 1e5))",
        "({ ...a.slice(0, 1e5) })",
        "a.with(0, 1)",
        "a.toReversed()",
        "a.flat()",
        "a.unshift(1), a.pop()",
        "a.length = 1e6, a.at(-1)",
        "t.slice().sort()",
        "t.indexOf(1)",
        "t.fill(3)",
        "t.reverse()",
        "t.set(t.slice())",
        "s.indexOf('b')",
        "s.split('')",
        "s.replaceAll('a', 'bc')",
        "s.toUpperCase()",
        "s.repeat(3).length",
        "JSON.stringify(a)",
        "JSON.parse('[' + '1,'.repeat(1e6) + '1]')",
        "s.padEnd(4e6, 'xy')",
        "(s + 'é€').normalize('NFD')",
        "s.split('a')",
        "s.lastIndexOf('b')",
        "s.localeCompare(s + 'b')",
        "encodeURIComponent(s)",
        "s === 'a'.repeat(3e6)",
        "BigInt(3) ** 200000n",
        "String(7n ** 40000n)",
        "[a, a].flat()",
        "Object.values(a)",
        "Object.entries(a)",
        "a.flatMap(x => x)",
    ] {
        // What does not stop goes on in its thread until the process ends.
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || send.send(interrupt(body)));
        match receive.recv_timeout(LIMIT + Duration::from_secs(5)) {
            Ok(took) if took < LIMIT => eprintln!("{body}: {took:?}"),
            other => failed.push(format!("{body}: {other:?}")),
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
fn weak_references_let_go_without_jobs() {
    let source = "globalThis.gone = 0; globalThis.refs = []; globalThis.kept = {};
        const registry = new FinalizationRegistry(() => gone++);
        (() => { for (let i = 0; i < 500; i++) {
            const o = { i };
            refs.push(new WeakRef(o));
            registry.register(o, i);
        } })();
        refs.push(new WeakRef(kept));";
    let alive = "refs.filter(r => r.deref()).length";
    // In runs of their own, and all in one run with the job queue emptied.
    let (rt, ctx) = env();
    ctx.with(|ctx| ctx.eval::<(), _>(source)).unwrap();
    rt.run_gc();
    // The collector scans the native stack too, where a few can still be seen.
    assert!(ctx.with(|ctx| ctx.eval::<i32, _>(alive)).unwrap() < 20);
    ctx.with(|ctx| ctx.drain_jobs().unwrap());
    assert!(ctx.with(|ctx| ctx.eval::<i32, _>("gone")).unwrap() > 480);

    let (_rt, ctx) = env();
    ctx.with(|ctx| {
        ctx.eval::<(), _>(source).unwrap();
        ctx.drain_jobs().unwrap();
        ctx.run_gc();
        assert!(ctx.eval::<i32, _>(alive).unwrap() < 20);
        assert!(ctx.eval::<bool, _>("refs.at(-1).deref() === kept").unwrap());
    });
}

#[test]
fn a_catch_sees_what_a_returned_call_throws() {
    let source = "export function f() {
        const boom = () => { throw 1 };
        try { return boom() } catch { return 'caught' }
    }";
    assert_eq!(call_f(source, WriteOptions::default()), "caught");
}
