---
title: Threads
description: Run scripts on several threads, with one runtime each or with a shared one.
---

# Threads

Runtimes have nothing in common, so the simplest way is one for each thread:

```rust
use opon::{Context, Runtime};
use std::thread;

fn main() {
    let results: Vec<i32> = thread::scope(|scope| {
        let threads: Vec<_> = (1..=4)
            .map(|n| {
                scope.spawn(move || {
                    let runtime = Runtime::new().unwrap();
                    let context = Context::full(&runtime).unwrap();
                    context.with(|ctx| ctx.eval(format!("{n} * 10")).unwrap())
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(results, [10, 20, 30, 40]);
}
```

A runtime takes about 80 µs to make, so a pool is only worth it if scripts are large.

## Share one runtime

With the feature `parallel`, `Runtime` and `Context` are `Send` and `Sync`. Any thread can call
`with`; a lock lets in one at a time. You need this for `tokio::spawn` with an executor on several threads.

- It doesn't make scripts run at the same time.
- Everything that JavaScript owns must be `Send`: functions, futures, classes and user data.
- Calling `with` inside `with` of the same runtime waits forever instead of panicking.
- Every access takes a lock, so leave the feature out if you don't need it.

## Pass data between runtimes

Values can't leave their runtime. [`opon::serialize`](/docs/embedding/values/#copy-to-another-runtime)
makes bytes of them. To share memory, give both an `ArrayBuffer` made with `from_source_shared`: scripts see it as a
`SharedArrayBuffer`.

## Stack size

Scripts can go as deep as the stack of the thread allows, up to `set_max_stack_size`. Threads made by Rust have
2 MB. Use `thread::Builder::stack_size` for more.
