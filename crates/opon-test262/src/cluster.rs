//! Grouping failures that probably have the same cause.
//!
//! Every message has two keys. The fine one drops what varies from test to
//! test but keeps names, as in `ReferenceError: Temporal is not defined`. If
//! too few tests share it, the coarse one is used, which drops names as well.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

use crate::engine::Status;
use crate::run::Run;

/// Fewer tests than this do not make a cluster of their own.
const MIN_FINE: usize = 3;
const EXAMPLES: usize = 3;

pub struct Cluster<'a> {
    pub key: String,
    pub status: Status,
    pub runs: Vec<&'a Run<'a>>,
    /// Distinct test files.
    pub tests: usize,
}

/// The clusters of all failures, the largest first.
pub fn clusters<'a>(runs: &'a [Run<'a>]) -> Vec<Cluster<'a>> {
    let mut fine: BTreeMap<(Status, String), Vec<&Run>> = BTreeMap::new();
    for run in runs.iter().filter(|run| !run.passed()) {
        let key = fine_key(run);
        fine.entry((run.verdict.status, key)).or_default().push(run);
    }
    let mut merged: BTreeMap<(Status, String), Vec<&Run>> = BTreeMap::new();
    for ((status, key), runs) in fine {
        let key = if count_tests(&runs) < MIN_FINE {
            coarse_key(&key)
        } else {
            key
        };
        merged.entry((status, key)).or_default().extend(runs);
    }
    let mut clusters: Vec<Cluster> = merged
        .into_iter()
        .map(|((status, key), runs)| Cluster {
            key,
            status,
            tests: count_tests(&runs),
            runs,
        })
        .collect();
    clusters.sort_by_key(|c| std::cmp::Reverse((c.tests, c.runs.len())));
    clusters
}

fn count_tests(runs: &[&Run]) -> usize {
    let paths: HashSet<&str> = runs.iter().map(|run| run.test.path.as_str()).collect();
    paths.len()
}

/// Describes the largest `limit` clusters.
pub fn render(runs: &[Run], limit: usize) -> String {
    let clusters = clusters(runs);
    let mut out = String::new();
    let total: usize = clusters.iter().map(|c| c.tests).sum();
    let _ = writeln!(out, "{} failure clusters", clusters.len());
    let mut covered = 0;
    for (i, cluster) in clusters.iter().take(limit).enumerate() {
        covered += cluster.tests;
        let class = match cluster.status {
            Status::Fail => String::new(),
            other => format!("[{}] ", other.name()),
        };
        let _ = writeln!(
            out,
            "\n{:>3}. {} tests ({} runs)  {class}{}",
            i + 1,
            cluster.tests,
            cluster.runs.len(),
            cluster.key
        );
        let dirs = main_dirs(&cluster.runs);
        let shown: Vec<String> = dirs
            .iter()
            .take(4)
            .map(|(dir, runs)| format!("{dir} ({})", count_tests(runs)))
            .collect();
        let more = match dirs.len().saturating_sub(4) {
            0 => String::new(),
            n => format!(", {n} more"),
        };
        let _ = writeln!(out, "     in   {}{more}", shown.join(", "));
        let features = common_features(&cluster.runs);
        if !features.is_empty() {
            let _ = writeln!(out, "     uses {}", features.join(", "));
        }
        for run in examples(&cluster.runs, &dirs) {
            let _ = writeln!(out, "     e.g. {} ({})", run.test.path, run.mode.name());
            let message = first_line(&run.verdict.message, 200);
            if message != cluster.key {
                let _ = writeln!(out, "          {message}");
            }
        }
    }
    if clusters.len() > limit {
        let _ = writeln!(
            out,
            "\n{} smaller clusters with {} tests not shown (--cluster-limit)",
            clusters.len() - limit,
            total - covered
        );
    }
    out.push_str(&failing_features(runs));
    out
}

/// Features most of whose tests fail: probably missing altogether.
fn failing_features(runs: &[Run]) -> String {
    let mut counts: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for run in runs {
        for feature in run.features() {
            let (failed, total) = counts.entry(feature).or_default();
            *failed += usize::from(!run.passed());
            *total += 1;
        }
    }
    let mut rows: Vec<_> = counts
        .into_iter()
        .filter(|(_, (failed, total))| failed * 2 >= *total)
        .collect();
    rows.sort_by_key(|(_, (failed, _))| std::cmp::Reverse(*failed));
    let mut out = String::new();
    if !rows.is_empty() {
        out.push_str("\nFeatures with at least half of their runs failing\n");
        for (feature, (failed, total)) in rows.iter().take(25) {
            let _ = writeln!(out, "{failed:>7} of {total:<6} {feature}");
        }
    }
    out
}

/// Groups by directory, as deep as three directories still cover most runs.
fn main_dirs<'a>(runs: &[&'a Run<'a>]) -> Vec<(String, Vec<&'a Run<'a>>)> {
    let group = |depth: usize| {
        let mut dirs: HashMap<String, Vec<&Run>> = HashMap::new();
        for run in runs {
            dirs.entry(directory(&run.test.path, depth))
                .or_default()
                .push(run);
        }
        let mut dirs: Vec<_> = dirs.into_iter().collect();
        dirs.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        dirs
    };
    for depth in (3..=5).rev() {
        let dirs = group(depth);
        let covered: usize = dirs.iter().take(3).map(|(_, runs)| runs.len()).sum();
        if covered * 10 >= runs.len() * 7 {
            return dirs;
        }
    }
    group(2)
}

/// The first `depth` directories of a test's path.
pub fn directory(path: &str, depth: usize) -> String {
    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let parts: Vec<&str> = dir.split('/').take(depth).collect();
    parts.join("/")
}

/// Features that nearly all tests of a cluster have.
fn common_features(runs: &[&Run]) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for run in runs {
        for feature in run.features() {
            *counts.entry(feature).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .filter(|(_, count)| *count * 10 >= runs.len() * 9)
        .map(|(feature, _)| feature.to_owned())
        .collect()
}

/// A few runs from different directories, preferring simple-looking names.
fn examples<'a>(runs: &[&'a Run<'a>], dirs: &[(String, Vec<&'a Run<'a>>)]) -> Vec<&'a Run<'a>> {
    let simplest = |runs: &[&'a Run<'a>], taken: &[&Run]| {
        runs.iter()
            .filter(|run| !taken.iter().any(|t| t.test.path == run.test.path))
            .min_by_key(|run| (run.test.path.len(), run.mode))
            .copied()
    };
    let mut chosen: Vec<&Run> = Vec::new();
    for (_, runs) in dirs.iter().take(EXAMPLES) {
        chosen.extend(simplest(runs, &chosen));
    }
    while chosen.len() < EXAMPLES {
        match simplest(runs, &chosen) {
            Some(run) => chosen.push(run),
            None => break,
        }
    }
    chosen
}

pub fn first_line(message: &str, max: usize) -> String {
    let line = message.lines().next().unwrap_or("").trim();
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

fn fine_key(run: &Run) -> String {
    let message = first_line(&run.verdict.message, 400);
    match run.verdict.status {
        Status::Timeout | Status::Memory => match run.verdict.status {
            Status::Timeout => "time limit exceeded".to_owned(),
            _ => "memory limit exceeded".to_owned(),
        },
        _ => normalise(&message),
    }
}

/// Drops the details of one test from a failure message.
fn normalise(message: &str) -> String {
    const GARBAGE: &str = "stdout does not hold a frame";
    if let Some((before, _)) = message.split_once(GARBAGE) {
        return format!("{before}{GARBAGE}");
    }
    // `$DONE` reports the name twice.
    let message = &message.replace("Test262Error: Test262Error: ", "Test262Error: ");
    if let Some((before, assertion)) = message.split_once("Test262Error: ") {
        // Added by harness/testTypedArray.js.
        let assertion = assertion.split(" (Testing with ").next().unwrap_or("");
        let assertion = normalise_assertion(assertion);
        return format!("{before}Test262Error: {assertion}");
    }
    replace_literals(message, true)
}

/// Recognises the messages of `harness/assert.js`, which follow or precede a
/// description that differs in every test.
fn normalise_assertion(message: &str) -> String {
    if let Some(at) = message.rfind("Expected SameValue(«") {
        let rest = &message[at + "Expected SameValue(«".len()..];
        if let Some((actual, rest)) = rest.split_once("», «")
            && let Some((expected, end)) = rest.rsplit_once("») to be ")
        {
            let (actual, expected) = (value_class(actual), value_class(expected));
            return format!("Expected SameValue(«{actual}», «{expected}») to be {end}");
        }
    }
    if let Some(at) = message.rfind("Expected a ") {
        let tail = &message[at..];
        if tail.contains(" but ") {
            return tail.to_owned();
        }
    }
    if message.contains("should have the same contents") {
        return "Actual […] and expected […] should have the same contents".to_owned();
    }
    replace_literals(message, false)
}

/// Keeps the values that tell something by themselves, and the type of others.
fn value_class(value: &str) -> &str {
    const TELLING: [&str; 13] = [
        "undefined",
        "null",
        "true",
        "false",
        "NaN",
        "-0",
        "\"\"",
        "\"undefined\"",
        "\"object\"",
        "\"function\"",
        "\"number\"",
        "\"string\"",
        "\"symbol\"",
    ];
    let digits = value.trim_start_matches('-').trim_end_matches('n');
    if TELLING.contains(&value) || value.starts_with("[object ") {
        value
    } else if value.starts_with('"') {
        "string"
    } else if digits.parse::<f64>().is_ok() {
        if value.ends_with('n') {
            "bigint"
        } else {
            "number"
        }
    } else if value.starts_with("function") || value.starts_with("class") || value.contains("=>") {
        "function"
    } else {
        "…"
    }
}

/// Replaces numbers but exit codes by `N`, and quoted text by `…` unless `keep_names` is set
/// and it is a name. Names of Rust source files keep their line numbers.
fn replace_literals(message: &str, keep_names: bool) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    let mut previous = ' ';
    while let Some(c) = rest.chars().next() {
        let in_word = previous.is_alphanumeric() || matches!(previous, '_' | '$');
        let mut len = c.len_utf8();
        if !in_word && let Some(close) = closing_quote(c) {
            if let Some(end) = rest[len..].find(close) {
                let inner = &rest[len..len + end];
                out.push(c);
                out.push_str(if keep_names && is_name(inner) {
                    inner
                } else {
                    "…"
                });
                out.push(close);
                len += end + close.len_utf8();
            } else {
                out.push(c);
            }
            previous = close;
        } else if !in_word && c.is_ascii_digit() {
            len = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.')
                .count();
            if rest[..len].ends_with('.') {
                len -= 1;
            }
            out.push_str(if out.ends_with("exit code ") {
                &rest[..len]
            } else {
                "N"
            });
            previous = 'N';
        } else {
            let word = &rest[..rest.find(' ').unwrap_or(rest.len())];
            if !in_word && word.contains(".rs:") {
                len = word.len();
            }
            out.push_str(&rest[..len]);
            previous = rest[..len].chars().next_back().unwrap_or(' ');
        }
        rest = &rest[len..];
    }
    out
}

fn closing_quote(open: char) -> Option<char> {
    match open {
        '"' | '\'' | '`' => Some(open),
        '«' => Some('»'),
        '“' => Some('”'),
        '‘' => Some('’'),
        _ => None,
    }
}

fn is_name(text: &str) -> bool {
    text.len() <= 40
        && text.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '_' | '$' | '%' | '#'))
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_$.%#".contains(&b))
}

fn coarse_key(fine: &str) -> String {
    if let Some((before, assertion)) = fine.split_once("Test262Error: ") {
        let assertion = if assertion.starts_with("Expected SameValue(") {
            let end = assertion.rsplit(' ').next().unwrap_or("");
            format!("Expected SameValue(«…», «…») to be {end}")
        } else if assertion.starts_with("Expected a ") || assertion.starts_with("Actual […]") {
            assertion.to_owned()
        } else {
            "(a message of the test's own)".to_owned()
        };
        return format!("{before}Test262Error: {assertion}");
    }
    let text = replace_literals(fine, false);
    // "TypeError: a.b is not a function"
    for predicate in [
        " is not defined",
        " is not a function",
        " is not a constructor",
        " is not iterable",
        " is not an object",
    ] {
        if let Some((subject, rest)) = text.split_once(predicate) {
            let prefix = subject.find(": ").map_or("", |at| &subject[..at + 2]);
            return format!("{prefix}…{predicate}{rest}");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Verdict;
    use crate::suite::{Mode, Test};
    use std::time::Duration;

    #[test]
    fn assertions() {
        for (message, key) in [
            (
                "Test262Error: The value of x is 1 Expected SameValue(«2», «\"abc\"») to be true",
                "Test262Error: Expected SameValue(«number», «string») to be true",
            ),
            (
                "Test262Error: Expected SameValue(«undefined», «function () { return 1; }») to be true",
                "Test262Error: Expected SameValue(«undefined», «function») to be true",
            ),
            (
                "Test262Error: f(1) Expected a TypeError to be thrown but no exception was thrown at all",
                "Test262Error: Expected a TypeError to be thrown but no exception was thrown at all",
            ),
            (
                "Test262Error: Actual [1, 2] and expected [2] should have the same contents. order",
                "Test262Error: Actual […] and expected […] should have the same contents",
            ),
            (
                "Test262Error: obj['foo'] descriptor should not be enumerable",
                "Test262Error: obj['…'] descriptor should not be enumerable",
            ),
            (
                "Test262Error: #1.2: x === 5. Actual: 7",
                "Test262Error: #N: x === N. Actual: N",
            ),
        ] {
            assert_eq!(normalise(message), key);
        }
    }

    #[test]
    fn engine_messages() {
        for (message, key) in [
            (
                "ReferenceError: Temporal is not defined",
                "ReferenceError: Temporal is not defined",
            ),
            (
                "(parse) SyntaxError: expected ')' but got 'x y' at 12:3",
                "(parse) SyntaxError: expected '…' but got '…' at N:N",
            ),
            (
                "TypeError: Int8Array has no property 'at', isn't it",
                "TypeError: Int8Array has no property 'at', isn't it",
            ),
            ("exit code 3: 4", "exit code 3: N"),
            (
                "SIGABRT: panicked at crates/a/src/b.rs:10:5: index 7 of 3",
                "SIGABRT: panicked at crates/a/src/b.rs:10:5: index N of N",
            ),
        ] {
            assert_eq!(normalise(message), key);
        }
    }

    #[test]
    fn coarse() {
        for (fine, coarse) in [
            (
                "TypeError: a.b is not a function",
                "TypeError: … is not a function",
            ),
            (
                "(parse) SyntaxError: bad 'let'",
                "(parse) SyntaxError: bad '…'",
            ),
            (
                "Test262Error: whatever",
                "Test262Error: (a message of the test's own)",
            ),
        ] {
            assert_eq!(coarse_key(fine), coarse);
        }
    }

    #[test]
    fn grouping() {
        let failures = [
            ("a/b/1.js", "ReferenceError: Foo is not defined"),
            ("a/b/2.js", "ReferenceError: Foo is not defined"),
            ("a/c/3.js", "ReferenceError: Foo is not defined"),
            ("a/c/4.js", "ReferenceError: x is not defined"),
            ("a/c/5.js", "ReferenceError: y is not defined"),
            ("a/c/6.js", ""),
        ];
        let tests: Vec<Test> = failures
            .iter()
            .map(|(path, _)| Test {
                path: (*path).to_owned(),
                meta: Ok(Default::default()),
            })
            .collect();
        let runs: Vec<Run> = tests
            .iter()
            .zip(&failures)
            .map(|(test, (_, message))| Run {
                test,
                mode: Mode::Sloppy,
                verdict: Verdict::new(
                    if message.is_empty() {
                        Status::Pass
                    } else {
                        Status::Fail
                    },
                    *message,
                ),
                time: Duration::ZERO,
            })
            .collect();
        let found: Vec<_> = clusters(&runs)
            .into_iter()
            .map(|c| (c.key, c.tests))
            .collect();
        assert_eq!(
            found,
            [
                ("ReferenceError: Foo is not defined".to_owned(), 3),
                ("ReferenceError: … is not defined".to_owned(), 2),
            ]
        );
        assert!(render(&runs, 1).contains("1 smaller clusters with 2 tests"));
    }
}
