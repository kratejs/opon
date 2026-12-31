---
title: CLI Reference
description: Every option of the opon command.
---

# CLI Reference

```sh
opon [options] [file | - [arguments]]
```

Without a file, Opon starts an [interactive session](/docs/cli/repl/), or runs what comes in on
standard input. `-` means standard input as well.

## What to run

| Option | |
|---|---|
| `-e`, `--eval CODE` | run `CODE` |
| `-p`, `--print CODE` | run `CODE` and print its result |
| `-i`, `--interactive` | start an interactive session, after the file if there is one |
| `-I`, `--include FILE` | run this script first; can be repeated |
| `-q`, `--quit` | start and end at once |

## How to run it

| Option | |
|---|---|
| `-m`, `--module` | the program is a module |
| `-C`, `--script` | the program is a classic script |
| `--std` | make `std`, `os` and `bjson` global variables |
| `--transform-types` | accept TypeScript's enums and parameter properties |
| `--no-jit` | do not compile to machine code |
| `--memory-limit SIZE` | limit the heap |
| `--stack-size SIZE` | limit the stack: how deep calls can go |

A size is in kilobytes, or ends in `b`, `k`, `m` or `g`.

## Compile

| Option | |
|---|---|
| `-c`, `--compile FILE` | compile `FILE` into an executable, or with `-b` into bytecode |
| `-o`, `--out FILE` | where to write that |
| `-b`, `--bytecode` | write bytecode |
| `-s`, `--strip` | leave out the source text; twice: positions, too |
| `--exe FILE` | the `opon` executable to put the program into |

See [Compiled programs](/docs/cli/compiling/).

## Look inside

| Option | |
|---|---|
| `-d`, `--dump` | print memory statistics at the end |
| `-T`, `--trace` | print every memory allocation |
| `-v`, `--version` | print the version |
| `-h`, `--help` | print the options |

## Forms

Letters can be joined: `-pe CODE` is `-p -e CODE`. Long options take their value after a space or
after `=`. `--` ends the options.
