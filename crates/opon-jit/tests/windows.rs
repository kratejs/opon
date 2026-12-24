//! What the system must be able to do with machine code on the stack: walk
//! through it, and find the program's handler for crashes.
#![cfg(all(windows, target_arch = "x86_64"))]

use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::{Args, Result, Runtime, Value};
use std::cell::RefCell;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlCaptureStackBackTrace(skip: u32, count: u32, to: *mut usize, hash: *mut u32) -> u16;
    fn SetUnhandledExceptionFilter(filter: extern "system" fn(*mut u8) -> i32) -> usize;
    fn SetProcessMitigationPolicy(policy: i32, flags: *const u32, len: usize) -> i32;
    fn VirtualAlloc(at: *mut u8, len: usize, kind: u32, access: u32) -> *mut u8;
    fn VirtualQuery(at: usize, to: *mut Region, len: usize) -> usize;
}

/// `MEMORY_BASIC_INFORMATION`
#[repr(C)]
#[derive(Default)]
struct Region {
    base: usize,
    allocation: usize,
    allocation_access: u32,
    partition: u32,
    size: usize,
    state: u32,
    access: u32,
    kind: u32,
}
fn is_code(address: usize) -> bool {
    const ANY_EXECUTE: u32 = 0xF0;
    let mut region = Region::default();
    // SAFETY: writes to `region`, which is as long as it says.
    unsafe { VirtualQuery(address, &mut region, size_of::<Region>()) };
    region.access & ANY_EXECUTE != 0
}

/// Whether a stack was walked right: up to how this thread was started, which
/// only a walk past all of the machine code gets to, and through nothing but
/// code. Where the system knows nothing it takes any word for a return address,
/// and may get through by luck.
fn is_right(seen: &[usize], here: &[usize]) -> bool {
    seen.len() > here.len() && seen.ends_with(&here[here.len() - 3..]) && !seen.contains(&NO_CODE)
}

thread_local!(static SEEN: RefCell<Vec<Vec<usize>>> = const { RefCell::new(Vec::new()) });

/// Stands for an address that is not one of code. It has to be looked up while
/// the code is still there.
const NO_CODE: usize = 0;

fn callers() -> Vec<usize> {
    let mut frames = [0; 60];
    // SAFETY: there is room for as many as it says.
    let n = unsafe { RtlCaptureStackBackTrace(0, 60, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let known = |&address: &usize| if is_code(address) { address } else { NO_CODE };
    frames[..n as usize].iter().map(known).collect()
}

fn look(_: &mut Runtime, _: &Args) -> Result {
    SEEN.with_borrow_mut(|seen| seen.push(callers()));
    Ok(Value::UNDEFINED)
}
fn crash(_: &mut Runtime, _: &Args) -> Result {
    // SAFETY: none. This is the crash.
    unsafe { std::ptr::without_provenance_mut::<u32>(8).write_volatile(1) };
    Ok(Value::UNDEFINED)
}

/// Runs a script that ends in a call from compiled code, three frames deep.
fn run(name: &str) {
    // SAFETY: the tests are the only ones to change it, each before it reads it.
    unsafe { std::env::set_var("OPON_JIT_HOT", "2") };
    let mut rt = Runtime::new();
    opon_jit::install(&mut rt);
    let realm = rt.new_realm();
    rt.enter(|rt| {
        rt.define_method_fn(realm.global, "look", 0, look, 0);
        rt.define_method_fn(realm.global, "crash", 0, crash, 0);
    });
    let script = format!(
        "function a(x) {{ return x ? {name}() : 0 }}
         function b(x) {{ return [a(x)] }}
         function c(x) {{ return b(x) }}
         for (let i = 0; i < 20; i++) c(0);
         c(1);"
    );
    let done = rt.eval_script(&Source::new("test", script), &ScriptOptions::default());
    assert!(done.is_ok());
}

#[test]
fn stacks_can_be_walked() {
    let here = callers();
    run("look");
    let seen = SEEN.take().pop().expect("it was called");
    assert!(is_right(&seen, &here), "{seen:x?} {here:x?}");
}

/// The same from an interrupt handler that a regular expression calls.
#[test]
fn stacks_can_be_walked_from_patterns() {
    let here = callers();
    // SAFETY: as in `run`, and the value is the same.
    unsafe { std::env::set_var("OPON_JIT_HOT", "2") };
    let mut rt = Runtime::new();
    opon_jit::install(&mut rt);
    rt.new_realm();
    rt.hooks.interrupt = Some(Box::new(|| {
        SEEN.with_borrow_mut(|seen| seen.push(callers()));
        false
    }));
    let script = "const r = /^(?:a+)+$/, s = 'a'.repeat(20) + 'b';
                  for (let i = 0; i < 40; i++) r.test('aab');
                  r.test(s)";
    let done = rt.eval_script(&Source::new("test", script), &ScriptOptions::default());
    assert!(done.is_ok());
    let seen = SEEN.take();
    assert!(seen.len() > 10, "called {} times", seen.len());
    for seen in seen {
        assert!(is_right(&seen, &here), "{seen:x?} {here:x?}");
    }
}

/// Runs one test of this file again, in a process of its own. `None` if it does
/// not end: a crash that finds no handler may be tried again for ever.
fn in_a_process(test: &str, variable: &str, value: &str) -> Option<i32> {
    let mut process = std::process::Command::new(std::env::current_exe().expect("it runs"))
        .args(["--exact", test, "--nocapture"])
        .env(variable, value)
        .spawn()
        .expect("starts");
    for _ in 0..600 {
        if let Some(status) = process.try_wait().expect("a child") {
            return status.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = process.kill();
    None
}

/// Arbitrary Code Guard: no new executable memory, and none can be changed.
/// Returns whether the system enforces it, which Wine does not.
fn forbid_code() -> bool {
    const DYNAMIC_CODE_POLICY: i32 = 2;
    const COMMIT_AND_RESERVE: u32 = 0x3000;
    const EXECUTE_READ: u32 = 0x20;
    // SAFETY: plain calls.
    unsafe {
        SetProcessMitigationPolicy(DYNAMIC_CODE_POLICY, &1, 4);
        VirtualAlloc(std::ptr::null_mut(), 4096, COMMIT_AND_RESERVE, EXECUTE_READ).is_null()
    }
}

/// The interpreter does what cannot be compiled, whether that is everything or
/// what comes after the first few functions.
#[test]
fn code_guard() {
    const NAME: &str = "OPON_TEST_GUARD";
    let Ok(when) = std::env::var(NAME) else {
        for when in ["before", "between"] {
            assert_eq!(in_a_process("code_guard", NAME, when), Some(0), "{when}");
        }
        return;
    };
    let mut enforced = when == "before" && forbid_code();
    // SAFETY: nothing else runs in this process.
    unsafe { std::env::set_var("OPON_JIT_HOT", "2") };
    let mut rt = Runtime::new();
    opon_jit::install(&mut rt);
    rt.new_realm();
    for round in 0..3 {
        let script = format!(
            "function f{round}(x) {{ let s = 0; for (let i = 0; i < x; i++) s += i * {round}; return s }}
             let r{round} = 0;
             for (let i = 0; i < 50; i++) r{round} += f{round}(100) + (globalThis.f0 ? f0(10) : 0);
             r{round}"
        );
        let result = rt.eval_script(&Source::new("test", script), &ScriptOptions::default());
        let sum = result.expect("no error").as_number();
        assert_eq!(sum, 4950.0 * round as f64 * 50.0);
        if when == "between" && round == 0 {
            enforced = forbid_code();
        }
    }
    println!("code guard {when}: the system enforces it: {enforced}");
}

#[test]
fn crash_handlers_are_found() {
    const NAME: &str = "OPON_TEST_CRASH";
    const CODE: i32 = 77;
    if std::env::var_os(NAME).is_none() {
        let code = in_a_process("crash_handlers_are_found", NAME, "1");
        assert_eq!(code, Some(CODE));
        return;
    }
    extern "system" fn handler(_: *mut u8) -> i32 {
        std::process::exit(CODE)
    }
    // SAFETY: a function of the right type.
    unsafe { SetUnhandledExceptionFilter(handler) };
    run("crash");
}
