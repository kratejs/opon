---
title: Benchmarks
description: Opon's speed, memory and size next to Node, Bun, QuickJS, Boa and rquickjs, with the cases where it is slower.
---

# Benchmarks

Measured on 24 December 2026 on a virtual server with an AMD EPYC (Rome) processor and Debian Linux: Node 24.22, Bun 1.4 and
quickjs-ng 0.18. Other programs were running, so small differences mean little. Compare on your own machine before
you decide anything.

In short: Opon is about as fast as Node, somewhat slower than Bun in small tests, and uses less memory than both.

## Small tests

300 loops that do one thing each, such as `Array.prototype.map` or a property read. The number is Opon's time divided by the
other's, so **below 1 Opon is faster**. Groups are geometric means.

| Group | Tests | Against Node | Against Bun |
|---|---:|---:|---:|
| Regular expressions | 24 | **0.25** | **0.69** |
| Arrays | 48 | **0.66** | 1.06 |
| Control flow, errors, generators | 31 | **0.72** | **0.98** |
| JSON, dates, big integers | 22 | **0.77** | 1.08 |
| Strings | 53 | 1.08 | 1.25 |
| Memory | 5 | 1.14 | 1.06 |
| Small programs | 24 | 1.16 | 1.50 |
| Maps, sets and others | 44 | 1.30 | 2.53 |
| Objects | 49 | 1.66 | 1.92 |
| **All** | **300** | **0.93** | **1.32** |

Opon is faster than Node in 136 of them and faster than Bun in 105.

## Whole programs

Processor time for 24 programs from start to end:

| | Opon | Node | Bun |
|---|---:|---:|---:|
| All 24 programs | 13.5 s | **12.6 s** | 15.1 s |
| 21 classic benchmark programs | **1.7 s** | 3.3 s | 2.2 s |
| Loading the TypeScript compiler | 0.29 s | 0.32 s | **0.28 s** |
| A TypeScript compiler run, small | **1.1 s** | 1.3 s | 1.8 s |
| A TypeScript compiler run, large | 10.4 s | **7.7 s** | 10.9 s |

:::note
The large TypeScript run is Opon's weak spot. Node and Bun also compile and collect garbage on other threads, so they finish after
4.4 and 4.9 seconds. Opon does everything on one thread and takes 10.8.
:::

## Start

An empty program, 300 runs:

| | Time | Memory |
|---|---:|---:|
| quickjs-ng | **2.5 ms** | 3.8 MB |
| Opon | 2.8 ms | **3.2 MB** |
| Bun | 9.0 ms | 11.2 MB |
| Node | 45.7 ms | 44.6 MB |

## Memory

45 programs that fill memory in different ways. At its peak Opon used less than Node and less than Bun in all of them. Some
examples:

| Program | Opon | Bun | Node | quickjs-ng |
|---|---:|---:|---:|---:|
| Many objects | 23 MB | 48 MB | 79 MB | 47 MB |
| Large array of numbers | 40 MB | 74 MB | 153 MB | 49 MB |
| JSON | 21 MB | 30 MB | 63 MB | 44 MB |
| Many short-lived objects | 8 MB | 34 MB | 50 MB | 3 MB |

## Without machine code

With the [compilers turned off](/docs/core-concepts/jit/#turn-it-off), both Opon and quickjs-ng interpret. Opon is
faster in 299 of the 300 small tests, and takes 0.28 times as long in the mean. The exception is `bind`, at 1.06.

It uses less memory than quickjs-ng in 33 of the 45 programs. In the other 12 it uses up to about 3 MB more.

The 21 classic programs take about eight times as long as with machine code.

## Between Rust and JavaScript

Opon and rquickjs 0.15, both built for release:

| Operation | Opon | rquickjs |
|---|---:|---:|
| Make a runtime and a context | **77 µs** | 152 µs |
| JavaScript calls Rust with two numbers | **35 ns** | 128 ns |
| JavaScript calls Rust with a string | **44 ns** | 191 ns |
| Rust calls JavaScript with two numbers | **41 ns** | 86 ns |
| Read a number from an object | **15 ns** | 32 ns |
| `Vec<i32>` from JavaScript, each number | **6 ns** | 19 ns |
| Call a method of a Rust class | **59 ns** | 197 ns |
| Enter a context | 7.5 ns | **5.1 ns** |
| `eval("1 + 1")` | 2.2 µs | **1.7 µs** |

Opon was faster in 28 of 30 operations. The last two rows are the exceptions.

## Other engines in Rust

[Boa](https://boajs.dev) is a JavaScript engine in Rust as well. It has no compiler, so this is not a comparison of
equals: with machine code Opon took about 1/86 of Boa's time in the classic programs, and about 1/11 without.

## Size

The program file without symbols:

| Opon | Bun | Node |
|---:|---:|---:|
| 29.6 MB | 79.5 MB | 108.7 MB |

Embedded in a Rust program, the engine takes [between 4 and 11 MB](/docs/reference/platforms/#size).
