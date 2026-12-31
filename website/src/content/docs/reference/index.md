---
title: Reference
description: Tables to look things up in, from command line options to supported systems.
---

# Reference

| | |
|---|---|
| [CLI](/docs/reference/cli/) | every option of the `opon` command |
| [Environment variables](/docs/reference/environment/) | switches for the compilers, languages and time zones |
| [Language support](/docs/reference/language/) | what of ECMAScript is there, and how it is tested |
| [Platform support](/docs/reference/platforms/) | systems, processors and sizes |
| [Troubleshooting](/docs/reference/troubleshooting/) | common errors and what to do |
| [Cargo features](/docs/embedding/features/) | what the parts of the crate add |
| [Standard library](/docs/std/) | globals and the modules `std`, `os` and `bjson` |

The Rust API is documented in the code. To read it, run this in a copy of the repository:

```sh
cargo doc -p opon --features full-async,std --no-deps --open
```
