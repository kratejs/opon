//! Most built-in objects are made when something first touches them. Whatever
//! that is, a program must find the same objects as if all had been there from
//! the start.

use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::{Runtime, Value};

fn new_runtime() -> Box<Runtime> {
    let mut rt = Runtime::new();
    rt.new_realm();
    rt
}

/// Runs a script and returns its value as text, or its exception.
fn eval(rt: &mut Runtime, text: &str) -> String {
    let source = Source::new("test.js", text.as_bytes().to_vec());
    let result = rt.eval_script(&source, &ScriptOptions::default());
    rt.enter(|rt| {
        let value = match result {
            Ok(value) if value.is_symbol() => Value::UNDEFINED,
            Ok(value) => value,
            Err(_) => rt.take_exception(),
        };
        match value.as_string() {
            Some(s) => s.to_rust_string(),
            None => rt.describe(value),
        }
    })
}

/// What a program can reach in the current realm. See the script.
fn describe(rt: &mut Runtime) -> String {
    let text = eval(rt, include_str!("scripts/builtins.js"));
    assert!(text.lines().count() > 500, "{text}");
    text
}

#[track_caller]
fn same(expected: &str, got: &str, after: &str) {
    if expected != got {
        for (a, b) in expected.lines().zip(got.lines()) {
            assert_eq!(a, b, "after {after}");
        }
        panic!("after {after} there are fewer or more objects");
    }
}

/// The names on the global object that are classes, namespaces or functions.
fn global_names() -> Vec<String> {
    let text = eval(
        &mut new_runtime(),
        "Object.getOwnPropertyNames(globalThis)
            .filter((n) => globalThis[n] && globalThis[n] !== globalThis && isNaN(globalThis[n]))
            .join()",
    );
    let names: Vec<String> = text.split(',').map(String::from).collect();
    assert!(names.len() > 60, "{text}");
    names
}

/// Expressions that need some built-in object without naming it.
const LITERALS: &[&str] = &[
    "[].concat([1])",
    "[...[1]]",
    "for (const x of [1]);",
    "for (const x of 'a');",
    "''.length",
    "'x'.at(0)",
    "'x'['y']",
    "(1).toFixed(1)",
    "true.valueOf()",
    "Object(true)",
    "1n + 1n",
    "(1n).toString()",
    "/a/",
    "/a/.exec('a')",
    "'a'.replace(/a/, 'b')",
    "'a'.split('')",
    "`a${1}`",
    "((s) => s)`a`",
    "(function* () {})",
    "[...(function* () { yield 1; })()]",
    "(async function () {})",
    "(async () => { await 1; })()",
    "(async function* () {})().next()",
    "(async () => { for await (const x of [1]); })()",
    "(async () => { for await (const x of (async function* () { yield 1; })()); })()",
    "try { null.x } catch {}",
    "try { missing } catch {}",
    "try { eval('(') } catch {}",
    "try { [].length = -1 } catch {}",
    "try { decodeURI('%') } catch {}",
    "try { (function f() { f(); })() } catch {}",
    "class A {}; new A",
    "class A { #x = 1; static y = 2 }; new A",
    "class A extends Array {}; new A",
    "class A extends Map {}; new A",
    "class A extends Error {}; new A",
    "class A extends Promise {}; A.resolve()",
    "(function () { return arguments })()[Symbol.iterator]",
    "(function () { 'use strict'; return arguments })()",
    "[1].values().map((x) => x).next()",
    "[1].values().next()",
    "Object.getPrototypeOf(Object.getPrototypeOf([].values())).constructor",
    "Object.getPrototypeOf(Int8Array)",
    "new Int8Array(1).length",
    "new Uint8Array([1]).slice()",
    "new Uint8ClampedArray(new ArrayBuffer(8)).buffer",
    "new Float64Array(2).map((x) => x)",
    "new DataView(new ArrayBuffer(1))",
    "new Map([[1, 2]])",
    "[...new Set([1])]",
    "new WeakMap([[{}, 1]])",
    "Object.groupBy([1], (x) => x)",
    "Object.fromEntries([['a', 1]])",
    "JSON.stringify({ a: [1] })",
    "JSON.parse('[1, {\"a\": 2}]')",
    "Math.max(1, 2)",
    "new Date(0).toISOString()",
    "Number.parseFloat === parseFloat",
    "Reflect.construct(Object, [], Date)",
    "Function('return 1')()",
    "(0, eval)('1')",
    "Symbol.for('a')",
    "Object(Symbol.iterator)",
    "({}).toString()",
    "({}).constructor",
    "Object.getOwnPropertyDescriptors(globalThis)",
    "Object.entries(globalThis)",
    "({ ...globalThis })",
    "Object.assign({}, globalThis)",
    "for (const x in globalThis);",
    "with (globalThis) { typeof Map }",
    "with ({}) { Set }",
    "Object.create(globalThis).WeakSet",
    "new Proxy(globalThis, {}).WeakRef",
    "Promise.resolve(1).then(() => {})",
    "Temporal.Now",
    "new AggregateError([])",
    "new SuppressedError(1, 2)",
    "{ using x = null }",
    "import('x').catch(() => {})",
];

#[test]
fn the_first_touch_does_not_matter() {
    let expected = describe(&mut new_runtime());
    let names = global_names();
    let forms: [fn(&str) -> String; 7] = [
        |n| n.to_string(),
        |n| format!("typeof {n}"),
        |n| format!("globalThis.{n}.prototype"),
        |n| format!("'{n}' in globalThis"),
        |n| format!("globalThis['{n}'].name"),
        |n| format!("Object.getOwnPropertyDescriptor(globalThis, '{n}').value"),
        |n| format!("new {n}"),
    ];
    let mut touches: Vec<String> = LITERALS.iter().map(|s| s.to_string()).collect();
    // One form for each name, but another for its neighbours.
    for (i, name) in names.iter().enumerate() {
        for k in 0..2 {
            touches.push(forms[(i + k * 3) % forms.len()](name));
        }
    }
    for touch in &touches {
        let mut rt = new_runtime();
        eval(&mut rt, touch);
        same(&expected, &describe(&mut rt), touch);
    }
    // All of them, in several orders.
    for step in [1, 7, 31, 67] {
        let mut rt = new_runtime();
        for i in 0..touches.len() {
            eval(&mut rt, &touches[(i * step + step) % touches.len()]);
        }
        same(&expected, &describe(&mut rt), &format!("steps of {step}"));
    }
}

/// Functions of a realm that was dropped still find what its strings have, and
/// those of the next one do not.
#[test]
fn dropped_realms() {
    let mut rt = Runtime::new();
    rt.enter(|rt| {
        let mut make = |tag: &str| {
            let realm = rt.new_realm();
            let text = format!(
                "String.prototype.own = '{tag}';
                (() => {{
                    const many = []; for (let i = 0; i < 100; i++) many.push({{ ['p' + i]: 1, own: i }});
                    const read = o => o.own;
                    return () => {{ for (let n = 0; n < 9; n++) many.forEach(read); return read('text'); }};
                }})()"
            );
            let source = Source::new("<test>", text);
            let options = ScriptOptions::default();
            let f = rt.in_realm(realm, |rt| rt.eval_script(&source, &options));
            rt.drop_realm(realm);
            f.expect("it runs")
        };
        let functions = [("A", make("A")), ("B", make("B"))];
        for (tag, f) in functions.iter().cycle().take(6) {
            let found = rt.call(*f, Value::UNDEFINED, &[]).expect("it runs");
            assert_eq!(rt.to_string(found).expect("a string").to_rust_string(), *tag);
        }
    });
}

/// Each realm makes its own, whichever realm is running.
#[test]
fn realms_make_their_own() {
    let mut rt = Runtime::new();
    let (a, b) = (rt.new_realm(), rt.new_realm());
    rt.enter(|rt| {
        for (name, value) in [("a", a), ("b", b)] {
            let global = value.global;
            for realm in [a, b] {
                rt.define_builtin(realm.global, name, global.into(), 7);
            }
        }
    });
    let script = "(() => {
        const log = [];
        for (const name of Object.getOwnPropertyNames(b)) {
            if (typeof b[name] !== 'function') continue;
            if (b[name] === globalThis[name]) log.push(name + ' is shared');
            if (Object.getPrototypeOf(b[name]) === Function.prototype) log.push(name + ' is ours');
        }
        // `new.target` without a prototype: its realm supplies one.
        const f = new b.Function();
        f.prototype = 1;
        for (const name of ['Date', 'Promise', 'WeakRef', 'Map', 'Uint16Array', 'DataView',
            'Error', 'RangeError', 'DisposableStack']) {
            const arg = { Promise: () => {}, WeakRef: {}, DataView: new ArrayBuffer(1) }[name];
            const args = arg === undefined ? [] : [arg];
            const o = Reflect.construct(globalThis[name], args, f);
            if (Object.getPrototypeOf(o) !== b[name].prototype) log.push(name + ' of the wrong realm');
        }
        try { b.eval('null.x'); } catch (e) {
            if (e.constructor !== b.TypeError || e instanceof TypeError) log.push('wrong error');
        }
        const generator = b.eval('(function* () {})');
        if (generator() instanceof Iterator || !(generator() instanceof b.Iterator)) log.push('wrong generator');
        return log.join();
    })()";
    assert_eq!(eval(&mut rt, script), "");
    let expected = describe(&mut new_runtime());
    // Without the two names that this test has added.
    for realm in [a, b] {
        rt.realm = realm;
        eval(&mut rt, "delete globalThis.a; delete globalThis.b");
        same(&expected, &describe(&mut rt), "another realm");
    }
}

/// What a program does to the property itself shows, and nothing else changes.
#[test]
fn global_properties_behave_as_ones_that_exist() {
    let check = "(() => {
        const d = Object.getOwnPropertyDescriptor(globalThis, 'NAME');
        const at = Object.getOwnPropertyNames(globalThis).indexOf('NAME');
        const own = d && (typeof d.value === 'function' || typeof d.value === 'object');
        return !d ? 'none' : [own ? 'original' : d.value, d.writable, d.enumerable, d.configurable, at].join(' ');
    })()";
    for name in global_names() {
        // The checks need the first, and the last cannot move to the end.
        if ["Object", "eval", "Intl"].contains(&name.as_str()) {
            continue;
        }
        let run = |change: &str| {
            let mut rt = new_runtime();
            let place = eval(&mut rt, &check.replace("NAME", &name));
            let place = place.rsplit(' ').next().unwrap().to_string();
            let mut rt = new_runtime();
            let first = eval(&mut rt, &change.replace("NAME", &name));
            let found = eval(&mut rt, &check.replace("NAME", &name));
            let kept = found.ends_with(&format!(" {place}"));
            let last = eval(&mut rt, "Object.getOwnPropertyNames(globalThis).length - 1");
            let found = match found.rsplit_once(' ') {
                Some((rest, _)) if kept => rest.to_string(),
                Some((rest, at)) if at == last => format!("{rest} last"),
                _ => found,
            };
            (first, found)
        };
        let after = |change: &str| run(change).1;
        assert_eq!(after("0"), "original true false true", "{name}");
        assert_eq!(after("NAME = 1"), "1 true false true", "{name}");
        assert_eq!(after("globalThis.NAME = 1"), "1 true false true", "{name}");
        assert_eq!(
            after("'use strict'; NAME = 1; NAME"),
            "1 true false true",
            "{name}"
        );
        assert_eq!(after("delete globalThis.NAME"), "none", "{name}");
        assert_eq!(
            after("delete NAME; NAME = 1"),
            "1 true true true last",
            "{name}"
        );
        assert_eq!(after("var NAME"), "original true false true", "{name}");
        assert_eq!(after("var NAME = 1"), "1 true false true", "{name}");
        assert_eq!(
            after("function NAME() {}"),
            "original true true false",
            "{name}"
        );
        assert_eq!(after("let NAME = 1"), "original true false true", "{name}");
        assert_eq!(run("let NAME = 1; NAME").0, "1", "{name}");
        assert_eq!(
            after("Object.freeze(globalThis)"),
            "original false false false",
            "{name}"
        );
        assert_eq!(
            after("Object.seal(globalThis)"),
            "original true false false",
            "{name}"
        );
        assert_eq!(
            after("Object.defineProperty(globalThis, 'NAME', { enumerable: true })"),
            "original true true true",
            "{name}"
        );
        assert_eq!(
            after("Object.defineProperty(globalThis, 'NAME', { value: 1 })"),
            "1 true false true",
            "{name}"
        );
        assert_eq!(
            run("Object.freeze(globalThis); NAME = 1; typeof NAME === 'number'").0,
            "false",
            "{name}"
        );
        // The literals and other classes go on working without it.
        let mut rt = new_runtime();
        eval(&mut rt, &format!("delete globalThis.{name}"));
        for literal in LITERALS {
            eval(&mut rt, literal);
        }
    }
}

/// What was done to an object before others were made that inherit from it.
#[test]
fn changes_to_a_parent_come_through() {
    let scripts = [
        "Iterator.prototype[0] = 'x';
            const parent = Object.getPrototypeOf([].values());
            Object.setPrototypeOf([, 1], parent)[0]",
        "const read = (o) => o.added; read({}); Iterator.prototype.added = 'x';
            read([].values()); read([].values())",
        "const add = Object.getPrototypeOf(Int8Array); add.added = 'x';
            const read = (o) => o.added; read(Uint8Array); read(Uint16Array)",
        "Error.prototype.added = 'x'; const read = (o) => o.added;
            try { null.x } catch (e) { read(e); read(e) }",
        "Iterator.prototype[Symbol.iterator] = function* () { yield 'x' };
            [...new Set([1]).values()][0]",
        "Object.getPrototypeOf([].values()).next = () => ({ done: true });
            [...[1]].length ? '' : 'x'",
        "Object.setPrototypeOf(Iterator.prototype, { added: 'x' }); [].values().added",
        "Object.setPrototypeOf(Error, { added: 'x' }); RangeError.added",
        "Function.added = 'x'; Object.getPrototypeOf(async () => {}).constructor.added",
    ];
    for script in scripts {
        assert_eq!(eval(&mut new_runtime(), script), "x", "{script}");
    }
}

/// A property that a cache has found to be missing, and that is added later:
/// making the prototype must not hide that.
#[test]
fn misses_do_not_outlive_a_change() {
    let values = [
        ("'a'", "String"),
        ("1", "Number"),
        ("true", "Boolean"),
        ("Symbol.iterator", "Symbol"),
        ("1n", "BigInt"),
        ("/a/", "RegExp"),
        ("(() => {})", "Function"),
        ("new Map", "Map"),
        ("[].values()", "Iterator"),
        ("Promise.resolve()", "Promise"),
        ("new Uint8Array(1)", "Object.getPrototypeOf(Uint8Array)"),
        ("new RangeError", "Error"),
    ];
    for (value, class) in values {
        // Both on the class and further up, and with the class touched before
        // or after the first miss.
        for owner in [class, "Object"] {
            for first in ["", class] {
                let script = format!(
                    "{first}; const read = (v) => v.added;
                    read({{}}); read({value}); read({value}); const kept = {value}; read(kept);
                    {owner}.prototype.added = 'x';
                    [read(kept), read({value}), read(kept)].join('')"
                );
                assert_eq!(eval(&mut new_runtime(), &script), "xxx", "{script}");
            }
        }
    }
}

/// Programs cannot see the objects being made, whatever they did before.
#[test]
fn nothing_runs_when_they_are_made() {
    let script = "(() => {
        const log = [];
        const { getOwnPropertyNames, defineProperty, prototype } = Object;
        const names = getOwnPropertyNames(globalThis);
        for (const key of ['constructor', 'prototype', 'name', 'length', 'next', 'from', 'of',
            'parseFloat', 'get', 'set', 'then', 'value', 'BYTES_PER_ELEMENT', Symbol.iterator,
            Symbol.toStringTag, Symbol.species]) {
            defineProperty(prototype, key, {
                __proto__: null,
                get() { log.push('get ' + String(key)); },
                set(v) { log.push('set ' + String(key)); },
                configurable: true,
            });
        }
        parseFloat = null;
        parseInt = null;
        Array.prototype.toString = null;
        Function.prototype.call = null;
        for (const name of names) globalThis[name];
        for (const key of Reflect.ownKeys(prototype)) if (key !== '__proto__') delete prototype[key];
        return log.join() + typeof Number.parseFloat + typeof Uint8Array.prototype.toString;
    })()";
    assert_eq!(eval(&mut new_runtime(), script), "functionfunction");
}

/// Errors must be there when memory or stack run out, which can be the first
/// time that a program needs them.
#[test]
fn they_can_be_made_at_the_limits() {
    let mut rt = new_runtime();
    let deep = "let depth = 0; function f() { depth++; f(); } let e;
        try { f() } catch (x) { e = x } [e instanceof RangeError, e.message, depth > 100].join()";
    assert_eq!(
        eval(&mut rt, deep),
        "true,Maximum call stack size exceeded,true"
    );
    // Each at the very bottom of the stack.
    for name in global_names() {
        let mut rt = new_runtime();
        let text = format!(
            "let seen = 0, got; function f() {{ try {{ f() }} catch {{}} \
                if (!seen++) got = typeof globalThis['{name}']; }} \
            try {{ f() }} catch {{}} got ?? typeof globalThis['{name}']"
        );
        let found = eval(&mut rt, &text);
        assert!(
            ["function", "object"].contains(&found.as_str()),
            "{name}: {found}"
        );
    }
    let mut rt = new_runtime();
    let used = rt.memory_used();
    rt.set_memory_limit(used + 200_000);
    let full = "let list = [], e; try { for (;;) list.push([1, 2, 3, 4]) } catch (x) { e = x }
        list = null; [e instanceof InternalError, e.message].join()";
    assert_eq!(eval(&mut rt, full), "true,out of memory");
    rt.set_memory_limit(usize::MAX);
    let expected = describe(&mut new_runtime());
    same(&expected, &describe(&mut rt), "running out of memory");
}
