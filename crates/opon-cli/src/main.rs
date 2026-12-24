//! The `opon` command.

// See `entry`. A test build has a `main` of its own.
#![cfg_attr(all(target_os = "linux", target_env = "gnu", not(test)), no_main)]

mod agents;
mod args;
mod compile;
#[cfg(all(target_os = "linux", target_env = "gnu", not(test)))]
mod entry;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod libm;
mod memory;
mod repl;
mod run;
mod test262;

#[global_allocator]
static ALLOCATOR: memory::Tracing = memory::Tracing;

#[cfg(not(all(target_os = "linux", target_env = "gnu", not(test))))]
fn main() {
    start();
}

fn start() {
    let mut arguments = std::env::args_os();
    if arguments.nth(1).is_some_and(|a| a == "--test262-worker") {
        return test262::run();
    }
    // As C programs: `opon x.js | head` ends quietly.
    // SAFETY: nothing else runs yet.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let command_line: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // The Node.js runtime is not finished, so for now it has to be asked for.
    // Later it becomes what a plain command line gets.
    let mode = std::env::args_os()
        .nth(1)
        .and_then(|a| a.into_string().ok())
        .unwrap_or_default();
    // An executable that `--node --compile` or `postject` put a program into.
    let is_sea = opon_node::sea::is_sea();
    // A link called `node` stands in for Node, as for package managers.
    let is_link = std::env::args_os()
        .next()
        .is_some_and(|name| opon_node::process::is_called_node(&name));
    let is_mode = !is_sea && matches!(mode.as_str(), "--node" | "--qjs");
    let is_node = is_sea || mode == "--node" || is_link && mode != "--qjs";
    let command_line: Vec<String> = command_line
        .into_iter()
        .enumerate()
        .filter(|(i, _)| *i != 1 || !is_mode)
        .map(|(_, a)| a)
        .collect();
    if is_node && compile::embedded_program().is_none() {
        std::process::exit(node(command_line));
    }
    let options = match compile::embedded_program() {
        Some(program) => args::Options::for_standalone(program, command_line),
        None => args::parse(command_line),
    };
    std::process::exit(run::start(options));
}

/// Runs a command line as Node does.
fn node(args: Vec<String>) -> i32 {
    let jit = std::env::var_os("OPON_NO_JIT").is_none();
    let new_runtime = move || {
        let mut rt = opon_vm::Runtime::new();
        if jit {
            opon_jit::install(&mut rt);
        }
        rt
    };
    opon_node::main(opon_node::Command {
        args,
        new_runtime: std::sync::Arc::new(new_runtime),
    })
}
