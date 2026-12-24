//! Bindings that are little more than tables, or that have next to nothing to
//! do here.

use crate::env::env;
use crate::support::{
    Binding, Shared, bool_arg, methods, number_arg, numbers, set, set_number, set_string,
    string_arg,
};
use crate::tables;
use opon_vm::function::NativeFn;
use opon_vm::shape::attr;
use opon_vm::{Args, Object, Result, Runtime, Value};

const NOTHING: NativeFn = |_, _| Ok(Value::UNDEFINED);
const NO: NativeFn = |_, _| Ok(Value::FALSE);

// --- symbols, config, constants ------------------------------------------------------

pub static SYMBOLS: Binding = Binding {
    name: "symbols",
    init: |rt, target| {
        for &(name, symbol) in &env(rt).symbols {
            set(rt, target, name, symbol.into());
        }
        Ok(())
    },
};

pub static CONFIG: Binding = Binding {
    name: "config",
    init: |rt, target| {
        for (name, value) in [
            ("isDebugBuild", false),
            ("hasOpenSSL", crate::process::HAS_CRYPTO),
            ("openSSLIsBoringSSL", false),
            ("fipsMode", false),
            ("hasIntl", true),
            ("hasTracing", false),
            ("hasNodeOptions", true),
            ("noBrowserGlobals", false),
            ("hasInspector", false),
        ] {
            set(rt, target, name, value.into());
        }
        set_number(rt, target, "bits", 64.0);
        methods(
            rt,
            target,
            &[("getDefaultLocale", |rt, _| Ok(rt.string_value("en-US")))],
        );
        Ok(())
    },
};

pub static CONSTANTS: Binding = Binding {
    name: "constants",
    init: |rt, target| {
        // Each part is made when it is asked for: most programs need one.
        rt.define_lazy(target, "os", attr::ALL, |rt| {
            let os = rt.new_object_with_proto(None);
            set_number(rt, os, "UV_UDP_REUSEADDR", 4.0);
            for (name, list) in [
                ("dlopen", tables::OS_DLOPEN),
                ("errno", tables::OS_ERRNO),
                ("signals", tables::OS_SIGNALS),
                ("priority", tables::OS_PRIORITY),
            ] {
                let part = numbers(rt, list);
                set(rt, os, name, part.into());
            }
            os.into()
        });
        rt.define_lazy(target, "fs", attr::ALL, |rt| numbers(rt, tables::FS).into());
        rt.define_lazy(target, "crypto", attr::ALL, |rt| {
            let crypto = numbers(rt, tables::CRYPTO);
            for &(name, value) in tables::CRYPTO_STRINGS {
                set_string(rt, crypto, name, value);
            }
            crypto.into()
        });
        rt.define_lazy(target, "zlib", attr::ALL, |rt| {
            numbers(rt, tables::ZLIB).into()
        });
        rt.define_lazy(target, "trace", attr::ALL, |rt| {
            numbers(rt, tables::TRACE).into()
        });
        rt.define_lazy(target, "internal", attr::ALL, |rt| {
            let internal = rt.new_object_with_proto(None);
            set_number(rt, internal, "EXTENSIONLESS_FORMAT_JAVASCRIPT", 0.0);
            set_number(rt, internal, "EXTENSIONLESS_FORMAT_WASM", 1.0);
            internal.into()
        });
        Ok(())
    },
};

// --- task_queue, timers, async_context_frame -------------------------------------------

pub static TASK_QUEUE: Binding = Binding {
    name: "task_queue",
    init: init_task_queue,
};

fn init_task_queue(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("enqueueMicrotask", |rt, args| {
                let (function, realm) = (args.get(0), rt.realm);
                rt.enqueue(opon_vm::promise::Job::Call {
                    function,
                    args: Vec::new(),
                    realm,
                });
                Ok(Value::UNDEFINED)
            }),
            ("setTickCallback", |rt, args| {
                env(rt).callbacks.tick = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("runMicrotasks", |rt, _| {
                let continuation = rt.continuation;
                crate::async_hooks::run_microtasks(rt);
                rt.continuation = continuation;
                Ok(Value::UNDEFINED)
            }),
            ("setPromiseRejectCallback", |rt, args| {
                env(rt).callbacks.promise_reject = args.get(0);
                rt.hooks.promise_rejection = Some(Box::new(|rt, promise, reason, handled| {
                    promise_event(
                        rt,
                        handled as i32,
                        promise,
                        if handled { Value::UNDEFINED } else { reason },
                    );
                }));
                rt.hooks.resolved_again = Some(|rt, promise, value, rejected| {
                    promise_event(rt, 3 - rejected as i32, promise, value)
                });
                Ok(Value::UNDEFINED)
            }),
        ],
    );
    let environment = env(rt);
    set(rt, target, "tickInfo", environment.tick_info.array);
    let events = rt.new_object();
    for (name, value) in [
        ("kPromiseRejectWithNoHandler", 0.0),
        ("kPromiseHandlerAddedAfterReject", 1.0),
        ("kPromiseRejectAfterResolved", 2.0),
        ("kPromiseResolveAfterResolved", 3.0),
    ] {
        set_number(rt, events, name, value);
    }
    set(rt, target, "promiseRejectEvents", events.into());
    Ok(())
}

/// Tells the library what happened to a promise. This happens in the middle of
/// other things, so an exception ends here.
fn promise_event(rt: &mut Runtime, event: i32, promise: Object, value: Value) {
    let callback = env(rt).callbacks.promise_reject;
    // Nothing may be pending while other code runs.
    let pending = rt.has_exception().then(|| rt.take_exception());
    if rt
        .call(
            callback,
            Value::UNDEFINED,
            &[event.into(), promise.into(), value],
        )
        .is_err()
    {
        let error = rt.take_exception();
        crate::stdio::write_stderr(rt, b"Exception in PromiseRejectCallback:\n");
        crate::errors::print_exception(rt, error, None);
    }
    if let Some(pending) = pending {
        let _ = rt.throw::<()>(pending);
    }
}

pub static TIMERS: Binding = Binding {
    name: "timers",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                ("setupTimers", |rt, args| {
                    let mut env = env(rt);
                    env.callbacks.process_immediate = args.get(0);
                    env.callbacks.process_timers = args.get(1);
                    Ok(Value::UNDEFINED)
                }),
                ("getLibuvNow", |rt, _| {
                    Ok((env(rt).event_loop.now() as f64).into())
                }),
                ("scheduleTimer", |rt, args| {
                    env(rt)
                        .event_loop
                        .set_timer(Some(number_arg(args, 0).max(1.0) as u64));
                    Ok(Value::UNDEFINED)
                }),
                ("toggleTimerRef", |rt, args| {
                    env(rt).event_loop.reference_timer(bool_arg(args, 0));
                    Ok(Value::UNDEFINED)
                }),
                // The loop looks at `immediateInfo` itself.
                ("toggleImmediateRef", NOTHING),
            ],
        );
        let env = env(rt);
        set(rt, target, "immediateInfo", env.immediate_info.array);
        set(rt, target, "timeoutInfo", env.timeout_info.array);
        Ok(())
    },
};

pub static ASYNC_CONTEXT_FRAME: Binding = Binding {
    name: "async_context_frame",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                ("getContinuationPreservedEmbedderData", |rt, _| {
                    Ok(rt.continuation)
                }),
                ("setContinuationPreservedEmbedderData", |rt, args| {
                    rt.continuation = args.get(0);
                    Ok(Value::UNDEFINED)
                }),
            ],
        );
        Ok(())
    },
};

// --- trace_events, mksnapshot, diagnostics_channel ---------------------------------------

pub static TRACE_EVENTS: Binding = Binding {
    name: "trace_events",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                ("hasAgent", NO),
                ("getEnabledCategories", NOTHING),
                ("setTraceCategoryStateUpdateHandler", |rt, args| {
                    env(rt).callbacks.trace_state = args.get(0);
                    Ok(Value::UNDEFINED)
                }),
                ("getCategoryEnabledBuffer", |rt, _| {
                    Ok(Shared::uint8(rt, 1).array)
                }),
                ("isTraceCategoryEnabled", NO),
                ("trace", NOTHING),
            ],
        );
        let construct: NativeFn = |rt, args| {
            let proto = crate::support::new_target_prototype(rt, args)?;
            Ok(rt.new_object_with_proto(Some(proto)).into())
        };
        let class = crate::support::class(
            rt,
            "CategorySet",
            None,
            construct,
            &[("enable", NOTHING), ("disable", NOTHING)],
        );
        set(rt, target, "CategorySet", class.into());
        let available = rt.new_native_function(rt.names.empty, 0, NO, 0);
        set(rt, target, "available", available.into());
        Ok(())
    },
};

pub static MKSNAPSHOT: Binding = Binding {
    name: "mksnapshot",
    init: |rt, target| {
        const NO_SNAPSHOTS: NativeFn =
            |rt, _| crate::support::not_implemented(rt, "A startup snapshot");
        methods(
            rt,
            target,
            &[
                ("runEmbedderPreload", NO_SNAPSHOTS),
                ("compileSerializeMain", NO_SNAPSHOTS),
                ("setSerializeCallback", NOTHING),
                ("setDeserializeCallback", NOTHING),
                ("setDeserializeMainFunction", NOTHING),
            ],
        );
        set_string(rt, target, "anonymousMainPath", "__node_anonymous_main");
        let building = Shared::uint8(rt, 1);
        set(rt, target, "isBuildingSnapshotBuffer", building.array);
        Ok(())
    },
};

pub static DIAGNOSTICS_CHANNEL: Binding = Binding {
    name: "diagnostics_channel",
    init: |rt, target| {
        // No channel is published to from the native side yet, so nobody needs
        // to know who listens.
        methods(
            rt,
            target,
            &[
                ("linkNativeChannel", NOTHING),
                ("notifyChannelActive", NOTHING),
                ("notifyChannelInactive", NOTHING),
            ],
        );
        let subscribers = Shared::uint32(rt, 1024);
        set(rt, target, "subscribers", subscribers.array);
        Ok(())
    },
};

// --- icu, string_decoder ------------------------------------------------------------------

pub static STRING_DECODER: Binding = Binding {
    name: "string_decoder",
    init: |rt, target| {
        let encodings = rt.new_array();
        for name in crate::encoding::NAMES {
            let name = rt.string_value(name);
            crate::support::push(rt, encodings, name);
        }
        set(rt, target, "encodings", encodings.into());
        for (name, value) in [
            ("kIncompleteCharactersStart", 0.0),
            ("kIncompleteCharactersEnd", 4.0),
            ("kMissingBytes", 4.0),
            ("kBufferedBytes", 5.0),
            ("kEncodingField", 6.0),
            ("kNumFields", 7.0),
            ("kSize", 7.0),
        ] {
            set_number(rt, target, name, value);
        }
        methods(
            rt,
            target,
            &[
                ("decode", crate::bindings::string_decoder::decode),
                ("flush", crate::bindings::string_decoder::flush),
            ],
        );
        Ok(())
    },
};

// --- permission, report, sea, wasm, heap_utils ----------------------------------------------

pub static WASM_WEB_API: Binding = Binding {
    name: "wasm_web_api",
    init: |rt, target| {
        methods(rt, target, &[("setImplementation", NOTHING)]);
        Ok(())
    },
};

pub static WORKER: Binding = Binding {
    name: "worker",
    init: |rt, target| {
        methods(rt, target, &[("getEnvMessagePort", NOTHING)]);
        for (name, value) in [
            ("isMainThread", true),
            ("isInternalThread", false),
            ("ownsProcessState", true),
        ] {
            set(rt, target, name, value.into());
        }
        set_number(rt, target, "threadId", 0.0);
        set_string(rt, target, "threadName", "");
        for (i, name) in [
            "kMaxYoungGenerationSizeMb",
            "kMaxOldGenerationSizeMb",
            "kCodeRangeSizeMb",
            "kStackSizeMb",
            "kTotalResourceLimitCount",
        ]
        .iter()
        .enumerate()
        {
            set_number(rt, target, name, i as f64);
        }
        let limits = Shared::float64(rt, 4);
        set(rt, target, "resourceLimits", limits.array);
        Ok(())
    },
};

pub static WATCHDOG: Binding = Binding {
    name: "watchdog",
    init: |rt, target| {
        let construct: NativeFn =
            |rt, _| crate::support::not_implemented(rt, "TraceSigintWatchdog");
        let class = crate::support::class(
            rt,
            "TraceSigintWatchdog",
            None,
            construct,
            &[("start", NOTHING), ("stop", NOTHING)],
        );
        set(rt, target, "TraceSigintWatchdog", class.into());
        Ok(())
    },
};

pub static CREDENTIALS: Binding = Binding {
    name: "credentials",
    init: init_credentials,
};

fn init_credentials(rt: &mut Runtime, target: Object) -> Result<()> {
    set(rt, target, "implementsPosixCredentials", true.into());
    methods(
        rt,
        target,
        &[
            ("safeGetenv", |rt, args| {
                // SAFETY: as above.
                let raised = unsafe {
                    libc::getuid() != libc::geteuid() || libc::getgid() != libc::getegid()
                };
                if raised {
                    return Ok(Value::UNDEFINED);
                }
                let name = string_arg(rt, args, 0)?;
                Ok(match super::process_env::get(&name) {
                    Some(value) => crate::support::utf8_value(rt, &value),
                    None => Value::UNDEFINED,
                })
            }),
            ("getTempDir", |rt, _| {
                let directory = ["TMPDIR", "TMP", "TEMP"]
                    .iter()
                    .find_map(|name| super::process_env::get(name).filter(|v| !v.is_empty()))
                    .unwrap_or(b"/tmp".to_vec());
                let trimmed = directory
                    .strip_suffix(b"/")
                    .filter(|d| !d.is_empty())
                    .unwrap_or(&directory);
                Ok(crate::support::utf8_value(rt, trimmed))
            }),
            // SAFETY: as above.
            ("getuid", |_, _| Ok(unsafe { libc::getuid() }.into())),
            // SAFETY: as above.
            ("geteuid", |_, _| Ok(unsafe { libc::geteuid() }.into())),
            // SAFETY: as above.
            ("getgid", |_, _| Ok(unsafe { libc::getgid() }.into())),
            // SAFETY: as above.
            ("getegid", |_, _| Ok(unsafe { libc::getegid() }.into())),
            ("getgroups", |rt, _| {
                // SAFETY: the first call asks for the count, the second has room.
                let groups = unsafe {
                    let count = libc::getgroups(0, std::ptr::null_mut());
                    let mut groups = vec![0; count.max(0) as usize];
                    let count = libc::getgroups(groups.len() as i32, groups.as_mut_ptr());
                    groups.truncate(count.max(0) as usize);
                    let own = libc::getegid();
                    if !groups.contains(&own) {
                        groups.push(own);
                    }
                    groups
                };
                let list: Vec<Value> = groups.into_iter().map(Value::from).collect();
                Ok(rt.new_array_from(&list).into())
            }),
            ("setuid", |rt, args| {
                set_id(rt, args, "setuid", find_user, |id| unsafe {
                    libc::setuid(id)
                })
            }),
            ("seteuid", |rt, args| {
                set_id(rt, args, "seteuid", find_user, |id| unsafe {
                    libc::seteuid(id)
                })
            }),
            ("setgid", |rt, args| {
                set_id(rt, args, "setgid", find_group, |id| unsafe {
                    libc::setgid(id)
                })
            }),
            ("setegid", |rt, args| {
                set_id(rt, args, "setegid", find_group, |id| unsafe {
                    libc::setegid(id)
                })
            }),
            ("initgroups", |rt, args| {
                let user = match args.get(0).as_string() {
                    Some(name) => Some(name.to_rust_string()),
                    None => user_name(number_arg(args, 0) as u32),
                };
                let Some(user) = user.filter(|u| find_user(u).is_some()) else {
                    return Ok(Value::int(1));
                };
                let group = match args.get(1).as_string() {
                    Some(name) => find_group(&name.to_rust_string()),
                    None => Some(number_arg(args, 1) as u32),
                };
                let Some(group) = group else {
                    return Ok(Value::int(2));
                };
                let user = std::ffi::CString::new(user).expect("it was found, so it has no zeros");
                // SAFETY: a valid string.
                if unsafe { libc::initgroups(user.as_ptr(), group) } != 0 {
                    return throw_errno(rt, "initgroups");
                }
                Ok(Value::int(0))
            }),
            ("setgroups", |rt, args| {
                let list = rt.list_from_array_like(args.get(0))?;
                let mut groups = Vec::new();
                for (i, group) in list.iter().enumerate() {
                    let id = match group.as_string() {
                        Some(name) => find_group(&name.to_rust_string()),
                        None => Some(group.as_number() as u32),
                    };
                    match id {
                        Some(id) => groups.push(id),
                        None => return Ok(Value::from(i + 1)),
                    }
                }
                // SAFETY: a valid slice.
                if unsafe { libc::setgroups(groups.len(), groups.as_ptr()) } != 0 {
                    return throw_errno(rt, "setgroups");
                }
                Ok(Value::int(0))
            }),
        ],
    );
    Ok(())
}

/// The older sort of error, without a path: `EPERM: operation not permitted,
/// setuid`.
fn throw_errno(rt: &mut Runtime, syscall: &str) -> Result {
    let errno = crate::uv::last_error();
    crate::support::throw_uv(rt, errno, syscall)
}

/// Returns 1 for a name that nobody has.
fn set_id(
    rt: &mut Runtime,
    args: &Args,
    syscall: &str,
    find: fn(&str) -> Option<u32>,
    f: fn(u32) -> i32,
) -> Result {
    let id = match args.get(0).as_string() {
        Some(name) => find(&name.to_rust_string()),
        None => Some(number_arg(args, 0) as u32),
    };
    let Some(id) = id else {
        return Ok(Value::int(1));
    };
    if f(id) != 0 {
        return throw_errno(rt, syscall);
    }
    Ok(Value::int(0))
}

/// An entry of `/etc/passwd` or the like by name.
fn find_user(name: &str) -> Option<u32> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut buffer = vec![0; 16 << 10];
    // SAFETY: valid strings and room for the answer.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        libc::getpwnam_r(
            name.as_ptr(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        );
        (!found.is_null()).then_some(entry.pw_uid)
    }
}
fn find_group(name: &str) -> Option<u32> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut buffer = vec![0; 64 << 10];
    // SAFETY: as above.
    unsafe {
        let mut entry: libc::group = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        libc::getgrnam_r(
            name.as_ptr(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        );
        (!found.is_null()).then_some(entry.gr_gid)
    }
}
fn user_name(id: u32) -> Option<String> {
    super::os::user(id).map(|user| String::from_utf8_lossy(&user.name).into_owned())
}

pub static PERMISSION: Binding = Binding {
    name: "permission",
    init: |rt, target| {
        // Without `--permission` everything is allowed, and with it the command
        // refuses to start: see `bootstrap.rs`.
        methods(
            rt,
            target,
            &[("has", |_, _| Ok(Value::TRUE)), ("drop", NOTHING)],
        );
        Ok(())
    },
};

pub static HEAP_UTILS: Binding = Binding {
    name: "heap_utils",
    init: |rt, target| {
        const NONE: NativeFn = |rt, _| crate::support::not_implemented(rt, "A heap snapshot");
        methods(
            rt,
            target,
            &[
                ("buildEmbedderGraph", NONE),
                ("triggerHeapSnapshot", NONE),
                ("createHeapSnapshotStream", NONE),
            ],
        );
        Ok(())
    },
};

pub static INTERNAL_ONLY_V8: Binding = Binding {
    name: "internal_only_v8",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[("queryObjects", |rt, _| {
                crate::support::not_implemented(rt, "v8.queryObjects")
            })],
        );
        Ok(())
    },
};
