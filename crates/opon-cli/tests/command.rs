//! The command line, errors, and compiled programs.

mod common;
use common::{Directory, Ran, eval};
use std::io::Write;
use std::process::Stdio;

#[test]
fn eval_and_print() {
    let d = Directory::new(&[]);
    d.run(&[
        "-e",
        "console.log(1, typeof require, scriptArgs)",
        "a",
        "-b",
    ])
    .prints("1 function [ 'a', '-b' ]");
    d.run(&["-p", "[1, { a: 'x' }]"])
        .prints("[ 1, { a: 'x' } ]");
    d.run(&["-pe", "'text'"]).prints("text");
    d.run(&["-p", "await Promise.resolve(5)"]).prints("5");
    d.run(&[
        "-e",
        "import { sprintf } from 'std'; console.log(sprintf('%03d', 7))",
    ])
    .prints("007");
    d.run(&[
        "--std",
        "-e",
        "print(std.sprintf('%x', 255), typeof os.now, typeof bjson.read)",
    ])
    .prints("ff function function");
}

#[test]
fn standard_input() {
    let d = Directory::new(&[]);
    let mut child = d
        .command(&["-", "x"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"console.log(scriptArgs)")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    Ran::new(output, std::path::Path::new("/none")).prints("[ '-', 'x' ]");
}

/// The environment lies at the end of the main thread's stack. Without one that
/// ends soon after the first function, and the collector must not look further.
/// How far it is differs from one process to the next.
#[test]
fn no_environment() {
    let garbage = "let last; for (let i = 0; i < 5e4; i++) last = { i, text: 'n' + i }; console.log(last.text)";
    let d = Directory::new(&[("garbage.js", garbage)]);
    for size in [0, 0, 11, 211, 1000, 3000] {
        for _ in 0..8 {
            let mut command = d.command(&["garbage.js"]);
            command.env_clear();
            if size != 0 {
                command.env("A", "x".repeat(size));
            }
            let output = command.output().unwrap();
            Ran::new(output, std::path::Path::new("/none")).prints("n49999");
        }
    }
}

#[test]
fn wrong_use() {
    let d = Directory::new(&[]);
    assert_eq!(d.run(&["--zork"]).code, Some(9));
    assert_eq!(d.run(&["-e"]).code, Some(9));
    d.run(&["nothing.js"])
        .fails(&["Cannot find module 'nothing.js'"]);
}

#[test]
fn uncaught_errors() {
    let d = Directory::new(&[(
        "e.js",
        "function f() {\n\tthrow new TypeError('bad', { cause: 1 });\n}\nf();\n",
    )]);
    d.run(&["e.js"]).fails(&[
        "e.js:2\n\tthrow new TypeError('bad', { cause: 1 });\n\t      ^\n\n",
        "TypeError: bad\n    at f (e.js:2:8)\n    at e.js:4:1 {\n  [cause]: 1\n}\n",
    ]);
    eval("throw 'text'").fails(&["Uncaught:\n'text'\n"]);
    eval("let a = ;").fails(&[
        "[eval]:1\nlet a = ;\n        ^\n",
        "SyntaxError: Unexpected token ';'",
    ]);
    eval(
        "setTimeout(() => { throw new Error('late') }); setTimeout(() => console.log('never'), 20)",
    )
    .fails(&["Error: late"]);
}

#[test]
fn unhandled_rejections() {
    eval("Promise.reject(new Error('lost')); setTimeout(() => {}, 1e6)").fails(&["Error: lost"]);
    eval("Promise.reject(3)").fails(&["ERR_UNHANDLED_REJECTION", "\"3\""]);
    eval("const p = Promise.reject(1); queueMicrotask(() => p.catch(() => console.log('caught')))")
        .prints("caught");
    let never = eval("await new Promise(() => {})");
    assert_eq!(never.code, Some(13), "{}", never.err);
}

#[test]
fn limits() {
    let d = Directory::new(&[]);
    let code = "try { const a = []; for (;;) a.push(new Array(100).fill(1)) } catch (e) { console.log(e.message) }";
    d.run(&["--memory-limit", "20m", "-e", code])
        .prints("out of memory");
    // Plain calls, callbacks, and what takes native stack.
    for call in ["1 + f()", "[1].map(f)", "'a'.replace(/a/, f)"] {
        let code = format!(
            "let n = 0; function f() {{ n++; return {call} }} \
             try {{ f() }} catch (e) {{ console.log(e instanceof RangeError ? n : -1) }}"
        );
        let depth = |size| {
            let out = d.run(&["--stack-size", size, "-e", &code]).out;
            out.trim().parse::<i32>().unwrap()
        };
        let (small, large) = (depth("512k"), depth("8m"));
        assert!(small > 100 && large > 4 * small, "{call}: {small}, {large}");
    }
}

#[test]
fn compiled_programs() {
    let d = Directory::new(&[
        (
            "app.js",
            "import * as std from 'qjs:std';\nconsole.log('app', scriptArgs.slice(1), import.meta.main);\nstd.exit(3)",
        ),
        (
            "script.js",
            "function f() {\n  throw new Error('x')\n}\nconsole.log(1); f()",
        ),
    ]);
    assert_eq!(d.run(&["-c", "app.js", "-o", "app"]).code, Some(0));
    let output = std::process::Command::new(d.path("app"))
        .args(["--version", "b"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "app [ '--version', 'b' ] true\n"
    );
    assert_eq!(output.status.code(), Some(3));

    d.run(&["-b", "-c", "script.js", "-o", "script.opbc"])
        .prints("");
    let ran = d.run(&["script.opbc"]);
    assert_eq!(ran.out, "1\n");
    ran.fails(&[
        "script.js:2\n  throw new Error('x')\n        ^\n",
        "at f (script.js:2:9)",
    ]);
    // Without the source there are still positions; stripped twice, none.
    d.run(&["-b", "-s", "-c", "script.js", "-o", "s.opbc"])
        .prints("");
    d.run(&["s.opbc"]).fails(&["at f (script.js:"]);
}

#[test]
fn a_session_without_a_terminal() {
    let d = Directory::new(&[]);
    let mut child = d
        .command(&["-i"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = b"1 + 1\nlet a = [\n1]\n{ a: 1 }\nconst x = await Promise.resolve(7)\nx + _\nthrow new Error('no')\n.exit\nnever";
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    let ran = Ran::new(output, std::path::Path::new("/none"));
    ran.prints("2\nundefined\n{ a: 1 }\nundefined\nNaN\nUncaught Error: no\n    at REPL:1:7");
}
