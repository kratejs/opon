# The `opon` command and its library

`crates/opon-std` is what surrounds the engine; `crates/opon-cli` is the
command. An embedder that wants the same environment calls
`opon_std::install(&mut rt, &Options::default())` on a runtime with a realm,
runs its code, and then `opon_std::run_event_loop(&mut rt)`. One that has its own
module loader calls `opon_std::install_modules` instead, for each realm: that
adds `std`, `os` and `bjson` and nothing else.

## What a program finds

| | |
|---|---|
| `qjs:std`, `qjs:os`, `qjs:bjson` | quickjs-ng's modules, also as `std`, `os`, `bjson` |
| `console`, `print` | formatted as Node 24 does it |
| `setTimeout`, `setInterval`, `setImmediate`, `clear*`, `queueMicrotask` | the timers are Node's objects, and convert to numbers |
| `structuredClone`, `DOMException`, `performance`, `navigator`, `atob`, `btoa` | |
| `TextEncoder`, `TextDecoder` | UTF-8, UTF-16 and Windows-1252 |
| `URL`, `URLSearchParams` | |
| `scriptArgs`, `execArgv`, `argv0`, `gc` | as in `qjs` |

Everything that is not a function is made when it is first looked at.

## Programs

A file is a module or CommonJS, decided as Node decides it: by extension, by
the `type` of the nearest `package.json`, else by its syntax. `--module` and
`--script` override that; a script is a classic one whose variables are global.
`.ts`, `.mts` and `.cts` are read with their types erased, by the parser itself,
so positions are those of the file. Enums and parameter properties need
`--transform-types`.

Imports are resolved as by Node's ES module loader, `require` as by its CommonJS
loader, with the conditions `node`, `import` or `require`, and `module-sync`.
Differences: `.json` files need no import attribute, and Node's built-in modules
do not exist.

Uncaught exceptions and unhandled rejections end the program with code 1, a
top-level `await` that nothing will end with 13, wrong options with 9.

## Event loop

One turn is: all jobs; unhandled rejections; one signal; one timer or message;
one file descriptor. While only timers and messages can happen, the thread waits
on the runtime's own condition variable. With descriptors or signals it waits in
`poll`, and other threads wake it through a pipe.

Standard output is buffered. It is flushed when it is a terminal and a line
ends, before the program waits, starts a process or writes elsewhere, and
otherwise at most 5 ms after `console.log`.

## Workers

`new os.Worker(file)` starts a thread with a runtime of its own. Messages are
written with `opon_vm::serialize`; `SharedArrayBuffer`s are passed by reference.
A worker keeps the program alive while either side has a handler and the other
side exists.

## Compiled programs

`opon -c app.js -o app` appends the program's bytecode to a copy of the
executable; `opon -b -c app.js -o app.opbc` writes the bytecode alone. Bytecode
belongs to the version of opon that wrote it. Imports of other files are not
included: use a bundler first.

## Starting

`cargo run --profile perf -p opon-std --example startup` shows the phases of
starting with their page faults. Most of the time is the system's, not the
engine's: touching a page for the first time costs more than what is then
written to it. So:

- The heap makes the cells of a new block a page at a time (`grow_block`).
- Globals that a small program does not use are made on first use.
- An executable linked statically starts about 0.6 ms sooner, as there is
  nothing to load and to relocate:
  `RUSTFLAGS="-C target-feature=+crt-static" cargo build --release -p opon-cli
  --target x86_64-unknown-linux-gnu`. Looking up host names, for `std.urlGet`,
  then still needs the system's shared C library.

## Differences from quickjs-ng

- Messages have V8's wording, and `Error.prepareStackTrace` gets no call sites
  for built-in functions.
- `os.exec` sets the group before the user, without which it cannot work.
- An exception in a worker message handler of the main thread ends the program.
- `std.urlGet` speaks HTTP itself instead of running `curl`, and has no TLS.
- `gc()` may miss an object that something on the native stack still looks like
  a reference to, so `WeakRef`s can live longer.
- Shared libraries (`.so` modules) cannot be loaded.
