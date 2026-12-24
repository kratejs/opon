//! The `process` object as the library finds it, and the end of the process.

use crate::env::{Env, env};
use crate::options::Options;
use crate::support::{set, set_constant, set_number, set_string, symbol_key};
use opon_vm::props::Descriptor;
use opon_vm::shape::attr;
use opon_vm::{Args, Object, Result, Runtime, Value};

pub const VERSION: &str = concat!("v", std::env!("NODE_VERSION"));

/// Whether the parts that other crates bring are there. Node's library asks
/// for each at start.
pub const HAS_CRYPTO: bool = cfg!(feature = "crypto");

const VERSIONS: &[(&str, &str)] = &[
    ("node", std::env!("NODE_VERSION")),
    ("acorn", "8.18.0"),
    ("amaro", "1.1.11"),
    ("cldr", "48.0"),
    ("icu", "78.3"),
    ("modules", "137"),
    ("napi", "10"),
    ("opon", std::env!("CARGO_PKG_VERSION")),
    ("tz", "2026e"),
    ("undici", "7.30.1"),
    ("unicode", "17.0"),
    ("uv", "1.52.1"),
    // Some packages read its major version to guess what the language has.
    ("v8", "13.6.233.17-node.63"),
    ("zlib", "1.3.2.1"),
];

/// Ends the process.
pub fn exit(rt: &mut Runtime, code: i32) -> ! {
    crate::stdio::finish(rt);
    std::process::exit(code)
}

/// The path of this executable: without links, as Node has it, but for one
/// called `node`. That name is what makes the command a Node, and programs
/// start others with this path.
pub fn exec_path() -> String {
    if let Some(link) = std::env::args_os()
        .next()
        .and_then(|name| node_link(name.as_ref()))
    {
        return link;
    }
    std::env::current_exe().map_or_else(
        |_| std::env::args().next().unwrap_or_default(),
        |path| path.to_string_lossy().into_owned(),
    )
}

/// Whether a command was started under the name `node`.
pub fn is_called_node(command: &std::ffi::OsStr) -> bool {
    std::path::Path::new(command)
        .file_name()
        .is_some_and(|name| name == "node")
}
/// The absolute path of the link called `node` that `command` is.
fn node_link(command: &std::ffi::OsStr) -> Option<String> {
    if !is_called_node(command) {
        return None;
    }
    let own = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()?;
    let is_own = |path: &std::path::PathBuf| std::fs::canonicalize(path).is_ok_and(|p| p == own);
    let path = if command.as_encoded_bytes().contains(&b'/') {
        Some(std::path::absolute(command).ok()?).filter(is_own)
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|d| d.join(command))
            .find(is_own)
    };
    path?.into_os_string().into_string().ok()
}

/// An object whose prototype has its own prototype, as the library extends the
/// first and replaces the second.
pub fn new_object(rt: &mut Runtime) -> Object {
    let object_proto = rt.intrinsic(opon_vm::realm::Intrinsic::ObjectPrototype);
    let proto = rt.new_object_with_proto(Some(object_proto));
    let constructor = rt.key("process");
    let constructor = rt.new_native_function(constructor, 0, |_, _| Ok(Value::UNDEFINED), 0);
    let key = rt.names.constructor;
    rt.put_own(proto, key, constructor.into(), attr::HIDDEN);
    rt.new_object_with_proto(Some(proto))
}

/// Puts on it what is there before the library runs.
pub fn fill(rt: &mut Runtime, env: &Env) {
    let process = env.process;
    let key = symbol_key(env.private("exit_info_private_symbol"));
    rt.put_own(process, key, env.exit_info.array, attr::ALL);
    let version = rt.string_value(VERSION);
    set_readonly(rt, process, "version", version);
    let versions = rt.new_object();
    for &(name, version) in VERSIONS {
        let version = rt.string_value(version);
        set_constant(rt, versions, name, version);
    }
    if HAS_CRYPTO {
        let version = rt.string_value("3.5.9");
        set_constant(rt, versions, "openssl", version);
    }
    set_readonly(rt, process, "versions", versions.into());
    let arch = rt.string_value(arch());
    set_readonly(rt, process, "arch", arch);
    let platform = rt.string_value(platform());
    set_readonly(rt, process, "platform", platform);
    let release = rt.new_object();
    let base = format!("https://nodejs.org/download/release/{VERSION}/node-{VERSION}");
    for (name, value) in [
        ("name", "node".to_string()),
        ("lts", "Krypton".to_string()),
        ("sourceUrl", format!("{base}.tar.gz")),
        ("headersUrl", format!("{base}-headers.tar.gz")),
    ] {
        set_string(rt, release, name, &value);
    }
    set_readonly(rt, process, "release", release.into());
    crate::bindings::process_methods::add_raw_debug(rt, process);
    let environment = crate::bindings::process_env::new(rt);
    set(rt, process, "env", environment);
}

/// Cannot be assigned to but redefined, as most of what Node puts there.
fn set_readonly(rt: &mut Runtime, target: Object, name: &str, value: Value) {
    let key = rt.key(name);
    rt.put_own(target, key, value, attr::ENUMERABLE | attr::CONFIGURABLE);
}

pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        "powerpc64" => "ppc64",
        other => other,
    }
}
pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

/// `patchProcessObject`: what belongs to this run.
pub fn patch(rt: &mut Runtime, args: &Args) -> Result {
    let Some(process) = args.get(0).as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let environment = env(rt);
    let options: &Options = &environment.options;
    let title: opon_vm::function::NativeFn = |rt, _| {
        let title = crate::bindings::process_methods::title();
        Ok(rt.string_value(&title))
    };
    let set_title: opon_vm::function::NativeFn = |rt, args| {
        let title = crate::support::string_arg(rt, args, 0)?;
        crate::bindings::process_methods::set_title(&title);
        Ok(Value::UNDEFINED)
    };
    let key = rt.key("title");
    let get = rt.new_native_function(key, 0, title, 0);
    let set_function = rt.new_native_function(key, 1, set_title, 0);
    let descriptor = Descriptor {
        get: Some(get.into()),
        set: Some(set_function.into()),
        enumerable: Some(true),
        configurable: Some(true),
        ..Default::default()
    };
    rt.define_or_throw(process, key, &descriptor)?;
    let mut argv = vec![options.program.clone()];
    argv.extend(options.args.iter().cloned());
    for (name, list) in [("argv", argv), ("execArgv", options.exec_args.clone())] {
        let array = rt.new_array();
        for item in list {
            let item = rt.string_value(&item);
            crate::support::push(rt, array, item);
        }
        set(rt, process, name, array.into());
    }
    let pid = Value::from(std::process::id());
    set_readonly(rt, process, "pid", pid);
    // SAFETY: takes nothing and cannot fail.
    let parent: opon_vm::function::NativeFn = |_, _| Ok(unsafe { libc::getppid() }.into());
    let key = rt.key("ppid");
    let get = rt.new_native_function(key, 0, parent, 0);
    let descriptor = Descriptor {
        get: Some(get.into()),
        set: Some(Value::UNDEFINED),
        enumerable: Some(true),
        configurable: Some(true),
        ..Default::default()
    };
    rt.define_or_throw(process, key, &descriptor)?;
    set_string(rt, process, "execPath", &exec_path());
    set_number(rt, process, "debugPort", 9229.0);
    Ok(Value::UNDEFINED)
}
