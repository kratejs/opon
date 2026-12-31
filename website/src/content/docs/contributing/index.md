---
title: Contributing
description: Get the source, build it and find your way around the repository.
---

# Contributing

The code is on [GitHub](https://github.com/kratejs/opon), under the Apache License 2.0.

## Report a problem

[Open an issue](https://github.com/kratejs/opon/issues) with a short program, what it should do and what it
does. If the result is wrong, say whether it changes with `OPON_JIT=0`.

## Build

```sh
git clone https://github.com/kratejs/opon
cd opon
cargo build --profile perf -p opon-cli
target/perf/opon -p "1 + 1"
```

| Profile | For |
|---|---|
| `perf` | everyday work: almost as fast as a release, and quicker to build |
| `dev-opt` | tests: with debug assertions |
| `release` | what users get |

A plain debug build is too slow for most tests.

## Before you send a change

```sh
cargo fmt --all
cargo test --profile dev-opt -p opon-jit --test tiers
```

[Testing](/docs/contributing/testing/) says what else to run, depending on what you changed.

## Rules

- Rust only. No C, C++ or assembly files, and no crate that builds any.
- Fix the cause, and add a test that fails without the fix.
- Measure changes for speed on your machine, before and after.

## Read on

- [Architecture](/docs/contributing/architecture/): the crates and how they work together.
- [Testing](/docs/contributing/testing/): the suites and the switches for finding bugs.
- [Writing docs](/docs/contributing/docs/): this site.
