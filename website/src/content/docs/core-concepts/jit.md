---
title: Machine Code
description: What the compilers do, where they run and how to turn them off or watch them.
---

# Machine Code

Code that runs often is compiled to machine code while the program runs. This is called
just-in-time compilation, or JIT.

| | Baseline compiler | Optimizer |
|---|---|---|
| Starts after | about 200 calls or loop rounds | 300 to 100,000, depending on the size of the function |
| Takes | very little time | more, but never over a quarter of the program's time |
| Makes | code that works for any types | code for the types it has seen, with small functions built in |

Regular expressions have a compiler of their own. It starts once an expression has looked
at enough text.

## Where it runs

On x86-64 and ARM64, on Linux, macOS and Windows. On other processors the interpreter
runs everything. On x86-64, regular expressions are compiled only if the processor has AVX2
and BMI. Most made since 2015 do.

Some systems refuse memory for new code. macOS does for programs with the hardened
runtime but without the entitlement `com.apple.security.cs.allow-jit`, Windows under
Arbitrary Code Guard, and iOS always. Opon then stays in the interpreter. There's no
error, and results are the same.

:::warning
A macOS program with the entitlement `com.apple.security.cs.jit-write-allowlist` has to
turn the JIT off with `OPON_JIT=0`, or macOS ends it.
:::

## Turn it off

```sh
opon --no-jit app.js
OPON_JIT=0 opon app.js
```

In Rust, leave out the [feature](/docs/embedding/features/) `jit`. Without it a program uses
less memory, starts no compiler, and needs no memory that is executable. How much slower it gets
depends on the program: the classic benchmark programs take [about eight
times](/docs/performance/#without-machine-code) as long.

## See what it does

```sh
OPON_JIT_TRACE=1 opon app.js
```

This prints each time optimized code had to give up an assumption, with the place and the
reason. Many lines for one place mean that values there keep changing their type.
[Writing fast code](/docs/performance/tuning/) shows what to do about it, and
[Environment variables](/docs/reference/environment/) lists all switches.
