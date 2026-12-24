//! `inspector` and `profiler`: there is no debugger. `config.hasInspector` is
//! false, so that `require('inspector')` says so as in a Node without one;
//! what the library calls all the same does nothing here.

use crate::support::{Binding, methods, not_implemented};
use opon_vm::Value;
use opon_vm::function::NativeFn;

const NOTHING: NativeFn = |_, _| Ok(Value::UNDEFINED);
const NO: NativeFn = |_, _| Ok(Value::FALSE);

pub static BINDING: Binding = Binding {
    name: "inspector",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                ("isEnabled", NO),
                ("url", NOTHING),
                ("waitForDebugger", NO),
                ("setConsoleExtensionInstaller", NOTHING),
                ("registerAsyncHook", NOTHING),
                ("setupNetworkTracking", NOTHING),
                ("asyncTaskScheduled", NOTHING),
                ("asyncTaskCanceled", NOTHING),
                ("asyncTaskStarted", NOTHING),
                ("asyncTaskFinished", NOTHING),
                ("emitProtocolEvent", NOTHING),
                ("putNetworkResource", NOTHING),
                // (inspector's method, Node's method, ...arguments)
                ("consoleCall", |rt, args| {
                    let rest: Vec<Value> = args.list.iter().skip(2).copied().collect();
                    rt.call(args.get(1), args.this, &rest)
                }),
                // (function, this, ...arguments): nothing pauses.
                ("callAndPauseOnStart", |rt, args| {
                    let rest: Vec<Value> = args.list.iter().skip(2).copied().collect();
                    rt.call(args.get(0), args.get(1), &rest)
                }),
                ("open", |rt, _| not_implemented(rt, "The inspector")),
            ],
        );
        Ok(())
    },
};

pub static PROFILER: Binding = Binding {
    name: "profiler",
    init: |rt, target| {
        const NONE: NativeFn = |rt, _| not_implemented(rt, "Code coverage");
        methods(
            rt,
            target,
            &[
                // Called whenever NODE_V8_COVERAGE is set, also by a parent that
                // measures itself: that must not end the program.
                ("setCoverageDirectory", NOTHING),
                ("setSourceMapCacheGetter", NOTHING),
                ("startCoverage", NONE),
                ("takeCoverage", NONE),
                ("stopCoverage", NONE),
                ("endCoverage", NONE),
            ],
        );
        Ok(())
    },
};
