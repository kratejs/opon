---
title: Architecture
description: The crates of Opon and the main ideas behind values, memory, bytecode and machine code.
---

# Architecture

This is an overview. The notes in the repository go into the details:
[architecture.md](https://github.com/kratejs/opon/blob/main/docs/architecture.md) and
[jit.md](https://github.com/kratejs/opon/blob/main/docs/jit.md).

## Crates

| Crate | |
|---|---|
| `opon-syntax` | lexer, parser, early errors, removal of types |
| `opon-regexp` | regular expressions and Unicode tables |
| `opon-num` | numbers as text, `BigInt`, dates and time zones |
| `opon-temporal`, `opon-intl` | calendars, locale data and formatting |
| `opon-bytecode` | instructions, compiler, file format |
| `opon-vm` | values, collector, objects, interpreter, built-ins |
| `opon-jit` | the two compilers, for x86-64 and ARM64 |
| `opon-std` | `std`, `os`, `bjson`, the event loop, files as modules |
| `opon`, `opon-macro` | the embedding API |
| `opon-node`, `opon-node-crypto` | the unfinished Node mode |
| `opon-cli` | the command |
| `opon-test262` | runs the standard's tests |

`opon-vm` doesn't know the compilers. It calls them through a hook, and runs everything without them.

## Values

Every value is one 64-bit word. A number that isn't an integer is stored as such, everything else hides in bit
patterns that no real number uses. Integers, `true`, `null` and the like need no memory of their own.

## Objects

An object has a **shape**: a table shared by all objects with the same properties, made in the same order. The
shape says where each property is, and what the prototype is. Comparing one number is therefore enough to
know that a remembered place is still right.

## Memory

The collector marks what can be reached and frees the rest. It looks at the processor's stack word by word and keeps
everything that looks like a reference. So Rust code can hold a value in a local variable without further
ado.

The one rule: a value inside a `Vec`, a `Box` or other memory of Rust is invisible. Use `RootedVec`, or a cell
whose `trace` visits it.

## Bytecode

The parser reads the whole program, since errors have to come first. Functions are compiled when they are called for the
first time. The interpreter notes what it sees, such as shapes and types, for the compilers to use.

## Machine code

Compiled code works on the interpreter's own frames. All values of a function can be found there before each
instruction. That makes the rest simple: code can go over to the interpreter anywhere, the collector finds all values, and
errors work the same everywhere.

The optimizer turns bytecode into a graph in which every value is computed once. It relies on what was seen, checks that before
it does anything, and leaves for baseline code when a check fails.
