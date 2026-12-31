---
title: Modules
description: How the opon command finds imports, packages and CommonJS files.
---

# Modules

The `opon` command finds modules the way Node does. Packages in `node_modules` work if
they don't need Node's own modules.

:::note
This page is about the command. A Rust program decides by itself what an import means:
see [Modules and loaders](/docs/embedding/modules/).
:::

## Module or CommonJS

For each file, Opon goes through this list and stops at the first match:

1. `.mjs` and `.mts` are modules, `.cjs` and `.cts` are CommonJS.
2. The nearest `package.json` says `"type": "module"` or `"type": "commonjs"`.
3. A file with `import`, `export` or a top-level `await` is a module.
4. Everything else is CommonJS.

`--module` and `--script` override this for the program you start. A script is the third
kind: its top-level variables are global, as in a web page's `<script>`.

## What you can import

| Import | What it finds |
|---|---|
| `./file.js`, `/path/file.ts` | that file, with its extension |
| `package`, `package/part` | a package in `node_modules`, through its `exports` |
| `#name` | an entry of `imports` in your `package.json` |
| `./data.json` | the parsed file, as the default export |
| `std`, `os`, `bjson` | Opon's [standard library](/docs/std/), also as `qjs:std` and so on |

`exports` and `imports` are read with the conditions `node`, `import` or `require`, and
`module-sync`.

```js no-check
import data from "./data.json" with { type: "json" };
console.log(data.name);
```

The attribute is optional. Leave it in if the code has to run in Node, too.

## CommonJS

`require`, `module`, `exports`, `__filename` and `__dirname` are there in CommonJS files.
A module can import a CommonJS file, and `require` can load a module that doesn't use
top-level `await`.

## import.meta

| | |
|---|---|
| `import.meta.url` | the file as a `file:` URL |
| `import.meta.filename`, `import.meta.dirname` | the file and its directory as paths |
| `import.meta.main` | `true` in the file that was started |
| `import.meta.resolve(name)` | the URL that an import of `name` would load |

## What is missing

Node's built-in modules (`node:fs`, `node:path` and so on) are not part of a plain
`opon` run. Work on them is [in progress](/docs/cli/node/).
