---
title: Embedding Opon
description: Add a JavaScript and TypeScript engine to a Rust program.
template: hero
hero:
  title: Scripts inside your program
  tagline: Add JavaScript and TypeScript to a Rust program, and decide what scripts can see, how much memory they get and how long they may run.
  actions:
    - link: /docs/embedding/getting-started/
      text: Get started
    - link: /docs/embedding/from-rquickjs/
      text: Coming from rquickjs
      variant: secondary
---

```toml
[dependencies]
opon = { git = "https://github.com/kratejs/opon" }
```

## Highlights

- [Call both ways](/docs/embedding/functions/) · Pass Rust closures to scripts and call their functions from Rust.
- [Share Rust types](/docs/embedding/classes/) · Give a struct methods and fields that JavaScript can use.
- [Wait for promises](/docs/embedding/async/) · Await JavaScript in Rust, and Rust futures in JavaScript.
- [Run code you don't trust](/docs/embedding/limits/) · Limit memory, stack depth and time.

## A taste

```rust
use opon::{Context, Function, Runtime};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;

    context.with(|ctx| {
        let greet = Function::new(ctx.clone(), |name: String| format!("Hello, {name}!"))?;
        ctx.globals().set("greet", greet)?;

        let text: String = ctx.eval("greet('world')")?;
        assert_eq!(text, "Hello, world!");
        Ok(())
    })
}
```

## Why Opon

- **Only Rust.** No C compiler is needed, not even to build for another system.
- **Fast calls.** A call from JavaScript to Rust takes about 35 ns, a
  [quarter of what rquickjs needs](/docs/performance/#between-rust-and-javascript).
- **Machine code.** Scripts that run long get [compiled](/docs/core-concepts/jit/). You can leave
  that out.
- **A familiar API.** It follows [rquickjs](/docs/embedding/from-rquickjs/). Most programs
  move over by changing the name of the crate.

## In use

[Krate](/docs/embedding/krate/) embeds Opon in its compiler, its server and its desktop
shell.
