# Opon architecture

Opon runs JavaScript, and TypeScript by erasing its types. It keeps Velo's
architecture (NaN-boxed values, a register bytecode, tiered JIT whose frames
are interpreter frames) and replaces its runtime core, which was built for a
statically typed language without a garbage collector.

## Requirements

1. Pass test262. `crates/opon-test262` is the judge; nothing is "done" before
   its directory passes there. ECMA-262 comes first, then ECMA-402 (`Intl`).
2. Pure Rust: no C, C++ or assembly files, and no crate that builds any
   (`ring`, `*-sys` with bundled sources, ...). `libc` declarations are fine.
3. Fast: start-up, interpreter, JIT and GC. Measured, not assumed.
4. Embeddable, with everything quickjs-ng and rquickjs offer.

## Crates

| crate | contents | depends on |
|---|---|---|
| `opon-syntax` | names, lexer, AST, parser, early errors, TypeScript erasure | - |
| `opon-regexp` | regular expression compiler and matcher, Unicode tables | - |
| `opon-num` | number formatting and parsing, BigInt, date algorithms | - |
| `opon-temporal` | calendars, durations and ISO 8601 text of Temporal | num |
| `opon-intl` | locale data and formatting for `Intl` | num, temporal |
| `opon-bytecode` | instruction set, scope analysis, compiler, serialization | syntax |
| `opon-machine` | the attribute of functions that machine code calls | - |
| `opon-vm` | values, GC, objects, interpreter, builtins | all above |
| `opon-jit` | baseline and optimizing tiers | vm |
| `opon-std` | quickjs-ng `std`/`os`/`bjson`, event loop, module loader | vm |
| `opon` | public embedding API, modelled on `rquickjs` | vm, std, jit |
| `opon-node` | Node.js compatibility for the `opon` command only | std, vm, node-crypto |
| `opon-node-crypto` | cryptography, TLS and compression in pure Rust | - |
| `opon-cli` | the `opon` command | node, std, jit |
| `opon-test262` | conformance runner | vm, jit |

## Embedding constraints on the core

- No global or thread-local state. A process holds any number of runtimes, and
  a runtime may move between threads while it is not running.
- `Runtime` owns the heap, atoms, shapes and job queue. `Realm` (rquickjs
  `Context`) owns the intrinsics and global object. Realms of one runtime
  share values.
- Memory limit, GC threshold, native stack limit, interrupt handler, promise
  rejection tracker and module loader are per-runtime settings.
- Exceeding the memory limit raises a catchable error. An interrupt is an
  uncatchable one.
- Host classes carry Rust data with `trace` and drop hooks.

## Values

One 64-bit word (`opon-vm/src/value.rs`):

    pointer   0000:pppp:pppp:pppp   a heap cell, usable without unmasking
    double    0002:....  - FFFC:....  the IEEE bits plus 2^49
    int32     FFFE:0000:iiii:iiii
    special   empty 0x00, null 0x02, undefined 0x0A, false 0x06, true 0x07

A number that is an int32 (and not -0) is *usually* stored as one, but no code
may assume it: both encodings of 1 are valid and equal.

`empty` marks array holes and uninitialised bindings. It never reaches user
code.

## Garbage collector

Non-moving mark-sweep. Small cells live in 64 KiB blocks of one size class;
large cells are allocated singly.

- **Roots are the native stack (scanned conservatively), the VM register
  stack, and explicit roots.** So a builtin may keep a `Value` in a local
  variable or an array on the stack with no ceremony.
- **A `Value` stored in Rust heap memory (`Vec`, `Box`, `HashMap`) is
  invisible to the collector.** Use `RootedVec`, or store it in a cell whose
  `trace` visits it. This is the one rule to remember.
- Nothing moves, so interior pointers and JIT code stay valid.
- `OPON_GC_STRESS=n` collects at every n-th allocation. Run new builtins
  under it.
- `OPON_GC_BYTES=n` collects after every n bytes. Under `OPON_GC_STRESS` machine code
  gets no free cells and leaves every allocation to Rust; here it takes them by
  itself, and they lie between live ones. Use both: 20000 is a good number.
- **When it runs** (`Heap::set_threshold`): the time that marking takes is
  measured and compared with the time that the program ran since the last
  collection. The heap may grow until marking takes a small part of the time, a
  larger part without machine code. So a program that makes garbage slowly stays
  small. Only marking counts: freeing takes as long in the end however often it
  is done.
  Heaps of long texts or lists of numbers are kept smaller still: what is freed
  there is used again while it is in the processor's cache, so that is faster,
  too. Without machine code a small heap that does not grow is collected a little
  earlier than one that does.
- Blocks that stay empty through several cycles go back to the system.
- Long lists and tables are marked in parts (`Marker::values`, `Marker::rows`),
  or the mark stack would become as large as they are.
- Marking asks for cells some steps ahead, as waiting for memory is most of its
  work. `Marker::mark` therefore only takes a note: whether something is marked
  can be asked after `drain`.
- Caches by shape (`shared.rs`, lists of names) lose what died and keep the rest.

## Strings

A string is flat, a slice of a flat one, or a rope. What a string is may change
at any allocation, its text never does.

- Reading a rope makes it and all ropes in it slices of one flat string. If a
  text is read and grows again, that flat string is a buffer with room at its
  end, where the next pieces go. Older strings are slices of its start and do
  not notice.
- A collection flattens ropes that take more memory than their text. It gives
  small slices a copy of their own if nothing else needs the large text that
  they are a part of.
- So a `Text` may be kept across an allocation only while the string, or the
  text itself, is in a local variable, where the scan of the stack finds it.

## Objects

Every cell starts with an 8-byte header: 32-bit shape id, kind, flags. A shape
maps property keys to slot indexes and attributes and holds the prototype.
Shapes form a transition tree; an object with many or deleted properties gets
its own dictionary shape. Objects of different kinds never share a shape
(`shape::Sort`), so one comparison also tells how an object is laid out.
Because the prototype is part of the shape, one
32-bit compare validates an inline cache.

Integer-keyed properties live in `elements`, apart from named ones: a dense
vector while possible, a sparse map otherwise.

Property keys are `PropertyKey` words: an interned string, a symbol or an
array index. A string that is a canonical array index is always the index form.

## Start-up

A program that embeds the engine may make a runtime for every request, and most
programs use few of the built-in objects. So a realm starts with `Object`,
`Function`, `Array` and the global functions, and makes others on first use.

- `Runtime::intrinsic(which)` is the only way to a built-in object. If it is not
  there yet, `builtins::make` runs the `init` of its class. JavaScript gets to
  such an object only through something that called `intrinsic`, or through the
  global object, whose classes are lazy properties (`lazy.rs`). So no object is
  ever seen half made, and reading properties needs no extra check.
- An `init` can run at any point of a program. It must not read or change what
  programs can: `Number.parseFloat` comes from an intrinsic, not from the global
  property. It changes no caches, collects nothing and runs no user code.
- `RealmData::try_get` says `None` for what nobody has asked for: no object can
  be that intrinsic then.
- `tests/builtins.rs` of `opon-vm` touches everything first once and compares all
  that a program can reach afterwards.
- Page faults and mappings cost more than the work itself. A runtime has one
  mapping for registers, frames and the first heap blocks; strings of one
  Latin-1 unit are static; machine code gets memory when something is hot.

## Several realms

- `Runtime::realm` is the realm of the running function. Whatever makes an array
  or asks for a built-in goes by it, so every return has to put it back.
  Optimized code that knows its callee does not: the callee is of the same
  realm. If that ends in a tail call to a function of another realm, the frame
  gets the flag `FOREIGN` and returns through the runtime.
- What a runtime keeps for all code must not depend on the realm. All strings
  have one shape but each realm its own `String.prototype`, so `shared.rs` keeps
  nothing of theirs but the length once there is a second realm.
- Realms that only live as long as something refers to them, which is all that an
  embedder makes with a handle, are in `weak_realms`: ask `all_realms`.
- `newRealm()` in the JIT's test runner makes one; see `tests/js/across_realms.js`.

## Bytecode and functions nobody calls

Programs run a small part of their code at the start, and an embedder waits for
all of it to load. So most work on a function is done when it is first called.

- A file of bytecode has the names, the module record, the length of each
  function, and the functions. Loading compares the checksum of everything, so
  damaged data is an error at once, and decodes nothing but the top-level code.
- `Functions` (`opon-bytecode/src/functions.rs`) decodes and checks a function
  when it is first used. One that fails, which only forged data with a right
  checksum can, is replaced by one that throws a SyntaxError.
- What the compiler makes is kept in the same serialized form if a unit has more
  than a few functions. That takes about a tenth of the memory.
- The parser reads all of a program, as early errors come at once. But of a large
  program it keeps the bodies of functions only until it knows which outer
  variables they mention (`opon-syntax/src/late.rs`, `scope::find_escapes`). On
  the first call `Unit::compile_late` reads the function again and compiles it;
  bodies inside it are skipped until they are called themselves. The unit keeps
  what that takes: the names, the scopes around (only variables in the heap),
  and the text. `OPON_LATE=1` does so with every function in builds that check
  assertions: test262 has to pass with it.
- Until then `Code::is_late` holds, and the number of registers and whether
  the function looks at its arguments are not known. Compiled code must not
  take them for granted.
- `Code` starts as a head, which is all that a closure needs. `ready_code` adds
  instructions, constants and caches when the function is entered. Whatever
  looks into code that is not running has to expect that there is none.
- Tables of exports and the names of a module's scope are made when somebody
  asks for them.
- The fingerprint in a file is a hash of `isa.rs`, `unit.rs` and
  `serialize.rs`: any change there makes older files unreadable.

## Execution

- Register bytecode with an accumulator-free three-address format. Property
  access, calls and arithmetic carry a feedback slot that the interpreter
  fills and the JIT reads.
- JS-to-JS calls do not recurse on the native stack. Builtins that call back
  into JS start a nested interpreter loop.
- A frame's registers live in the VM register stack. Generators copy theirs
  to the heap on suspension.
- Variables captured by a closure live in heap scopes; all others are
  registers.
- Errors are `Result<Value, Throw>`; the thrown value is in the runtime.

## Promises and suspended functions

- A `Coroutine` (`promise.rs`) is a stopped frame: one register buffer, made at
  the first stop and used again at every later one.
- Resolving functions exist only where user code can get hold of them. A
  promise made by the runtime (async functions, async generators, `then` with
  the original species) is settled directly; `await` adds a reaction that
  names the coroutine. When a promise resolves to a native promise with the
  original `then`, it is followed without calling anything, in the same job
  the specification uses.

## Modules

`opon-vm/src/module.rs` and its parts are the specification's Cyclic Module
Records, algorithm by algorithm. A module's captured variables live in a heap
scope that the linker makes; an import's slot holds a `Binding` to another
module's slot, or the value itself for a namespace or module source.

Embedders implement `ModuleHost`: `resolve` turns a specifier, referrer and
attributes into a key, `load` returns source text, a module made in Rust, or a
promise for the text. Modules are kept per realm by key and attributes.
Evaluation errors stay with the module; failed loads are tried again.

## Intl

`opon-intl` has the locale data and all formatting; `builtins/intl` reads
options and makes objects. The feature `intl` of `opon-vm`, on by default in
`opon` and `opon-cli`, removes both, and `toLocaleString` and the like fall back
to plain forms.

- Nothing is done before a program touches `Intl` or a locale-sensitive method:
  the global is a lazy property, and the data is compressed blocks, one for
  each language and kind of data, that are unpacked when first needed.
- `Runtime::intl` keeps unpacked blocks, resolved locales and the formatters
  used last, so `toLocaleString` in a loop makes one formatter. Calls without
  options skip the resolution of options altogether.
- The data is our own compact form of CLDR rather than ICU4X's, whose
  formatters cover only part of ECMA-402 (no ranges, no compact currencies, few
  units, no `formatToParts` for much of it) and leave out patterns that
  `DateTimeFormat` needs. Collation and segmentation do use ICU4X, which is
  complete there.
- A runtime's default locale comes from `LC_ALL`, `LC_MESSAGES` or `LANG`;
  embedders set it with `Runtime::set_default_locale`.

## JIT

Frames are interpreter frames, exactly as in Velo: compiled code reads and
writes the register stack, so bailing out needs no reconstruction and the GC
needs no stack maps. The baseline tier compiles everything, from templates
with inline caches. The optimizing tier compiles hot functions from SSA built
with the recorded feedback, keeps values in machine registers, and exits to
the interpreter when a guess fails.

`opon-vm` never depends on the JIT; it calls it through a hook. Without it, or
on an unsupported target, everything still runs.

## The `opon` command is a Node.js runtime

The command is to run what Node 24 runs, unchanged: that is a goal of the
command only. Nothing of it may reach the embedding crate `opon`, `opon-std` or
`opon-vm`, except general hooks that cost an embedder nothing.

- **Node's own JavaScript library** (`lib/` of the version in
  `opon-node/node-version`, MIT licence, vendored with its notices) runs on
  Opon. What Node implements in C++ behind `internalBinding(...)` is written in
  Rust in `opon-node`. The library is changed only where it depends on V8
  itself, by small patches kept beside it, so that following a new Node
  release stays easy.
- The library is compiled to bytecode when `opon` is built and loaded one
  module at a time, on first use. A script that uses little of Node must start
  nearly as fast as without any of it.
- `process.version` is that of the Node release followed;
  `process.versions.opon` tells the engine.
- `opon-cli/build.rs` has the linker put the functions that programs use first
  (`link/first.txt`): the system maps 64 KiB around each page that is touched.
  After larger changes run `link/first.py`; an old list costs memory, up to a
  megabyte, and nothing else.
- Node's `test/` directory is the judge, as test262 is for the language.
- Command-line options mean what they mean to Node. Options of `opon`'s own
  have names Node does not use.
- Still pure Rust: cryptography, TLS, compression, HTTP parsing and DNS
  included.
