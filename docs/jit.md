# The JIT

`opon-jit` turns hot bytecode into machine code for x86-64 and ARM64, on Unix and
Windows. On other targets `install` does nothing and the interpreter runs
everything. This describes the design as built; the contract between machine
code and the interpreter is at the top of `opon-vm/src/native.rs`.

## The one idea

**Machine code runs on interpreter frames.** Before every instruction, all of a
frame's values can be found in its registers in memory. So

- control can pass between the interpreter and either tier at any instruction;
- giving up a guess needs no reconstruction beyond storing what machine
  registers still hold;
- the collector finds everything in the register stack, and needs no stack maps;
- exceptions, stack traces and generators work the same in all tiers.

Calls and returns between compiled functions push and pop interpreter frames
and never nest Rust functions. One Rust call into machine code
(`Stubs::enter`) runs any number of them.

## Tiers

| tier | starts after | makes |
|---|---|---|
| interpreter | - | feedback: caches, types, callees |
| baseline | 200 calls and backward jumps | one template per instruction |
| optimizer | as many calls, or rounds of a loop, as pay for compiling it (`Config::heat`: 300 to 100,000) | SSA from the feedback |

Optimizing may take 40 ms and a quarter of the processor time used so far.
Beyond that a hot function has to ask again after as many calls or rounds, so
that large programs, which run very many functions a little, are not slowed
down by it. Setting `OPON_JIT_OPT_HOT` takes the limit away, for tests.

What a function has called so far counts, too, if it would be built in place
(`expected_size`): a short function that pulls in many others waits longer.

Baseline code keeps collecting feedback. A function has one optimized piece
for calls and one for each loop it was in when it became hot, and a counter for
each (`tiers::Counters`). A loop that has a piece keeps one round left on its
counter, so that the next run enters the piece at once. Code that stops there
(`Yield`, `Await`) is not optimized, but loops in it that do not are. Functions of more
than 3000 instructions stay in baseline code, and of more than 50,000 in the
interpreter.

## Calls

Everything a return needs is in the caller's frame: the callee pops its own
frame and goes on at `Frame::native_pc`, with the result in `rax` and the
caller's frame in `rcx`. The native stack only helps the processor predict
that: calls use `call`, and returns use `ret` if the address on the native stack
is the right one. When it is not (after an exception, say) the native stack is
reset, which loses nothing but predictions.

That is x86-64. On ARM64 a call is a `blr` and a return a `ret` to
`Frame::native_pc`: the processor may guess wrong but `ret` always goes where it
is told, so nothing is compared and calls take no native stack.

- `Function.prototype.call`, `apply`, bound functions and spread calls are
  looked through (`native::forward`): the function that is meant in the end gets
  a frame directly. The optimizer does the same while it builds (`calls.rs`
  `forward`), with the arguments past the frame's registers, and can then build
  the callee in place. Which function that was comes from `shared::Forwarded`.
- An exit because of a wrong callee tells the call site what is called now
  (`Runtime::teach_call`), as the quick ways of the baseline tier do not.
- Built-in iterators of maps, sets, plain arrays and strings are stepped by a leaf
  function (`native::stepper`) if `IterNext` has seen only one sort of them. The
  array of an entry is built in place, and mostly not at all.
- Generators run in the same way. `for-of` and `next()` push the generator's
  frame with the flag `RESUMED` but not `ENTRY`, and whatever ends its run
  (`Yield`, a return, an exception) gives the outcome to the instruction that
  resumed it; see `Runtime::enter_generator` and `deliver`. A generator resumed
  by Rust code, and async functions, still nest an interpreter loop. On x86-64
  `generators.rs` does the usual step without calling Rust.
- A user's `next` runs in the same way, with the flag `ITERATED`: whatever ends its
  run gives the result object to the `IterNext` that called it.

## Names, strings and built-ins without a frame

- **The shared table** (`opon_vm::shared`): where an inline cache sees too many
  shapes, or `o[key]` many names, all code uses one table from shape and key to the
  place. A collection drops the entries whose shape, name or holder is gone.
  Baseline code finds properties there without its cache noticing, but lets the
  cache see each shape once (`Ic::seen`), as the optimizer goes by the caches.
- **`Asked`** there remembers by instruction which shapes `instanceof`, `in` and
  `hasOwn` were asked about, and for which constructor or name. The optimizer finds
  the answers while it compiles and leaves a comparison of shapes; they hold as long
  as the prototype epoch does (`ops.rs` `answer`).
- **`Forwarded` and `Keyed`** in the same file remember by instruction what a call
  through `call` or a list ended up with, and the one shape and name an `o[key]`
  has seen. Both are guesses: code that uses them checks.
- **Small stubs** (`stubs.rs`, on ARM64 `a64/stubs.rs`) are called like functions
  but keep all registers except `rax`, `rcx` and two for doubles: truth, `===`,
  reading and writing by the shared table, the code unit of a string, joining two
  strings, stepping a map or set. Each has a Rust twin that does the rest. The join
  takes cells from the heap's free lists; under GC stress it gets none.
- **Leaves** (`opon_vm::simple`): built-ins that nobody can catch running are called
  without a frame, sorted by what their arguments must be for that. An empty answer
  means that nothing was done, and the call is made in the usual way: so do all
  errors. A leaf cannot throw. An interrupt in one is kept in
  `Runtime::interrupted`, and the usual call throws it. Loops in leaves use up fuel
  (`work_unchecked`).
- **`Simple::Primitives`** is for leaves whose result depends on their operands and
  nothing else, not even a setting or the time zone. They become `Op::PureLeaf`,
  which is called once for equal operands, and not at all where nobody needs the
  result.
- The address of an object may only be put into code if the code keeps the object
  alive (`Builder::known`). The interned twin of a constant string is another
  object.

## Callbacks of array methods

`forEach`, `map`, `filter`, `some`, `every`, `find`, `findIndex`, `reduce` and
`sort` exist twice: in Rust, and as JavaScript in `opon-vm/src/hosted.js`. Once a
callback has machine code, a *copy* of the JavaScript is made for that method and
that callback, and goes on where the Rust loop is. Its feedback is about this
callback alone, so the optimizer builds the callback into the loop, and the loop
into the caller. See `opon-vm/src/hosted.rs`.

- Nothing is compiled or allocated for callbacks that never get hot.
- Which of the two runs must not show: the same steps in the same order, down to
  the comparisons `sort` makes. A change to one is a change to both.
- Frames of copies have the native function as their callee and are left out of
  stack traces (`Code::is_hosted`).
- A call that went to a copy is noted as `Callees::Closures(copy)`.

## The optimizer (`opt/`)

| step | file | |
|---|---|---|
| analysis | `bytecode` | registers used and set, blocks, loops, liveness |
| building | `build`, `env`, `ops`, `access`, `calls`, `iterate`, `hosted`, `create` | bytecode and feedback to SSA |
| clean-up | `pass`, `escape` | value numbering, dead code, cells that need not exist |
| registers | `alloc` | one place per value for its whole life |
| code | `emit`, `a64/emit` | x86-64, ARM64 |
| leaving | `exit` | putting the frame in order |

**Facts.** Most of the work is done while building. The builder knows what
holds at each point: shapes, checked indexes, contents of memory (`Facts`). A
check adds a fact, and whatever could make it false removes it, so nothing is
checked or loaded twice. What may run JavaScript removes almost all of them
(`clobber`); a call also loses machine registers (`lose_registers`).

**Guesses.** Feedback is checked once and then taken as true. A failed check
leaves for baseline code at the start of the instruction, so *all checks of an
instruction come before anything it does*. Each has a `Reason`. After 20
failures the code is thrown away and made again without that guess, which
`failed(reason)` tells the builder. Give a second-best way a reason of its own,
or its first failure also rules out the third-best way.

**Loops.** The first round of an inner loop is built before the loop, so that
the loop starts with everything its body checks already known. The loop itself is
built on guesses about its variables and effects, and again with weaker ones
when its end contradicts them. Two things keep that rare. What the first round did counts
as known for the others, and a loop that turns out to make calls, thought to make
none, is left in the middle (`Refusal::Again`): the builder may then be inside
callees, so errors have to be handed on at once.

**Inlining.** Functions of up to 70 instructions, six deep, getters of
prototypes among them. An inlined activation has its registers where a real
call would have put them. Its frame is only pushed when something may look.

**Iterators written in JavaScript** (`iterate.rs`). Where `IterNext` has always
stepped the same code, that is built into the loop.

- *A user's `next`* is a call whose result object is looked into where it is
  returned, so mostly no object is made.
- *A generator* is built from each `yield` it can have stopped at to the next one.
  It stays what it is for everybody else: its registers are read from its
  coroutine, and those that have changed are written back at the `yield`. In between
  its state is `Running`. The frame that an exit or a call out pushes gets the
  coroutine from the caller's register with the iterator, so that has to be in
  memory then (`sync`). Direct calls of `next` are built likewise.
- The activation has the flags its frame would have (`ITERATED`, `RESUMED`,
  `BY_CALL`), and `ret` and `yield` go by them.
- An iteration can end inside such a step. So what the caller needs after it is what
  is live *before* the instruction (`keep_for_caller`), not behind it.

**Scalar replacement.** A cell that only this code refers to is not allocated.
Exits list its fields and make it after all.

## Two processors

`lib.rs` decides which code is made. `crate::machine` is `baseline` on x86-64 and
`a64` on ARM64, with the same names in both (`cold`, `make_stubs`, `compile`), and
`opt::emit` is the file for the processor. `tiers`, and `opt` up to the register
allocator, do not know which it is.

- A new `Op` has to be added to both `emit`s: neither has a `_ =>`, so
  `cargo check --target aarch64-unknown-linux-musl` finds what is missing.
- A bytecode instruction without a template in `a64/baseline.rs` goes to the
  interpreter's `step`, which is correct and slower.
- **Registers on ARM64:** `x19` the frame's registers, `x20` the runtime, `x21`
  the number tag, `x22` the bits no cell has; `x14` to `x17`, `d0` and `d1` scratch;
  `x18` is the system's; `x29` stays on the frame of `Stubs::enter`, so that tools
  can walk the stack. The stack pointer moves only while an exit saves registers.
- **Reach.** Conditional branches on ARM64 go 1 MB, `tbz` 32 KB. `Asm::patch` notes a
  jump that is too long, and the function is compiled again for a longer `Reach`.
- **Rounding once.** `fmadd` would give other results than JavaScript asks for.
- `a64/a64.txt` has every encoding as LLVM's assembler makes it; `a64.sh` renews it.
- **Regular expressions** have one compiler, `regexp/x64`, for both. On ARM64 it
  works with `a64::like_x64`, an assembler with the operations and flags of
  x86-64, whose vectors of 32 bytes are two registers. An operation that is
  missing there does not compile, but for a new instruction of `vex`, which
  panics when it is first made: run `tests/regexp.rs` on both processors. A
  condition for unsigned numbers may only follow a comparison.

## What to watch out for

- **A shape proves what its objects are**, and so how they are laid out: their
  kind, and for functions whether `materialize_function` has run
  (`shape::Sort`). Code that has compared a shape need not look at the kind,
  and much of it does not. So a shape must never get to an object of another
  sort: whoever makes a root shape says for what, and debug builds check it
  wherever a shape is set or read. What else can differ within a kind
  (`EXOTIC` of host objects, `NON_EXTENSIBLE`) has to give the object another
  shape as well.
- **The prototype epoch does not cover values.** It changes when a prototype's
  properties come, go or change attributes, not when one gets a new value or
  another getter. What a prototype's slot holds has to be checked itself
  (`read_shared`, `check_getter`).
- **A word that is an int may be encoded as a double.** Only a check or a
  constant proves the encoding.
- **The epoch only tells of objects marked as prototypes** (`IS_PROTOTYPE`). No shape
  names the prototypes of primitives: whoever relies on one marks it first
  (`mark_string_prototype`, `prototype_of_numbers`).
- **Constants are shared by the whole function**, and so is what is noted of them:
  give a computed int its range with `set_range`.
- **Feedback says what was seen, never what is.** Nothing may follow from it
  without a check.
- **Allocation can collect**, except while compiling. A new cell is only
  reachable after every word of it is written.
- **Helpers return 0 or an address to go to.** `CallHelper` keeps machine
  registers and `CallJs` does not. Something that can push a frame has to be a
  `CallJs`.
- **Endless loops must stay interruptible.** Backward jumps use up fuel, and
  after a call it is left to the callee.

## Systems

- **One calling convention.** Machine code follows System V on every x86-64
  system. The functions it calls are declared with `#[machine]`, which makes them
  `extern "sysv64"` there and `extern "C"` on other processors. Their addresses
  are only taken with `machine::Address::ofN(f)` (N arguments), whose type
  rejects any other function: what compiles on Linux is right on Windows.
- **Executable memory** (`memory.rs`, `memory/os.rs`) is never writable at the same
  time. On Apple silicon that is so for each thread, by `MAP_JIT`.
- **A system may refuse it**: macOS to programs with the hardened runtime
  without the entitlement `com.apple.security.cs.allow-jit`, Windows under
  Arbitrary Code Guard. The runtime then stays in the interpreter, with no error
  and without asking again. A program with the entitlement
  `com.apple.security.cs.jit-write-allowlist` must turn the JIT off
  (`OPON_JIT=0`), as `pthread_jit_write_protect_np` ends it.
- **Unwinding.** Panics never leave a helper. But Windows looks for a program's
  crash handler by walking the stack, and may not get past machine code without
  `unwind.rs` (in Wine the process then hung). It describes each chunk of code
  as one function. That works
  because `rbp`, and `x29` on ARM64, stay the same inside `Stubs::enter`.
- **ARM64** has one calling convention on all systems, as far as helpers use it:
  up to eight words or doubles in registers, and no small integers or variadic
  functions, where Apple differs. `x18` belongs to the system on Apple and
  Windows and is never used. iOS gives programs no executable memory: no JIT.
- **Threads on ARM64.** `memory.rs` tells all processors of new code, but one
  that was running already may have fetched the old. `Runtime::enter` therefore has
  an `isb` when a thread takes over a runtime.
- **Native stack.** Machine code goes at most a few hundred bytes below `rsp` before it
  touches them, as Windows needs for its guard page. Rust code compares with
  the bounds of the real stack (`opon`), as a main thread there has 1 MB.

## Regular expressions (`regexp/`)

`opon-regexp` compiles expressions to bytecode and interprets it. When an
expression has looked at enough text (`HOT` in `opon-vm/src/builtins/regexp.rs`),
`regexp/` makes machine code from the same bytecode, for Latin-1 and UTF-16
separately. On x86-64 it needs AVX2 and BMI, and without these the interpreter
goes on; every ARM64 processor has what it needs. The interface is
`opon_regexp::native`, which knows nothing of the JIT.

| file | |
|---|---|
| `flow` | what is known beforehand: which old register values failure needs, where it goes on, what is on top of the backtrack stack. The same for every processor |
| `set`, `classify` | sets of units, and tests of 16 or 32 at once |
| `x64/search` | finding where a match can start |
| `x64/ops` | the ops, and what goes on where something was pushed |

- Matches do not nest Rust functions or use the native stack. What can go on for
  long uses up fuel, and `refill` then asks for interrupts and memory.
- Vectors may read behind the end of the text, but only on its last page.
- An op may use what the ones before it have shown about the units around it
  (`State`). Whatever leads to an op in two ways must show the same in both, or
  nothing.
- A captured position is only pushed if something on the stack can still read the
  old one (`Flow::undo`).

`builtins/regexp_memo.rs` remembers what `replace` with a text, `split` and
`match` with `g` gave for the same string cell. Every collection empties it.

`tests/regexp.rs` compares machine code with the interpreter on random
expressions and texts that lie next to pages which cannot be read.
`OPON_RE_SEED=n OPON_RE_ROUNDS=n` choose others.

## Settings

`install` takes no executable memory: the shared code (`Stubs`) is made with the
first function that is compiled, as most runtimes never get that far. Only the
first `Code::entry`, `cold`, has to be there before; it is part of the program.

Read from the environment by `install`:

| variable | effect |
|---|---|
| `OPON_JIT=0` | interpreter only |
| `OPON_JIT_HOT=n` | baseline after `n` calls and backward jumps |
| `OPON_JIT_REGEXP=0` | no machine code for regular expressions |
| `OPON_RE_DUMP=file` | write the code of the last regular expression to `file0` (Latin-1) or `file1` |
| `OPON_JIT_OPT=0` | no optimizer |
| `OPON_JIT_OPT_HOT=n` | optimize after `n` loop rounds |
| `OPON_JIT_EXITS=n` | give up a guess after `n` failures |
| `OPON_JIT_MEMORY=n` | address space for code in bytes; with 0 as if the system refused it |
| `OPON_JIT_VERIFY=1` | compare the frame with what the code believes at every check |
| `OPON_JIT_DUMP=1` | print bytecode and SSA of what is optimized |
| `OPON_JIT_TRACE=1` | print every exit with its place and reason |
| `OPON_JIT_TIME=1` | print the time each step of compiling took |

To find out why something is slow, look at the exits first
(`OPON_JIT_TRACE=1`), then for `CallHelper` in the dump of the loop.

## Tests

- `cargo test --profile dev-opt -p opon-jit --test tiers` runs the programs in
  `tests/js` in all tiers, and under constant garbage collection, against the
  interpreter. It takes seconds: run it after every change, and add a program
  for every bug.
- For ARM64 on another machine: build with `cargo zigbuild --target
  aarch64-unknown-linux-musl` and set `RUNNER=qemu-aarch64` for `tiers`.
- `tests/fuzz/fuzz.py` does the same with random programs, and shrinks those
  that differ.
- `examples/run.rs` (with `support/files.rs`) runs scripts on the engine alone. Its `performance.now()`
  counts processor time.
- test262 in all tiers: run `opon-test262` with `OPON_JIT_HOT=1
  OPON_JIT_OPT_HOT=1 OPON_JIT_EXITS=1 OPON_JIT_VERIFY=1` and compare with
  `OPON_JIT=0`.

Constant collection (`OPON_GC_STRESS=n`) works only with debug assertions, and
leaves out all allocations that machine code makes itself. `OPON_GC_BYTES=n`
has them: it collects after so many bytes. `tiers` and the fuzzer do both. The
fuzzer's `near` calls small functions between live neighbours and looks at these
afterwards. Before relying on its silence about a new way to write cells, put a
mistake in and see that it is found.
A comparison in which the interpreter itself fails proves nothing; both tools
report it as an error.

## Known gaps

- Async functions and generators resumed by Rust code nest an interpreter loop.
- A loop inside a generator leaves optimized code at every `yield`, unless the
  generator is built into the loop that steps it. That is not done with `yield*`,
  `arguments`, or more than a few `yield`s.
- Callbacks of `findLast`, `reduceRight`, `flatMap`, `Array.from`, `replace` and of
  methods of typed arrays, maps and sets are called from Rust and not inlined.
- `Object.keys` is a leaf, and so are `in`, `instanceof` and `hasOwnProperty` where they
  have seen more than four shapes or changing names.
- Spreading, `Array.from` and the like step iterators written in JavaScript from
  Rust. Iterators of typed arrays are stepped by a leaf. Functions that use `arguments` are not built in place.
- Machine code for ARM64 on macOS and Windows has been compiled, never run.
- A hardware shadow stack does not know of resets of the native stack on x86-64
  (see Calls). By its documentation, Windows ends a process for that only in the
  shadow stack's strict mode, which programs have to ask for.
