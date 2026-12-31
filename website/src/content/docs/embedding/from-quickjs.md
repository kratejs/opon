---
title: From quickjs-ng
description: Replace qjs with opon, and find the Rust counterparts of QuickJS's C functions.
---

# From quickjs-ng

## Scripts

Programs for `qjs` run with `opon`. The modules `std`, `os` and `bjson` have the same functions, and most options have the
same names.

| | |
|---|---|
| `qjs -m file.js` | `opon -m file.js`; without `-m`, Opon decides [as Node does](/docs/core-concepts/modules/#module-or-commonjs) |
| `qjsc -o app app.js` | `opon -c app.js -o app` |
| `.so` modules | can't be loaded |

A file without `import` or `export` is CommonJS, so its variables are not global. Use `--script` for the old
behaviour.

### Differences

- Messages of errors are V8's.
- `std.urlGet` has no HTTPS. `qjs` runs `curl` for it, Opon doesn't.
- `gc()` can miss an object for a while if the processor's stack still seems to refer to it.
- An error in the main program's handler for worker messages ends the program.
- [Bytecode](/docs/cli/compiling/#make-bytecode) has another format.

## C programs

Opon has no C interface. If your program is written in Rust or can call it, these are the counterparts:

| C | Rust |
|---|---|
| `JS_NewRuntime`, `JS_NewContext` | `Runtime::new`, `Context::full` |
| `JS_Eval` | `Ctx::eval`, `Module::evaluate` |
| `JS_NewCFunction`, `JS_NewCFunctionData` | `Function::new` with a closure; `Function::new_traced` |
| `JS_NewClass` | [`#[opon::class]`](/docs/embedding/classes/) |
| `JS_SetMemoryLimit`, `JS_SetMaxStackSize`, `JS_SetInterruptHandler` | [`Runtime::set_…`](/docs/embedding/limits/) |
| `JS_SetModuleLoaderFunc` | [`Runtime::set_loader`](/docs/embedding/modules/) |
| `JS_ExecutePendingJob`, `js_std_loop` | `Runtime::execute_pending_job`, `Runtime::run_event_loop` |
| `JS_WriteObject`, `JS_ReadObject` | `serialize::write_object`, `serialize::read_object`; `Module::write`, `Module::load` for bytecode |
| `JS_SetContextOpaque` | `Ctx::store_userdata` |
| `JS_FreeValue`, `JS_DupValue` | nothing: values are freed when you drop them, and `clone` makes another handle |
