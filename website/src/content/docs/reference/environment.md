---
title: Environment Variables
description: Variables that change how Opon runs, compiles and prints.
---

# Environment Variables

The variables whose names start with `OPON_JIT` work in Rust programs, too. They are read when a runtime is
made.

## Everyday use

| Variable | |
|---|---|
| `OPON_JIT=0` | interpreter only |
| `OPON_REPL_HISTORY=file` | where the interactive session keeps its history; empty for nowhere |
| `TZ` | the time zone, such as `Europe/London` |
| `TZDIR` | a directory with time zone files to use instead of the system's |
| `LC_ALL`, `LC_MESSAGES`, `LANG` | the default language of `Intl` and `toLocaleString`, in this order |

Opon has time zone data of its own for systems without it, such as small containers and Windows.

## Compilers

| Variable | |
|---|---|
| `OPON_JIT_HOT=n` | baseline code after `n` calls and loop rounds |
| `OPON_JIT_OPT=0` | no optimizer |
| `OPON_JIT_OPT_HOT=n` | optimize after `n` loop rounds, with no limit on the time it takes |
| `OPON_JIT_EXITS=n` | give up an assumption after it was wrong `n` times |
| `OPON_JIT_REGEXP=0` | no machine code for regular expressions |
| `OPON_JIT_MEMORY=n` | address space for machine code, in bytes |

## Finding out why

| Variable | |
|---|---|
| `OPON_JIT_TRACE=1` | print each time optimized code gives up, with place and reason |
| `OPON_JIT_TIME=1` | print the time each step of compiling took |
| `OPON_JIT_DUMP=1` | print the bytecode of what is optimized, and what becomes of it |
| `OPON_JIT_VERIFY=1` | compare every assumption with the real values; slow |

`OPON_GC_STRESS=n` and `OPON_GC_BYTES=n` collect garbage very often. They are for
[testing Opon](/docs/contributing/testing/) and work only in builds with debug assertions.
