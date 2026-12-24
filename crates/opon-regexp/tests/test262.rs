//! Checks this crate against the parts of test262 that need no JavaScript
//! engine: generated property and set tests, and negative syntax tests.
//! `examples/test262_node.rs` covers the behavioural tests.
//!
//! The suite is looked for in `$OPON_TEST262`, then `~/wt/opon-scratch/test262`
//! and `test262` in the workspace; without it these tests do nothing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use opon_regexp::unicode::push_code_point;
use opon_regexp::{Flags, Limits, Regex, RegexError, Scratch, compile};

fn suite() -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let candidates = [
        std::env::var("OPON_TEST262").unwrap_or_default(),
        format!("{home}/wt/opon-scratch/test262"),
        format!("{}/../../test262", env!("CARGO_MANIFEST_DIR")),
    ];
    let found = candidates
        .iter()
        .map(|c| Path::new(c).join("test"))
        .find(|p| p.is_dir());
    if found.is_none() {
        eprintln!("test262 not found, nothing checked");
    }
    found
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else if path.extension().is_some_and(|e| e == "js") {
            out.push(path);
        }
    }
}

/// Runs `f` on every file, on all cores; `f` returns the number of checks or
/// what is wrong.
fn check_all(dirs: &[&str], f: impl Fn(&str) -> Result<usize, String> + Sync) {
    let Some(root) = suite() else { return };
    let mut all = Vec::new();
    dirs.iter().for_each(|d| files(&root.join(d), &mut all));
    let (next, checks) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let failures = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(6)
        {
            scope.spawn(|| {
                while let Some(path) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    match f(&std::fs::read_to_string(path).unwrap()) {
                        Ok(n) => _ = checks.fetch_add(n, Ordering::Relaxed),
                        Err(e) => failures
                            .lock()
                            .unwrap()
                            .push(format!("{}: {e}", path.display())),
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    println!(
        "{} files, {} checks, {} failures",
        all.len(),
        checks.into_inner(),
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The code after the front matter.
fn code(source: &str) -> &str {
    source.split_once("---*/").expect("front matter").1
}

/// Splits a regular expression literal at the start of `text`.
fn literal(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix('/')?;
    let (mut escaped, mut in_class) = (false, false);
    for (i, c) in body.char_indices() {
        match c {
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => return None,
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => {
                let rest = &body[i + 1..];
                let end = rest.find(|c: char| !c.is_alphanumeric() && !"$_\\{}".contains(c));
                return Some((&body[..i], &rest[..end.unwrap_or(rest.len())]));
            }
            _ => {}
        }
    }
    None
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn regex(pattern: &str, flags: &str) -> Result<Regex, RegexError> {
    compile(
        &units(pattern),
        Flags::parse(&units(flags)).expect("valid flags"),
    )
}

fn matches(re: &Regex, input: &[u16]) -> bool {
    let mut scratch = Scratch::new();
    let found = re.exec(input, 0, &mut scratch, &mut Limits::default());
    found.expect("no limit is reached").is_some()
}

/// The value of what is between the quotes of a string literal.
fn unescape(s: &str) -> Vec<u16> {
    let mut out = Vec::new();
    let mut push = |c: u32| push_code_point(&mut out, c);
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c != '\\' {
            push(c.into());
            continue;
        }
        let kind = rest.chars().next().expect("an escape");
        rest = &rest[kind.len_utf8()..];
        let digits = match kind {
            'x' => 2,
            'u' if rest.starts_with('{') => {
                let (digits, after) = rest[1..].split_once('}').expect("closed");
                push(u32::from_str_radix(digits, 16).expect("hex"));
                rest = after;
                continue;
            }
            'u' => 4,
            _ => {
                push(kind.into());
                continue;
            }
        };
        push(u32::from_str_radix(&rest[..digits], 16).expect("hex"));
        rest = &rest[digits..];
    }
    out
}

/// The part of `text` between two markers.
fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &text[text.find(start)? + start.len()..];
    Some(&rest[..rest.find(end)?])
}

/// `buildString` of the harness, applied to the declaration of `name`.
fn build_string(source: &str, name: &str) -> Option<Vec<u16>> {
    let args = between(source, &format!("const {name} = buildString({{"), "});")?;
    let numbers = |s: &str| -> Vec<u32> {
        let hex = |n: &str| u32::from_str_radix(n.strip_prefix("0x")?, 16).ok();
        s.split([',', '[', ']'])
            .filter_map(|n| hex(n.trim()))
            .collect()
    };
    let (lone, ranges) = args.split_once("ranges:")?;
    let mut out = Vec::new();
    numbers(lone)
        .into_iter()
        .for_each(|c| push_code_point(&mut out, c));
    for r in numbers(ranges).chunks(2) {
        (r[0]..=r[1]).for_each(|c| push_code_point(&mut out, c));
    }
    Some(out)
}

/// Runs a `testPropertyOfStrings` or `testExtendedCharacterClass` call.
fn check_strings(source: &str) -> Result<usize, String> {
    let at = source.find("regExp: ").ok_or("no regExp")? + "regExp: ".len();
    let (pattern, flags) = literal(&source[at..]).ok_or("no literal")?;
    let re = regex(pattern, flags).map_err(|e| e.message)?;
    let mut checks = 0;
    for (name, want) in [("matchStrings: [", true), ("nonMatchStrings: [", false)] {
        let Some(list) = between(source, &format!("\n  {name}"), "],\n") else {
            continue;
        };
        let strings: Vec<Vec<u16>> = list
            .lines()
            .filter_map(|l| {
                l.trim()
                    .trim_end_matches(',')
                    .strip_prefix('"')?
                    .strip_suffix('"')
            })
            .map(unescape)
            .collect();
        checks += strings.len();
        // As in the harness: strings count one by one only if together they
        // give the wrong answer.
        if matches(&re, &strings.concat()) == want {
            continue;
        }
        if let Some(s) = strings.iter().find(|s| matches(&re, s) != want) {
            let s = String::from_utf16_lossy(s);
            return Err(format!("/{pattern}/{flags} on {s:?} should give {want}"));
        }
    }
    if checks == 0 {
        Err("nothing checked".into())
    } else {
        Ok(checks)
    }
}

#[test]
fn property_escapes() {
    check_all(&["built-ins/RegExp/property-escapes/generated"], |source| {
        let version = opon_regexp::unicode::VERSION;
        assert!(
            source.contains(&format!("Unicode v{version}")),
            "another Unicode version"
        );
        if source.contains("negative:") {
            return check_syntax_error(source);
        }
        if source.contains("testPropertyOfStrings(") {
            return check_strings(source);
        }
        let mut checks = 0;
        for call in source.split("\ntestPropertyEscapes(\n  ").skip(1) {
            let (pattern, flags) = literal(call).ok_or("no literal")?;
            let name = call
                .lines()
                .nth(1)
                .unwrap_or_default()
                .trim()
                .trim_end_matches(',');
            let input = build_string(source, name).ok_or("no such string")?;
            let re = regex(pattern, flags).map_err(|e| e.message)?;
            if !matches(&re, &input) {
                return Err(format!("/{pattern}/{flags} does not match {name}"));
            }
            checks += 1;
        }
        if checks == 0 {
            Err("nothing checked".into())
        } else {
            Ok(checks)
        }
    });
}

#[test]
fn unicode_sets() {
    check_all(&["built-ins/RegExp/unicodeSets/generated"], check_strings);
}

fn check_syntax_error(source: &str) -> Result<usize, String> {
    let mut code = code(source)
        .split_once("$DONOTEVALUATE();")
        .ok_or("no marker")?
        .1;
    // Skip comments up to the literal.
    loop {
        // A few tests are about what is no literal at all.
        let Some(at) = code.find('/') else {
            return Ok(0);
        };
        code = &code[at..];
        if code.starts_with("//") {
            code = &code[code.find('\n').unwrap_or(code.len())..];
        } else if code.starts_with("/*") {
            code = &code[code.find("*/").ok_or("open comment")? + 2..];
        } else {
            break;
        }
    }
    // Without a closing slash on the line it is an error of the lexer.
    let Some((pattern, flags)) = literal(code) else {
        return Ok(0);
    };
    let after = &code[pattern.len() + flags.len() + 2..];
    if after.starts_with('/') && !after.starts_with("/*") {
        // The literal is fine, but `/a//.source` as a whole is not.
        return Ok(0);
    }
    let Some(flags) = Flags::parse(&units(flags)) else {
        return Ok(1);
    };
    match compile(&units(pattern), flags) {
        Ok(_) => Err(format!("/{pattern}/ should be a syntax error")),
        Err(_) => Ok(1),
    }
}

#[test]
fn syntax_errors() {
    let dirs = [
        "language/literals/regexp",
        "annexB/language/literals/regexp",
        "annexB/built-ins/RegExp",
        "built-ins/RegExp",
    ];
    check_all(&dirs, |source| {
        if source.contains("\nnegative:") && source.contains("SyntaxError") {
            check_syntax_error(source)
        } else {
            Ok(0)
        }
    });
}
