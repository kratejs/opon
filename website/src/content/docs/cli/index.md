---
title: Running Programs
description: Start files, snippets and standard input, pass arguments and read exit codes.
---

# Running Programs

```sh
opon app.ts                        # a file
opon -e "console.log(1 + 1)"       # a piece of code
opon -p "2 ** 64"                  # code, and print its result
echo "console.log(1)" | opon       # standard input
opon                               # an interactive session
```

The [CLI reference](/docs/reference/cli/) lists every option.

## Arguments

Options for Opon come before the file. Everything after it belongs to the program.
`scriptArgs[0]` is the file itself:

```js
// args.js
console.log(scriptArgs.slice(1)); // []
```

```sh
opon args.js --verbose input.txt   # [ '--verbose', 'input.txt' ]
```

With `-e` there is no file, so `scriptArgs[0]` is the first argument.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | the program ended |
| 1 | an error nobody caught, or a rejected promise nobody handled |
| 9 | wrong options |
| 13 | a top-level `await` that nothing can end |
| any | what the program passed to `std.exit(code)` |

## Errors

Uncaught errors go to standard error, with the line and the stack:

```text
/home/ada/app.js:1
null.x
^

TypeError: Cannot read properties of null (reading 'x')
    at /home/ada/app.js:1:1

Opon v0.1.0
```

## Use std without importing it

`--std` makes `std`, `os` and `bjson` global variables, which is handy with `-e`:

```sh
opon --std -e 'console.log(os.readdir(".")[0])'
```

## Load a file first

`--include` runs a script before the program. You can repeat it:

```sh
opon --include polyfills.js app.js
```

## Limits

```sh
opon --memory-limit 64m --stack-size 512k app.js
```

A size is in kilobytes unless it ends in `b`, `k`, `m` or `g`. Both limits raise errors that
the program can catch.

## As a script on Linux

With `#!/usr/bin/env opon` as its first line and `chmod +x`, a file runs like any other
command. The file name needs an extension only for TypeScript.
