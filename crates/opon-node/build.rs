//! Compiles Node's JavaScript library to bytecode.
//!
//! The library is `vendor/`, as Node ships it, changed by `patches/`, plus the
//! files in `js/`, which replace or add to it. The result is one file:
//!
//! - every module's bytecode, readable where it lies in the executable, and
//! - every module's text, compressed: it is needed only for stack traces and
//!   `Function.prototype.toString`.
//!
//! `index.rs` lists the modules, sorted by id.

use opon_bytecode::compile::{UnitKind, compile};
use opon_bytecode::serialize;
use opon_syntax::ast::SourceKind;
use opon_syntax::names::Names;
use opon_syntax::{ParseOptions, line_column, parse_wtf8};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    for input in [
        "vendor",
        "js",
        "patches",
        "node-version",
        "build.rs",
        "src/parameters.rs",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }

    let version = std::fs::read_to_string(root.join("node-version")).expect("there is a version");
    println!("cargo:rustc-env=NODE_VERSION={}", version.trim());

    let mut files = BTreeMap::new();
    collect(&root.join("vendor/lib"), "", &mut files);
    collect(&root.join("vendor/deps"), "internal/deps/", &mut files);
    collect(&root.join("js"), "", &mut files);
    let mut texts: BTreeMap<String, String> = files
        .into_iter()
        .map(|(id, path)| {
            (
                id,
                std::fs::read_to_string(path).expect("the library is UTF-8"),
            )
        })
        .collect();
    let mut patches: Vec<_> = std::fs::read_dir(root.join("patches"))
        .map(|d| d.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    patches.sort();
    for patch in patches
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "patch"))
    {
        apply(patch, &mut texts);
    }

    let modules: Vec<(String, String)> = texts.into_iter().collect();
    let compiled = compile_all(&modules);
    let (mut blob, mut index) = (Vec::new(), String::from("&[\n"));
    for ((id, _), (code, text)) in modules.iter().zip(&compiled) {
        let code_at = blob.len();
        blob.extend_from_slice(code);
        let text_at = blob.len();
        blob.extend_from_slice(text);
        let end = blob.len();
        writeln!(
            index,
            "    Builtin {{ id: {id:?}, code: ({code_at}, {text_at}), text: ({text_at}, {end}) }},"
        )
        .unwrap();
    }
    index.push_str("]\n");
    std::fs::write(out.join("library.bin"), blob).unwrap();
    std::fs::write(out.join("index.rs"), index).unwrap();
}

/// Finds modules. An id is the path without its extension.
fn collect(directory: &Path, prefix: &str, files: &mut BTreeMap<String, PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if path.is_dir() {
            collect(&path, &format!("{prefix}{name}/"), files);
        } else if let Some(name) = name.strip_suffix(".js") {
            files.insert(format!("{prefix}{name}"), path);
        }
    }
}

include!("src/parameters.rs");

type Compiled = (Vec<u8>, Vec<u8>);

fn compile_all(modules: &[(String, String)]) -> Vec<Compiled> {
    let next = AtomicUsize::new(0);
    let jobs = std::env::var("NUM_JOBS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let mut done: Vec<(usize, Compiled)> = std::thread::scope(|scope| {
        let worker = || {
            let mut done = Vec::new();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((id, text)) = modules.get(i) else {
                    return done;
                };
                done.push((i, compile_one(id, text)));
            }
        };
        let threads: Vec<_> = (0..jobs)
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(64 << 20)
                    .spawn_scoped(scope, worker)
                    .unwrap()
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("compiles"))
            .collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, compiled)| compiled).collect()
}

fn compile_one(id: &str, text: &str) -> Compiled {
    // The head stays on the first line, where positions leave it out: see
    // `Source::with_prefix`.
    let text = format!("(function ({}) {{{text}\n}})", parameters(id));
    let options = ParseOptions {
        kind: SourceKind::Script,
        ..ParseOptions::default()
    };
    let mut names = Names::new();
    let program = parse_wtf8(text.as_bytes(), &mut names, &options).unwrap_or_else(|error| {
        let at = line_column(text.as_bytes(), error.span.start);
        panic!("{id}.js:{}:{}: {}", at.line, at.column, error.message)
    });
    let unit = compile(&program, &mut names, UnitKind::Script)
        .unwrap_or_else(|error| panic!("{id}.js: {}", error.message));
    let options = serialize::Options {
        strip_source: true,
        strip_positions: false,
    };
    let code = serialize::write(&unit, &format!("node:{id}"), text.as_bytes(), &options);
    (
        code,
        miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 8),
    )
}

// ---------------------------------------------------------------------------
// Patches

/// Applies a unified diff whose paths are `a/<id>.js` and `b/<id>.js`. Every
/// line of context must fit exactly.
fn apply(patch: &Path, texts: &mut BTreeMap<String, String>) {
    let text = std::fs::read_to_string(patch).unwrap();
    let name = patch.file_name().unwrap().to_string_lossy();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(path) = line.strip_prefix("+++ b/") else {
            continue;
        };
        let id = path.trim_end().trim_end_matches(".js");
        let old = texts
            .get(id)
            .unwrap_or_else(|| panic!("{name}: there is no {id}.js"));
        let old: Vec<&str> = old.split('\n').collect();
        let (mut new, mut at) = (Vec::new(), 0);
        while let Some(header) = lines.next_if(|l| l.starts_with("@@ ")) {
            let start: usize = header[4..]
                .split([',', ' '])
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let start = start - 1;
            assert!(
                start >= at,
                "{name}: the parts for {id}.js are out of order"
            );
            new.extend_from_slice(&old[at..start]);
            at = start;
            while let Some(line) = lines.next_if(|l| {
                !l.starts_with("@@ ") && !l.starts_with("--- ") && !l.starts_with("diff ")
            }) {
                let (sign, rest) = line.split_at(line.len().min(1));
                match sign {
                    "+" => new.push(rest),
                    "\\" => {}
                    _ => {
                        let found = old.get(at).copied().unwrap_or("<end of file>");
                        assert!(
                            found == rest,
                            "{name}: {id}.js:{} is\n  {found}\nnot\n  {rest}",
                            at + 1
                        );
                        if sign != "-" {
                            new.push(rest);
                        }
                        at += 1;
                    }
                }
            }
        }
        new.extend_from_slice(&old[at..]);
        let new = new.join("\n");
        texts.insert(id.to_string(), new);
    }
}
