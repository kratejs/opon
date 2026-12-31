---
title: Workers
description: Run code on other threads and exchange messages with it.
---

# Workers

`new os.Worker(file)` runs a file on a thread of its own, with its own memory. The two sides send each
other messages.

```js file=main.js
// main.js
import * as os from "os";

const worker = new os.Worker("./square.js");
worker.onmessage = ({ data }) => {
  console.log(data); // 49
  worker.onmessage = null;
};
worker.postMessage(7);
```

```js file=square.js
// square.js
import * as os from "os";

const parent = os.Worker.parent;
parent.onmessage = ({ data }) => {
  parent.postMessage(data * data);
  parent.onmessage = null;
};
```

The path is relative to the file that makes the worker. It can be TypeScript.

## When it ends

A handler for messages keeps the program alive. Set `onmessage` to `null` on both sides when you're
done, as above, or call `std.exit`.

## What can be sent

Messages are copies. Everything `structuredClone` can copy is allowed; functions throw a
`TypeError`.

A `SharedArrayBuffer` is not copied. Both sides see the same memory:

```js no-check
const shared = new SharedArrayBuffer(4);
worker.postMessage(shared);
Atomics.add(new Int32Array(shared), 0, 1);
```

## Errors

An error that a worker doesn't catch is printed and ends that worker. An error in the main
program's `onmessage` ends the program.
