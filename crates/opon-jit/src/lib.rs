//! Machine code for hot functions. See `opon_vm::native` for the contract.
//!
//! There are two tiers: the baseline tier compiles every function, one template
//! per instruction, and the optimizer in `opt` the hot ones. They exist for
//! x86-64 and ARM64 on Unix and Windows, but not for iOS and the like, which give
//! programs no executable memory; elsewhere [`install`] does nothing and the
//! interpreter runs everything.

// What code is made for. Each has the same names in `machine`, and nothing
// outside of it, `memory` and `opt::emit` knows which it is.
#[cfg(any(target_arch = "aarch64", test))]
mod a64;
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
mod asm;
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
mod baseline;
#[cfg(target_arch = "aarch64")]
#[allow(unused_imports)]
use a64 as machine;
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
use baseline as machine;

#[cfg(any(
    all(target_arch = "x86_64", any(unix, windows)),
    all(
        target_arch = "aarch64",
        any(
            windows,
            all(unix, any(target_os = "macos", not(target_vendor = "apple")))
        )
    )
))]
mod clock;
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
mod generators;
#[cfg(any(
    all(target_arch = "x86_64", any(unix, windows)),
    all(
        target_arch = "aarch64",
        any(
            windows,
            all(unix, any(target_os = "macos", not(target_vendor = "apple")))
        )
    )
))]
mod memory;
#[cfg(any(
    all(target_arch = "x86_64", any(unix, windows)),
    all(
        target_arch = "aarch64",
        any(
            windows,
            all(unix, any(target_os = "macos", not(target_vendor = "apple")))
        )
    )
))]
mod opt;
#[cfg(any(
    all(target_arch = "x86_64", any(unix, windows)),
    all(
        target_arch = "aarch64",
        any(
            windows,
            all(unix, any(target_os = "macos", not(target_vendor = "apple")))
        )
    )
))]
mod regexp;
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
mod stubs;
#[cfg(any(
    all(target_arch = "x86_64", any(unix, windows)),
    all(
        target_arch = "aarch64",
        any(
            windows,
            all(unix, any(target_os = "macos", not(target_vendor = "apple")))
        )
    )
))]
mod tiers;
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
mod unwind;

/// The compiler for regular expressions on its own, for tests.
#[doc(hidden)]
#[cfg(any(
    all(target_arch = "x86_64", any(unix, windows)),
    all(
        target_arch = "aarch64",
        any(
            windows,
            all(unix, any(target_os = "macos", not(target_vendor = "apple")))
        )
    )
))]
pub fn regexp_compiler() -> Option<impl opon_regexp::native::Compiler> {
    regexp::Native::new()
}

/// Turns the JIT on for a runtime. In the environment, `OPON_JIT=0` keeps it
/// off, and `OPON_JIT_HOT=n` compiles after `n` calls and backward jumps: 1
/// makes any program a test of the JIT.
pub fn install(rt: &mut opon_vm::Runtime) {
    if std::env::var("OPON_JIT").is_ok_and(|v| v == "0") {
        return;
    }
    if let Some(hot) = std::env::var("OPON_JIT_HOT")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        rt.set_jit_threshold(hot);
    }
    #[cfg(any(
        all(target_arch = "x86_64", any(unix, windows)),
        all(
            target_arch = "aarch64",
            any(
                windows,
                all(unix, any(target_os = "macos", not(target_vendor = "apple")))
            )
        )
    ))]
    {
        let (jit, stubs) = tiers::Baseline::new();
        rt.set_jit(Box::new(jit), stubs);
    }
    #[cfg(any(
        all(target_arch = "x86_64", any(unix, windows)),
        all(
            target_arch = "aarch64",
            any(
                windows,
                all(unix, any(target_os = "macos", not(target_vendor = "apple")))
            )
        )
    ))]
    if std::env::var("OPON_JIT_REGEXP").map_or(true, |v| v != "0")
        && let Some(compiler) = regexp::Native::new()
    {
        rt.set_regexp_compiler(Box::new(compiler));
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", any(unix, windows)),
        all(
            target_arch = "aarch64",
            any(
                windows,
                all(unix, any(target_os = "macos", not(target_vendor = "apple")))
            )
        )
    )))]
    let _ = rt;
}
