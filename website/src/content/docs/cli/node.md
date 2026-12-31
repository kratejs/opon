---
title: Node Compatibility
description: The state of the experimental mode that runs Node's own library on Opon.
---

# Node Compatibility

:::warning
This is unfinished and mostly untested. Don't use it for anything that matters.
:::

The goal is that `opon` runs what Node 24 runs, unchanged. Node's own JavaScript library is
part of the command already. What Node writes in C++ is being written again in
Rust.

Until it's ready, you have to ask for it:

```sh
opon --node app.js
```

A link to `opon` that is called `node` does the same.

## What to expect

Most of the library is written, and little of it has been tested. The only complete run of
Node's own tests, on 23 December 2026, passed 47 of 4,999 files. Much has changed since, but
it has not been measured again.

A function that nobody has written yet throws `ERR_OPON_NOT_IMPLEMENTED` with its name.

## What works without it

A plain `opon` run doesn't have Node's modules, but it has Node's rules for
[finding packages](/docs/core-concepts/modules/), `console`, timers, `URL` and
[other globals](/docs/std/). Many packages without system access need no more.

## In Rust programs

This mode belongs to the command. The library has nothing of it, so embedding Opon doesn't
bring Node's library with it.
