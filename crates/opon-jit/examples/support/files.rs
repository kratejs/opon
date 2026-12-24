//! Runs script files on the engine and its JIT alone, for the JIT's tests and
//! measurements: `run FILE...`. Scripts share one global object, with `print`
//! and a `performance.now()` that counts this thread's processor time, as other
//! work on the machine does not slow that down. See `opon_jit::install` and
//! `opt::Config` for the environment variables that choose tiers.

use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::{Args, Result, Runtime, Value};
use std::io::Write;

fn print(rt: &mut Runtime, args: &Args) -> Result {
    let mut line = String::new();
    for (i, &value) in args.list.iter().enumerate() {
        if i > 0 {
            line.push(' ');
        }
        line.push_str(&rt.to_string(value)?.to_rust_string());
    }
    // The reader may be gone, which is no concern of the script.
    let _ = writeln!(std::io::stdout(), "{line}");
    Ok(Value::UNDEFINED)
}

/// Milliseconds.
#[cfg(not(unix))]
fn now(_: &mut Runtime, _: &Args) -> Result {
    static START: std::sync::LazyLock<std::time::Instant> =
        std::sync::LazyLock::new(std::time::Instant::now);
    Ok(Value::number(START.elapsed().as_secs_f64() * 1e3))
}
/// Milliseconds.
#[cfg(unix)]
fn now(_: &mut Runtime, _: &Args) -> Result {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes to `time` only.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    Ok(Value::number(
        time.tv_sec as f64 * 1e3 + time.tv_nsec as f64 / 1e6,
    ))
}

/// `newRealm()`: the global object of another realm, which lives as long as
/// something refers to it.
fn new_realm(rt: &mut Runtime, _: &Args) -> Result {
    let realm = rt.new_realm();
    rt.release_realm(realm);
    Ok(realm.global.into())
}

fn run(rt: &mut Runtime, file: &str) -> Result<()> {
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{file}: {e}"));
    rt.eval_script(&Source::new(file, text), &ScriptOptions::default())?;
    rt.enter(|rt| rt.run_jobs())
}

/// The main thread has 1 MB of stack on Windows, but what limits the engine
/// alone is a number: 1 MB, too. `opon` looks at the real size.
#[cfg(windows)]
pub fn run_files(files: &[String]) {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(8 << 20);
        let run = thread.spawn_scoped(scope, || run_here(files));
        run.expect("starts").join().expect("no panic");
    });
}
#[cfg(not(windows))]
pub fn run_files(files: &[String]) {
    run_here(files);
}

fn run_here(files: &[String]) {
    let mut rt = Runtime::new();
    opon_jit::install(&mut rt);
    let realm = rt.new_realm();
    rt.enter(|rt| {
        rt.define_method_fn(realm.global, "print", 1, print, 0);
        rt.define_method_fn(realm.global, "newRealm", 0, new_realm, 0);
        let performance = rt.new_object();
        rt.define_method_fn(performance, "now", 0, now, 0);
        let hidden = opon_vm::shape::attr::HIDDEN;
        rt.define_builtin(realm.global, "performance", performance.into(), hidden);
    });
    for file in files {
        if run(&mut rt, file).is_err() {
            rt.enter(|rt| {
                let error = rt.take_exception();
                let text = rt.to_string(error).map(|s| s.to_rust_string());
                eprintln!("uncaught {}", text.unwrap_or_default());
            });
            std::process::exit(1);
        }
    }
}
