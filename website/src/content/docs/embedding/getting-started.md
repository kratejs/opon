---
title: Embed in Rust
description: Add Opon to a Rust project, run a script and exchange values with it.
---

# Embed in Rust

You'll build a program that lets users write a discount rule in TypeScript.

## Add the crate

Opon is not on crates.io yet. Use the repository, and pin a commit so that builds stay the
same:

```sh
cargo new shop
cd shop
cargo add opon --git https://github.com/kratejs/opon
```

The first build takes a few minutes. The engine is much faster with optimizations, also while
you develop. Add this to `Cargo.toml`:

```toml
[profile.dev.package."*"]
opt-level = 2
```

## Run a script

```rust
// src/main.rs
use opon::{Context, Runtime};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;

    context.with(|ctx| {
        let total: f64 = ctx.eval("[12.5, 7, 3].reduce((a, b) => a + b)")?;
        println!("{total}");
        Ok(())
    })
}
```

A `Runtime` has the memory, a `Context` the global objects. Everything you do with
JavaScript values happens inside `with`.

## Call a function from the script

The rule is TypeScript, so use `eval_typescript`. The types are removed, not checked.

```rust
// src/main.rs
use opon::{CatchResultExt, Context, Function, Object, Runtime};

const RULE: &str = "
    function discount(cart: { total: number; items: number }): number {
        return cart.items >= 3 ? cart.total * 0.1 : 0;
    }
";

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;

    context.with(|ctx| {
        ctx.eval_typescript::<(), _>(RULE)?;
        let discount: Function = ctx.globals().get("discount")?;

        let cart = Object::new(ctx.clone())?;
        cart.set("total", 22.5)?;
        cart.set("items", 3)?;

        match discount.call::<_, f64>((cart,)).catch(&ctx) {
            Ok(amount) => println!("discount: {amount}"),
            Err(error) => eprintln!("the rule failed: {error}"),
        }
        Ok(())
    })
}
```

`catch` turns an exception into an error with its message and stack. Without it you only learn
that there was one.

## Set limits

Users make mistakes. Before you run their code, say how much it may use:

```rust
use opon::Runtime;
use std::time::{Duration, Instant};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(64 << 20);

    let end = Instant::now() + Duration::from_millis(100);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > end)));
    Ok(())
}
```

## Next steps

- [Runtimes and contexts](/docs/embedding/runtimes/): what to keep and what to make anew.
- [Values and conversions](/docs/embedding/values/): from `f64` to your own structs.
- [Cargo features](/docs/embedding/features/): add only what you need.
