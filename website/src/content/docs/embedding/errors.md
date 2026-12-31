---
title: Errors
description: Read exceptions in Rust, with message and stack, and throw your own.
---

# Errors

Everything that runs JavaScript returns `opon::Result`. If a script throws, you get `Error::Exception`. The thrown
value itself waits in the context.

## See what was thrown

`catch` puts both together:

```rust
use opon::{CatchResultExt, CaughtError};

let result = ctx.eval::<(), _>("null.x").catch(&ctx);
match result {
    Err(CaughtError::Exception(exception)) => {
        assert_eq!(
            exception.message().as_deref(),
            Some("Cannot read properties of null (reading 'x')")
        );
        println!("{}", exception.stack().unwrap_or_default());
    }
    Err(CaughtError::Value(value)) => println!("threw {value:?}"),
    Err(CaughtError::Error(error)) => println!("not from the script: {error}"),
    Ok(()) => {}
}
```

| | |
|---|---|
| `CaughtError::Exception` | an `Error` object, with `message()` and `stack()` |
| `CaughtError::Value` | anything else that was thrown, such as a string |
| `CaughtError::Error` | an error of Rust code, such as a conversion that failed |

To print any of them, `{error}` is enough.

:::tip
Call `catch` before you leave `with`. Outside of it, only `Error::Exception` is left, which doesn't say what
happened.
:::

## Throw from Rust

A function that returns `Err` throws. `Exception` has a function for each kind of error:

```rust
use opon::{Ctx, Exception, Function};

fn load(ctx: Ctx<'_>, id: u32) -> opon::Result<String> {
    match id {
        1 => Ok("Dune".into()),
        _ => Err(Exception::throw_message(&ctx, &format!("no book {id}"))),
    }
}
ctx.globals().set("load", Function::new(ctx.clone(), load)?)?;
let text: String = ctx.eval("try { load(2) } catch (e) { e.message }")?;
assert_eq!(text, "no book 2");
```

| | |
|---|---|
| `throw_message` | `Error` |
| `throw_type`, `throw_range`, `throw_syntax`, `throw_reference` | `TypeError` and so on |
| `ctx.throw(value)` | any value |

## Pass an exception on

If a callback fails, return its error with `?`. The exception goes on to the JavaScript code that
called you, with its stack.

## Stack traces

Give scripts a name with [`EvalOptions::filename`](/docs/embedding/runtimes/#evaluate-code), or modules
a real path. For TypeScript, lines and columns are those of the source.

## Errors of jobs

`JobError` comes from functions that run jobs, such as `drain_jobs` and `run_event_loop`. It means that a
callback threw where nobody could catch it. The other jobs are still there: call the function again to go
on.
