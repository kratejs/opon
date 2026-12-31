---
title: bjson
description: Turn values into bytes and back.
---

# bjson

`bjson` writes a value as bytes, and reads it again. It keeps more than JSON does: `Map`, `Set`,
`Date`, `BigInt`, typed arrays and `undefined`.

```js
import * as bjson from "bjson";

const bytes = bjson.write({ when: new Date(0), ids: new Set([1n, 2n]) });
console.log(bytes instanceof ArrayBuffer); // true
console.log(bjson.read(bytes).ids.has(2n)); // true
```

| | |
|---|---|
| `write(value, flags?)` | an `ArrayBuffer` |
| `read(buffer, position?, length?, flags?)` | the value |

Functions, symbols and objects of other classes can't be written, and throw a `TypeError`.

## Cycles

Objects that refer to each other need a flag on both sides:

```js
import * as bjson from "bjson";

const list = [1];
list.push(list);
const bytes = bjson.write(list, bjson.WRITE_OBJ_REFERENCE);
const copy = bjson.read(bytes, 0, bytes.byteLength, bjson.READ_OBJ_REFERENCE);
console.log(copy[1] === copy); // true
```

## Compiled code

With `WRITE_OBJ_BYTECODE` and `READ_OBJ_BYTECODE`, `bjson` also takes code that
`std.evalScript` compiled:

```js
import * as std from "std";
import * as bjson from "bjson";

const code = std.evalScript("6 * 7", { compile_only: true });
const bytes = bjson.write(code, bjson.WRITE_OBJ_BYTECODE);
const again = bjson.read(bytes, 0, bytes.byteLength, bjson.READ_OBJ_BYTECODE);
console.log(std.evalScript(again, { eval_function: true })); // 42
```

Add `WRITE_OBJ_STRIP_SOURCE` or `WRITE_OBJ_STRIP_DEBUG` to leave out the source text, or
the positions as well.

:::warning
Don't read bytecode from people you don't trust. Reading other values is safe: damaged data is an
error.
:::

The format belongs to one version of Opon. Use JSON for files that have to last.
