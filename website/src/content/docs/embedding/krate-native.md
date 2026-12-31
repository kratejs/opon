---
title: Krate Native Apps
description: Use Opon for the TypeScript that runs outside the window of a Krate desktop app.
---

# Krate Native Apps

A [Krate Native](https://kratejs.com/docs/native/) app shows its interface in the system's web view. Code that opens files or talks to the system runs
outside of it, as **host code**. TypeScript host code runs in Opon, inside the app's own process.

There's nothing to set up. Opon is the default, and nothing has to be shipped with the app for it.

```ts no-check
// krate.config.ts
import { defineConfig } from "@krate/core";

export default defineConfig({
  native: {
    host: {
      runtime: "opon", // the default
      memoryMB: 64,    // the most memory that host code can use
    },
  },
});
```

## Why it's used here

- It starts in a few milliseconds, at the moment the app does.
- It's part of the program, so a release has no second runtime inside.
- Code that runs long is compiled to machine code. Signed releases for macOS are the exception: Krate 0.7 doesn't ask for the
  [entitlement](/docs/core-concepts/jit/#where-it-runs), so host code stays in the interpreter there.

## When you need Node

Host code in Opon can't import Node's modules. Send single packages to Node, and leave the rest where it is:

```ts no-check
export default defineConfig({
  native: {
    host: { islands: { sharp: "node" } },
  },
});
```

[Host runtimes](https://kratejs.com/docs/native/runtimes/) in Krate's docs explains islands, Bun and Deno.
