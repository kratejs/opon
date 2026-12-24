//! Where the time goes between starting a runtime and running a script:
//! `cargo run --profile perf -p opon-std --example startup`.
//!
//! The first round is what a new process sees; the best of many shows the
//! work alone, without page faults and cold caches.

use opon_vm::Runtime;
use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use std::time::Instant;

const PHASES: [&str; 6] = [
    "Runtime::new",
    "new_realm",
    "install",
    "empty script",
    "console.log",
    "drop",
];

/// Pages the process has touched for the first time.
fn faults() -> i64 {
    // SAFETY: all zeros is a valid value, which the call fills in.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage.ru_minflt
    }
}

/// Microseconds and page faults of each phase.
fn round() -> [(f64, i64); 6] {
    let mut times = [(0.0, 0); 6];
    let mut last = (Instant::now(), faults());
    let mut phase = 0;
    let mut done = || {
        let now = (Instant::now(), faults());
        times[phase] = ((now.0 - last.0).as_secs_f64() * 1e6, now.1 - last.1);
        phase += 1;
        last = now;
    };
    let mut rt = Runtime::new();
    done();
    rt.new_realm();
    done();
    opon_std::install(&mut rt, &opon_std::Options::default());
    done();
    let options = ScriptOptions::default();
    rt.eval_script(&Source::new("a.js", ""), &options).unwrap();
    opon_std::run_event_loop(&mut rt).unwrap();
    done();
    // Makes `console`, and formats without printing.
    rt.eval_script(&Source::new("b.js", "console.table; `${1.5}`"), &options)
        .unwrap();
    done();
    drop(rt);
    done();
    times
}

fn main() {
    let first = round();
    let mut best = first.map(|t| t.0);
    for _ in 0..200 {
        for (best, time) in best.iter_mut().zip(round()) {
            *best = best.min(time.0);
        }
    }
    println!(
        "{:14} {:>9} {:>7} {:>9}",
        "", "first us", "faults", "best us"
    );
    for ((name, first), best) in PHASES.iter().zip(first).zip(best) {
        println!("{name:14} {:9.1} {:7} {best:9.1}", first.0, first.1);
    }
}
