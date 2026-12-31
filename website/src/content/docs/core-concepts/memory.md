---
title: Memory
description: How Opon collects garbage, how to measure memory and how to limit it.
---

# Memory

Opon finds unused objects by looking at everything the program can still reach, and frees
the rest. Cycles are no problem. Objects never move.

## When it collects

Opon measures how long a collection takes and compares it with the time the program has
run. The heap may grow until collecting takes a small part of the time. A program that
makes little garbage stays small, and one that makes a lot gets more room.

`gc()` collects at once. You rarely need it. It's useful before measuring:

```js
let big = new Array(1e6).fill(0);
big = null;
gc();
console.log("collected"); // collected
```

An object can survive a collection for a while if something on the processor's stack looks
like a reference to it. Don't rely on the moment when a `WeakRef` is cleared or a
`FinalizationRegistry` calls back.

## Measure

`opon --dump app.js` prints the memory in use at the end:

```text
Opon memory usage
  heap in use               57216 bytes
  heap reachable            33440 bytes
  process, at most           5552 kilobytes
```

In Rust, call [`Runtime::memory_usage`](/docs/embedding/limits/#measure-memory).

## Limit

```sh
opon --memory-limit 64m app.js
```

A program that needs more gets an `InternalError: out of memory`, which it can catch. The
limit covers the JavaScript heap, not the whole process.

## Using less

- Turn the JIT off. Machine code and the compilers need memory of their own.
- Drop references you don't need, for example entries of a `Map` that serves as a cache.
- Read large files [in parts](/docs/std/std/#files) instead of at once.
