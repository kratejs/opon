---
title: Writing Docs
description: How this site is built with Krate, and how to add or change a page.
---

# Writing Docs

This site is a [Krate](https://kratejs.com) project in the directory `website`. Pages are Markdown files in
`src/content/docs`, and `docs-sidebar.ts` puts them in order.

```sh
cd website
pnpm install
pnpm dev
```

The site is then at [localhost:3000](http://localhost:3000) and changes as you save.

## Add a page

1. Create the file, for example `src/content/docs/cli/debugging.md`:

   ```md
   ---
   title: Debugging
   description: One sentence that says what the reader finds here.
   ---

   # Debugging
   ```

2. Add it to `docs-sidebar.ts`.
3. Run `pnpm build`. It fails if a page has no description or a heading is out of order.

Pages below `embedding/` belong to the tab **Embedding**, all others to **Engine**.

## Examples are run

`pnpm check:examples` runs the examples on all pages. Give it the programs to use:

```sh
OPON=../target/perf/opon pnpm check:examples
```

- JavaScript and TypeScript have to end without an error. Comments that follow `console.log(…)` have to match
  what is printed.
- Rust has to compile and run. A piece without `main` is put inside `context.with`, with `ctx` ready to use.
- `no-check` after the language, as in <code>```js no-check</code>, leaves an example out.

## Style

- Say what the reader can do, then how. Reasons and internals belong under Contributing.
- One idea per paragraph, short sentences, common words.
- Show the smallest example that works.
- Give numbers with their date and machine.
- Link with full paths, such as `/docs/std/os/`.
