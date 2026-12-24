//! Runs the runner against this very binary, which misbehaves as the "test"
//! files tell it to.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use opon_test262::frontmatter;
use opon_test262::protocol::{self, Outcome, Request, Response};

fn main() {
    if std::env::args().any(|arg| arg == "--test262-worker") {
        return worker();
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("suite-{}", std::process::id()));
    write_suite(&dir);
    every_outcome(&dir);
    baseline(&dir);
    selection(&dir);
    shell(&dir);
    not_an_engine(&dir);
    fs::remove_dir_all(&dir).unwrap();
    real_suite();
    println!("worker tests passed");
}

// ---- the engine ----

fn worker() {
    let mut served = 0;
    while let Some(text) = protocol::read_frame(&mut io::stdin().lock()).unwrap() {
        let request = Request::decode(&text).unwrap();
        served += 1;
        let source = fs::read_to_string(&request.path).unwrap();
        let act = source.lines().find_map(|l| l.strip_prefix("act: "));
        let mut response = Response {
            outcome: Outcome::Ok,
            error_name: None,
            message: None,
            printed: Vec::new(),
        };
        let mut linger = false;
        match act.unwrap_or("pass") {
            "pass" => {}
            "strict only" if request.strict => {}
            "strict only" => {
                response.outcome = Outcome::Runtime;
                response.error_name = Some("TypeError".to_owned());
                response.message = Some("sloppy".to_owned());
            }
            "syntax" => {
                response.outcome = Outcome::Parse;
                response.error_name = Some("SyntaxError".to_owned());
            }
            "async" => {
                assert!(request.is_async);
                assert!(request.includes[2].ends_with("/harness/doneprintHandle.js"));
                response
                    .printed
                    .push("Test262:AsyncTestComplete".to_owned());
            }
            "chat" => {
                // More than a pipe holds, on both streams.
                eprintln!("{}", "x".repeat(300_000));
                response.printed.push("y".repeat(300_000));
            }
            "abort" => {
                eprintln!("fatal: told to abort");
                std::process::abort();
            }
            "overflow" => {
                println!("{}", recurse(1));
            }
            "panic" => panic!("told to"),
            "exit" => std::process::exit(3),
            "exit when used" if served > 1 => std::process::exit(4),
            "exit when used" => {}
            "exit late" => linger = true,
            "garbage" => print!("hello, world"),
            "hang" => std::thread::sleep(Duration::from_secs(1000)),
            "eat" => {
                let mut food = Vec::new();
                loop {
                    food.push(vec![1u8; 8 << 20]);
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            act => panic!("unknown act {act}"),
        }
        protocol::write_frame(&mut io::stdout().lock(), &response.encode()).unwrap();
        if linger {
            std::process::exit(5);
        }
    }
}

#[allow(unconditional_recursion)]
fn recurse(n: u64) -> u64 {
    std::hint::black_box(recurse(std::hint::black_box(n + 1))) + n
}

// ---- the tests ----

const TESTS: &[(&str, &str, &str)] = &[
    ("a/abort.js", "noStrict", "abort"),
    ("a/async.js", "async, noStrict", "async"),
    ("a/chat.js", "noStrict", "chat"),
    ("a/eat.js", "noStrict", "eat"),
    ("a/exit.js", "noStrict", "exit"),
    ("a/garbage.js", "noStrict", "garbage"),
    ("a/hang.js", "noStrict", "hang"),
    ("a/overflow.js", "noStrict", "overflow"),
    ("a/panic.js", "noStrict", "panic"),
    ("b/late.js", "noStrict", "exit late"),
    ("b/module.js", "module", "pass"),
    ("b/plain.js", "", "pass"),
    ("b/strict.js", "", "strict only"),
    ("b/used.js", "noStrict", "exit when used"),
    ("b/x_FIXTURE.js", "", "hang"),
    ("intl402/x.js", "", "hang"),
];

fn write_suite(dir: &Path) {
    for name in ["assert.js", "sta.js", "doneprintHandle.js"] {
        write(&dir.join("harness").join(name), "");
    }
    for (path, flags, act) in TESTS {
        let source = format!(
            "/*---\nflags: [{flags}]\nfeatures: [{}]\n---*/\nact: {act}\n",
            &path[..1]
        );
        write(&dir.join("test").join(path), &source);
    }
    let negative = "/*---\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nact: syntax\n";
    write(&dir.join("test/b/negative.js"), negative);
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Exit code and stdout.
fn run(dir: &Path, engine: &str, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_opon-test262"))
        .arg("--test262")
        .arg(dir)
        .arg(engine)
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn this_engine() -> String {
    format!("--engine={}", std::env::current_exe().unwrap().display())
}

#[track_caller]
fn assert_has(text: &str, part: &str) {
    assert!(text.contains(part), "no {part:?} in:\n{text}");
}

fn every_outcome(dir: &Path) {
    // One slot, so that the order is known.
    let args = [
        "-j1",
        "--timeout=3",
        "--max-rss=200",
        "--verbose",
        "--clusters",
    ];
    let args: Vec<&str> = args
        .iter()
        .flat_map(|a| match *a {
            "-j1" => vec!["-j", "1"],
            a => vec![a],
        })
        .collect();
    let (code, out, err) = run(dir, &this_engine(), &args);
    assert_eq!(code, 1, "{err}");
    for part in [
        "crash a/abort.js (sloppy)\n    SIGABRT: fatal: told to abort",
        "memory a/eat.js (sloppy)\n    used ",
        "crash a/exit.js (sloppy)\n    exit code 3\n",
        "crash a/garbage.js (sloppy)\n    protocol error: stdout does not hold a frame: \"hello, world",
        "timeout a/hang.js (sloppy)\n    no result after 3 s",
        "crash a/overflow.js (sloppy)\n    SIGABRT: ",
        "has overflowed its stack",
        "crash a/panic.js (sloppy)\n    exit code 101: panicked at ",
        "told to",
        "fail b/strict.js (sloppy)\n    TypeError: sloppy\n",
        "crash b/used.js (sloppy)\n    exit code 4 [only after other tests in the same worker]\n",
        "a  ",
        "8/18 runs pass",
        "1 fail, 7 crash, 1 timeout, 1 memory",
    ] {
        assert_has(&out, part);
    }
    assert!(
        !out.contains("FIXTURE") && !out.contains("intl402"),
        "{out}"
    );
}

fn baseline(dir: &Path) {
    let file = dir.join("baseline");
    let file = file.to_str().unwrap();
    let engine = this_engine();
    let (code, _, _) = run(
        dir,
        &engine,
        &["--save", file, "b/plain", "b/strict", "b/module"],
    );
    assert_eq!(code, 1);
    let saved = fs::read_to_string(file).unwrap();
    assert_eq!(
        saved,
        "pass\tmodule\tb/module.js\npass\tsloppy\tb/plain.js\npass\tstrict\tb/plain.js\n\
         fail\tsloppy\tb/strict.js\npass\tstrict\tb/strict.js\n"
    );
    let (code, out, _) = run(dir, &engine, &["--baseline", file, "b/plain", "b/strict"]);
    assert_eq!(code, 0, "a known failure is no regression: {out}");
    let better = saved.replace("fail", "pass").replacen("pass", "fail", 1);
    fs::write(file, better).unwrap();
    let (code, out, _) = run(dir, &engine, &["--baseline", file, "b/strict", "b/module"]);
    assert_eq!(code, 1);
    assert_has(&out, "1 newly passing\n  + b/module.js (module)");
    assert_has(
        &out,
        "1 newly failing\n  - b/strict.js (sloppy)\n      fail: TypeError: sloppy",
    );
}

fn selection(dir: &Path) {
    let engine = this_engine();
    let (code, out, _) = run(dir, &engine, &["b/m*", "b/plain.js"]);
    assert_eq!(code, 0);
    assert_has(&out, "3/3 runs pass (100.00%)");
    let (_, out, _) = run(
        dir,
        &engine,
        &["--features=b", "--skip-features=a", "a/async", "b/plain"],
    );
    assert_has(&out, "1 tests, 1 skipped");
    let (code, _, err) = run(dir, &engine, &["nowhere"]);
    assert_eq!(code, 2);
    assert_has(&err, "no test matches 'nowhere'");
    let (code, out, _) = run(dir, &engine, &["--repeat-one", "b/strict"]);
    assert_eq!(code, 1);
    assert_has(
        &out,
        "//////// strict mode\n\"use strict\";\n//////// harness/assert.js\n",
    );
    assert_has(&out, "fail: TypeError: sloppy");
}

fn shell(dir: &Path) {
    let script = dir.join("shell.sh");
    // Knows the test by its source, as an engine would.
    let text = "case $(cat \"$1\") in\n\
         *'act: async'*) echo Test262:AsyncTestComplete;;\n\
         *'act: syntax'*) echo 'x.js:1: SyntaxError: no' >&2; exit 1;;\n\
         *'act: abort'*) kill -ABRT $$;;\n\
         *'act: hang'*) sleep 100;;\n\
         *'act: strict'*) grep -q 'use strict' \"$1\" || { echo 'TypeError: sloppy' >&2; exit 1; };;\n\
         esac\n";
    write(&script, text);
    let shell = format!("--shell=sh '{}'", script.display());
    let scratch = dir.join("scratch");
    let scratch_arg = format!("--scratch={}", scratch.display());
    let args = [
        &scratch_arg,
        "--timeout=1",
        "--verbose",
        "a/a*",
        "a/hang",
        "b/negative",
        "b/plain",
        "b/strict",
        "b/module",
    ];
    let (code, out, err) = run(dir, &shell, &args);
    assert_eq!(code, 1, "{err}");
    assert_has(&out, "crash a/abort.js (sloppy)\n    SIGABRT\n");
    assert_has(&out, "timeout a/hang.js");
    assert_has(&out, "fail b/strict.js (sloppy)\n    TypeError: sloppy\n");
    assert_has(&out, "7/10 runs pass");
    assert_eq!(
        fs::read_dir(scratch).unwrap().count(),
        0,
        "scratch files are removed"
    );
}

fn not_an_engine(dir: &Path) {
    let (code, _, err) = run(dir, "--engine=false", &[]);
    assert_eq!(code, 2);
    assert_has(&err, "did not answer a first request: crash: exit code 1");
    let (code, _, err) = run(dir, "--engine=/nonexistent", &[]);
    assert_eq!(code, 2);
    assert_has(&err, "cannot run the engine");
}

/// Parses the metadata of all of test262, if there is a checkout.
fn real_suite() {
    let Some(root) = std::env::var_os("TEST262_DIR").map(PathBuf::from) else {
        println!("TEST262_DIR is not set: not checking the real metadata");
        return;
    };
    let mut dirs = vec![root.join("test")];
    let (mut tests, mut negative, mut asynchronous, mut features) = (0, 0, 0, 0);
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() {
                dirs.push(path);
            } else if name.ends_with(".js") && !name.contains("_FIXTURE") {
                let source = fs::read_to_string(&path).unwrap();
                let meta = frontmatter::parse(&source)
                    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                assert!(!meta.description.is_empty(), "{}", path.display());
                for include in &meta.includes {
                    assert!(root.join("harness").join(include).is_file(), "{include}");
                }
                tests += 1;
                negative += usize::from(meta.negative.is_some());
                asynchronous += usize::from(meta.flags.is_async);
                features += meta.features.len();
            }
        }
    }
    println!("{tests} tests: {negative} negative, {asynchronous} async, {features} feature tags");
}
