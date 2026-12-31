---
title: Troubleshooting
description: Common errors, what they mean and how to get past them.
---

# Troubleshooting

## Cannot find module

`ERR_MODULE_NOT_FOUND` for a file next to yours usually means that the extension is missing. Write
`./count.ts`, not `./count`.

For `fs`, `path` and other modules of Node: a plain `opon` run
[doesn't have them](/docs/core-concepts/modules/#what-is-missing). Use
[`std`](/docs/std/std/) and [`os`](/docs/std/os/) instead.

## TypeScript enum is not supported in strip-only mode

Start the program with [`--transform-types`](/docs/core-concepts/typescript/#what-is-refused).

## The requested module does not provide an export

If the name is a type, import it with `import type`. Opon removes such imports, but can't recognize a
type that is imported like a value.

## process is not defined

`process` belongs to Node. Use `scriptArgs` for the arguments, `std.getenv` for the environment and
`std.exit` to end the program.

## Detected unsettled top-level await

The program waits for a promise that nothing can fulfil any more. Look for a callback that is never
called, or a missing `resolve()`.

## InternalError: out of memory

The heap reached the limit set with `--memory-limit` or `Runtime::set_memory_limit`.

## A result is wrong or the program crashes

That's a bug in Opon. Find out whether the compilers are involved:

```sh
OPON_JIT=0 opon app.js        # without machine code
OPON_JIT_OPT=0 opon app.js    # without the optimizer
```

Please [report it](https://github.com/kratejs/opon/issues) with the program, the system and which of these
two made a difference.
