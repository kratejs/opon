---
title: Values & Conversions
description: Convert between Rust and JavaScript types, read objects and arrays, and use serde.
---

# Values & Conversions

Values convert wherever you get, set, call or return them. You choose the Rust type:

```rust
use opon::{Object, Value};

let point: Object = ctx.eval("({ x: 1, y: [2, 3], label: null })")?;
let x: i32 = point.get("x")?;
let y: Vec<i32> = point.get("y")?;
let label: Option<String> = point.get("label")?;
let anything: Value = point.get("y")?;

assert_eq!((x, y, label), (1, vec![2, 3], None));
assert!(anything.is_array());
```

A value of the wrong type is an error, `Error::FromJs`. Nothing is converted behind your back: to get what
`String(value)` or `Number(value)` would give, ask for `Coerced<String>` or `Coerced<f64>`.

## Types

| Rust | JavaScript |
|---|---|
| `bool`, `()` | boolean, `undefined` |
| `i8` … `u64`, `usize`, `f32`, `f64` | number; one that doesn't fit is an error |
| `String`, `&str`, `char` | string |
| `Option<T>` | `None` is `undefined`; both `null` and `undefined` become `None` |
| `Vec<T>`, tuples | array |
| `HashMap<String, T>`, `BTreeMap<String, T>` | object |
| `Result<T, opon::Error>` | the value, or a thrown exception |
| closures, wrapped in `Func` | function |
| `TypedArray<T>`, `ArrayBuffer` | typed arrays and buffers |

`Object`, `Array`, `Function`, `Symbol`, `BigInt`, `Promise` and others stand for JavaScript's own values. They
are handles: a clone is the same object, and it stays alive as long as you hold it.

## Objects

```rust
use opon::Object;

let book = Object::new(ctx.clone())?;
book.set("title", "Dune")?;
book.set("pages", 612)?;
ctx.globals().set("book", book.clone())?;

ctx.eval::<(), _>("book.read = true")?;
assert!(book.get::<_, bool>("read")?);
assert!(!book.contains_key("author")?);

for entry in book.props::<String, opon::Value>() {
    let (key, value) = entry?;
    println!("{key}: {:?}", value.type_of());
}
```

## Your own structs

The feature `macro` has derives that turn a struct into a plain object and back:

```rust
use opon::{Context, FromJs, IntoJs, Runtime};

#[derive(FromJs, IntoJs)]
#[qjs(rename_all = "camelCase")]
struct Book {
    title: String,
    page_count: u32,
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        let book: Book = ctx.eval("({ title: 'Emma', pageCount: 474 })")?;
        assert_eq!((book.title.as_str(), book.page_count), ("Emma", 474));
        ctx.globals().set("book", book)?;
        assert_eq!(ctx.eval::<u32, _>("book.pageCount")?, 474);
        Ok(())
    })
}
```

The object is a copy. To let JavaScript work on the Rust value itself, make it a
[class](/docs/embedding/classes/).

## serde

With the feature `serde`, `Serde<T>` converts every type that has serde's derives:

```rust
use opon::{Context, Runtime, serde::Serde};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Point {
    x: i32,
    y: Option<f64>,
}

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    Context::full(&runtime)?.with(|ctx| {
        let Serde(point): Serde<Point> = ctx.eval("({ x: 1, y: 2.5 })")?;
        ctx.globals().set("point", Serde(point))?;
        assert_eq!(ctx.eval::<i32, _>("point.x")?, 1);
        Ok(())
    })
}
```

It converts directly, without JSON text in between. The result is what JSON would give, but `NaN` and
infinities are kept, large integers become a `BigInt` and bytes a `Uint8Array`.

## Copy to another runtime

`opon::serialize::write_object` turns a value into bytes, and `read_object` makes a value of them, in
the same runtime or another. It keeps `Map`, `Set`, `Date`, typed arrays and cycles.
