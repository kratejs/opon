---
title: From rquickjs
description: Move a Rust program from rquickjs to Opon, and know what behaves differently.
---

# From rquickjs

Opon's API follows rquickjs 0.15. Most of a port is a new name for the crate.

## Move over

1. Replace the dependency. Features have the same names, but `std` means something else (see below).

   ```toml
   [dependencies]
   opon = { git = "https://github.com/kratejs/opon", features = ["macro", "futures"] }
   ```

2. Rename the crate in your code:

   ```sh
   grep -rl rquickjs src | xargs sed -i 's/rquickjs/opon/g'
   ```

3. Build, and look up errors in the [full table](https://github.com/kratejs/opon/blob/main/crates/opon/docs/rquickjs.md) of
   every public item.

Attributes in macros are still written `#[qjs(...)]`.

## What behaves differently

| | rquickjs | Opon |
|---|---|---|
| Freeing | an object dies with its last reference | at a later collection; Rust data in it is dropped then. `Runtime::run_gc` does it at once |
| Panics in callbacks | | can't be caught by JavaScript; they continue in the Rust code that called it |
| Endless recursion | stack overflow | `const f = () => f()` never ends, as strict code has proper tail calls. Set an [interrupt handler](/docs/embedding/limits/) |
| Constructors made from Rust functions | | must return an object |
| Numbers too large for an `i32` | the nearest `i32`, in 0.15.0 | an error, as for all other integers |
| Error messages | QuickJS's | V8's |
| Feature `parallel` | | functions, futures and classes must be `Send` |

## What is missing

| rquickjs | Instead |
|---|---|
| `Runtime::new_with_alloc`, feature `rust-alloc` | Opon always uses Rust's global allocator. Replace that |
| `NativeLoader`, `module_init!`, feature `dyn-load` | nothing: they load C libraries made for QuickJS |
| `qjs`, the C functions | `opon::vm`, an interface that may change |
| `set_dump_flags`, features `dump-*` | `Value::dump`, `Runtime::memory_usage` |

`MemoryUsage` has other fields. The feature `std` adds the JavaScript modules `std`, `os` and `bjson`; Rust's own `std` is
always needed.

## Bytecode

The format is different. Compile your modules again with [`embed!` or `Module::write`](/docs/embedding/bytecode/).

## What you gain

- [TypeScript](/docs/core-concepts/typescript/), with `Ctx::eval_typescript` or modules named `.ts`
- machine code, `Intl` and `Temporal`
- conversions through [serde](/docs/embedding/values/#serde)
- builds without a C compiler
- faster calls between the languages, by a factor of [two to six](/docs/performance/#between-rust-and-javascript) for most of
  them
