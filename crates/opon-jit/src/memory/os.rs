//! What `memory` needs of each system.
//!
//! | | while written | executable | also |
//! |---|---|---|---|
//! | Linux and other Unix | `mprotect` | `mprotect` | |
//! | macOS, Intel | `mprotect` | `mprotect` | `MAP_JIT` |
//! | macOS, Apple silicon | for the writing thread | for all others | `MAP_JIT` |
//! | Windows | `VirtualProtect` | `VirtualProtect` | unwinding |
//!
//! ARM64 processors must be told of new code: `flush`. A thread that was
//! running when another one wrote code needs an `isb` before it runs that.

/// Why code was not written.
#[cfg_attr(all(target_os = "macos", target_arch = "aarch64"), expect(dead_code))]
pub enum Failure {
    /// All is as it was before.
    Unchanged,
    /// The pages cannot be executed any more.
    NotExecutable,
}

/// Whether `Unwinding` does anything.
pub const UNWINDS: bool = cfg!(windows);

pub use system::*;

/// Makes the processor see new code.
///
/// # Safety
/// The bytes are mapped.
#[cfg(all(target_arch = "aarch64", not(any(target_os = "macos", windows))))]
unsafe fn flush(start: *const u8, len: usize) {
    let (start, end) = (start as usize, start as usize + len);
    let sizes: usize;
    // SAFETY: cache maintenance that programs may do; it changes no data.
    unsafe {
        use std::arch::asm;
        asm!("mrs {}, ctr_el0", out(reg) sizes, options(nomem, nostack, preserves_flags));
        let data = 4 << (sizes >> 16 & 15);
        for line in (start & !(data - 1)..end).step_by(data) {
            asm!("dc cvau, {}", in(reg) line, options(nostack, preserves_flags));
        }
        asm!("dsb ish", options(nostack, preserves_flags));
        let instructions = 4 << (sizes & 15);
        for line in (start & !(instructions - 1)..end).step_by(instructions) {
            asm!("ic ivau, {}", in(reg) line, options(nostack, preserves_flags));
        }
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}
#[cfg(all(unix, not(target_arch = "aarch64")))]
unsafe fn flush(_: *const u8, _: usize) {}

/// The whole pages that some bytes are in, as address and length.
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn pages(start: *mut u8, len: usize, page: usize) -> (*mut u8, usize) {
    let offset = start as usize % page;
    (
        start.wrapping_sub(offset),
        (offset + len).next_multiple_of(page),
    )
}

#[cfg(unix)]
mod system {
    use super::*;
    use libc::{MAP_ANONYMOUS, MAP_PRIVATE, PROT_EXEC, PROT_READ, PROT_WRITE};

    /// Chunks have their memory from the start.
    pub const STEP: usize = usize::MAX / 2 + 1;
    pub unsafe fn commit(_: *mut u8, _: usize) -> bool {
        true
    }

    /// Only Windows has to know: debuggers elsewhere follow what they can.
    pub struct Unwinding;
    impl Unwinding {
        pub unsafe fn new(_: *mut u8, _: usize, _: usize) -> Option<Unwinding> {
            None
        }
    }

    const APPLE_SILICON: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    #[cfg(target_os = "macos")]
    const FLAGS: i32 = MAP_PRIVATE | MAP_ANONYMOUS | libc::MAP_JIT;
    #[cfg(not(target_os = "macos"))]
    const FLAGS: i32 = MAP_PRIVATE | MAP_ANONYMOUS;

    pub fn reserve(len: usize) -> Option<*mut u8> {
        // On Apple silicon the processor sees to it that no thread can do both.
        let access = match APPLE_SILICON {
            true => PROT_READ | PROT_EXEC | PROT_WRITE,
            false => PROT_READ | PROT_EXEC,
        };
        // SAFETY: a fresh anonymous mapping.
        let base = unsafe { libc::mmap(std::ptr::null_mut(), len, access, FLAGS, -1, 0) };
        (base != libc::MAP_FAILED).then_some(base.cast())
    }
    /// # Safety
    /// From `reserve`, and not used any more.
    pub unsafe fn release(base: *mut u8, len: usize) {
        // SAFETY: by the contract.
        unsafe { libc::munmap(base.cast(), len) };
    }

    /// Copies code to where it runs. Only the thread that runs a runtime runs
    /// its code, and it is here.
    ///
    /// # Safety
    /// The place is in a chunk and not used.
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    pub unsafe fn write(ptr: *mut u8, code: &[u8]) -> Result<(), Failure> {
        // SAFETY: a plain call.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let (first, len) = pages(ptr, code.len(), page);
        let protect = |access| {
            // SAFETY: the pages belong to one of our mappings, and none of the
            // code in them runs before they are executable again.
            unsafe { libc::mprotect(first.cast(), len, PROT_READ | access) == 0 }
        };
        if !protect(PROT_WRITE) {
            // Some of the pages may have changed.
            return Err(match protect(PROT_EXEC) {
                true => Failure::Unchanged,
                false => Failure::NotExecutable,
            });
        }
        // SAFETY: writable now.
        unsafe { ptr.copy_from_nonoverlapping(code.as_ptr(), code.len()) };
        if !protect(PROT_EXEC) {
            return Err(Failure::NotExecutable);
        }
        // SAFETY: mapped.
        unsafe { flush(ptr, code.len()) };
        Ok(())
    }

    /// As above. The switch is for all memory with `MAP_JIT` and this thread
    /// alone, which can run none of it meanwhile.
    ///
    /// # Safety
    /// The place is in a chunk and not used.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub unsafe fn write(ptr: *mut u8, code: &[u8]) -> Result<(), Failure> {
        unsafe extern "C" {
            fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
        }
        // SAFETY: writable between the two switches.
        unsafe {
            libc::pthread_jit_write_protect_np(0);
            ptr.copy_from_nonoverlapping(code.as_ptr(), code.len());
            libc::pthread_jit_write_protect_np(1);
            sys_icache_invalidate(ptr.cast(), code.len());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(at: *mut u8, len: usize, kind: u32, access: u32) -> *mut u8;
        fn VirtualFree(at: *mut u8, len: usize, kind: u32) -> i32;
        fn VirtualProtect(at: *mut u8, len: usize, access: u32, old: *mut u32) -> i32;
        fn FlushInstructionCache(process: *mut c_void, at: *const u8, len: usize) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessMitigationPolicy(
            process: *mut c_void,
            policy: i32,
            to: *mut u32,
            len: usize,
        ) -> i32;
        fn RtlAddFunctionTable(table: *const Function, count: u32, base: u64) -> u8;
        fn RtlDeleteFunctionTable(table: *const Function) -> u8;
    }
    const COMMIT: u32 = 0x1000;
    const RESERVE: u32 = 0x2000;
    const RELEASE: u32 = 0x8000;
    const NO_ACCESS: u32 = 0x01;
    const READ_WRITE: u32 = 0x04;
    const EXECUTE_READ: u32 = 0x20;
    /// On all processors that Windows runs on.
    const PAGE: usize = 4096;

    /// Memory counts towards the system's limit when it is committed, so that
    /// is done in steps.
    pub const STEP: usize = 64 << 10;

    pub fn reserve(len: usize) -> Option<*mut u8> {
        // SAFETY: new addresses of the system's choice.
        let base = unsafe { VirtualAlloc(std::ptr::null_mut(), len, RESERVE, NO_ACCESS) };
        (!base.is_null()).then_some(base)
    }
    /// # Safety
    /// Whole pages in what `reserve` gave.
    pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
        // SAFETY: by the contract.
        !unsafe { VirtualAlloc(at, len, COMMIT, EXECUTE_READ) }.is_null()
    }
    /// # Safety
    /// From `reserve`, and not used any more.
    pub unsafe fn release(base: *mut u8, _: usize) {
        // SAFETY: by the contract. A length of zero means all of it.
        unsafe { VirtualFree(base, 0, RELEASE) };
    }

    /// Whether the process may not make anything executable any more (Arbitrary
    /// Code Guard), which can begin at any time.
    fn is_forbidden() -> bool {
        const DYNAMIC_CODE_POLICY: i32 = 2;
        const PROHIBIT_DYNAMIC_CODE: u32 = 1;
        let mut flags = 0;
        // SAFETY: writes to `flags`, which is as long as it says.
        let known = unsafe {
            GetProcessMitigationPolicy(GetCurrentProcess(), DYNAMIC_CODE_POLICY, &mut flags, 4)
        };
        known != 0 && flags & PROHIBIT_DYNAMIC_CODE != 0
    }

    /// Copies code to where it runs. Only the thread that runs a runtime runs
    /// its code, and it is here.
    ///
    /// # Safety
    /// The place is in a chunk, committed and not used.
    pub unsafe fn write(ptr: *mut u8, code: &[u8]) -> Result<(), Failure> {
        let (first, len) = pages(ptr, code.len(), PAGE);
        let protect = |access| {
            let mut old = 0;
            // SAFETY: the pages belong to one of our chunks, and none of the
            // code in them runs before they are executable again.
            unsafe { VirtualProtect(first, len, access, &mut old) != 0 }
        };
        // The guard lets pages with code become writable, but then they are not
        // executable again, with all the code that is there already.
        if is_forbidden() {
            return Err(Failure::Unchanged);
        }
        // All of the pages change, or none.
        if !protect(READ_WRITE) {
            return Err(Failure::Unchanged);
        }
        // SAFETY: writable now.
        unsafe { ptr.copy_from_nonoverlapping(code.as_ptr(), code.len()) };
        if !protect(EXECUTE_READ) {
            return Err(Failure::NotExecutable);
        }
        // SAFETY: committed. Nothing but emulators need this on x86-64.
        unsafe { FlushInstructionCache(GetCurrentProcess(), ptr, code.len()) };
        Ok(())
    }

    /// `RUNTIME_FUNCTION`
    #[repr(C)]
    struct Function {
        start: u32,
        /// ARM64 has the length in the unwind information.
        #[cfg(target_arch = "x86_64")]
        end: u32,
        unwind_info: u32,
    }

    /// Tells the system that a chunk is one function whose frame can be left
    /// from anywhere in it. Without that, a crash in something called from
    /// machine code never gets to the program's crash handler, and debuggers
    /// show no callers. Panics do not need it: helpers do not let them out.
    pub struct Unwinding(Box<Function>);
    impl Unwinding {
        /// # Safety
        /// The unwind information is at `base`, and code from `start` to `len`.
        pub unsafe fn new(base: *mut u8, start: usize, len: usize) -> Option<Unwinding> {
            #[cfg(not(target_arch = "x86_64"))]
            let _ = len;
            let function = Box::new(Function {
                start: start as u32,
                #[cfg(target_arch = "x86_64")]
                end: len as u32,
                unwind_info: 0,
            });
            // SAFETY: the table stays where it is until it is taken back.
            let added = unsafe { RtlAddFunctionTable(&*function, 1, base as u64) } != 0;
            added.then_some(Unwinding(function))
        }
    }
    impl Drop for Unwinding {
        fn drop(&mut self) {
            // SAFETY: added by `new`.
            unsafe { RtlDeleteFunctionTable(&*self.0) };
        }
    }
}
