---
title: Interactive Session
description: Try code line by line, with completion, history and results that you can use again.
---

# Interactive Session

Run `opon` without a file. Each line is run when you press Enter, and its result is
printed:

```text
> const primes = [2, 3, 5, 7]
undefined
> primes.map(p => p ** 2)
[ 4, 9, 25, 49 ]
> _.length
4
> await os.sleepAsync(100)
undefined
```

`std`, `os`, `bjson` and `require` are there without an import, and `await` works
anywhere. The session takes JavaScript only, not TypeScript.

## Keys

| | |
|---|---|
| Tab | completes a name |
| Up, Down | earlier lines |
| Ctrl+R | searches earlier lines |
| Alt+Enter | starts a new line without running anything |
| Ctrl+C | stops code that is running, or clears the line |
| Ctrl+D | leaves |

An unfinished line, such as one that ends in `{`, continues on the next.

## Commands

| | |
|---|---|
| `.clear` | forgets an unfinished text |
| `.load FILE` | runs the lines of a file |
| `.save FILE` | writes what you typed to a file |
| `.help` | lists the commands |
| `.exit` | leaves |

`_` is the last result, `_error` the last exception.

## After a program

`opon -i app.js` runs the program first and then starts a session, so you can look at the
global variables it made.

## History

Lines are kept in `~/.opon_repl_history`. Set `OPON_REPL_HISTORY` to use another file, or
to nothing to keep none:

```sh
OPON_REPL_HISTORY= opon
```
