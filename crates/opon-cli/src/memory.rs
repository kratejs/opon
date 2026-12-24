//! `--trace`: every allocation of the process, on standard output.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

/// The system's allocator, which can also say what it does.
pub struct Tracing;

static IS_ON: AtomicBool = AtomicBool::new(false);

pub fn trace() {
    IS_ON.store(true, Ordering::Relaxed);
}

/// Writes a line without allocating.
#[cold]
fn report(arguments: std::fmt::Arguments) {
    let mut buffer = [0u8; 96];
    let mut rest = &mut buffer[..];
    let _ = rest.write_fmt(arguments);
    let left = rest.len();
    let line = &buffer[..buffer.len() - left];
    // SAFETY: a valid slice.
    unsafe { libc::write(1, line.as_ptr().cast(), line.len()) };
}

// SAFETY: passes everything on to the system's allocator.
unsafe impl GlobalAlloc for Tracing {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: by the caller's contract, here and below.
        let ptr = unsafe { System.alloc(layout) };
        if IS_ON.load(Ordering::Relaxed) {
            report(format_args!("A {} -> {ptr:p}\n", layout.size()));
        }
        ptr
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as above.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if IS_ON.load(Ordering::Relaxed) {
            report(format_args!("C {} -> {ptr:p}\n", layout.size()));
        }
        ptr
    }
    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if IS_ON.load(Ordering::Relaxed) {
            report(format_args!("F {ptr:p}\n"));
        }
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) };
    }
    #[inline]
    unsafe fn realloc(&self, old: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: as above.
        let ptr = unsafe { System.realloc(old, layout, size) };
        if IS_ON.load(Ordering::Relaxed) {
            report(format_args!("R {size} {old:p} -> {ptr:p}\n"));
        }
        ptr
    }
}

/// `--dump`
pub fn dump(rt: &mut opon_vm::Runtime) {
    let before = rt.memory_used();
    rt.enter(|rt| rt.collect());
    // SAFETY: all zeros is a valid value, which the call fills in.
    let peak = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage.ru_maxrss
    };
    println!("\nOpon memory usage");
    println!("  heap in use        {before:>12} bytes");
    println!("  heap reachable     {:>12} bytes", rt.memory_used());
    println!("  process, at most   {peak:>12} kilobytes");
}
