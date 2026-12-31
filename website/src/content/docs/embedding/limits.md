---
title: Limits & Sandboxing
description: Limit memory, stack and time of scripts, and know what a sandbox does not cover.
---

# Limits & Sandboxing

A context has the language and nothing else. A script can't read files, open connections or see the environment
unless you add a function for it.

What a script can do is use up memory and time. Set limits for both.

```rust
use opon::{CatchResultExt, Context, Runtime};
use std::time::{Duration, Instant};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(32 << 20);
    runtime.set_max_stack_size(512 << 10);

    let end = Instant::now() + Duration::from_millis(50);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > end)));

    Context::full(&runtime)?.with(|ctx| {
        let result = ctx.eval::<(), _>("for (;;) {}").catch(&ctx);
        assert!(result.is_err());
        Ok(())
    })
}
```

| Limit | Default | When it is reached |
|---|---|---|
| `set_memory_limit(bytes)` | none | `InternalError: out of memory`, which the script can catch |
| `set_max_stack_size(bytes)` | 1 MB, never more than the thread has | `RangeError`, which the script can catch |
| `set_interrupt_handler` | none | the script ends. It can't catch that |

The interrupt handler is called every so often while a script runs, machine code and regular expressions
included. Return `true` to stop it. Set the end anew before each script.

:::warning
A script that caught an out-of-memory error can go on and try again. Always set a time limit as well.
:::

## Take things away

- `Context::builder` leaves out [whole parts](/docs/embedding/runtimes/#create-a-context), `eval` for
  example.
- Without a [loader](/docs/embedding/modules/#imports), no `import` works.
- Without the feature `std`, there is no way to files and processes.
- `runtime.set_can_block(false)` keeps `Atomics.wait` from stopping the thread.
- Without the feature `jit`, no memory is made executable.

## Keep users apart

Use one runtime per user or request. Contexts of the same runtime share memory limits and can
hand each other objects.

Your own functions are part of the border. A script can call them with any arguments, in any order, and as often as
it likes. Check paths and sizes in Rust.

## What this doesn't cover

- **Memory of your own functions.** The limit counts what JavaScript owns.
- **Timing attacks.** Scripts have precise clocks if you give them one, and share a process with your data.
- **Bugs in the engine.** Opon is young, and machine code is the hardest part to get right. For hostile code, leave
  out `jit` and run it in a process of its own with the limits of the system.
- **Bytecode.** Never load any [from others](/docs/embedding/bytecode/).

## Measure memory

```rust
use opon::Runtime;

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let usage = runtime.memory_usage();
    println!("{} bytes, {} objects, {} collections", usage.used, usage.objects, usage.collections);
    Ok(())
}
```

`runtime.run_gc()` collects at once and drops all Rust data of unused objects.
`set_gc_threshold` says how large the heap may get before the next collection.
