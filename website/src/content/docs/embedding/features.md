---
title: Cargo Features
description: What each feature of the opon crate adds and what it costs.
---

# Cargo Features

| Feature | Default | What it adds |
|---|---|---|
| `jit` | yes | [machine code](/docs/core-concepts/jit/) for code that runs often |
| `intl` | yes | `Intl` and `toLocaleString`, with the data of common languages |
| `intl-full` | | the data of all languages in CLDR |
| `macro` | | the macros for [classes](/docs/embedding/classes/), modules and conversions; turns on `loader` |
| `loader` | | [resolvers and loaders](/docs/embedding/modules/) for imports |
| `futures` | | [`AsyncRuntime`](/docs/embedding/async/) and promises as futures |
| `parallel` | | runtimes that [threads can share](/docs/embedding/threads/) |
| `std` | | the modules [`std`, `os` and `bjson`](/docs/std/), on Unix |
| `serde` | | [conversions](/docs/embedding/values/#serde) for types with serde's derives |
| `chrono`, `either`, `indexmap`, `half`, `bytes`, `hashbrown`, `phf` | | conversions for the types of these crates |
| `full` | | everything above except `jit`, `intl`, `intl-full`, `futures`, `parallel` and `std` |
| `full-async` | | `full` and `futures` |

## Small programs

`intl` makes up most of the engine's size, since it comes with the data of many languages. Without it, a program
is about 7 MB smaller:

```toml
[dependencies]
opon = { git = "https://github.com/kratejs/opon", default-features = false, features = ["jit"] }

[profile.release]
lto = "fat"
codegen-units = 1
panic = "abort"
strip = true
```

`toLocaleString` still works then, but formats everything the same way. The sizes are listed under
[Platform support](/docs/reference/platforms/#size).

:::note
With `panic = "abort"`, a panic in one of your functions ends the program instead of only the script.
:::
