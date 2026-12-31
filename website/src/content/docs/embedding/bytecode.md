---
title: Bytecode
description: Compile scripts ahead of time and put them into your program.
---

# Bytecode

Compiled modules load without being parsed, and mistakes in them show up when you build.

## Put modules into your program

`embed!` compiles files while your program is built. It takes the features `macro` and `loader`. Paths start at
the directory of your `Cargo.toml`.

```rust no-check
use opon::{Context, Module, Runtime, embed, loader::Bundle};

static SCRIPTS: Bundle = embed! {
    "app": "scripts/app.js",
    "app/format": "scripts/format.js",
};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_loader(SCRIPTS, SCRIPTS);
    Context::full(&runtime)?.with(|ctx| Module::import(&ctx, "app")?.finish::<()>())
}
```

## Compile and load yourself

```rust
use opon::{Context, Module, Runtime, WriteOptions};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;

    let bytes = context.with(|ctx| {
        Module::declare(ctx, "rule", "export const limit = 10")?.write(WriteOptions::default())
    })?;

    context.with(|ctx| {
        // SAFETY: this program just wrote these bytes.
        let module = unsafe { Module::load(ctx.clone(), &bytes) }?;
        let (module, done) = module.eval()?;
        done.finish::<()>()?;
        assert_eq!(module.get::<_, i32>("limit")?, 10);
        Ok(())
    })
}
```

`WriteOptions` can leave out the source text (`strip_source`) or the positions as well (`strip_debug`).

## Rules

- **Loading is `unsafe`.** Damaged bytes are an error, but bytes that somebody made on purpose can break memory
  safety. Only load what your own program or build wrote.
- **One version.** Bytecode is for the version of Opon that wrote it; any other refuses it. Keep the source and
  compile again after an update.
- **Any system.** It doesn't depend on processor or system.

## When it's worth it

Opon already compiles functions only when they are called, so loading source text is quick. Bytecode helps most
for large bundles and for programs that start often.
