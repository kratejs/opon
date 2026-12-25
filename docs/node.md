# Node.js in the `opon` command

`opon` runs Node's own JavaScript library, the `lib/` of the release named in
`crates/opon-node/node-version`, on Opon. What Node writes in C++ behind
`internalBinding(...)` is written in Rust in `crates/opon-node`. The embedding
crates (`opon`, `opon-std`, `opon-vm`) know nothing of it.

For now the runtime has to be asked for: `opon --node ...`, or a link to `opon`
that is called `node`. `process.execPath` is then that link, so that programs
which start others get the same runtime.

**State, 2026-12-23.** Much of this is written and compiles, but has not run:
see "Test results" below.

## How it is put together

| | |
|---|---|
| `vendor/` | Node's `lib/` and the packages it includes, untouched, with licences. `vendor.sh <checkout> <version>` refreshes it |
| `patches/` | what must differ, as unified diffs that the build applies; `make-patch.sh` writes them |
| `js/` | files that replace or add to the library |
| `extract-tables.js` | asks the real `node` for constants, options and the shapes of its bindings: `src/tables.rs`, `src/shapes.rs`, `tests/bindings.json` |
| `build.rs` | compiles the library to bytecode, which is read where it lies in the executable; the text is kept compressed and unpacked for stack traces and `Function.prototype.toString` only |
| `src/bootstrap.rs` | from the command line to the exit code |
| `src/early.rs` | runs simple scripts before the library is there |
| `src/sea.rs` | programs inside of executables |
| `src/env.rs` | what is kept per runtime |
| `src/primordials.rs` | the copies of the language's functions that the library uses |
| `src/async_hooks.rs` | calls into JavaScript: async context, ticks, microtasks |
| `src/event_loop.rs`, `pool.rs` | the loop, in libuv's phases, and the threads for work that blocks |
| `src/wrap.rs`, `stream.rs` | requests and handles; descriptors as streams |
| `src/stack.rs`, `errors.rs` | V8's call sites; uncaught errors |
| `src/bindings/` | one file per binding |

## Adding a binding

1. Write `src/bindings/name.rs` with `pub static BINDING: Binding`. Its `init`
   gets a new object and fills it in; `support::methods` adds functions.
2. Add it to `BINDINGS` in `src/bindings/mod.rs`.

A function is `fn(&mut Runtime, &Args) -> Result`. `support.rs` has what most
need: arguments, buffers, errors with codes, `Shared` arrays that both sides
read, and `class` for constructors. Rules of the engine apply: a `Value` in a
`Vec` or `Box` is invisible to the collector. Add to arrays with
`support::push`, which keeps `length` right.

- **Requests and handles** are objects made with `wrap::construct_request` and
  `construct_handle`. Their Rust data is a `WrapState`. `wrap::set_active` says
  that the loop should wait for a handle, `wrap::call` calls one of its methods
  in its async context, `wrap::finish` ends a request.
- **Descriptors**: `env(rt).event_loop.watch(fd, READABLE | WRITABLE, callback,
  owner, referenced)`; or make the class with `stream::class` and get reading,
  writing and shutting down for nothing.
- **Work that blocks**: `pool::queue_work(rt, held, work, done)`. `held` stays
  alive and `done` runs on the loop's thread.
- **From other threads**: `rt.host_sender().send(...)`.
- **Objects that `structuredClone` or `postMessage` can take**: implement
  `messaging::Part` and add a function to `CLONERS`.

What Node has and nobody has written yet is there all the same, as a function
that throws `ERR_OPON_NOT_IMPLEMENTED` and names itself.

`OPON_NODE_LIB=dir` makes a debug build take `dir/<id>.js` instead of a built-in
file, for working on patches without building.

## Tests

    node crates/opon-node/tests/run.mjs --exe target/release/opon --node-src ~/src/node parallel/test-fs-

runs Node's own tests. `--save` and `--baseline` keep results and show
regressions, `--causes` counts why tests fail. `tests/skip.txt` says which are
not run, and why.

### Test results

The only complete run so far, from 2026-12-23 13:15, passed 47 of 4,999 files:

| Result | Files | Why |
|---|---|---|
| passed | 47 | |
| skipped | 37 | the tests say so themselves, or `skip.txt` does |
| failed | 4,846 | one cause: `udp_wrap` had no `constants`, which `dgram` reads when it is loaded, and `test/common` loads it |
| failed | 69 | mostly bindings nobody had written: `worker` 18, `tcp_wrap` 12, `serdes` 9, `spawn_sync` 6, `process_wrap` 6 |

That cause is gone: bindings that are not written yet get their constants from
`VALUES` in `src/shapes.rs`. The tests have not run since, so there are no
numbers by area.

## Starting

Setting up the library takes most of the time of a short program. `early.rs`
looks at the text of the main script first. If the script has no name that
Node adds to the language, that changes built-in objects or that shows a stack,
it runs at once, with a `console` that prints text and numbers. The library is
set up when that `console` gets something else, or when the script throws; the
stack then ends with the frames of Node's loader, as it would have.

This is on only if `OPON_LAZY_BOOT` is set, until the tests have run with it.
Scripts that replace a function of `Math` or the like, or put a telling name
together at run time, are not recognised.

## TypeScript

`opon_syntax::strip_types` makes JavaScript of TypeScript as text, in the place
of Node's package amaro. Types become spaces, so everything keeps its line and
column. As in Node, a `;` goes where two statements would become one, and a
parenthesis moves where a line break may not be.

`--experimental-transform-types` also translates enums, namespaces, parameter
properties, `import x = ...`, `export = ...` and `<T>x`. The translation stays on
the lines of the original. A `const` or function that a namespace exports is
copied to its object; a variable that can change becomes an accessor there.

## Programs as executables

- `--experimental-sea-config FILE` writes a blob, and `postject` puts it into a
  copy of `opon`, as Node's documentation describes. Startup snapshots are an
  error, and a code cache is ignored.
- `--compile FILE --out APP` does both at once. Options before it are the
  program's own. The program is one file and can `require` built-in modules
  only.

## Options that only `opon` has

| | |
|---|---|
| `--node`, `--qjs` | first on the command line: which command this is |
| `--compile FILE`, `--out APP` | make an executable |
| `--no-jit` | do not compile to machine code |

They are not allowed in `NODE_OPTIONS`.

## Differences from Node

- There is no inspector: `process.features.inspector` is false and
  `require('inspector')` throws `ERR_INSPECTOR_NOT_AVAILABLE`. Code coverage
  needs it too.
- There are no startup snapshots and no heap snapshots.
- `--permission` is refused, as nothing would enforce it.
- Transformed TypeScript is not the text that SWC writes. Without source maps,
  lines in stack traces are those of the original, where Node's are not.
- A parameter property in a class that calls `super()` inside of another
  statement is assigned too early.
- Decorators work (the standard ones, as in the proposal of TC39, and not
  TypeScript's older `experimentalDecorators`). Node reports a syntax error.
- Reports have no native stack, and numbers that only V8 has are 0.

## Networking

- **Streams** (`src/stream.rs`) are sockets, pipes and terminals, or anything
  that says in `Ops` what to do instead of system calls (`JSStream`,
  `Http2Stream`, later `TLSWrap`). Native code reads one by setting its
  `Listener` and writes with `write_native`: the HTTP parser, HTTP/2 and
  `StreamPipe` do, so data does not pass through JavaScript on the way.
- **HTTP/1** (`bindings/http_parser/machine.rs`) is a state machine with
  llhttp's errors, reasons and lenient flags. `fetch` uses it too:
  `patches/03-undici-native-parser.patch` puts it in the place of undici's
  WebAssembly build of llhttp.
- **HTTP/2** (`bindings/http2`): `hpack.rs` and `session.rs` are the protocol,
  without input, output or JavaScript; `mod.rs` is what the library sees.
- **DNS** (`bindings/cares`): `lookup` and `lookupService` ask the system on the
  thread pool. The rest is a resolver of our own with the errors of c-ares. Each
  question has its own socket, port and random id.
- There is no QUIC: `process.features.quic` is false. HTTP/2 makes no
  `PerformanceEntry` yet.

## Cryptography

`process::HAS_CRYPTO`, the cargo feature `crypto`, tells the library whether
there is any. Without it Node behaves as if built without OpenSSL.
