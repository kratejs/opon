//! The command line.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::thread;
use std::time::{Duration, Instant};

use crate::cluster;
use crate::engine::{Config, Engine, Launch, Raw, assemble};
use crate::judge::judge;
use crate::process::{CommandLine, Limits};
use crate::report::{self, Baseline};
use crate::run::{is_unsupported, run_all};
use crate::suite::{Filter, Mode, Selection, Suite, Test};

const USAGE: &str = "\
Runs test262 against an engine.

usage: opon-test262 (--engine CMD | --shell CMD) [options] [filter...]

A filter is a path or glob relative to test/: 'built-ins/Array',
'language/**/dstr', '**/*-tco*'. It selects everything below what it matches.
Without filters, everything but intl402 runs.

engine
  --engine CMD          engine that speaks the worker protocol (see the crate
                        docs); a path, or a command with arguments
  --shell CMD           engine without it: runs 'CMD file' for every test
  --test262 DIR         test262 checkout [default: $TEST262_DIR]
  -j, --jobs N          parallel engines [default: number of CPUs]
  --timeout SECONDS     per run [default: 10]
  --recycle N           restart a worker after N runs [default: 200]
  --max-rss MIB         kill an engine that uses more memory, 0 for no limit
                        [default: 2048]
  --max-address-space MIB   setrlimit(RLIMIT_AS) for the engine [default: none]
  --scratch DIR         where --shell writes its files
                        [default: a directory in the user's cache directory]

selection
  --all                 include intl402
  --features A,B        only tests that use one of these features
  --skip-features A,B   no tests that use any of these features
  --shard I/N           every N-th test, starting with the I-th (from 1)

output
  --summary-depth N     table grouped by the first N directories [default: 2]
  --clusters            group the failures by probable cause
  --cluster-limit N     how many groups to show [default: 40]
  --list-failures       print the failing runs
  --verbose             print the failing runs with their messages
  --save FILE           write the results, to be used by --baseline
  --baseline FILE       compare with saved results
  --json FILE           write everything as JSON
  --repeat-one PATH     run one test; print its source and all that came back

exit status: 0 if all runs passed or, with --baseline, none regressed;
1 otherwise; 2 if the tests could not be run.
";

struct Options {
    engine: Option<String>,
    shell: Option<String>,
    test262: Option<PathBuf>,
    jobs: usize,
    timeout: Duration,
    recycle: usize,
    limits: Limits,
    scratch: Option<PathBuf>,
    all: bool,
    features: Vec<String>,
    skip_features: Vec<String>,
    shard: Option<(usize, usize)>,
    summary_depth: usize,
    clusters: bool,
    cluster_limit: usize,
    list_failures: bool,
    verbose: bool,
    save: Option<PathBuf>,
    baseline: Option<PathBuf>,
    json: Option<PathBuf>,
    repeat_one: Option<String>,
    filters: Vec<String>,
    help: bool,
}

impl Options {
    fn parse(args: impl Iterator<Item = OsString>) -> Result<Options, String> {
        let mut o = Options {
            engine: None,
            shell: None,
            test262: env::var_os("TEST262_DIR").map(PathBuf::from),
            jobs: thread::available_parallelism().map_or(4, usize::from),
            timeout: Duration::from_secs(10),
            recycle: 200,
            limits: Limits {
                rss: Some(2048 << 20),
                address_space: None,
            },
            scratch: None,
            all: false,
            features: Vec::new(),
            skip_features: Vec::new(),
            shard: None,
            summary_depth: 2,
            clusters: false,
            cluster_limit: 40,
            list_failures: false,
            verbose: false,
            save: None,
            baseline: None,
            json: None,
            repeat_one: None,
            filters: Vec::new(),
            help: false,
        };
        let mut args = args.map(|arg| {
            arg.into_string()
                .map_err(|arg| format!("argument is not UTF-8: {}", arg.display()))
        });
        let mut only_filters = false;
        while let Some(arg) = args.next().transpose()? {
            if only_filters || !arg.starts_with('-') {
                o.filters.push(arg);
                continue;
            }
            if arg == "--" {
                only_filters = true;
                continue;
            }
            // --key=value
            let (key, mut inline) = match arg.split_once('=') {
                Some((key, value)) if key.starts_with("--") => (key, Some(value.to_owned())),
                _ => (arg.as_str(), None),
            };
            let mut value = || match inline.take() {
                Some(value) => Ok(value),
                None => args
                    .next()
                    .unwrap_or_else(|| Err(format!("{key} needs a value"))),
            };
            match key {
                "--engine" => o.engine = Some(value()?),
                "--shell" => o.shell = Some(value()?),
                "--test262" => o.test262 = Some(value()?.into()),
                "-j" | "--jobs" => o.jobs = number(key, &value()?)?,
                "--timeout" => {
                    let seconds: f64 = number(key, &value()?)?;
                    o.timeout = Duration::try_from_secs_f64(seconds)
                        .ok()
                        .filter(|t| !t.is_zero() && *t < Duration::from_secs(1 << 20))
                        .ok_or("--timeout is out of range")?;
                }
                "--recycle" => o.recycle = number(key, &value()?)?,
                "--max-rss" => o.limits.rss = mebibytes(key, &value()?)?,
                "--max-address-space" => o.limits.address_space = mebibytes(key, &value()?)?,
                "--scratch" => o.scratch = Some(value()?.into()),
                "--all" => o.all = true,
                "--features" => o.features.extend(comma_list(&value()?)),
                "--skip-features" => o.skip_features.extend(comma_list(&value()?)),
                "--shard" => o.shard = Some(shard(&value()?)?),
                "--summary-depth" => o.summary_depth = number(key, &value()?)?,
                "--clusters" => o.clusters = true,
                "--cluster-limit" => o.cluster_limit = number(key, &value()?)?,
                "--list-failures" => o.list_failures = true,
                "--verbose" | "-v" => o.verbose = true,
                "--save" => o.save = Some(value()?.into()),
                "--baseline" => o.baseline = Some(value()?.into()),
                "--json" => o.json = Some(value()?.into()),
                "--repeat-one" => o.repeat_one = Some(value()?),
                "--help" | "-h" => o.help = true,
                _ => return Err(format!("unknown option {key}")),
            }
            if inline.is_some() {
                return Err(format!("{key} takes no value"));
            }
        }
        Ok(o)
    }
}

fn number<T: FromStr>(key: &str, text: &str) -> Result<T, String> {
    text.parse()
        .map_err(|_| format!("{key}: '{text}' is not a valid number"))
}

fn mebibytes(key: &str, text: &str) -> Result<Option<u64>, String> {
    let mib: u32 = number(key, text)?;
    Ok((mib > 0).then(|| u64::from(mib) << 20))
}

fn comma_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn shard(text: &str) -> Result<(usize, usize), String> {
    text.split_once('/')
        .and_then(|(i, n)| Some((i.parse().ok()?, n.parse().ok()?)))
        .filter(|(i, n)| (1..=*n).contains(i))
        .ok_or_else(|| format!("--shard: '{text}' is not I/N with 1 <= I <= N"))
}

pub fn main() -> ExitCode {
    match Options::parse(env::args_os().skip(1)).and_then(|options| execute(&options)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(message) => {
            eprintln!("opon-test262: {message}");
            ExitCode::from(2)
        }
    }
}

/// Prints without minding a closed pipe, as in `... | head`.
fn show(text: &str) {
    let _ = io::stdout().write_all(text.as_bytes());
}

fn execute(o: &Options) -> Result<bool, String> {
    if o.help {
        show(USAGE);
        return Ok(true);
    }
    let dir = o
        .test262
        .as_ref()
        .ok_or("no test262 checkout given: use --test262 or $TEST262_DIR")?;
    let suite = Suite::open(dir)?;
    // Removes the scratch directory at the end.
    let (config, _scratch) = configure(o)?;
    if matches!(config.launch, Launch::Worker(_)) {
        probe(&suite, &config)?;
    }
    if let Some(path) = &o.repeat_one {
        return repeat_one(&suite, &config, path);
    }
    // Read before the long part, and before --save overwrites it.
    let baseline = o.baseline.as_deref().map(Baseline::load).transpose()?;

    let (tests, skipped) = select(o, &suite, &config)?;
    let start = Instant::now();
    let runs = run_all(&suite, &config, &tests, o.jobs)
        .map_err(|e| format!("cannot run the engine: {e}"))?;
    let elapsed = start.elapsed();

    if o.verbose || o.list_failures {
        show(&report::failures(&runs, o.verbose));
        show("\n");
    }
    if o.clusters {
        show(&cluster::render(&runs, o.cluster_limit));
        show("\n");
    }
    if o.summary_depth > 0 {
        show(&report::summary_table(&runs, o.summary_depth));
        show("\n");
    }
    show(&format!(
        "{}\n{} tests, {skipped} skipped, {:.1} s\n",
        report::totals(&runs),
        tests.len(),
        elapsed.as_secs_f64()
    ));

    let write_error = |file: &Path, e: io::Error| format!("{}: {e}", file.display());
    if let Some(file) = &o.save {
        report::save(&runs, file).map_err(|e| write_error(file, e))?;
    }
    if let Some(file) = &o.json {
        fs::write(file, report::to_json(&runs, skipped)).map_err(|e| write_error(file, e))?;
    }
    if let Some(baseline) = baseline {
        let (text, regressions) = baseline.compare(&runs);
        show("\n");
        show(&text);
        return Ok(regressions == 0);
    }
    Ok(runs.iter().all(|run| run.passed()))
}

/// The tests to run, and the number of those left out for their features or
/// because the engine cannot run them.
fn select(o: &Options, suite: &Suite, config: &Config) -> Result<(Vec<Test>, usize), String> {
    let filters: Vec<Filter> = o
        .filters
        .iter()
        .map(|text| Filter::new(text, suite))
        .collect::<Result<_, _>>()?;
    let selection = Selection {
        filters,
        intl: o.all,
    };
    let mut paths = suite.list(&selection).map_err(|e| e.to_string())?;
    for (filter, text) in selection.filters.iter().zip(&o.filters) {
        if !paths.iter().any(|path| filter.matches(path)) {
            return Err(format!("no test matches '{text}'"));
        }
    }
    if let Some((i, n)) = o.shard {
        paths = paths.into_iter().skip(i - 1).step_by(n).collect();
    }
    let mut tests = suite.load(paths, o.jobs).map_err(|e| e.to_string())?;
    let found = tests.len();
    let uses = |test: &Test, features: &[String]| {
        let meta = test.meta.as_ref();
        meta.is_ok_and(|meta| meta.features.iter().any(|f| features.contains(f)))
    };
    tests.retain(|test| {
        (o.features.is_empty() || uses(test, &o.features))
            && !uses(test, &o.skip_features)
            && !test.meta.as_ref().is_ok_and(|m| is_unsupported(m, config))
    });
    let skipped = found - tests.len();
    Ok((tests, skipped))
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn configure(o: &Options) -> Result<(Config, Option<Scratch>), String> {
    let mut scratch = None;
    let launch = match (&o.engine, &o.shell) {
        (Some(command), None) => Launch::Worker(CommandLine::parse(command)?),
        (None, Some(command)) => {
            // Not the system's temporary directory, which may be in memory.
            let base = match &o.scratch {
                Some(dir) => dir.clone(),
                None => env::var_os("XDG_CACHE_HOME")
                    .map(PathBuf::from)
                    .or_else(|| env::home_dir().map(|home| home.join(".cache")))
                    .ok_or("no home directory: use --scratch")?
                    .join("opon-test262"),
            };
            let dir = base.join(std::process::id().to_string());
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let dir = fs::canonicalize(&dir).map_err(|e| e.to_string())?;
            scratch = Some(Scratch(dir.clone()));
            Launch::Shell {
                command: CommandLine::parse(command)?,
                scratch: dir,
            }
        }
        _ => return Err("give either --engine or --shell (--help for more)".to_owned()),
    };
    let config = Config {
        launch,
        timeout: o.timeout,
        limits: o.limits,
        recycle: o.recycle,
    };
    Ok((config, scratch))
}

/// Finds out early if the engine does not speak the protocol at all.
fn probe(suite: &Suite, config: &Config) -> Result<(), String> {
    let Launch::Worker(command) = &config.launch else {
        return Ok(());
    };
    let mut request = suite.request("", &Default::default(), Mode::Raw);
    request.path = suite.root.join("harness/sta.js").display().to_string();
    request.raw = true;
    request.includes.clear();
    match Engine::new(suite, config, 0).ask(command, &request) {
        Ok(Raw::Response(_)) => Ok(()),
        Ok(Raw::Broken(verdict)) => Err(format!(
            "the engine did not answer a first request: {}: {}\n{}",
            verdict.status.name(),
            verdict.message,
            verdict.stderr
        )),
        Err(e) => Err(format!("cannot run the engine: {e}")),
    }
}

fn repeat_one(suite: &Suite, config: &Config, path: &str) -> Result<bool, String> {
    let filter = Filter::new(path, suite)?;
    let selection = Selection {
        filters: vec![filter],
        intl: true,
    };
    let paths = suite.list(&selection).map_err(|e| e.to_string())?;
    let count = paths.len();
    let tests = suite.load(paths, 1).map_err(|e| e.to_string())?;
    let [test] = tests.as_slice() else {
        return Err(format!("'{path}' matches {count} tests instead of one"));
    };
    let meta = test.meta.as_ref().map_err(|e| format!("{path}: {e}"))?;
    let mut all_passed = true;
    for &mode in test.modes() {
        let mode_name = mode.name();
        show(&format!("######## {} ({mode_name})\n", test.path));
        for part in assemble(suite, &test.path, meta, mode).map_err(|e| e.to_string())? {
            show(&format!("//////// {}\n{}", part.name, part.text));
        }
        if mode == Mode::Module {
            let source = fs::read(suite.test_path(&test.path)).map_err(|e| e.to_string())?;
            show(&format!(
                "//////// test/{} (as a module)\n{}",
                test.path,
                String::from_utf8_lossy(&source)
            ));
        }
        if is_unsupported(meta, config) {
            show("\n######## cannot be run in shell mode\n");
            continue;
        }
        let mut engine = Engine::new(suite, config, 0);
        let start = Instant::now();
        let raw = engine
            .execute(&test.path, meta, mode)
            .map_err(|e| format!("cannot run the engine: {e}"))?;
        let millis = start.elapsed().as_secs_f64() * 1000.0;
        show(&format!(
            "\n######## result ({mode_name}, {millis:.1} ms)\n"
        ));
        let (status, message, mut stderr) = match raw {
            Raw::Broken(v) => (v.status.name(), v.message, v.stderr),
            Raw::Response(response) => {
                show(&format!("response: {}\n", response.encode()));
                match judge(meta, &response) {
                    Ok(()) => ("pass", String::new(), String::new()),
                    Err(message) => ("fail", message, String::new()),
                }
            }
        };
        stderr.push_str(&engine.take_errors());
        if !stderr.is_empty() {
            show(&format!("stderr:\n{}\n", stderr.trim_end()));
        }
        show(&format!("{status}: {message}\n\n"));
        all_passed &= status == "pass";
    }
    Ok(all_passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> Result<Options, String> {
        Options::parse(args.split_whitespace().map(OsString::from))
    }

    #[test]
    fn options() {
        let o = parse(
            "--engine x -j 3 --features=a,b --timeout 0.5 dir --max-rss 0 --shard 2/3 -- --odd",
        )
        .unwrap();
        assert_eq!(o.engine.as_deref(), Some("x"));
        assert_eq!(o.jobs, 3);
        assert_eq!(o.features, ["a", "b"]);
        assert_eq!(o.timeout, Duration::from_millis(500));
        assert_eq!(o.limits.rss, None);
        assert_eq!(o.shard, Some((2, 3)));
        assert_eq!(o.filters, ["dir", "--odd"]);
    }

    #[test]
    fn bad_options() {
        for args in [
            "--nope",
            "--engine",
            "-j x",
            "--shard 0/2",
            "--shard 3/2",
            "--shard 1",
            "--all=1",
            "--timeout 0",
            "--timeout -1",
        ] {
            assert!(parse(args).is_err(), "{args}");
        }
    }
}
