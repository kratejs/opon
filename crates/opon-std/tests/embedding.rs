//! The library in a runtime of somebody else.

use opon_std::{Options, install, install_modules, run_event_loop};
use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::{Runtime, Value};

fn eval(rt: &mut Runtime, code: &str) -> Value {
    let source = Source::new("test.js", code);
    rt.eval_script(&source, &ScriptOptions::default()).unwrap()
}
fn text(rt: &mut Runtime, code: &str) -> String {
    let value = eval(rt, code);
    rt.enter(|rt| rt.to_string(value).unwrap().to_rust_string())
}

#[test]
fn modules_alone() {
    let mut rt = Runtime::new();
    for _ in 0..2 {
        let realm = rt.new_realm();
        rt.in_realm(realm, |rt| {
            install_modules(rt, &Options::default());
            assert_eq!(text(rt, "typeof console"), "undefined");
        });
    }
    // The embedder's hooks are as they were.
    assert!(rt.hooks.modules.is_none() && rt.hooks.promise_rejection.is_none());
}

#[test]
fn several_realms_share_an_event_loop() {
    let mut rt = Runtime::new();
    let first = rt.new_realm();
    install(&mut rt, &Options::default());
    let second = rt.new_realm();
    rt.in_realm(second, |rt| {
        install(rt, &Options::default());
        eval(rt, "setTimeout(() => { globalThis.done = 'second' }, 2)");
    });
    rt.in_realm(first, |rt| {
        eval(rt, "setTimeout(() => { globalThis.done = 'first' }, 1)");
    });
    run_event_loop(&mut rt).unwrap();
    for (realm, expected) in [(first, "first"), (second, "second")] {
        assert_eq!(rt.in_realm(realm, |rt| text(rt, "done")), expected);
        assert_eq!(
            rt.in_realm(realm, |rt| text(rt, "new URL('http://a/') instanceof URL")),
            "true"
        );
    }
}

#[test]
fn an_uncaught_exception_ends_the_loop() {
    let mut rt = Runtime::new();
    rt.new_realm();
    install(&mut rt, &Options::default());
    eval(
        &mut rt,
        "setTimeout(() => { throw 1 }); setTimeout(() => { globalThis.later = 2 }, 5)",
    );
    assert!(run_event_loop(&mut rt).is_err());
    assert_eq!(rt.take_exception(), Value::int(1));
    // It can go on if the embedder wants it to.
    run_event_loop(&mut rt).unwrap();
    assert_eq!(text(&mut rt, "later"), "2");
}
