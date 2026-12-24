//! Node.js compatibility for the `opon` command.
//!
//! Node's own JavaScript library (`vendor/`) runs on Opon; what Node writes in
//! C++ behind `internalBinding(...)` is here in Rust, one file per binding in
//! `bindings/`. `docs/node.md` tells how it fits together.

pub mod async_hooks;
pub mod bindings;
pub(crate) mod bootstrap;
pub mod builtins;
mod compile;
mod dotenv;
mod early;
pub mod encoding;
pub mod env;
pub mod errors;
pub mod event_loop;
pub mod options;
mod parameters;
pub mod pool;
mod primordials;
pub mod process;
mod run_script;
pub mod sea;
mod shapes;
pub mod signals;
pub mod sockaddr;
pub mod stack;
pub mod stdio;
pub mod stream;
pub mod support;
pub mod tables;
mod url_pattern;
pub mod uv;
pub mod wrap;

pub use bootstrap::{Command, main};
