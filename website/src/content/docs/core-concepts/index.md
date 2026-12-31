---
title: How Opon Works
description: What happens to a program between its source text and machine code.
---

# How Opon Works

A program goes through up to four stages. Most code only sees the first two.

| Stage | What happens | When |
|---|---|---|
| Parser | Checks the syntax, and removes TypeScript's types | When a file is loaded |
| Bytecode | A compact form of the program that the interpreter runs | When a function is called for the first time |
| Baseline code | Machine code, one instruction after the other | After about 200 calls or loop rounds |
| Optimized code | Machine code built for the types seen so far | When a function is worth the time to optimize |

## Starting quickly

Functions that nobody calls are checked for errors but not compiled. Built-in objects
such as `Map` or `Intl` are made when a program first mentions them. That's why an
empty program takes about 3 ms, and why a Rust program can afford to make a runtime
for a single task.

## Staying correct

Optimized code relies on what a function has seen: that `n` was always a whole
number, for example. It checks this as it runs. When a check fails, the function goes on
in baseline code at the same place, and is optimized again later without that
assumption. You may notice a change in speed, never in the result.

## Runtimes and realms

A **runtime** holds the memory of a program. Inside it are one or more **realms**: sets of
global objects. Realms of one runtime can pass objects to each other; runtimes can't.
Nothing is shared between runtimes, so a process can have as many as it needs. In Rust a
realm is called a [`Context`](/docs/embedding/runtimes/).

## Read on

- [TypeScript](/docs/core-concepts/typescript/): what is removed and what is refused.
- [Modules](/docs/core-concepts/modules/): how imports are found.
- [Event loop](/docs/core-concepts/event-loop/): the order in which things run.
- [Machine code](/docs/core-concepts/jit/): how to watch and turn off the compilers.
- [Memory](/docs/core-concepts/memory/): when garbage is collected.
