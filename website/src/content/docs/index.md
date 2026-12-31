---
title: Opon
description: A JavaScript and TypeScript engine written in Rust, for running scripts and for embedding in Rust programs.
template: hero
hero:
  title: JavaScript in pure Rust
  tagline: Run JavaScript and TypeScript from the command line, or put the engine inside your own Rust program.
  actions:
    - link: /docs/installation/
      text: Get started
    - link: /docs/embedding/
      text: Embed in Rust
      variant: secondary
---

```sh
opon hello.ts
```

## Highlights

- [Run your first program](/docs/first-program/) · Start a TypeScript file without a build step.
- [Embed the engine](/docs/embedding/getting-started/) · Call JavaScript from Rust, and Rust from JavaScript.
- [Use the standard library](/docs/std/) · Files, processes, timers and workers.
- [Compare the speed](/docs/performance/) · Opon next to Node, Bun and QuickJS.

## A taste

```ts
// books.ts
interface Book { title: string; pages: number }

const books: Book[] = [
  { title: "Dune", pages: 612 },
  { title: "Emma", pages: 474 },
];
const pages = books.reduce((sum, book) => sum + book.pages, 0);
console.log(`${books.length} books, ${pages} pages`); // 2 books, 1086 pages
```

Opon removes the types while it reads the file, so there is nothing to compile
first. Code that runs often is turned into machine code as the program goes.

## What you get

| | |
|---|---|
| The language | All of ECMAScript that [test262](/docs/reference/language/) checks, `Intl` and `Temporal` included |
| TypeScript | Types are [removed, not checked](/docs/core-concepts/typescript/) |
| Speed | [Two compilers](/docs/core-concepts/jit/) for x86-64 and ARM64, behind a fast interpreter |
| Embedding | An API that follows [rquickjs](/docs/embedding/from-rquickjs/), with memory limits and interrupts |
| Building | Rust only. There is no C code, so a C compiler is not needed |

## Where to go next

Opon is at version 0.1 and is built from source. It already runs inside
[Krate](/docs/embedding/krate/), which uses it for config files, server code and
desktop apps.

- [Installation](/docs/installation/) · [Command line](/docs/reference/cli/) · [Platform support](/docs/reference/platforms/)
- [How Opon works](/docs/core-concepts/) · [Architecture](/docs/contributing/architecture/)
