//! Recursion without end, in JavaScript and inside built-ins, on a stack of
//! one megabyte: what the main thread has on Windows. It has to be an error
//! that scripts can catch, whatever the embedder says about the size.

use opon::{CatchResultExt, Context, Runtime, Value};

const STACK: usize = 1 << 20;

/// What recurses, and whether it has to fail: what does not recurse on the
/// native stack may also just do it.
const PROGRAMS: [(&str, bool, &str); 18] = [
    ("calls", true, "function f() { return f() + 1 } f()"),
    ("getter", true, "({ get x() { return this.x } }).x"),
    ("callback", true, "function f() { return [1].map(f) } f()"),
    ("sort", true, "function f() { return [2, 1].sort(f) } f()"),
    (
        "replace",
        true,
        "function f() { return 'a'.replace(/a/, f) } f()",
    ),
    (
        "iterator",
        true,
        "const o = { [Symbol.iterator]() { return new Set(o) } }; new Set(o)",
    ),
    (
        "to string",
        true,
        "const o = { toString() { return '' + o } }; '' + o",
    ),
    ("class", true, "class A { constructor() { new A } } new A"),
    ("generator", true, "function* g() { yield* g() } g().next()"),
    (
        "eval",
        true,
        "function f() { return [1].map(() => eval('[[[f()]]]')) } f()",
    ),
    ("json parse", false, "JSON.parse('['.repeat(1e6))"),
    (
        "json reviver",
        false,
        "JSON.parse('['.repeat(1e5) + ']'.repeat(1e5), (k, v) => v)",
    ),
    (
        "json stringify",
        true,
        "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; JSON.stringify(a)",
    ),
    (
        "join",
        true,
        "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; String(a)",
    ),
    (
        "flat",
        true,
        "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; a.flat(Infinity)",
    ),
    (
        "regular expression",
        false,
        "new RegExp('('.repeat(1e5) + 'a' + ')'.repeat(1e5)).exec('a')",
    ),
    ("backtracking", false, "/^(?:a|b)*c/.exec('ab'.repeat(1e5))"),
    (
        "proxy",
        true,
        "let p = {}; for (let i = 0; i < 1e6; i++) p = new Proxy(p, {}); p.x",
    ),
];

/// Source text that is nested: what a level starts and ends with, and what is
/// inside all of them.
const NESTED: [(&str, &str, &str); 14] = [
    ("(", ")", "1"),
    ("[", "]", "1"),
    ("({a: ", "})", "1"),
    ("{", "}", ""),
    ("if (1) ", "", ";"),
    ("(() => ", ")", "1"),
    ("(function () { return ", "})", "1"),
    ("(class { static x = ", "})", "1"),
    ("`${", "}`", "1"),
    ("- ", "", "1"),
    ("1 + (", ")", "1"),
    ("a?.[", "]", "0"),
    ("a => { for (const x of y) try { ", "} finally {} }", ""),
    ("{ let x = () => x; ", "}", ""),
];

fn on_a_small_stack(limit: Option<usize>) {
    let run = move || {
        let mut programs = PROGRAMS.map(|p| (p.0, p.1, p.2.to_string())).to_vec();
        for (open, close, inside) in NESTED {
            // Within what the parser takes, and past it.
            for depth in [600, 1650, 4900, 100_000] {
                let script = format!(
                    "'use strict'; var a, y; eval('{open}'.repeat({depth}) + '{inside}' + '{close}'.repeat({depth}))"
                );
                programs.push((open, false, script));
            }
        }
        if let Ok(only) = std::env::var("ONLY") {
            programs.retain(|p| p.0 == only);
        }
        for (name, must_fail, script) in programs {
            eprintln!("{name}: {}", &script[..script.len().min(100)]);
            let rt = Runtime::new().expect("a runtime");
            if let Some(limit) = limit {
                rt.set_max_stack_size(limit);
            }
            let ctx = Context::full(&rt).expect("a context");
            ctx.with(|ctx| {
                // Twice, so that the first error has left all in order.
                for _ in 0..2 {
                    let script = format!(
                        "(() => {{ try {{ {script}; return 'done' }} catch (e) {{ return e.name }} }})()"
                    );
                    let result = ctx.eval::<Value, _>(script).catch(&ctx);
                    let result = result.unwrap_or_else(|e| panic!("{name}: {e}"));
                    let result = result.as_string().expect("a string").to_string();
                    let result = result.expect("text");
                    let is_right = match result.as_str() {
                        "RangeError" => true,
                        "done" | "SyntaxError" | "InternalError" => !must_fail,
                        _ => false,
                    };
                    assert!(is_right, "{name}: {result}");
                }
            });
        }
    };
    let thread = std::thread::Builder::new().stack_size(STACK).spawn(run);
    thread.expect("starts").join().expect("no panic");
}

#[test]
fn by_default() {
    on_a_small_stack(None);
}
#[test]
fn with_a_limit_past_the_end_of_the_stack() {
    on_a_small_stack(Some(4 << 20));
}
