//! Deep nesting and long chains: accepted within the limits, a `SyntaxError`
//! beyond them, and never a native stack overflow.

use opon_syntax::ast::*;
use opon_syntax::names::Names;
use opon_syntax::{ParseOptions, parse};
use std::time::{Duration, Instant};

fn accepts(source: &str, options: &ParseOptions) -> Result<Program, String> {
    parse(source, &mut Names::new(), options).map_err(|e| e.message)
}

fn nested(open: &str, middle: &str, close: &str, depth: usize) -> String {
    [&open.repeat(depth), middle, &close.repeat(depth)].concat()
}

/// Runs on a stack of the size that Rust threads have by default.
fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().stack_size(2 << 20).spawn(f);
    thread.unwrap().join().unwrap();
}

const SHAPES: &[(&str, &str, &str)] = &[
    ("(", "a", ")"),
    ("[", "", "]"),
    ("{", "", "}"),
    ("({a:", "1", "})"),
    ("a(", "", ")"),
    ("a[", "0", "]"),
    ("!", "a", ""),
    ("- ", "a", ""),
    ("new ", "a", ""),
    ("`${", "a", "}`"),
    ("a?", "b", ":c"),
    ("a=", "b", ""),
    ("a**", "b", ""),
    ("if(a)", "b", ""),
    ("if(a);else ", "b", ""),
    ("()=>", "a", ""),
    ("(a=", "b", ")=>c"),
    ("function f(){", "", "}"),
    ("(class{a=", "1", "})"),
    ("var a=[", "", "]"),
];

#[test]
fn too_deep_is_an_error() {
    on_small_stack(|| {
        for (open, middle, close) in SHAPES {
            let source = nested(open, middle, close, 200_000);
            assert!(
                accepts(&source, &ParseOptions::default()).is_err(),
                "{open}"
            );
        }
        let ts = ParseOptions {
            typescript: true,
            ..ParseOptions::default()
        };
        for (open, close) in [
            ("(", ")"),
            ("[", "]"),
            ("{a:", "}"),
            ("A<", ">"),
            ("keyof ", ""),
        ] {
            let source = format!("type A = {}", nested(open, "b", close, 200_000));
            assert!(accepts(&source, &ts).is_err(), "{open}");
        }
    });
}

#[test]
fn depth_limit_is_configurable() {
    let options = ParseOptions {
        max_depth: 50,
        ..ParseOptions::default()
    };
    assert!(accepts(&nested("(", "a", ")", 40), &options).is_ok());
    assert!(accepts(&nested("(", "a", ")", 60), &options).is_err());
}

#[test]
fn thousands_of_levels_work() {
    on_small_stack(|| {
        for (open, middle, close) in SHAPES {
            let source = nested(open, middle, close, 2_000);
            // Not valid when nested; only the error case above applies.
            if matches!(*open, "(a=" | "var a=[") {
                continue;
            }
            if let Err(e) = accepts(&source, &ParseOptions::default()) {
                panic!("{open}: {e}");
            }
        }
    });
}

#[test]
fn long_chains_do_not_recurse() {
    on_small_stack(|| {
        for (first, link) in [
            ("a", "+b"),
            ("a", "||b"),
            ("a", ".b"),
            ("a", "()"),
            ("a", "[0]"),
            ("a", "``"),
            ("a", ",b"),
            ("a", "?.b"),
            ("a", " in b"),
        ] {
            let source = [first, &link.repeat(300_000)].concat();
            let program = accepts(&source, &ParseOptions::default());
            assert!(program.is_ok(), "{link}");
            drop(program);
        }
    });
}

/// Inputs that would take exponential time if ambiguities were retried.
#[test]
fn ambiguity_is_bounded() {
    let ts = ParseOptions {
        typescript: true,
        ..ParseOptions::default()
    };
    let start = Instant::now();
    for (open, middle, close) in [
        ("a?(b):c=>", "d", ""),
        ("a?(b=", "c", "):d=>e"),
        ("(a=", "b", ")"),
        ("a<", "b", ""),
        ("a<(", "b", ")"),
        ("f<T>(", "b", ")"),
        ("async<T>(", "b", ")"),
        ("a?async(", "b", "):c"),
        ("a?(", "b", "):c"),
    ] {
        let _ = accepts(&nested(open, middle, close, 60), &ts);
        let _ = accepts(&nested(open, middle, close, 60), &ParseOptions::default());
    }
    let infer = nested("infer A extends (", "b", ") ? c : d", 40);
    let _ = accepts(&format!("type T = a extends {infer}"), &ts);
    assert!(start.elapsed() < Duration::from_secs(5));
}
