---
title: Your First Program
description: Run a TypeScript file, split it into modules and read a file from disk.
---

# Your First Program

You'll write a small program that counts the words in a file. It uses TypeScript,
a second module and the standard library.

## Run a file

Create `words.ts`:

```ts
// words.ts
const text: string = "the quick brown fox jumps over the lazy dog";
const words = text.split(" ");
console.log(words.length); // 9
```

```sh
opon words.ts
```

Opon reads `.js`, `.mjs`, `.cjs`, `.ts`, `.mts` and `.cts` files.

## Add a module

Move the counting to a file of its own:

```ts
// count.ts
export function countWords(text: string): Map<string, number> {
  const counts = new Map<string, number>();
  for (const word of text.toLowerCase().match(/\p{L}+/gu) ?? []) {
    counts.set(word, (counts.get(word) ?? 0) + 1);
  }
  return counts;
}
```

Import it with its full name, extension included:

```ts
// words.ts
import { countWords } from "./count.ts";

const counts = countWords("The fox and the dog and the cat");
console.log(counts.get("the")); // 3
```

## Read a file

The module `std` has functions for files, and `scriptArgs` has the command line:

```ts
// words.ts
import * as std from "std";
import { countWords } from "./count.ts";

const file = scriptArgs[1];
const text = file && std.loadFile(file);
if (!text) {
  console.error("Usage: opon words.ts FILE");
  std.exit(1);
}
const top = [...countWords(text)].sort((a, b) => b[1] - a[1]).slice(0, 3);
for (const [word, count] of top) console.log(count, word);
```

```sh
opon words.ts README.md
```

## Next steps

- [Running programs](/docs/cli/) covers arguments, exit codes and options.
- [Modules](/docs/core-concepts/modules/) explains how imports are found.
- [Compiled programs](/docs/cli/compiling/) turns a script into one executable.
