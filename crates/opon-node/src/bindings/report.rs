//! `report`: the diagnostic report, a description of the process as JSON, and
//! its settings. Where Opon has no such thing as V8 the answer is 0.

use crate::env::env;
use crate::support::{Binding, bool_arg, methods, string_arg};
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicU32, Ordering};

struct Settings {
    flags: [bool; 6],
    texts: [String; 3],
}
impl NativeData for Settings {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, _: &mut Marker) {}
}

/// Getter and setter of flag or text `I` of the report's settings.
fn flag<const I: usize>(rt: &mut Runtime, _: &Args) -> Result {
    Ok(rt
        .extension::<Settings>()
        .expect("made with the binding")
        .flags[I]
        .into())
}
fn set_flag<const I: usize>(rt: &mut Runtime, args: &Args) -> Result {
    rt.extension::<Settings>()
        .expect("made with the binding")
        .flags[I] = bool_arg(args, 0);
    Ok(Value::UNDEFINED)
}
fn text<const I: usize>(rt: &mut Runtime, _: &Args) -> Result {
    let text = rt
        .extension::<Settings>()
        .expect("made with the binding")
        .texts[I]
        .clone();
    Ok(rt.string_value(&text))
}
fn set_text<const I: usize>(rt: &mut Runtime, args: &Args) -> Result {
    let text = string_arg(rt, args, 0)?;
    rt.extension::<Settings>()
        .expect("made with the binding")
        .texts[I] = text;
    Ok(Value::UNDEFINED)
}

pub static BINDING: Binding = Binding {
    name: "report",
    init: |rt, target| {
        let options = &crate::env::env(rt).options;
        let settings = Settings {
            flags: [
                options.flag("--report-compact"),
                options.flag("--report-exclude-network"),
                options.flag("--report-exclude-env"),
                options.flag("--report-on-fatalerror"),
                options.flag("--report-on-signal"),
                options.flag("--report-uncaught-exception"),
            ],
            texts: [
                options.text("--report-dir"),
                options.text("--report-filename"),
                options.text("--report-signal"),
            ],
        };
        rt.set_extension(settings);
        methods(
            rt,
            target,
            &[
                ("getCompact", flag::<0>),
                ("setCompact", set_flag::<0>),
                ("getExcludeNetwork", flag::<1>),
                ("setExcludeNetwork", set_flag::<1>),
                ("getExcludeEnv", flag::<2>),
                ("setExcludeEnv", set_flag::<2>),
                ("shouldReportOnFatalError", flag::<3>),
                ("setReportOnFatalError", set_flag::<3>),
                ("shouldReportOnSignal", flag::<4>),
                ("setReportOnSignal", set_flag::<4>),
                ("shouldReportOnUncaughtException", flag::<5>),
                ("setReportOnUncaughtException", set_flag::<5>),
                ("getDirectory", text::<0>),
                ("setDirectory", set_text::<0>),
                ("getFilename", text::<1>),
                ("setFilename", set_text::<1>),
                ("getSignal", text::<2>),
                ("setSignal", set_text::<2>),
                ("getReport", get_report),
                ("writeReport", write_report),
            ],
        );
        Ok(())
    },
};

// --- JSON -----------------------------------------------------------------------------

enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}
fn text_of(text: impl Into<String>) -> Json {
    Json::Text(text.into())
}
fn object<const N: usize>(fields: [(&str, Json); N]) -> Json {
    Json::Object(
        fields
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
    )
}
fn numbers<const N: usize>(fields: [(&str, f64); N]) -> Json {
    object(fields.map(|(name, value)| (name, Json::Number(value))))
}

fn write_text(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}
impl Json {
    /// `indent` is nothing for everything on one line.
    fn write(&self, out: &mut String, indent: Option<usize>) {
        let line = |out: &mut String, depth: usize| {
            if indent.is_some() {
                out.push('\n');
                (0..depth).for_each(|_| out.push_str("  "));
            }
        };
        let depth = indent.unwrap_or(0);
        let inner = indent.map(|d| d + 1);
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Json::Number(n) if n.is_finite() => out.push_str(&n.to_string()),
            Json::Number(_) => out.push('0'),
            Json::Text(text) => write_text(out, text),
            Json::List(list) if list.is_empty() => out.push_str("[]"),
            Json::Object(fields) if fields.is_empty() => out.push_str("{}"),
            Json::List(list) => {
                out.push('[');
                for (i, value) in list.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    line(out, depth + 1);
                    value.write(out, inner);
                }
                line(out, depth);
                out.push(']');
            }
            Json::Object(fields) => {
                out.push('{');
                for (i, (name, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    line(out, depth + 1);
                    write_text(out, name);
                    out.push_str(if indent.is_some() { ": " } else { ":" });
                    value.write(out, inner);
                }
                line(out, depth);
                out.push('}');
            }
        }
    }
}

// --- The parts --------------------------------------------------------------------------

/// The local time.
fn now() -> libc::tm {
    // SAFETY: room for both answers; all zeros are valid.
    unsafe {
        let seconds = libc::time(std::ptr::null_mut());
        let mut parts: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut parts);
        parts
    }
}

fn key_text(rt: &mut Runtime, key: opon_vm::PropertyKey) -> String {
    key.to_value(rt)
        .as_string()
        .map(|s| s.to_rust_string())
        .unwrap_or_default()
}

/// An object of texts, such as `process.versions`.
fn texts_in(rt: &mut Runtime, name: &str) -> Json {
    let process = env(rt).process;
    let key = rt.key(name);
    let Some(from) = rt
        .ordinary_property(process, key)
        .and_then(|p| p.value.as_object())
    else {
        return Json::Object(Vec::new());
    };
    let mut fields = Vec::new();
    for key in rt.ordinary_keys(from) {
        let value = rt
            .ordinary_property(from, key)
            .and_then(|p| p.value.as_string());
        if let Some(value) = value {
            let name = key_text(rt, key);
            fields.push((name, text_of(value.to_rust_string())));
        }
    }
    Json::Object(fields)
}

fn header(rt: &mut Runtime, event: &str, trigger: &str, filename: Option<&str>) -> Json {
    let settings = rt.extension::<Settings>().expect("made with the binding");
    // SAFETY: room for the answer; the fields are texts that end in a zero.
    let system = unsafe {
        let mut names: libc::utsname = std::mem::zeroed();
        libc::uname(&mut names);
        [
            &names.sysname,
            &names.release,
            &names.version,
            &names.machine,
            &names.nodename,
        ]
        .map(|field| {
            std::ffi::CStr::from_ptr(field.as_ptr())
                .to_string_lossy()
                .into_owned()
        })
    };
    let [name, release, version, machine, host] = system;
    let time = now();
    let stamp = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec
    );
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let cpus = super::os::cpus().into_iter().map(|cpu| {
        let [user, nice, sys, idle, irq] = cpu.times;
        let mut fields = vec![("model".to_string(), Json::Text(cpu.model))];
        for (name, value) in [
            ("speed", cpu.speed),
            ("user", user),
            ("nice", nice),
            ("sys", sys),
            ("idle", idle),
            ("irq", irq),
        ] {
            fields.push((name.to_string(), Json::Number(value)));
        }
        Json::Object(fields)
    });
    let directory = std::env::current_dir().unwrap_or_default();
    let Json::Object(mut fields) = object([
        ("reportVersion", Json::Number(5.0)),
        ("event", text_of(event)),
        ("trigger", text_of(trigger)),
        ("filename", filename.map_or(Json::Null, text_of)),
        ("dumpEventTime", text_of(stamp)),
        ("dumpEventTimeStamp", text_of(unix.as_millis().to_string())),
        ("processId", Json::Number(std::process::id().into())),
        ("threadId", Json::Number(0.0)),
        ("cwd", text_of(directory.to_string_lossy())),
        (
            "commandLine",
            Json::List(
                std::env::args_os()
                    .map(|a| text_of(a.to_string_lossy()))
                    .collect(),
            ),
        ),
        ("nodejsVersion", text_of(crate::process::VERSION)),
        ("wordSize", Json::Number(usize::BITS.into())),
        ("arch", text_of(crate::process::arch())),
        ("platform", text_of(crate::process::platform())),
        ("componentVersions", texts_in(rt, "versions")),
        ("release", texts_in(rt, "release")),
        ("osName", text_of(name)),
        ("osRelease", text_of(release)),
        ("osVersion", text_of(version)),
        ("osMachine", text_of(machine)),
        ("cpus", Json::List(cpus.collect())),
    ]) else {
        unreachable!("an object")
    };
    // Finding them out may ask other machines.
    if !settings.flags[1] {
        let interfaces = super::os::interfaces()
            .unwrap_or_default()
            .into_iter()
            .map(|interface| {
                let Json::Object(mut fields) = object([
                    ("name", text_of(String::from_utf8_lossy(&interface.name))),
                    ("internal", Json::Bool(interface.is_internal)),
                    ("mac", Json::Text(interface.mac)),
                    ("address", Json::Text(interface.address)),
                    ("netmask", Json::Text(interface.netmask)),
                    ("family", text_of(interface.family)),
                ]) else {
                    unreachable!("an object")
                };
                if interface.scope >= 0 {
                    fields.push(("scopeid".into(), Json::Number(interface.scope.into())));
                }
                Json::Object(fields)
            });
        fields.push(("networkInterfaces".into(), Json::List(interfaces.collect())));
    }
    fields.push(("host".into(), Json::Text(host)));
    Json::Object(fields)
}

/// A value as text, whatever it is and whatever its methods do.
fn describe(rt: &mut Runtime, value: Value) -> String {
    crate::errors::display(rt, value)
}

/// The stack of `error`, which is any value, and its own properties.
fn javascript_stack(rt: &mut Runtime, error: Value) -> Json {
    let missing = || {
        object([
            ("message", text_of("No stack.")),
            ("stack", Json::List(vec![text_of("Unavailable.")])),
            ("errorProperties", Json::Object(Vec::new())),
        ])
    };
    if error.is_undefined() {
        return missing();
    }
    let Some(error) = error.as_object() else {
        let message = describe(rt, error);
        return object([
            ("message", Json::Text(message)),
            ("errorProperties", Json::Object(Vec::new())),
        ]);
    };
    let stack = rt.get_str(error, "stack");
    let stack = rt
        .catch(stack)
        .ok()
        .and_then(|s| s.ok())
        .and_then(|s| s.as_string());
    let Some(stack) = stack.map(|s| s.to_rust_string()) else {
        return missing();
    };
    let mut lines = stack.lines();
    let message = lines.next().unwrap_or("").to_string();
    let frames = lines.map(|line| text_of(line.trim())).collect();
    let mut properties = Vec::new();
    for key in rt.ordinary_keys(error) {
        if key.is_symbol() {
            continue;
        }
        let name = key_text(rt, key);
        // Getters are not called: a report does not change anything.
        let Some(property) = rt.ordinary_property(error, key) else {
            continue;
        };
        if !matches!(&*name, "stack" | "message") && property.accessor().is_none() {
            let value = describe(rt, property.value);
            properties.push((name, Json::Text(value)));
        }
    }
    object([
        ("message", Json::Text(message)),
        ("stack", Json::List(frames)),
        ("errorProperties", Json::Object(properties)),
    ])
}

fn javascript_heap(rt: &mut Runtime) -> Json {
    let usage = rt.memory_usage();
    let limit = if usage.limit == usize::MAX {
        super::v8::LIMIT
    } else {
        usage.limit as f64
    };
    let (used, handles) = (usage.used as f64, usage.handles as f64 * 16.0);
    let Json::Object(mut fields) = numbers([
        ("totalMemory", used),
        ("executableMemory", 0.0),
        ("totalCommittedMemory", used),
        ("availableMemory", limit - used),
        ("totalGlobalHandlesMemory", handles),
        ("usedGlobalHandlesMemory", handles),
        ("usedMemory", used),
        ("memoryLimit", limit),
        ("mallocedMemory", used),
        ("externalMemory", 0.0),
        ("peakMallocedMemory", used),
        ("nativeContextCount", 1.0),
        ("detachedContextCount", 0.0),
        ("doesZapGarbage", 0.0),
    ]) else {
        unreachable!("an object")
    };
    // There is one space, which is where V8 has its old objects.
    let space = |(i, name): (usize, &&str)| {
        let used = if i == 2 { used } else { 0.0 };
        let sizes = numbers([
            ("memorySize", used),
            ("committedMemory", used),
            ("capacity", used),
            ("used", used),
            ("available", 0.0),
        ]);
        (name.to_string(), sizes)
    };
    let spaces = crate::tables::HEAP_SPACES
        .iter()
        .enumerate()
        .map(space)
        .collect();
    fields.push(("heapSpaces".into(), Json::Object(spaces)));
    Json::Object(fields)
}

/// Times and transfers, of the process or of this thread.
fn resource_usage(rt: &Runtime, who: i32) -> (Vec<(String, Json)>, libc::rusage) {
    let usage = super::process_methods::usage(who);
    let elapsed = env(rt).started.elapsed().as_secs_f64().max(1e-6);
    let [user, kernel] =
        [usage.ru_utime, usage.ru_stime].map(|t| super::process_methods::micros(t) / 1e6);
    let Json::Object(mut fields) = numbers([
        ("userCpuSeconds", user),
        ("kernelCpuSeconds", kernel),
        ("cpuConsumptionPercent", (user + kernel) / elapsed * 100.0),
        ("userCpuConsumptionPercent", user / elapsed * 100.0),
        ("kernelCpuConsumptionPercent", kernel / elapsed * 100.0),
    ]) else {
        unreachable!("an object")
    };
    let activity = [
        ("reads", usage.ru_inblock as f64),
        ("writes", usage.ru_oublock as f64),
    ];
    fields.push(("fsActivity".into(), numbers(activity)));
    (fields, usage)
}

fn process_usage(rt: &Runtime) -> Json {
    let (times, usage) = resource_usage(rt, libc::RUSAGE_SELF);
    let [free, total, available] =
        ["MemFree:", "MemTotal:", "MemAvailable:"].map(super::os::memory);
    let Json::Object(mut fields) = numbers([
        ("free_memory", free),
        ("total_memory", total),
        ("rss", super::process_methods::rss()),
        (
            "constrained_memory",
            super::process_methods::constrained_memory(),
        ),
        ("available_memory", available),
    ]) else {
        unreachable!("an object")
    };
    fields.extend(times);
    fields.push((
        "maxRss".into(),
        Json::Number(usage.ru_maxrss as f64 * 1024.0),
    ));
    let faults = [
        ("IORequired", usage.ru_majflt as f64),
        ("IONotRequired", usage.ru_minflt as f64),
    ];
    fields.push(("pageFaults".into(), numbers(faults)));
    Json::Object(fields)
}

/// Open handles, under the names libuv has for their kinds.
fn handles(rt: &Runtime) -> Json {
    let env = env(rt);
    let handle = |&handle: &Object| {
        let provider = crate::wrap::data(handle).map_or("", |wrap| wrap.provider);
        let kinds = [
            ("TCP", "tcp"),
            ("PIPE", "pipe"),
            ("TTY", "tty"),
            ("UDP", "udp"),
            ("SIGNAL", "signal"),
            ("PROCESS", "process"),
            ("FSEVENT", "fs_event"),
            ("STATWATCHER", "fs_poll"),
        ];
        let kind = kinds
            .iter()
            .find(|k| provider.starts_with(k.0))
            .map_or("async", |k| k.1);
        object([
            ("type", text_of(kind)),
            ("is_active", Json::Bool(crate::wrap::keeps_alive(handle))),
            (
                "is_referenced",
                Json::Bool(crate::wrap::data(handle).is_some_and(|w| w.is_referenced)),
            ),
            (
                "address",
                text_of(format!("{:#018x}", handle.as_ptr() as usize)),
            ),
        ])
    };
    let mut list: Vec<Json> = env.event_loop.handles.iter().map(handle).collect();
    list.push(object([
        ("type", text_of("loop")),
        ("is_active", Json::Bool(crate::event_loop::is_alive(rt))),
        (
            "address",
            text_of(format!("{:#018x}", &raw const env.event_loop as usize)),
        ),
    ]));
    Json::List(list)
}

fn environment_variables() -> Json {
    let text = |s: std::ffi::OsString| s.to_string_lossy().into_owned();
    Json::Object(
        std::env::vars_os()
            .map(|(k, v)| (text(k), Json::Text(text(v))))
            .collect(),
    )
}

fn user_limits() -> Json {
    let limit = |resource| {
        // SAFETY: room for the answer.
        let limit = unsafe {
            let mut limit: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(resource, &mut limit);
            limit
        };
        let value = |n: libc::rlim_t| {
            if n == libc::RLIM_INFINITY {
                text_of("unlimited")
            } else {
                Json::Number(n as f64)
            }
        };
        object([
            ("soft", value(limit.rlim_cur)),
            ("hard", value(limit.rlim_max)),
        ])
    };
    object([
        ("core_file_size_blocks", limit(libc::RLIMIT_CORE)),
        ("data_seg_size_bytes", limit(libc::RLIMIT_DATA)),
        ("file_size_blocks", limit(libc::RLIMIT_FSIZE)),
        ("max_locked_memory_bytes", limit(libc::RLIMIT_MEMLOCK)),
        ("max_memory_size_bytes", limit(libc::RLIMIT_RSS)),
        ("open_files", limit(libc::RLIMIT_NOFILE)),
        ("stack_size_bytes", limit(libc::RLIMIT_STACK)),
        ("cpu_time_seconds", limit(libc::RLIMIT_CPU)),
        ("max_user_processes", limit(libc::RLIMIT_NPROC)),
        ("virtual_memory_bytes", limit(libc::RLIMIT_AS)),
    ])
}

fn shared_objects() -> Json {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut paths: Vec<&str> = Vec::new();
    for line in maps.lines() {
        // address, access, offset, device, inode, path
        if let Some(start) = line.find('/')
            && line.contains(" r-xp ")
            && !paths.contains(&&line[start..])
        {
            paths.push(&line[start..]);
        }
    }
    Json::List(paths.into_iter().map(text_of).collect())
}

fn make(
    rt: &mut Runtime,
    event: &str,
    trigger: &str,
    filename: Option<&str>,
    error: Value,
) -> String {
    let settings = rt.extension::<Settings>().expect("made with the binding");
    let Json::Object(mut fields) = object([
        ("header", header(rt, event, trigger, filename)),
        ("javascriptStack", javascript_stack(rt, error)),
        ("javascriptHeap", javascript_heap(rt)),
        // Frames of the command itself say nothing to who reads this.
        ("nativeStack", Json::List(Vec::new())),
        ("resourceUsage", process_usage(rt)),
        (
            "uvthreadResourceUsage",
            Json::Object(resource_usage(rt, libc::RUSAGE_THREAD).0),
        ),
        ("libuv", handles(rt)),
        ("workers", Json::List(Vec::new())),
    ]) else {
        unreachable!("an object")
    };
    if !settings.flags[2] {
        fields.push(("environmentVariables".into(), environment_variables()));
    }
    fields.push(("userLimits".into(), user_limits()));
    fields.push(("sharedObjects".into(), shared_objects()));
    let mut out = String::new();
    Json::Object(fields).write(&mut out, if settings.flags[0] { None } else { Some(0) });
    out.push('\n');
    out
}

/// `getReport(error)`: the text of a report.
fn get_report(rt: &mut Runtime, args: &Args) -> Result {
    let report = make(rt, "JavaScript API", "GetReport", None, args.get(0));
    Ok(rt.string_value(&report))
}

/// `writeReport(event, trigger, file, error)`. Returns the name of the file.
fn write_report(rt: &mut Runtime, args: &Args) -> Result {
    let [event, trigger] = [string_arg(rt, args, 0)?, string_arg(rt, args, 1)?];
    let given = args.get(2).as_string().map(|s| s.to_rust_string());
    let name = write(rt, &event, &trigger, given, args.get(3));
    Ok(rt.string_value(&name))
}

/// Reports of all threads are counted together, as they may share a directory.
static COUNT: AtomicU32 = AtomicU32::new(0);

/// Writes a report to where the settings say. Returns the name of the file,
/// which is empty if that failed.
pub fn write(
    rt: &mut Runtime,
    event: &str,
    trigger: &str,
    name: Option<String>,
    error: Value,
) -> String {
    let settings = rt.extension::<Settings>().expect("made with the binding");
    let [directory, preset, _] = settings.texts.clone();
    let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| {
        if !preset.is_empty() {
            return preset;
        }
        let time = now();
        format!(
            "report.{:04}{:02}{:02}.{:02}{:02}{:02}.{}.0.{:03}.json",
            time.tm_year + 1900,
            time.tm_mon + 1,
            time.tm_mday,
            time.tm_hour,
            time.tm_min,
            time.tm_sec,
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed) + 1
        )
    });
    let report = make(rt, event, trigger, Some(&name), error);
    match &*name {
        "stdout" => {
            use std::io::Write;
            // A closed output is no reason to fail.
            let _ = std::io::stdout().write_all(report.as_bytes());
            return name;
        }
        "stderr" => {
            crate::stdio::write_stderr(rt, report.as_bytes());
            return name;
        }
        _ => {}
    }
    let path = if directory.is_empty() {
        name.clone()
    } else {
        format!("{directory}/{name}")
    };
    // It holds the environment, so it is nobody else's to read.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path);
    let result = file.and_then(|mut file| std::io::Write::write_all(&mut file, report.as_bytes()));
    if let Err(error) = result {
        let place = if directory.is_empty() {
            String::new()
        } else {
            format!(" in directory: {directory}")
        };
        let code = error.raw_os_error().unwrap_or(0);
        let message =
            format!("\nFailed to open Node.js report file: {name}{place} (errno: {code})\n");
        crate::stdio::write_stderr(rt, message.as_bytes());
        return String::new();
    }
    let message = format!("\nWriting Node.js report to file: {name}\nNode.js report completed\n");
    crate::stdio::write_stderr(rt, message.as_bytes());
    name
}
