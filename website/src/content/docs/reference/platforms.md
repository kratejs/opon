---
title: Platform Support
description: Systems and processors on which the library, its features and the command run.
---

# Platform Support

| System | Library | Machine code | Feature `std` | `opon` command |
|---|---|---|---|---|
| Linux x86-64 | yes | yes | yes | yes |
| Linux ARM64 | yes | yes | yes | yes |
| macOS, Apple Silicon | yes | yes | yes | not yet |
| macOS, Intel | yes | yes | yes | not yet |
| Windows x86-64 | yes | yes | not yet | not yet |
| Windows ARM64 | yes | yes | not yet | not yet |

CI runs Opon's tests on all six. On Linux both glibc and musl work, so programs for Alpine
do, too.

The command waits for its [Node mode](/docs/cli/node/), which uses calls that only Linux has.

## Other systems

On processors other than x86-64 and ARM64, there's no machine code and the interpreter runs
everything. Such systems are not tested.

## Rust

Rust 1.90 or later. No C compiler, no `bindgen` and no other tools: `cargo build --target` is
enough to build for another system, if you have a linker for it.

## Size

A small program with the engine inside, built with `opt-level = 3`, fat LTO, `panic = "abort"`
and without symbols:

| Features | Size |
|---|---:|
| none | 3.7 MB |
| `jit` | 3.8 MB |
| `jit`, `intl` (the default) | 10.9 MB |

The `opon` command is 29.6 MB without symbols. Node is 108.7 MB and Bun 79.5 MB, measured the
same way.
