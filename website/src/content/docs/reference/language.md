---
title: Language Support
description: Which parts of ECMAScript Opon has, how that is tested and what is missing.
---

# Language Support

Opon aims at the whole of ECMAScript, including proposals that
[test262](https://github.com/tc39/test262) already has tests for. It has no list of tests that are
skipped.

## How it is tested

test262 is the test suite of the standard. A full run is 103,970 test runs, most files once in
strict and once in sloppy mode. They are run in the interpreter, with the baseline compiler and with
the optimizer, on x86-64 and ARM64. All of them passed in the last full run, on 24 December 2026.

Full runs start once a week. Every change is checked with a sample.

## Included

| | |
|---|---|
| Modules | dynamic `import()`, `import defer`, import attributes, JSON modules, top-level `await` |
| Classes | private members, static blocks, accessors, decorators |
| `Temporal` | all calendars |
| `Intl` | ECMA-402, with the data of common languages; [a feature](/docs/embedding/features/) adds all |
| Resources | `using`, `await using`, `DisposableStack` |
| Threads | `SharedArrayBuffer`, `Atomics` with `waitAsync` |
| Numbers | `BigInt`, `Float16Array`, `Math.sumPrecise` |
| Text | well-formed Unicode, all flags of regular expressions with `v` |
| Realms | `ShadowRealm` |
| Calls | proper tail calls in strict code |

```js
const day = Temporal.PlainDate.from("2026-12-31").add({ months: 2 });
console.log(day.toString()); // 2027-02-28
console.log(new Intl.NumberFormat("de").format(1234.5)); // 1.234,5
```

## Not included

- `WebAssembly`. It's a standard of its own.
- Type checking. See [TypeScript](/docs/core-concepts/typescript/).
- JSX. Compile it first.

## Where engines differ

The standard leaves some things open. Opon follows V8 there: messages of errors, the format of
`stack`, `Error.captureStackTrace` and `Error.prepareStackTrace`, and how `console.log` prints
values.
