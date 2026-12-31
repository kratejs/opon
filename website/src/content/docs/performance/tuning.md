---
title: Writing Fast Code
description: Find slow places and write code that the compilers handle well.
---

# Writing Fast Code

Write clear code first. Then measure, and change what turns out to be slow.

## Measure

```js
const start = performance.now();
let sum = 0;
for (let i = 0; i < 1e6; i++) sum += i % 7;
const time = performance.now() - start;
console.log(sum, time < 1000); // 2999997 true
```

Repeat a test in a loop for at least some tenths of a second. The first rounds are slower, because nothing is
compiled yet.

## Keep objects alike

Objects with the same properties in the same order share a description of where each property is. Code that sees
only one or a few such shapes reads properties directly.

```js no-check
// Slower: two shapes, and more with every other order.
const a = { x: 1, y: 2 };
const b = { y: 2, x: 1 };

// Better: all properties, always in the same order.
const point = (x, y, label = null) => ({ x, y, label });
```

- Set all properties when you create an object, even to `null`.
- Avoid `delete`. Use a `Map` for keys that come and go.

## Keep types stable

A function that always gets whole numbers is compiled for them. When a string comes by, that code has to be
given up and made again. To see where this happens:

```sh
OPON_JIT_TRACE=1 opon app.js
```

A few lines at the start are normal. Many for the same place are worth a look.

## Keep hot functions small

Small functions are built into their callers, up to 70 instructions each. Move rare cases, such as building an
error message, into functions of their own.

Very large functions stay in simpler code. That often affects bundles in which one function holds a whole
program.

## In Rust programs

- **Keep the context** and call a `Function` again, instead of running the same text with `eval`.
- **Cross the border less often.** A call takes tens of nanoseconds. One call with a list beats a thousand with one
  number each.
- **Use typed arrays** for many numbers. `Vec<i32>` is converted number by number, a `TypedArray` isn't.
- **Build with optimizations**: `opt-level = 3`, `lto = "fat"` and `codegen-units = 1` for the release profile.

## Short programs

Compiling only pays off for code that runs for a while. If your scripts end within a few milliseconds, try
[without machine code](/docs/core-concepts/jit/#turn-it-off) and measure both.
