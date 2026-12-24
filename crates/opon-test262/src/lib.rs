//! test262 conformance runner.
//!
//! The runner never links an engine. It drives an engine *process*, so that a
//! crash, a hang or a native stack overflow costs one test and no more. There
//! are two ways to drive one:
//!
//! - **worker mode** (`--engine <cmd>`): long-lived processes that speak the
//!   protocol below. This is the fast and exact way.
//! - **shell mode** (`--shell <cmd>`): one process per test, for engines
//!   without the protocol. See [`engine`] for what it cannot check.
//!
//! # The worker protocol
//!
//! The runner starts `<engine> --test262-worker` and sends requests on its
//! stdin, one at a time. The worker answers each on its stdout. Both directions
//! use the same frame: a little-endian `u32` byte length, then that many bytes
//! of UTF-8 JSON.
//!
//! Request:
//!
//! ```json
//! {
//!   "path": "/abs/test262/test/language/x.js",
//!   "kind": "script",
//!   "strict": false,
//!   "async": false,
//!   "raw": false,
//!   "includes": ["/abs/test262/harness/assert.js", "/abs/test262/harness/sta.js"],
//!   "can_block": true
//! }
//! ```
//!
//! For each request the worker
//!
//! 1. creates a fresh realm with `print` and `$262`, whose agent has
//!    `[[CanBlock]]` = `can_block`;
//! 2. evaluates every file of `includes`, in order, as a sloppy global script.
//!    The list is complete: the runner has already put in `assert.js`,
//!    `sta.js` and, for async tests, `doneprintHandle.js`. It is empty for raw
//!    tests. An error here is reported like one from the test;
//! 3. reads `path` and evaluates it as a `kind` (`"script"` or `"module"`),
//!    with `"use strict";\n` prepended if `strict`. Module specifiers and
//!    `import()` resolve against the directory of `path`;
//! 4. runs the job queue until it is empty. If `async`, it also waits for
//!    timers, agents and `Atomics.waitAsync`, and may stop as soon as a string
//!    starting with `Test262:AsyncTest` has been printed;
//! 5. answers.
//!
//! `raw` tells that the source must not be touched. It is implied by an empty
//! `includes` and `strict: false`, so a worker may ignore it.
//!
//! Response:
//!
//! ```json
//! {
//!   "outcome": "runtime",
//!   "error_name": "TypeError",
//!   "message": "x is not a function",
//!   "printed": ["..."]
//! }
//! ```
//!
//! - `outcome`: `"ok"` if the test ran to its end; `"parse"` if the source of
//!   `path` itself has a syntax or early error; `"resolution"` if loading or
//!   linking its static imports failed, syntax errors in those included;
//!   `"runtime"` if evaluation threw, or a module's evaluation promise was
//!   rejected. Other unhandled rejections are not errors.
//! - `error_name`: the `name` of the thrown value's `constructor`, `null` if
//!   there is none. Note that `Test262Error` instances have no `name` property
//!   of their own, so the constructor is the only thing to go by.
//! - `message`: the thrown object's `message`, or the string conversion of any
//!   other value. Only for people.
//! - `printed`: the argument of each `print` call.
//!
//! Nothing else may be written to stdout. stderr is free: the runner keeps its
//! tail and shows it when the worker crashes. The worker exits when stdin
//! ends. The runner decides whether a test passed; the worker need not know
//! about `negative`. It also enforces the time limit, by killing the worker.
//!
//! [`protocol`] implements both directions, so an engine can use it.

pub mod cli;
pub mod cluster;
pub mod engine;
pub mod frontmatter;
pub mod json;
pub mod judge;
pub mod process;
pub mod protocol;
pub mod report;
pub mod run;
pub mod suite;
