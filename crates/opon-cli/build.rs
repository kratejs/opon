//! How the command is linked, on Linux with glibc: less of the file is mapped
//! into a process that needs little of it, and it starts sooner.
//!
//! - The functions that programs enter come first (`link/first.txt`). The
//!   system maps 64 KiB around each page that is touched, so a start that is
//!   spread over the whole file has most of it in memory.
//! - Large tables that are rarely needed come after all other constants.
//! - Relocations are packed: thousands of them are read by every process.
//! - The unwinder is linked in instead of loading a library for it.
//!
//! None of it changes what the command does. `OPON_PLAIN_LINK=1` leaves it out,
//! for linkers that do not know linker scripts.

use std::fmt::Write;
use std::path::PathBuf;

/// Parts of the names of tables for Unicode and for numbers.
const COLD: [&str; 7] = [
    "7unicode6tables",
    "9zmij_ecma",
    "12eisel_lemire",
    "7dec2flt5table",
    "16unicode_id_start",
    "10pow_tables",
    "4text11RECIPROCALS",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=link/first.txt");
    println!("cargo:rerun-if-env-changed=OPON_PLAIN_LINK");
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);
    let dynamic = !std::env::var("CARGO_CFG_TARGET_FEATURE")
        .is_ok_and(|features| features.split(',').any(|f| f == "crt-static"));
    let known = is("CARGO_CFG_TARGET_OS", "linux") && is("CARGO_CFG_TARGET_ENV", "gnu") && dynamic;
    if !known || is("OPON_PLAIN_LINK", "1") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo"));

    let list = std::fs::read_to_string("link/first.txt").expect("readable");
    // A name that no longer exists matches nothing, so an old list does no harm.
    let mut script = String::from("SECTIONS {\n  .text.first : {\n");
    for name in list
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let _ = writeln!(script, "    *(.text.{name} .text.unlikely.{name})");
    }
    script.push_str("  }\n}\nINSERT BEFORE .text;\n");
    // Large tables that few programs need lie between small constants that all do.
    script.push_str("SECTIONS {\n  .rodata.tables : {\n");
    for name in COLD {
        let _ = writeln!(script, "    *(.rodata.*{name}*)");
    }
    script.push_str("  }\n}\nINSERT AFTER .rodata;\n");
    let path = out.join("first.ld");
    std::fs::write(&path, script).expect("writable");
    println!("cargo:rustc-link-arg-bins=-Wl,-T,{}", path.display());
    println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");

    // What `-lgcc_s` finds first.
    let unwinder = out.join("unwinder");
    std::fs::create_dir_all(&unwinder).expect("writable");
    std::fs::write(unwinder.join("libgcc_s.so"), "INPUT(-lgcc_eh)\n").expect("writable");
    println!("cargo:rustc-link-arg-bins=-L{}", unwinder.display());
}
