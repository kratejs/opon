---
title: Runtimes & Contexts
description: Create runtimes and contexts, evaluate code and keep values for later.
---

# Runtimes & Contexts

| | |
|---|---|
| `Runtime` | the heap, the compilers, the limits and the module loader |
| `Context` | a set of global objects inside a runtime |
| `Ctx<'js>` | access to a context while you are inside `with` |

Both `Runtime` and `Context` are handles. Clones refer to the same thing, and it goes away with the
last of them.

## Create a context

`Context::full` has all of the language. `Context::builder` takes only what you name:

```rust
use opon::{Context, Runtime, context::intrinsic};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let context = Context::builder()
        .with::<intrinsic::Json>()
        .with::<intrinsic::Promise>()
        .build(&runtime)?;

    context.with(|ctx| {
        let has_date: bool = ctx.eval("typeof Date !== 'undefined'")?;
        assert!(!has_date);
        Ok(())
    })
}
```

`Object`, `Function`, `Array` and the errors are always there. Without `intrinsic::Eval`, scripts
can't run strings as code; `Ctx::eval` in Rust still can.

Contexts of one runtime can pass values to each other. Contexts of different runtimes can't.

## What to keep

A runtime with a full context takes about 80 µs to make. That's cheap enough for one per task, and the
safest way to keep tasks apart. To run the same script many times, keep the context and a function
instead: compiled code stays with it.

## Evaluate code

```rust
// Inside `context.with(|ctx| { … })`
let n: i32 = ctx.eval("6 * 7")?;
let typed: i32 = ctx.eval_typescript("const n: number = 41; n + 1")?;
assert_eq!(n, typed);
```

`eval` runs a script in strict mode and returns its last value. For other settings:

```rust
use opon::context::EvalOptions;

let mut options = EvalOptions::default();
options.strict = false;
options.filename = Some("rules/user-17.js".into());
ctx.eval_with_options::<(), _>("var count = 1", options)?;
```

The file name appears in stack traces. `eval_file` reads a file, and modules have
[functions of their own](/docs/embedding/modules/).

## Keep a value for later

A value belongs to the `with` it came from; the lifetime `'js` makes sure of that. `Persistent`
carries it out:

```rust
use opon::{Context, Function, Persistent, Runtime};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;

    let add: Persistent<Function<'static>> = context.with(|ctx| {
        let add: Function = ctx.eval("(a, b) => a + b")?;
        opon::Result::Ok(Persistent::save(&ctx, add))
    })?;

    context.with(|ctx| {
        let sum: i32 = add.restore(&ctx)?.call((2, 3))?;
        assert_eq!(sum, 5);
        Ok(())
    })
}
```

:::warning
Don't put a `Persistent` into a closure or a class that JavaScript owns. The collector can't see that cycle, and
it is never freed. Store the value itself there.
:::

## Keep Rust data in a context

`ctx.store_userdata(data)` keeps a value of any type with the context, and `ctx.userdata::<T>()`
gets it back. It's a good place for a database pool or a request, because every Rust function called from
JavaScript can ask for `Ctx`.

```rust
use opon::{Context, Ctx, Function, JsLifetime, Runtime};

#[derive(JsLifetime)]
struct User {
    name: String,
}

fn user_name(ctx: Ctx<'_>) -> String {
    ctx.userdata::<User>().map(|u| u.name.clone()).unwrap_or_default()
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        ctx.store_userdata(User { name: "Ada".into() }).ok();
        ctx.globals().set("userName", Function::new(ctx.clone(), user_name)?)?;
        let name: String = ctx.eval("userName()")?;
        assert_eq!(name, "Ada");
        Ok(())
    })
}
```

## Don't nest

Calling `with` inside `with` of the same runtime panics. Pass `&Ctx` on to your functions instead.
