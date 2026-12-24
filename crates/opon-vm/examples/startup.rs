//! Times what an embedder pays before any of its own code runs.

use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::{Runtime, Value};
use std::time::Instant;

fn best(name: &str, rounds: usize, per: usize, mut f: impl FnMut()) {
    let mut best = f64::MAX;
    for _ in 0..rounds {
        let start = Instant::now();
        (0..per).for_each(|_| f());
        best = best.min(start.elapsed().as_secs_f64() / per as f64);
    }
    println!("{name:<34} {:>9.2} us", best * 1e6);
}

/// Page faults of this process so far.
fn faults() -> i64 {
    let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
    // SAFETY: fills in the structure.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    usage.ru_minflt
}

fn main() {
    for _ in 0..2 {
        let (a, start) = (faults(), Instant::now());
        let mut rt = Runtime::new();
        let (b, made) = (faults(), start.elapsed());
        rt.new_realm();
        let (c, realm) = (faults(), start.elapsed() - made);
        let used = rt.memory_used();
        rt.new_realm();
        let second = start.elapsed() - made - realm;
        println!(
            "runtime {made:?} {} faults; realm {realm:?} {} faults, {} KB; another {second:?} {} faults",
            b - a,
            c - b,
            used / 1024,
            faults() - c
        );
    }
    best("runtime", 200, 1, || drop(Runtime::new()));
    best("runtime and realm", 200, 1, || {
        let mut rt = Runtime::new();
        rt.new_realm();
    });
    let mut rt = Runtime::new();
    rt.new_realm();
    best("second realm", 200, 1, || {
        let realm = rt.new_realm();
        rt.drop_realm(realm);
    });
    let options = ScriptOptions::default();
    for text in ["1 + 1", "(function (a, b) { return a + b; })(1, 2)"] {
        let source = Source::new("bench", text);
        best(text, 200, 200, || {
            rt.eval_script(&source, &options).unwrap();
        });
        best("  of which compiling", 200, 200, || {
            rt.enter(|rt| rt.compile_script(&source, &options).map(drop).unwrap());
        });
        best("  of which parsing", 200, 200, || {
            let mut names = opon_syntax::names::Names::new();
            opon_syntax::parse(text, &mut names, &Default::default()).unwrap();
        });
        best("  of which the name table", 200, 200, || {
            drop(opon_syntax::names::Names::new())
        });
    }
    let realm = rt.realm;
    rt.enter(|rt| {
        let f = rt.get_str(realm.global, "isNaN").unwrap();
        best("call of a native function", 200, 1000, || {
            rt.call(f, Value::UNDEFINED, &[Value::int(1)]).unwrap();
        });
    });
}
