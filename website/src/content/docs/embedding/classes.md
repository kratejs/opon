---
title: Classes
description: Let JavaScript create Rust structs, call their methods and read their fields.
---

# Classes

A class is a Rust value that JavaScript holds. Methods run on the value itself, not on a copy. You need the
feature `macro`.

```rust
use opon::{Class, Context, JsLifetime, Runtime, class::Trace};

#[derive(Trace, JsLifetime)]
#[opon::class]
struct Counter {
    #[qjs(get, set)]
    count: u32,
}

#[opon::methods]
impl Counter {
    #[qjs(constructor)]
    fn new(start: u32) -> Self {
        Counter { count: start }
    }
    fn add(&mut self, n: u32) -> u32 {
        self.count += n;
        self.count
    }
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        Class::<Counter>::define(&ctx.globals())?;
        let n: u32 = ctx.eval("const c = new Counter(1); c.add(2); c.count += 3; c.count")?;
        assert_eq!(n, 6);
        Ok(())
    })
}
```

`define` puts the constructor on an object, here the global one.

## Names and fields

| Attribute | On | |
|---|---|---|
| `rename = "Name"` | class, field, method | another name in JavaScript |
| `rename_all = "camelCase"` | class, methods | change the style of all names |
| `get`, `set` | field, method | a property that can be read, or written |
| `enumerable`, `configurable` | field, method | as in `Object.defineProperty` |
| `static` | method | a function of the class |
| `skip` | method | not for JavaScript |
| `skip_trace` | field | leave it out of `Trace` |
| `frozen` | class | only `&self` methods |

They all go into `#[qjs(...)]`, those of the class also into `#[opon::class(...)]`.

```rust
use opon::{Class, Context, JsLifetime, Runtime, class::Trace};

#[derive(Trace, JsLifetime)]
#[opon::class(rename = "Circle", rename_all = "camelCase")]
struct Round {
    #[qjs(get, set, enumerable)]
    radius: f64,
}

#[opon::methods(rename_all = "camelCase")]
impl Round {
    #[qjs(constructor)]
    fn new(radius: f64) -> Self {
        Round { radius }
    }
    #[qjs(get)]
    fn total_area(&self) -> f64 {
        std::f64::consts::PI * self.radius.powi(2)
    }
    #[qjs(static)]
    fn unit() -> Self {
        Round { radius: 1.0 }
    }
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        Class::<Round>::define(&ctx.globals())?;
        assert!(ctx.eval::<bool, _>("Circle.unit().totalArea === Math.PI")?);
        Ok(())
    })
}
```

## Create one in Rust

`Class::instance(ctx, value)` makes an object of a Rust value. A function that returns the struct does the same. To
get at the value again, borrow it:

```rust
use opon::{Class, Context, JsLifetime, Runtime, class::Trace};

#[derive(Trace, JsLifetime)]
#[opon::class]
struct Job {
    #[qjs(get, set)]
    done: bool,
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        let job = Class::instance(ctx.clone(), Job { done: false })?;
        ctx.globals().set("job", job.clone())?;
        ctx.eval::<(), _>("job.done = true")?;
        assert!(job.borrow().done);
        Ok(())
    })
}
```

`borrow` and `borrow_mut` follow the rules of `RefCell`: they panic if the value is borrowed the other way
at that moment. `try_borrow` and `try_borrow_mut` return an error instead.

## JavaScript values in fields

A struct can hold values, such as a callback. Give it the lifetime `'js`, and let `Trace` be derived so that
the collector sees them:

```rust
use opon::{Class, Context, Function, JsLifetime, Runtime, class::Trace};

#[derive(Trace, JsLifetime)]
#[opon::class]
struct Button<'js> {
    on_click: Function<'js>,
}

#[opon::methods]
impl<'js> Button<'js> {
    #[qjs(constructor)]
    fn new(on_click: Function<'js>) -> Self {
        Button { on_click }
    }
    fn click(&self) -> opon::Result<()> {
        self.on_click.call(())
    }
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        Class::<Button>::define(&ctx.globals())?;
        let n: i32 = ctx.eval("let n = 0; new Button(() => { n++ }).click(); n")?;
        assert_eq!(n, 1);
        Ok(())
    })
}
```

A value is dropped when the collector finds its object unused, not at a certain moment. For files or
locks, add a method that closes them.
