# opon

Embeds the Opon JavaScript and TypeScript engine in Rust programs. Opon is
written in Rust from end to end: there is no C code to build, and no C compiler
needed to cross-compile.

The interface is that of [rquickjs](https://github.com/DelSkayn/rquickjs), so
that programs can move from one to the other. [docs/rquickjs.md](docs/rquickjs.md)
lists every item and what is different.

## Quick start

```rust
use opon::{CatchResultExt, Context, Function, Object, Runtime};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(64 << 20);
    let context = Context::full(&runtime)?;

    context.with(|ctx| {
        // Rust functions become JavaScript functions.
        let greet = Function::new(ctx.clone(), |name: String| format!("Hello, {name}!"))?;
        ctx.globals().set("greet", greet)?;

        let text: String = ctx.eval("greet('world')")?;
        assert_eq!(text, "Hello, world!");

        // Values convert to Rust types, or stay what they are.
        let point: Object = ctx.eval("({ x: 1, y: [2, 3] })")?;
        let y: Vec<i32> = point.get("y")?;
        assert_eq!(y, [2, 3]);

        // TypeScript works too: its types are erased, not checked.
        let n: i32 = ctx.eval_typescript("const twice = (n: number): number => n * 2; twice(21)")?;
        assert_eq!(n, 42);

        // Exceptions are errors, and can be looked at.
        if let Err(error) = ctx.eval::<(), _>("null.x").catch(&ctx) {
            println!("{error}");
        }
        opon::Result::Ok(())
    })?;
    Ok(())
}
```

## Classes

With the feature `macro`:

```rust
use opon::{Class, Context, Runtime, class::Trace, JsLifetime};

#[derive(Trace, JsLifetime)]
#[opon::class]
struct Counter {
    #[qjs(get, set)]
    count: u32,
}

#[opon::methods]
impl Counter {
    #[qjs(constructor)]
    fn new() -> Self {
        Counter { count: 0 }
    }
    fn add(&mut self, n: u32) -> u32 {
        self.count += n;
        self.count
    }
}

# fn main() -> opon::Result<()> {
let runtime = Runtime::new()?;
Context::full(&runtime)?.with(|ctx| {
    Class::<Counter>::define(&ctx.globals())?;
    let n: u32 = ctx.eval("const c = new Counter(); c.add(2); c.count += 3; c.count")?;
    assert_eq!(n, 5);
    Ok(())
})
# }
```

## Futures

With the feature `futures`, promises are futures and async functions return
promises:

```rust
use opon::{AsyncContext, AsyncRuntime, Promise, prelude::*};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> opon::Result<()> {
let runtime = AsyncRuntime::new()?;
let context = AsyncContext::full(&runtime).await?;
let result = context.async_with(async |ctx| {
    let sleep = |ms: u64| tokio::time::sleep(std::time::Duration::from_millis(ms));
    ctx.globals().set("sleep", Func::from(Async(sleep)))?;
    let promise: Promise = ctx.eval("(async () => { await sleep(5); return 'done' })()")?;
    promise.into_future::<String>().await
});
assert_eq!(result.await.unwrap()?, "done");
# Ok(())
# }
```

## Memory and safety

Values are handles: they keep what they stand for alive wherever they are
stored. A handle belongs to its runtime through the lifetime `'js`; to keep a
value for later, use `Persistent`.

Rust data can be part of the JavaScript heap, and hold handles itself. A cycle
that goes through it is collected if the collector is told about those handles.
Classes do that with `Trace`, usually derived. The captures of a closure cannot
be looked into: put values that may lead back to the function into the data of
`Function::new_traced`.

No safe code should be able to cause undefined behaviour, whatever a `Trace`, a
`Drop` or a callback does. A wrong `Trace` can make values disappear early;
their handles then refer to some harmless stand-in. The one thing that has to
be trusted is bytecode, so loading it is `unsafe`.

## Features

| feature | what it adds |
|---|---|
| `jit` (default) | compiles hot code to machine code (x86-64 with System V calls) |
| `intl` (default) | `Intl`, and `toLocaleString` and its like for the languages of the world |
| `intl-full` | data for all locales of CLDR, not only the well covered ones |
| `macro` | attribute and derive macros |
| `loader` | module loaders and resolvers |
| `futures` | `AsyncRuntime` |
| `parallel` | runtimes that can be sent to and shared between threads |
| `serde` | conversions through serde |
| `std` | the modules `std`, `os` and `bjson` of quickjs-ng; run their timers with `Runtime::run_event_loop` |
| `chrono`, `either`, `indexmap`, `half`, `bytes`, `hashbrown`, `phf` | conversions for the types of these crates |
| `full`, `full-async` | all but `jit`, `intl`, `parallel` and `std`; without and with `futures` |

Most of the engine's size is the data for `Intl`. A small program with the
engine in it, built for release with `panic = "abort"`, fat LTO and stripped:

| features | size |
|---|---:|
| none | 3.7 MB |
| `jit` | 3.8 MB |
| `jit`, `intl` (default) | 10.9 MB |

## Compared with rquickjs

Release builds with the default features on x86-64 Linux, the best of nine
runs in turn with rquickjs 0.15 on a busy machine. They measure the border
between the languages, not the engines behind it:

| operation | opon | rquickjs | speed of opon |
|---|---:|---:|---:|
| Runtime::new + Context::full | 658.2 µs | 162.4 µs | 0.25x |
| Context::with (empty) | 8.3 ns | 5.3 ns | 0.64x |
| JS calls Rust (i32, i32) -> i32 | 36.5 ns | 139.8 ns | 3.83x |
| JS calls Rust no arguments | 15.6 ns | 84.8 ns | 5.44x |
| JS calls Rust String | 61.1 ns | 192.7 ns | 3.15x |
| JS calls Rust no arguments -> &str | 33.7 ns | 124.1 ns | 3.68x |
| JS calls Rust Vec<i32> of 100 | 1.0 µs | 2.3 µs | 2.24x |
| Rust calls JS (i32, i32) -> i32 | 75.5 ns | 86.6 ns | 1.15x |
| Rust calls JS () | 58.6 ns | 31.8 ns | 0.54x |
| Rust calls JS (&str) -> i32 | 96.8 ns | 105.0 ns | 1.08x |
| Object::get::<i32> | 30.8 ns | 34.1 ns | 1.11x |
| Object::get::<String> | 51.2 ns | 92.0 ns | 1.80x |
| Object::get::<Value> (object) | 27.3 ns | 34.7 ns | 1.27x |
| Object::set i32 | 30.5 ns | 35.9 ns | 1.18x |
| Object::new + 3 set | 228.5 ns | 440.9 ns | 1.93x |
| Object::keys of 4 | 168.0 ns | 358.2 ns | 2.13x |
| Array::get::<i32> | 5.8 ns | 12.3 ns | 2.12x |
| Vec<i32> from JS, each | 6.6 ns | 16.8 ns | 2.55x |
| Vec<i32> into JS, each | 5.7 ns | 17.2 ns | 3.02x |
| &str of 1000 into JS | 72.2 ns | 114.6 ns | 1.59x |
| String of 1000 from JS | 57.9 ns | 184.5 ns | 3.19x |
| String of 400, not ASCII, from JS | 1.4 µs | 1.7 µs | 1.18x |
| Value::clone + drop | 4.3 ns | 7.3 ns | 1.70x |
| Persistent save + restore | 19.9 ns | 9.6 ns | 0.48x |
| Function::new | 34.9 ns | 171.4 ns | 4.91x |
| JS calls a class method | 56.7 ns | 207.5 ns | 3.66x |
| JS reads a class field | 56.6 ns | 197.0 ns | 3.48x |
| JS makes a class instance | 172.0 ns | 360.2 ns | 2.09x |
| Rust error thrown and caught | 298.2 ns | 1.1 µs | 3.59x |
| eval("1 + 1") | 5.6 µs | 1.8 µs | 0.32x |

Five are slower here. Starting takes four times as long, since there is more to
set up, and code that is compiled to run once three times: keep a context
instead of making one for each task, and a `Function` instead of calling
`eval` again. The least things that can be done, which are entering a context,
calling a function that does nothing and saving a value, take about twice as
long, which is some ten or twenty nanoseconds.

What is different for code that comes from rquickjs is in
[docs/rquickjs.md](docs/rquickjs.md).

## Licence

[Apache-2.0](https://github.com/kratejs/opon/blob/main/LICENSE) (c) kratejs. Large parts of this crate and of `opon-macro` are derived
from rquickjs, which is under the MIT licence: see
[LICENSE-rquickjs](LICENSE-rquickjs).
