---
title: Modules & Loaders
description: Evaluate modules, decide what an import means and write modules in Rust.
---

# Modules & Loaders

A module's evaluation gives a promise, since it may use `await`. `finish` runs the jobs until it is
done:

```rust
use opon::Module;

let (module, done) = Module::declare(ctx.clone(), "math", "export const answer = 6 * 7")?.eval()?;
done.finish::<()>()?;
assert_eq!(module.get::<_, i32>("answer")?, 42);
```

A name that ends in `.ts` or `.mts` means TypeScript.

## Imports

A runtime can't import anything until you say how. That takes the feature `loader` and two parts: a
**resolver** turns what is written in the `import` into a name, and a **loader** gives the module of that
name.

```rust
use opon::{Context, Module, Runtime, loader::{BuiltinLoader, BuiltinResolver}};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_loader(
        BuiltinResolver::default().with_module("config"),
        BuiltinLoader::default().with_module("config", "export const port = 8080"),
    );
    Context::full(&runtime)?.with(|ctx| {
        let source = "import { port } from 'config'; globalThis.port = port";
        Module::evaluate(ctx.clone(), "main", source)?.finish::<()>()?;
        assert_eq!(ctx.globals().get::<_, u16>("port")?, 8080);
        Ok(())
    })
}
```

| Resolver | Loader | For |
|---|---|---|
| `BuiltinResolver` | `BuiltinLoader` | source text in your program |
| `BuiltinResolver` | `ModuleLoader` | modules written in Rust |
| `FileResolver` | `ScriptLoader` | files; `.js`, `.mjs`, `.ts` and `.mts` |
| `Bundle` | `Bundle` | [bytecode](/docs/embedding/bytecode/) in your program |

Put several into a tuple to try one after the other: `(first, second)`.

:::warning
`FileResolver` finds files below the paths you add, and relative ones from the importing module.
For code you don't trust, write a resolver that decides for each name.
:::

## Your own resolver and loader

```rust
use opon::{
    Context, Ctx, Error, Module, Result, Runtime,
    loader::{ImportAttributes, Loader, Resolver},
    module::Declared,
};

struct Plugins;

impl Resolver for Plugins {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<String> {
        match name.strip_prefix("plugin:") {
            Some(plugin) => Ok(format!("{plugin}.ts")),
            None => Err(Error::new_resolving(base, name)),
        }
    }
}

impl Loader for Plugins {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js, Declared>> {
        let source = format!("export const name: string = {name:?}");
        Module::declare(ctx.clone(), name, source)
    }
}

fn main() -> Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_loader(Plugins, Plugins);
    Context::full(&runtime)?.with(|ctx| {
        let source = "import { name } from 'plugin:mail'; globalThis.found = name";
        Module::evaluate(ctx.clone(), "main", source)?.finish::<()>()?;
        assert_eq!(ctx.globals().get::<_, String>("found")?, "mail.ts");
        Ok(())
    })
}
```

A module is loaded once for each context.

## Modules in Rust

With the feature `macro`, a Rust module becomes a JavaScript one. What is `pub` is exported:

```rust
use opon::{Context, Module, Runtime};

#[opon::module(rename_vars = "camelCase")]
mod geometry {
    pub const UNIT_NAME: &str = "cm";

    #[opon::function]
    pub fn area(width: f64, height: f64) -> f64 {
        width * height
    }
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        Module::declare_def::<js_geometry, _>(ctx.clone(), "geometry")?;
        let source = "import { area, unitName } from 'geometry'; globalThis.text = area(2, 3) + unitName";
        Module::evaluate(ctx.clone(), "main", source)?.finish::<()>()?;
        assert_eq!(ctx.globals().get::<_, String>("text")?, "6cm");
        Ok(())
    })
}
```

The macro makes a type named `js_` and the name of your module.

## std, os and bjson

The feature `std` adds [these modules](/docs/std/) to every context. They read files and start
programs, so leave them out for code you don't trust.
