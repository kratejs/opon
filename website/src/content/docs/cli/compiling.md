---
title: Compiled Programs
description: Turn a script into an executable, or into bytecode that loads faster.
---

# Compiled Programs

## Make an executable

```sh
opon --compile app.js --out app
./app --verbose
```

`app` is a copy of Opon with your program inside. It runs on machines that don't have
Opon, as long as system and processor are the same. All arguments go to the program.

The size is that of `opon` itself plus a little for your code. Strip `opon`
[before you compile](/docs/installation/#build-the-command); a compiled program must not be
stripped, or it loses the code inside.

:::warning
Only the file you name goes in. Imports of other files are looked up next to the executable's
working directory and usually fail. Bundle the program into one file first, with esbuild
for example.
:::

## Bundle first

```sh
npx esbuild app.ts --bundle --format=esm --external:std --external:os --outfile=app.bundle.mjs
opon --compile app.bundle.mjs --out app
```

`std`, `os` and `bjson` are part of Opon, so keep them out of the bundle.

## Make bytecode

```sh
opon --bytecode --compile app.js --out app.opbc
opon app.opbc
```

Opon runs the result like a source file, without parsing it again.

- Bytecode belongs to the version of Opon that wrote it. Another version refuses it.
- Only run bytecode you made yourself. It is checked for damage, but not made
  to withstand an attacker.

## Leave out the source

By default the source text is included, for stack traces and for
`Function.prototype.toString`.

| Option | Leaves out |
|---|---|
| `--strip` | the source text |
| `--strip --strip` | line and column numbers, too |

This makes the program smaller. It doesn't hide how it works.
