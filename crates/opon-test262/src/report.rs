//! Tables, saved results and comparisons.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::fs;
use std::io;
use std::path::Path;

use crate::cluster::directory;
use crate::engine::Status;
use crate::json;
use crate::run::Run;
use crate::suite::Mode;

/// Counts by status, e.g. `93120/100214 runs pass (92.92%): 7000 fail, 94 crash`.
pub fn totals(runs: &[Run]) -> String {
    let count = |status| runs.iter().filter(|r| r.verdict.status == status).count();
    let passed = count(Status::Pass);
    let rest: Vec<String> = Status::ALL[1..]
        .iter()
        .map(|&status| (status, count(status)))
        .filter(|(_, n)| *n > 0)
        .map(|(status, n)| format!("{n} {}", status.name()))
        .collect();
    let mut out = format!(
        "{passed}/{} runs pass ({})",
        runs.len(),
        percent(passed, runs.len())
    );
    if !rest.is_empty() {
        out.push_str(": ");
        out.push_str(&rest.join(", "));
    }
    out
}

/// Rounded down, so that only a perfect score reads 100%.
fn percent(part: usize, whole: usize) -> String {
    let hundredths = (part * 10_000).checked_div(whole).unwrap_or(0);
    format!("{}.{:02}%", hundredths / 100, hundredths % 100)
}

pub fn summary_table(runs: &[Run], depth: usize) -> String {
    let mut rows: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for run in runs {
        let (passed, total) = rows.entry(directory(&run.test.path, depth)).or_default();
        *passed += usize::from(run.passed());
        *total += 1;
    }
    let width = rows.keys().map(String::len).max().unwrap_or(0);
    let mut out = String::new();
    for (dir, (passed, total)) in rows {
        let percent = percent(passed, total);
        let _ = writeln!(out, "{dir:width$}  {passed:>6}/{total:<6} {percent:>7}");
    }
    out
}

pub fn failures(runs: &[Run], verbose: bool) -> String {
    let mut out = String::new();
    for run in runs.iter().filter(|run| !run.passed()) {
        let verdict = &run.verdict;
        let _ = writeln!(
            out,
            "{} {} ({})",
            verdict.status.name(),
            run.test.path,
            run.mode.name()
        );
        if verbose {
            for line in verdict.message.lines() {
                let _ = writeln!(out, "    {line}");
            }
            // The message quotes the only line that matters, if there is one.
            for line in verdict.stderr.lines().take(40) {
                let _ = writeln!(out, "    | {line}");
            }
        }
    }
    out
}

/// One line per run: status, mode, path.
pub fn save(runs: &[Run], file: &Path) -> io::Result<()> {
    let mut out = String::new();
    for run in runs {
        let status = run.verdict.status.name();
        let _ = writeln!(out, "{status}\t{}\t{}", run.mode.name(), run.test.path);
    }
    fs::write(file, out)
}

/// The results of an earlier run, by path and mode name.
pub struct Baseline(HashMap<(String, String), String>);

impl Baseline {
    pub fn load(file: &Path) -> Result<Baseline, String> {
        let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        text.lines()
            .enumerate()
            .map(|(i, line)| {
                let mut fields = line.splitn(3, '\t');
                let mut field = || fields.next().map(str::to_owned);
                match (field(), field(), field()) {
                    (Some(status), Some(mode), Some(path)) => Ok(((path, mode), status)),
                    _ => Err(format!("{}:{}: malformed line", file.display(), i + 1)),
                }
            })
            .collect::<Result<_, _>>()
            .map(Baseline)
    }

    fn passed(&self, path: &str, mode: Mode) -> Option<bool> {
        let key = (path.to_owned(), mode.name().to_owned());
        self.0.get(&key).map(|status| status == Status::Pass.name())
    }

    /// Describes the changes, and counts the regressions. Runs that only one
    /// side has are not changes.
    pub fn compare(&self, runs: &[Run]) -> (String, usize) {
        let mut broken = Vec::new();
        let mut fixed = Vec::new();
        let mut unknown = 0;
        for run in runs {
            match (self.passed(&run.test.path, run.mode), run.passed()) {
                (Some(true), false) => broken.push(run),
                (Some(false), true) => fixed.push(run),
                (None, _) => unknown += 1,
                _ => {}
            }
        }
        let mut out = String::new();
        for (title, runs, sign) in [
            ("newly passing", &fixed, '+'),
            ("newly failing", &broken, '-'),
        ] {
            let _ = writeln!(out, "{} {title}", runs.len());
            for run in runs {
                let _ = write!(out, "  {sign} {} ({})", run.test.path, run.mode.name());
                if !run.passed() {
                    let message = crate::cluster::first_line(&run.verdict.message, 200);
                    let _ = write!(out, "\n      {}: {message}", run.verdict.status.name());
                }
                out.push('\n');
            }
        }
        if unknown > 0 {
            let _ = writeln!(out, "{unknown} runs are not in the baseline");
        }
        (out, broken.len())
    }
}

pub fn to_json(runs: &[Run], skipped: usize) -> String {
    let mut out = String::from("{\"summary\":{");
    for status in Status::ALL {
        let count = runs.iter().filter(|r| r.verdict.status == status).count();
        let _ = write!(out, "\"{}\":{count},", status.name());
    }
    let _ = write!(
        out,
        "\"runs\":{},\"skipped_tests\":{skipped}}},\"results\":[",
        runs.len()
    );
    for (i, run) in runs.iter().enumerate() {
        out.push_str(if i == 0 { "\n" } else { ",\n" });
        out.push_str("{\"path\":");
        json::write_str(&mut out, &run.test.path);
        let _ = write!(
            out,
            ",\"mode\":\"{}\",\"status\":\"{}\",\"ms\":{:.1}",
            run.mode.name(),
            run.verdict.status.name(),
            run.time.as_secs_f64() * 1000.0
        );
        if !run.passed() {
            out.push_str(",\"message\":");
            json::write_str(&mut out, &run.verdict.message);
            if !run.verdict.stderr.is_empty() {
                out.push_str(",\"stderr\":");
                json::write_str(&mut out, &run.verdict.stderr);
            }
            out.push_str(",\"features\":");
            json::write_strs(&mut out, run.features());
        }
        out.push('}');
    }
    out.push_str("\n]}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Verdict;
    use crate::json::Json;
    use crate::suite::Test;
    use std::time::Duration;

    fn tests() -> Vec<Test> {
        ["a/b/1.js", "a/b/2.js", "a/c/3.js"]
            .map(|path| Test {
                path: path.to_owned(),
                meta: Ok(Default::default()),
            })
            .into()
    }

    fn runs(tests: &[Test], statuses: [Status; 3]) -> Vec<Run<'_>> {
        tests
            .iter()
            .zip(statuses)
            .map(|(test, status)| Run {
                test,
                mode: Mode::Strict,
                verdict: Verdict::new(status, if status == Status::Pass { "" } else { "why" }),
                time: Duration::ZERO,
            })
            .collect()
    }

    #[test]
    fn counting() {
        let tests = tests();
        let runs = runs(&tests, [Status::Pass, Status::Crash, Status::Pass]);
        assert_eq!(totals(&runs), "2/3 runs pass (66.66%): 1 crash");
        assert_eq!(
            summary_table(&runs, 2),
            "a/b       1/2       50.00%\na/c       1/1      100.00%\n"
        );
        assert_eq!(failures(&runs, true), "crash a/b/2.js (strict)\n    why\n");
        let json = Json::parse(&to_json(&runs, 4)).unwrap();
        let summary = json.get("summary").unwrap();
        assert_eq!(summary.get("crash"), Some(&Json::Number(1.0)));
        assert_eq!(json.get("results").unwrap().as_array().unwrap().len(), 3);
    }

    #[test]
    fn comparing() {
        let old = [("a/b/1.js", "pass"), ("a/b/2.js", "timeout")]
            .map(|(path, status)| ((path.to_owned(), "strict".to_owned()), status.to_owned()));
        let baseline = Baseline(old.into_iter().collect());
        let tests = tests();
        let (text, regressions) =
            baseline.compare(&runs(&tests, [Status::Fail, Status::Pass, Status::Fail]));
        assert_eq!(regressions, 1);
        assert_eq!(
            text,
            "1 newly passing\n  + a/b/2.js (strict)\n\
             1 newly failing\n  - a/b/1.js (strict)\n      fail: why\n\
             1 runs are not in the baseline\n"
        );
    }
}
