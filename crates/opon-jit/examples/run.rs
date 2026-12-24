//! `run FILE...`: see `support/files.rs`.

// Rust's own start costs a process a quarter of a megabyte. See `entry.rs` of
// `opon-cli`, which does the same for the command.
#![cfg_attr(all(target_os = "linux", target_env = "gnu"), no_main)]

#[path = "support/files.rs"]
mod files;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[unsafe(no_mangle)]
extern "C" fn main(_: i32, _: *const *const u8) -> i32 {
    start();
    // Writes out what is buffered, as the end of Rust's `main` does.
    std::process::exit(0)
}
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn main() {
    start();
}

fn start() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    files::run_files(&files);
}
