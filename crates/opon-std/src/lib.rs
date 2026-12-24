//! What surrounds the engine in the `opon` command: quickjs-ng's modules
//! `std`, `os` and `bjson`, the globals that shells and Node have, the event
//! loop and the module loader.
//!
//! [`install`] adds it all to a realm. State that belongs to a runtime is in
//! [`host::Host`], an extension of the runtime.

pub mod commonjs;
pub mod console;
pub mod dom_exception;
pub mod encoding;
pub mod event_loop;
pub mod exec;
pub mod file;
pub mod format;
pub mod globals;
pub mod host;
pub mod http;
pub mod inspect;
pub mod module_loader;
pub mod modules;
pub mod package;
pub mod report;
pub mod script;
pub mod structured_clone;
pub mod timers;
pub mod top_level_await;
pub mod url;
pub mod url_class;
pub mod worker;

pub use event_loop::run_event_loop;
pub use globals::{Options, install, install_modules};
