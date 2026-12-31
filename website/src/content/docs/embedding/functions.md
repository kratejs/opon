---
title: Functions
description: Give Rust functions to JavaScript, call JavaScript functions, and handle optional and repeated arguments.
---

# Functions

## From Rust to JavaScript

Any function or closure works if its arguments and its result [convert](/docs/embedding/values/#types):

```rust
use opon::Function;

let area = Function::new(ctx.clone(), |width: f64, height: f64| width * height)?;
ctx.globals().set("area", area)?;
assert_eq!(ctx.eval::<f64, _>("area(3, 4)")?, 12.0);
```

`Func::from` is shorter where you set a property:

```rust
use opon::prelude::Func;

ctx.globals().set("log", Func::from(|text: String| println!("{text}")))?;
ctx.eval::<(), _>("log('from a script')")?;
```

A missing argument, or one of the wrong type, throws a `TypeError` in JavaScript. Your function is not
called.

## Special arguments

| Type | What it gets |
|---|---|
| `Ctx<'js>` | the context, wherever it stands in the list |
| `Opt<T>` | an argument that may be left out |
| `Rest<T>` | all that follow |
| `This<T>` | `this` |
| `Exhaustive` | nothing, but more arguments than named are an error |

```rust
use opon::{Function, prelude::{Opt, Rest}};

let join = Function::new(ctx.clone(), |first: String, rest: Rest<String>| {
    rest.0.iter().fold(first, |text, part| text + "-" + part)
})?;
let round = Function::new(ctx.clone(), |n: f64, digits: Opt<i32>| {
    let factor = 10f64.powi(digits.0.unwrap_or(0));
    (n * factor).round() / factor
})?;
ctx.globals().set("join", join)?;
ctx.globals().set("round", round)?;

assert_eq!(ctx.eval::<String, _>("join('a', 'b', 'c')")?, "a-b-c");
assert_eq!(ctx.eval::<f64, _>("round(3.14159, 2)")?, 3.14);
assert_eq!(ctx.eval::<f64, _>("round(0.7)")?, 1.0);
```

## Throw an exception

Return a `Result`. `Exception` makes the errors of JavaScript:

```rust
use opon::{Ctx, Exception, Function};

fn divide(ctx: Ctx<'_>, a: f64, b: f64) -> opon::Result<f64> {
    if b == 0.0 {
        return Err(Exception::throw_range(&ctx, "division by zero"));
    }
    Ok(a / b)
}
ctx.globals().set("divide", Function::new(ctx.clone(), divide)?)?;
let name: String = ctx.eval("try { divide(1, 0) } catch (e) { e.name }")?;
assert_eq!(name, "RangeError");
```

A panic in a Rust function can't be caught by JavaScript. It ends the script and continues in the
Rust code that started it.

## Change state

A closure that changes what it captured needs `MutFn`:

```rust
use opon::prelude::{Func, MutFn};

let mut count = 0;
let next = MutFn::from(move || {
    count += 1;
    count
});
ctx.globals().set("next", Func::from(next))?;
assert_eq!(ctx.eval::<i32, _>("next(); next()")?, 2);
```

## From JavaScript to Rust

Arguments are a tuple. One argument needs a comma: `(1,)`.

```rust
use opon::{Function, Object, prelude::This};

let add: Function = ctx.eval("(a, b) => a + b")?;
assert_eq!(add.call::<_, i32>((2, 3))?, 5);

let cart: Object = ctx.eval("({ total: 5, tax(rate) { return this.total * rate } })")?;
let tax: Function = cart.get("tax")?;
assert_eq!(tax.call::<_, f64>((This(cart.clone()), 0.2))?, 1.0);
```

## Values inside closures

A closure keeps the JavaScript values it captured alive. If one of them leads back to the function, neither
is ever freed before the runtime. Hand such values to `new_traced`, where the collector can see
them:

```rust
use opon::{Function, Object};

let object = Object::new(ctx.clone())?;
let get = Function::new_traced(ctx.clone(), object.clone(), |object: &Object| {
    object.get::<_, i32>("n")
})?;
object.set("n", 7)?;
object.set("get", get)?;
ctx.globals().set("object", object)?;
assert_eq!(ctx.eval::<i32, _>("object.get()")?, 7);
```
