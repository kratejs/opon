//! Parses every test262 test and compares acceptance with its frontmatter.
//!
//!     TEST262_DIR=~/test262 cargo test --profile dev-opt -p opon-syntax --test test262 -- --nocapture
//!
//! `TEST262_FILTER` limits the run to paths that contain it.

use opon_syntax::ast::SourceKind;
use opon_syntax::names::Names;
use opon_syntax::{ParseOptions, parse_wtf8};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Totals {
    files: usize,
    runs: usize,
    rejected: usize,
    /// Expected errors that only a regular expression compiler can find.
    regexp: Vec<String>,
    mismatches: Vec<String>,
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|e| e == "js")
            && !path.to_string_lossy().contains("_FIXTURE")
        {
            files.push(path);
        }
    }
}

/// The words of `flags: [a, b]`, or of the same list written with dashes.
fn flags(meta: &str) -> Vec<&str> {
    let Some((_, rest)) = meta.split_once("\nflags:") else {
        return Vec::new();
    };
    if let Some((list, _)) = rest
        .trim_start()
        .strip_prefix('[')
        .and_then(|r| r.split_once(']'))
    {
        return list.split(',').map(str::trim).collect();
    }
    rest.lines()
        .skip(1)
        .map_while(|line| line.trim_start().strip_prefix("- "))
        .map(str::trim)
        .collect()
}

fn expects_parse_error(meta: &str) -> bool {
    meta.split_once("\nnegative:").is_some_and(|(_, rest)| {
        rest.lines()
            .skip(1)
            .take_while(|line| line.starts_with([' ', '\t']))
            .any(|line| line.trim() == "phase: parse")
    })
}

fn run_file(path: &Path, name: &str, totals: &mut Totals) {
    let source = std::fs::read(path).unwrap();
    let text = String::from_utf8_lossy(&source)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let meta = text
        .split_once("/*---")
        .and_then(|(_, rest)| rest.split_once("---*/"))
        .map_or("", |(meta, _)| meta);
    let flags = flags(meta);
    let has = |flag| flags.contains(&flag);
    let negative = expects_parse_error(meta);
    totals.files += 1;
    let runs: &[(&str, SourceKind, bool)] = if has("module") {
        &[("module", SourceKind::Module, false)]
    } else if has("raw") || has("noStrict") {
        &[("sloppy", SourceKind::Script, false)]
    } else if has("onlyStrict") {
        &[("strict", SourceKind::Script, true)]
    } else {
        &[
            ("sloppy", SourceKind::Script, false),
            ("strict", SourceKind::Script, true),
        ]
    };
    for &(mode, kind, strict) in runs {
        let mut code = Vec::new();
        if strict {
            code.extend_from_slice(b"\"use strict\";\n");
        }
        code.extend_from_slice(&source);
        let options = ParseOptions {
            kind,
            ..ParseOptions::default()
        };
        totals.runs += 1;
        match parse_wtf8(&code, &mut Names::new(), &options) {
            Ok(_) if !negative => {}
            Err(_) if negative => totals.rejected += 1,
            Ok(program) if !program.regexps.is_empty() => {
                totals.regexp.push(format!("{name} ({mode})"));
            }
            Ok(_) => totals.mismatches.push(format!("{name} ({mode}): accepted")),
            Err(e) => {
                let at = e.position(&code);
                totals.mismatches.push(format!(
                    "{name} ({mode}): {}:{}: {}",
                    at.line, at.column, e.message
                ));
            }
        }
    }
}

#[test]
fn test262_parses() {
    let Some(root) = std::env::var_os("TEST262_DIR").map(PathBuf::from) else {
        eprintln!("TEST262_DIR is not set; skipping");
        return;
    };
    let root = root.join("test");
    let filter = std::env::var("TEST262_FILTER").unwrap_or_default();
    let mut files = Vec::new();
    collect(&root, &mut files);
    let next = AtomicUsize::new(0);
    let all = Mutex::new(Totals::default());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut totals = Totals::default();
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = path.strip_prefix(&root).unwrap().to_string_lossy();
                    if name.contains(&filter) {
                        run_file(path, &name, &mut totals);
                    }
                }
                let mut all = all.lock().unwrap();
                all.files += totals.files;
                all.runs += totals.runs;
                all.rejected += totals.rejected;
                all.regexp.append(&mut totals.regexp);
                all.mismatches.append(&mut totals.mismatches);
            });
        }
    });
    let mut totals = all.into_inner().unwrap();
    totals.mismatches.sort();
    totals.regexp.sort();
    if std::env::var_os("TEST262_LIST_REGEXP").is_some() {
        for line in &totals.regexp {
            println!("regexp: {line}");
        }
    }
    for line in &totals.mismatches {
        println!("{line}");
    }
    println!(
        "{} files, {} runs, {} rejected as expected, {} left to the regexp crate, {} mismatches",
        totals.files,
        totals.runs,
        totals.rejected,
        totals.regexp.len(),
        totals.mismatches.len()
    );
    assert!(totals.mismatches.is_empty());
}
