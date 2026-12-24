//! The modules of the feature `std`.

use opon::{Context, Module, Runtime};

fn run(source: &str) -> (Runtime, Context) {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| Module::evaluate(ctx, "main", source).map(drop))
        .unwrap();
    (rt, ctx)
}

#[test]
fn modules_can_be_imported() {
    let (rt, ctx) = run("import * as std from 'std'; import * as os from 'qjs:os';
        import * as bjson from 'qjs:bjson';
        globalThis.text = std.sprintf('%d %s', 42, typeof os.setTimeout);
        globalThis.copy = bjson.read(bjson.write({ a: 1 }), 0, 9999).a;");
    rt.run_event_loop().unwrap();
    ctx.with(|ctx| {
        assert_eq!(ctx.eval::<String, _>("text").unwrap(), "42 function");
        assert!(ctx.eval::<bool, _>("globalThis.std === undefined").unwrap());
    });
}

#[test]
fn timers() {
    let (rt, ctx) = run("import * as os from 'os'; globalThis.log = [];
        os.setTimeout(() => { log.push(2); Promise.resolve().then(() => log.push(3)) }, 5);
        os.setTimeout(() => log.push(1), 0);");
    assert!(rt.poll_event_loop().unwrap());
    rt.run_event_loop().unwrap();
    assert!(!rt.poll_event_loop().unwrap());
    let log = ctx.with(|ctx| ctx.eval::<Vec<i32>, _>("log").unwrap());
    assert_eq!(log, [1, 2, 3]);
}

#[test]
fn exceptions_of_timers() {
    let (rt, ctx) = run("import * as os from 'os';
        os.setTimeout(() => { throw new Error('late') }, 0);");
    let error = rt.run_event_loop().unwrap_err();
    ctx.with(|ctx| {
        let error = error.into_value(&ctx).unwrap();
        let message = error.into_exception().unwrap().message();
        assert_eq!(message.as_deref(), Some("late"));
    });
    rt.run_event_loop().unwrap();
}

#[test]
fn runtimes_without_contexts() {
    let rt = Runtime::new().unwrap();
    rt.run_event_loop().unwrap();
    assert!(!rt.poll_event_loop().unwrap());
}
