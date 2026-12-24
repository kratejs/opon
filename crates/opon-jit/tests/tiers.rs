//! Every program in `tests/js` must print the same in all tiers as in the
//! interpreter: at several thresholds, with guesses given up early or late, and
//! with the frame checked at every exit. Builds with debug assertions also
//! collect garbage all the time, once in the tiers and once in the interpreter.
//!
//! `cargo test -p opon-jit --test tiers -- calls gens` runs some of them, and
//! `JOBS=3` three at a time.
//! `RUNNER=qemu-aarch64` starts each program with that, for tests of another
//! processor.
//! Each run is a process of its own, as the settings come from the environment.

#[path = "../examples/support/files.rs"]
mod run;

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(120);

/// Baseline and optimizer thresholds, exits per guess, whether to verify, and
/// allocations per collection.
const MODES: [[&str; 5]; 6] = [
    ["1", "1", "1", "1", "0"],
    ["1", "2", "2", "0", "0"],
    ["1", "7", "1", "0", "0"],
    ["3", "30", "3", "1", "0"],
    ["50", "100", "20", "0", "0"],
    ["1", "3", "2", "0", "7"],
];
/// The same thresholds and exits with a collection after so many bytes. Unlike
/// constant collection, that leaves machine code the free cells that it takes by
/// itself, and those lie between live ones.
const OFTEN: [[&str; 4]; 2] = [["1", "3", "2", "20000"], ["20", "60", "20", "50000"]];
/// Address space for machine code that these programs get besides: none, as from
/// a system that refuses it, and less than they need.
const LITTLE_MEMORY: [(&str, &str); 4] = [
    ("calls", "0"),
    ("callbacks", "0"),
    ("gens", "0"),
    ("much_code", "1048576"),
];
/// Too slow when every few allocations collect.
const NO_STRESS: [&str; 9] = [
    "calls",
    "deep",
    "each",
    "gens_deep",
    "neighbours",
    "numbers",
    "regexps_many",
    "sparse",
    "tail",
];

/// What a program prints, with how it ended.
fn output(file: &str, env: &[(&str, &str)]) -> String {
    let this = std::env::current_exe().expect("it runs");
    let mut command = match std::env::var_os("RUNNER") {
        Some(runner) => {
            let mut command = Command::new(runner);
            command.arg(this);
            command
        }
        None => Command::new(this),
    };
    command.arg("--run").arg(file).stdin(Stdio::null());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    for (name, _) in std::env::vars().filter(|v| v.0.starts_with("OPON_")) {
        command.env_remove(name);
    }
    let mut child = command.envs(env.iter().copied()).spawn().expect("starts");
    // Read while it runs, or a full pipe would stop it.
    let mut pipes: [Box<dyn std::io::Read + Send>; 2] = [
        Box::new(child.stdout.take().expect("piped")),
        Box::new(child.stderr.take().expect("piped")),
    ];
    std::thread::scope(|scope| {
        let readers = pipes.each_mut().map(|pipe| {
            scope.spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                String::from_utf8_lossy(&bytes).into_owned()
            })
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait().expect("a child") {
                Some(status) => break status.to_string(),
                None if start.elapsed() > LIMIT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break "took too long".to_string();
                }
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        let [out, err] = readers.map(|r| r.join().expect("reads"));
        format!("{out}{err}{status}")
    })
}

/// `ExitStatus` is worded differently on Windows.
fn is_success(output: &str) -> bool {
    output.ends_with("exit status: 0") || output.ends_with("exit code: 0")
}

/// The first line that differs.
fn difference(want: &str, got: &str) -> String {
    let (mut want, mut got) = (want.lines(), got.lines());
    loop {
        match (want.next(), got.next()) {
            (a, b) if a == b && a.is_some() => {}
            (a, b) => return format!("  want {a:?}\n  got  {b:?}"),
        }
    }
}

fn check(name: &str, file: &str) -> Vec<String> {
    let want = output(file, &[("OPON_JIT", "0")]);
    // Two failures would compare equal.
    if !is_success(&want) || want.lines().count() < 2 {
        return vec![format!("{name}: the interpreter fails:\n{want}")];
    }
    let mut failures = Vec::new();
    // Some of what the interpreter does, it does only without a compiler. And
    // these builds can leave every function to be compiled when it is called.
    if cfg!(debug_assertions) {
        let stressed = !NO_STRESS.contains(&name);
        let modes = [("OPON_LATE", "1", true), ("OPON_GC_STRESS", "7", stressed)];
        for &(mode, value, _) in modes.iter().filter(|m| m.2) {
            let got = output(file, &[("OPON_JIT", "0"), (mode, value)]);
            if got != want {
                let difference = difference(&want, &got);
                failures.push(format!("{name} OPON_JIT=0 {mode}={value}\n{difference}"));
            }
        }
    }
    for [hot, opt, exits, verify, stress] in MODES {
        if stress != "0" && (!cfg!(debug_assertions) || NO_STRESS.contains(&name)) {
            continue;
        }
        let env = [
            ("OPON_JIT_HOT", hot),
            ("OPON_JIT_OPT_HOT", opt),
            ("OPON_JIT_EXITS", exits),
            ("OPON_JIT_VERIFY", verify),
            ("OPON_GC_STRESS", stress),
        ];
        let got = output(file, if stress == "0" { &env[..4] } else { &env });
        if got != want {
            let settings: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
            let difference = difference(&want, &got);
            failures.push(format!("{name} {}\n{difference}", settings.join(" ")));
        }
    }
    for (k, [hot, opt, exits, bytes]) in OFTEN.iter().enumerate() {
        if !cfg!(debug_assertions) || k == 0 && NO_STRESS.contains(&name) {
            continue;
        }
        let env = [
            ("OPON_JIT_HOT", *hot),
            ("OPON_JIT_OPT_HOT", *opt),
            ("OPON_JIT_EXITS", *exits),
            ("OPON_GC_BYTES", *bytes),
        ];
        let got = output(file, &env);
        if got != want {
            let difference = difference(&want, &got);
            failures.push(format!(
                "{name} OPON_GC_BYTES={bytes}, optimized after {opt}\n{difference}"
            ));
        }
    }
    for (_, memory) in LITTLE_MEMORY.iter().filter(|m| m.0 == name) {
        let env = [
            ("OPON_JIT_MEMORY", *memory),
            ("OPON_JIT_HOT", "1"),
            ("OPON_JIT_OPT_HOT", "1"),
        ];
        let got = output(file, &env);
        if got != want {
            let difference = difference(&want, &got);
            failures.push(format!("{name} OPON_JIT_MEMORY={memory}\n{difference}"));
        }
    }
    failures
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--run") {
        return run::run_files(&args[1..]);
    }
    let names: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js");
    let mut programs: Vec<(String, String)> = std::fs::read_dir(directory)
        .expect("the programs")
        .map(|entry| entry.expect("readable").path())
        .map(|path| {
            let name = path.file_stem().expect("a name").to_string_lossy();
            (name.into_owned(), path.to_string_lossy().into_owned())
        })
        .filter(|p| names.is_empty() || names.contains(&&p.0))
        .collect();
    programs.sort();
    assert!(!programs.is_empty(), "no such program");
    let next = AtomicUsize::new(0);
    let failures: Vec<String> = std::thread::scope(|scope| {
        let work = || {
            let mut failures = Vec::new();
            while let Some((name, file)) = programs.get(next.fetch_add(1, Ordering::Relaxed)) {
                failures.extend(check(name, file));
            }
            failures
        };
        // Processes at a time.
        let jobs = std::env::var("JOBS").ok().and_then(|n| n.parse().ok());
        let jobs: Vec<_> = (0..jobs.unwrap_or(2)).map(|_| scope.spawn(work)).collect();
        let results = jobs.into_iter().flat_map(|j| j.join().expect("no panic"));
        results.collect()
    });
    failures.iter().for_each(|f| println!("{f}"));
    println!("{} programs, {} failures", programs.len(), failures.len());
    std::process::exit(!failures.is_empty() as i32);
}
