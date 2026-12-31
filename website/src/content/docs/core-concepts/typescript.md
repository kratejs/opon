---
title: TypeScript
description: How Opon runs TypeScript files, which syntax needs an option and what is not checked.
---

# TypeScript

Opon runs `.ts`, `.mts` and `.cts` files directly. It removes the types while it reads the
file and does not check them. Run `tsc --noEmit` for that, in your editor or in CI.

```ts
// area.ts
type Shape = { kind: "circle"; r: number } | { kind: "square"; side: number };

function area(shape: Shape): number {
  return shape.kind === "circle" ? Math.PI * shape.r ** 2 : shape.side ** 2;
}
console.log(area({ kind: "square", side: 3 } satisfies Shape)); // 9
```

Line and column numbers in errors are those of your file, because no other file is
made.

## What is refused

Some of TypeScript's syntax makes code of its own, so it can't just be removed:

- `enum`
- parameter properties, such as `constructor(private name: string)`

By default a program that uses them stops with `ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX`, as in
Node. To allow them, use an option:

```sh
opon --transform-types app.ts
```

`namespace` with code inside and `import x = require(…)` don't work with the option either. Use a module and
`import` instead.

`declare enum` and `import type` are types only and always work.

## Imports

Write the extension of the file that is there:

```ts no-check
import { area } from "./area.ts";
import type { Shape } from "./area.ts";
```

Use `import type`, or `import { type Shape }`, for names that are only types. Opon looks
at one file at a time, so it can't tell that `Shape` has no value.

These settings in `tsconfig.json` let `tsc` accept the same code. Opon doesn't read the
file.

```json
{
  "compilerOptions": {
    "module": "nodenext",
    "allowImportingTsExtensions": true,
    "erasableSyntaxOnly": true,
    "verbatimModuleSyntax": true,
    "noEmit": true
  }
}
```

## Decorators

Decorators work in JavaScript and TypeScript, in the form that ECMAScript is
standardizing. TypeScript's older `experimentalDecorators` are not supported.

```ts
// decorated.ts
function twice(method: () => number, _: ClassMethodDecoratorContext) {
  return function (this: unknown) { return method.call(this) * 2; };
}
class Counter {
  @twice next() { return 21; }
}
console.log(new Counter().next()); // 42
```

## In Rust

Use `Ctx::eval_typescript`, or give a module a name that ends in `.ts`. See
[Runtimes and contexts](/docs/embedding/runtimes/#evaluate-code).
