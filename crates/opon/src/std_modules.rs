//! The modules `std`, `os` and `bjson` of quickjs-ng.

use opon_std::{Options, event_loop, host::Host};
use opon_vm as vm;
use std::sync::Arc;

/// Called for each new context, while its realm is the current one. Registers
/// the modules, so that they can be imported without a loader.
pub(crate) fn init(rt: &mut vm::Runtime) {
    let options = Options {
        // For `os.Worker`.
        new_runtime: Arc::new(crate::runtime::raw::new_engine),
        ..Options::default()
    };
    opon_std::install_modules(rt, &options);
}

/// The key of a module whose name can mean nothing else.
pub(crate) fn resolve(name: &str) -> Option<&'static str> {
    name.strip_prefix("qjs:")
        .and_then(|_| opon_std::modules::builtin_key(name))
}

/// One turn of the event loop, or with `wait` all of it. `None` if no context
/// was made yet.
pub(crate) fn run(rt: &mut vm::Runtime, wait: bool) -> Option<vm::Result<bool>> {
    rt.extension::<Host>()?;
    Some(if wait {
        event_loop::run_event_loop(rt).map(|()| false)
    } else {
        event_loop::turn(rt, false)
    })
}
