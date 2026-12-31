---
title: Event Loop
description: The order in which promises, timers and other events run, and when a program ends.
---

# Event Loop

JavaScript runs one thing at a time. When the main program is done, Opon keeps taking
the next thing that is ready until nothing is left.

## One turn

1. All jobs: reactions of promises, and callbacks of `queueMicrotask`.
2. Rejected promises that nobody handled.
3. One signal, if one arrived.
4. One timer or message.
5. One file descriptor that can be read or written.

```js
setTimeout(() => console.log("timer"), 0);
Promise.resolve().then(() => console.log("promise"));
console.log("program");
// program
// promise
// timer
```

## When a program ends

A program ends when there is nothing left to wait for. These keep it alive:

- a timer that has not run yet
- a handler set with `os.setReadHandler`, `os.setWriteHandler` or `os.signal`
- a [worker](/docs/std/workers/) while either side has a handler for messages

A top-level `await` for something that can never happen ends the program with code 13:

```js exit=13
await new Promise(() => {});
```

An error that nobody catches, or a rejected promise that nobody handles, ends it with
code 1.

## Output

`console.log` is buffered. The buffer is written at the end of a line on a terminal, before
the program waits or starts a process, and otherwise 5 ms later at most. `std.out.flush()`
writes it at once.

## In Rust

A Rust program runs jobs and events itself. See
[Promises and async](/docs/embedding/async/).
