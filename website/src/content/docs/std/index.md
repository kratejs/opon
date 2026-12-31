---
title: Globals
description: What a program finds without importing anything, beyond the language itself.
---

# Globals

Besides everything in ECMAScript, programs run with `opon` have these global names.

| | |
|---|---|
| `console` | `log`, `error`, `warn`, `info`, `debug`, `table`, `dir`, `time`, `count`, `group`, `assert`, `trace`; output looks as in Node 24 |
| `print` | writes its arguments to standard output |
| `setTimeout`, `setInterval`, `setImmediate`, and `clear…` for each | timers; the objects are like Node's |
| `queueMicrotask` | runs a function after the current one |
| `structuredClone` | copies a value, cycles and typed arrays included |
| `TextEncoder`, `TextDecoder` | UTF-8, UTF-16 and Windows-1252 |
| `URL`, `URLSearchParams` | as in browsers |
| `atob`, `btoa` | Base64 |
| `performance` | `now()` and `timeOrigin` |
| `navigator` | `userAgent` |
| `DOMException` | the error class of web APIs |
| `scriptArgs`, `execArgv`, `argv0` | the program's arguments, the whole command line, and the name of the command |
| `gc` | collects garbage at once |

```js
const url = new URL("/books?sort=title", "https://example.com");
console.log(url.searchParams.get("sort")); // title
console.log(structuredClone({ at: new Map([["a", 1]]) })); // { at: Map(1) { 'a' => 1 } }
```

## What is not there

`fetch`, `process`, `Buffer`, `AbortController`, `WebSocket`, streams and `WebAssembly`. For
files, processes and the environment, use the modules below.

## Modules

| | |
|---|---|
| [`std`](/docs/std/std/) | files, the environment, formatted output |
| [`os`](/docs/std/os/) | directories, processes, signals, timers, workers |
| [`bjson`](/docs/std/bjson/) | values as bytes |

They are those of quickjs-ng, so its programs run unchanged. Import them by their short names
or as `qjs:std`, `qjs:os` and `qjs:bjson`.

## In Rust programs

A [context](/docs/embedding/runtimes/) has the language and none of the names above except
`performance`, `queueMicrotask` and `DOMException`. The feature `std` adds the three modules. Everything else
you add yourself, so a script can only do what you allow.
