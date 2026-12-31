---
title: Testing
description: Which tests to run for a change, and the switches that make bugs show up sooner.
---

# Testing

| You changed | Run |
|---|---|
| anything in the engine | `cargo test --profile dev-opt -p opon-jit --test tiers` |
| one crate | `cargo test --profile dev-opt -p opon-vm`, with its name |
| the embedding API | `cargo test --profile dev-opt -p opon --features full-async,std` |
| the command | `cargo test --profile dev-opt -p opon-cli` |
| a feature of the language | its directory in test262 |

`tiers` runs about a hundred programs in the interpreter and both compilers and compares the results. It takes
seconds. Add a program to `crates/opon-jit/tests/js` for each bug you fix.

## test262

```sh
git clone https://github.com/tc39/test262
cargo build --profile perf -p opon-cli -p opon-test262
target/perf/opon-test262 --engine target/perf/opon --test262 test262 test/built-ins/Map
```

Without a path and with `--all` it runs everything, which takes a while. `--shard 1/40` takes every fortieth
test.

## Make bugs show up

Machine code only starts after many calls. These settings make it start at once and check itself:

```sh
OPON_JIT_HOT=1 OPON_JIT_OPT_HOT=1 OPON_JIT_EXITS=1 OPON_JIT_VERIFY=1 target/dev-opt/opon app.js
```

In builds with debug assertions, such as `dev-opt`, the collector can run all the time:

| | |
|---|---|
| `OPON_GC_STRESS=n` | at every n-th allocation |
| `OPON_GC_BYTES=n` | after every n bytes, machine code included; 20000 is a good number |

## Random programs

`crates/opon-jit/tests/fuzz/fuzz.py` writes random programs, compares interpreter and compilers, and shortens those that
differ.

## Continuous integration

Each push is checked on Linux, macOS and Windows, on x86-64 and ARM64, together with a sample of test262. All of test262 runs once a
week, in all three modes.
