//! `--run`: a script of the nearest `package.json`, started without any of
//! JavaScript.

use crate::options::Options;
use opon_std::package::Json;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;

pub fn run(options: &Options) -> i32 {
    let name = options.text("--run");
    let start = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let Some((directory, text)) = start.ancestors().find_map(|d| {
        Some((
            d.to_path_buf(),
            std::fs::read_to_string(d.join("package.json")).ok()?,
        ))
    }) else {
        eprintln!("Can't find package.json for directory {}", start.display());
        return 1;
    };
    let file = directory.join("package.json");
    let Some(package) = Json::parse(&text) else {
        eprintln!("Can't parse {}", file.display());
        return 1;
    };
    let Some(scripts) = package.get("scripts") else {
        eprintln!("Can't find \"scripts\" field in {}", file.display());
        return 1;
    };
    let Some(command) = scripts.get(&name).and_then(Json::as_str) else {
        eprintln!(
            "Missing script: \"{name}\" for {}\n\nAvailable scripts are:",
            file.display()
        );
        for (name, value) in scripts.entries() {
            eprintln!("  {name}: {}", value.as_str().unwrap_or(""));
        }
        return 1;
    };
    let mut line = command.to_string();
    for arg in &options.args {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    // The binaries of packages come first.
    let mut path: Vec<PathBuf> = start
        .ancestors()
        .take_while(|d| d.starts_with(&directory))
        .chain(directory.ancestors().skip(1))
        .map(|d| d.join("node_modules/.bin"))
        .collect();
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut shell = std::process::Command::new("/bin/sh");
    shell
        .args(["-c", &line])
        .current_dir(&directory)
        .env("NODE_RUN_SCRIPT_NAME", &name)
        .env("NODE_RUN_PACKAGE_JSON_PATH", &file);
    if let Ok(path) = std::env::join_paths(path) {
        shell.env("PATH", path);
    }
    let error = shell.exec();
    eprintln!("cannot run /bin/sh: {error}");
    1
}

/// An argument as one word of the shell.
fn quote(text: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-./=:,@%+".contains(c);
    if !text.is_empty() && text.chars().all(is_plain) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}
