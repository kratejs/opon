---
title: Promises & Async
description: Await promises in Rust, return futures to JavaScript and run timers.
---

# Promises & Async

## Without async Rust

Reactions of promises are jobs. They run when you ask for it:

```rust
use opon::Promise;

let promise: Promise = ctx.eval("(async () => { await null; return 'done' })()")?;
let text: String = promise.finish()?;
assert_eq!(text, "done");
```

`finish` runs jobs until this promise is settled. It returns `Error::WouldBlock` if there are none left and it still
isn't. `ctx.drain_jobs()` runs all of them.

## With async Rust

The feature `futures` adds `AsyncRuntime` and `AsyncContext`. They work with any executor. This uses
Tokio:

```rust
use opon::{AsyncContext, AsyncRuntime, Promise, prelude::*};
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() -> opon::Result<()> {
    let runtime = AsyncRuntime::new()?;
    let context = AsyncContext::full(&runtime).await?;

    let result = context.async_with(async |ctx| {
        let sleep = |ms: u64| tokio::time::sleep(Duration::from_millis(ms));
        ctx.globals().set("sleep", Func::from(Async(sleep)))?;

        let promise: Promise = ctx.eval("(async () => { await sleep(5); return 'done' })()")?;
        promise.into_future::<String>().await
    });
    assert_eq!(result.await.expect("no job failed")?, "done");
    Ok(())
}
```

- `Async(f)` wraps a Rust function that returns a future. JavaScript gets a promise.
- `promise.into_future::<T>().await` waits for a promise in Rust.
- `ctx.spawn(future)` runs a future next to your script.

## Keep things going

Promises and spawned futures only move while somebody drives the runtime:

| | |
|---|---|
| inside `async_with` | while your closure waits |
| `runtime.idle().await` | until nothing is left |
| `tokio::spawn(runtime.drive())` | in the background, until the runtime is dropped. On several threads this takes the feature [`parallel`](/docs/embedding/threads/) |

## Values that may be promises

`MaybePromise` accepts both a value and a promise for one, as `await` does. Use it for callbacks that users may
write with or without `async`:

```rust
use opon::{Function, promise::MaybePromise};

let handler: Function = ctx.eval("async () => 5")?;
let result: MaybePromise = handler.call(())?;
assert_eq!(result.finish::<i32>()?, 5);
```

## Timers

A context has no `setTimeout`. You can write one with `Async` as above. Or use the feature `std`, where `os` has
timers, and run the event loop:

```rust
use opon::{Context, Module, Runtime};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        let source = "import * as os from 'os'; os.setTimeout(() => { globalThis.done = true }, 5)";
        Module::evaluate(ctx.clone(), "main", source)?.finish::<()>()
    })?;

    runtime.run_event_loop().expect("no callback failed");
    assert!(context.with(|ctx| ctx.globals().get::<_, bool>("done"))?);
    Ok(())
}
```

`run_event_loop` waits until nothing is left. `poll_event_loop` does only what is ready, for programs with a
loop of their own.

## Rejections nobody handles

By default they are ignored. To hear of them:

```rust
use opon::Runtime;

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_host_promise_rejection_tracker(Some(Box::new(|_ctx, _promise, reason, handled| {
        if !handled {
            eprintln!("not handled yet: {reason:?}");
        }
    })));
    Ok(())
}
```

It is called again with `handled` when somebody adds a handler later.
