//! ARM64: Linux, macOS and Windows. The optimizer's part is `opt::emit`, whose
//! file is here, too.

// Other machines only run its tests.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub mod asm;
#[cfg(target_arch = "aarch64")]
pub mod baseline;
#[cfg(target_arch = "aarch64")]
pub mod generators;
#[cfg(target_arch = "aarch64")]
pub mod like_x64;
#[cfg(target_arch = "aarch64")]
pub mod stubs;
#[cfg(target_arch = "aarch64")]
pub use baseline::{UNWIND_INFO, UNWIND_REGEXP, cold, compile, make_stubs};
