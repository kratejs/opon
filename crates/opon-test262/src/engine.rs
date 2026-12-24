//! Running one test on an engine process.
//!
//! Shell mode runs `<cmd> <file>`, where the file holds harness and test in
//! one script. For a module test, the script ends in an `import()` of the
//! test's absolute path. `OPON_TEST262_PATH` holds the path of the test in any
//! case, for hosts that want to resolve `import()` against it. What this mode
//! cannot do:
//!
//! - tell the phase of an error, so only the error's name is checked;
//! - resolve `import('./x')` in scripts, if the host ignores the variable;
//! - run `CanBlockIsFalse` tests, which are skipped.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::frontmatter::Metadata;
use crate::judge::judge;
use crate::process::{CommandLine, Event, Limits, Process, describe_status};
use crate::protocol::{self, Outcome, Response};
use crate::suite::{Mode, Suite};

/// How long a process may take to end after closing its output. Writing out
/// a crash report counts.
const EXIT_PATIENCE: Duration = Duration::from_secs(2);

const MODULE_ERROR: &str = "Test262:ModuleError:";

pub enum Launch {
    Worker(CommandLine),
    Shell {
        command: CommandLine,
        /// An existing directory for the assembled files.
        scratch: PathBuf,
    },
}

pub struct Config {
    pub launch: Launch,
    pub timeout: Duration,
    pub limits: Limits,
    /// Tests per worker process.
    pub recycle: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Pass,
    Fail,
    Crash,
    Timeout,
    /// Killed for using too much memory.
    Memory,
}

impl Status {
    pub const ALL: [Status; 5] = [
        Status::Pass,
        Status::Fail,
        Status::Crash,
        Status::Timeout,
        Status::Memory,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::Crash => "crash",
            Status::Timeout => "timeout",
            Status::Memory => "memory",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub status: Status,
    /// Empty for a pass.
    pub message: String,
    /// The end of the engine's stderr, after a crash.
    pub stderr: String,
}

impl Verdict {
    pub fn new(status: Status, message: impl Into<String>) -> Verdict {
        Verdict {
            status,
            message: message.into(),
            stderr: String::new(),
        }
    }

    fn crash(how: String, stderr: String) -> Verdict {
        let message = match crash_headline(&stderr) {
            Some(line) => format!("{how}: {line}"),
            None => how,
        };
        Verdict {
            status: Status::Crash,
            message,
            stderr,
        }
    }
}

/// What came out of a run, before it is judged.
pub enum Raw {
    Response(Response),
    /// Always a kind of failure.
    Broken(Verdict),
}

/// One slot that runs tests one after the other.
pub struct Engine<'a> {
    suite: &'a Suite,
    config: &'a Config,
    /// Distinguishes the files of concurrent slots.
    slot: usize,
    worker: Option<Process>,
    /// Requests sent to `worker`.
    served: usize,
}

impl<'a> Engine<'a> {
    pub fn new(suite: &'a Suite, config: &'a Config, slot: usize) -> Engine<'a> {
        Engine {
            suite,
            config,
            slot,
            worker: None,
            served: 0,
        }
    }

    /// Errors mean that the engine cannot be run at all.
    pub fn run(&mut self, path: &str, meta: &Metadata, mode: Mode) -> io::Result<Verdict> {
        let reused = self.worker.is_some();
        let first = self.verdict(path, meta, mode)?;
        // Earlier tests of the same process may be to blame for these.
        if !reused || !matches!(first.status, Status::Crash | Status::Memory) {
            return Ok(first);
        }
        let mut second = self.verdict(path, meta, mode)?;
        if first.status == Status::Crash && second.status == Status::Pass {
            // Not to be hidden: this is how heap corruption shows.
            second = first;
            second
                .message
                .push_str(" [only after other tests in the same worker]");
        }
        Ok(second)
    }

    fn verdict(&mut self, path: &str, meta: &Metadata, mode: Mode) -> io::Result<Verdict> {
        Ok(match self.execute(path, meta, mode)? {
            Raw::Broken(verdict) => verdict,
            Raw::Response(response) => match judge(meta, &response) {
                Ok(()) => Verdict::new(Status::Pass, ""),
                Err(message) => Verdict::new(Status::Fail, message),
            },
        })
    }

    pub fn execute(&mut self, path: &str, meta: &Metadata, mode: Mode) -> io::Result<Raw> {
        match &self.config.launch {
            Launch::Worker(command) => {
                let request = self.suite.request(path, meta, mode);
                self.ask(command, &request)
            }
            Launch::Shell { command, scratch } => {
                let file = scratch.join(format!("{}.js", self.slot));
                self.run_shell(command, file, path, meta, mode)
            }
        }
    }

    /// If the worker has died since its last answer, tells how.
    pub fn late_crash(&mut self) -> io::Result<Option<Verdict>> {
        let Some(worker) = &mut self.worker else {
            return Ok(None);
        };
        if !worker.is_closed()? {
            return Ok(None);
        }
        let how = describe_status(worker.finish(EXIT_PATIENCE)?);
        let stderr = worker.take_errors();
        self.worker = None;
        Ok(Some(Verdict::crash(
            format!("{how} after answering"),
            stderr,
        )))
    }

    /// Stderr since the last call, if the worker is alive.
    pub fn take_errors(&mut self) -> String {
        self.worker
            .as_mut()
            .map(Process::take_errors)
            .unwrap_or_default()
    }

    /// Sends a request to the worker, starting one if necessary.
    pub fn ask(&mut self, command: &CommandLine, request: &protocol::Request) -> io::Result<Raw> {
        let mut worker = match self.worker.take() {
            Some(worker) => worker,
            None => {
                self.served = 0;
                let mut command = command.command();
                command.arg("--test262-worker");
                Process::spawn(command, self.config.limits, true)?
            }
        };
        worker.output.clear();
        worker.take_errors();
        self.served += 1;
        let stdin = worker.stdin.as_mut().expect("workers have stdin");
        match protocol::write_frame(stdin, &request.encode()) {
            Ok(()) => {}
            // It is dead; waiting for the answer will tell how it died.
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
            Err(e) => return Err(e),
        }

        let deadline = Instant::now() + self.config.timeout;
        let event = worker.wait(deadline, |bytes| {
            !matches!(protocol::split_frame(bytes), Ok(None))
        })?;
        if event != Event::Done {
            return Ok(Raw::Broken(self.broken(&mut worker, event)?));
        }
        let response = protocol::split_frame(&worker.output)
            .and_then(|frame| std::str::from_utf8(frame.unwrap_or(&[])).map_err(|e| e.to_string()))
            .and_then(Response::decode);
        match response {
            Ok(response) => {
                if self.served < self.config.recycle {
                    self.worker = Some(worker);
                }
                Ok(Raw::Response(response))
            }
            Err(what) => Ok(Raw::Broken(Verdict::crash(
                format!("protocol error: {what}"),
                worker.take_errors(),
            ))),
        }
    }

    fn broken(&self, process: &mut Process, event: Event) -> io::Result<Verdict> {
        Ok(match event {
            Event::TimedOut => Verdict::new(
                Status::Timeout,
                format!("no result after {} s", self.config.timeout.as_secs_f32()),
            ),
            Event::OverMemory(bytes) => {
                Verdict::new(Status::Memory, format!("used {} MiB", bytes >> 20))
            }
            Event::Closed | Event::Done => {
                let how = describe_status(process.finish(EXIT_PATIENCE)?);
                Verdict::crash(how, process.take_errors())
            }
        })
    }

    fn run_shell(
        &self,
        command: &CommandLine,
        file: PathBuf,
        path: &str,
        meta: &Metadata,
        mode: Mode,
    ) -> io::Result<Raw> {
        let mut source = String::new();
        for part in assemble(self.suite, path, meta, mode)? {
            source.push_str(&part.text);
        }
        if mode == Mode::Module {
            source.push_str(&import_of(&self.suite.test_path(path).to_string_lossy()));
        }
        fs::write(&file, source)?;

        let mut command = command.command();
        command
            .arg(&file)
            .env("OPON_TEST262_PATH", self.suite.test_path(path));
        let mut process = Process::spawn(command, self.config.limits, false)?;
        let deadline = Instant::now() + self.config.timeout;
        let event = process.wait(deadline, |_| false)?;
        if event != Event::Closed {
            return Ok(Raw::Broken(self.broken(&mut process, event)?));
        }
        let status = process.finish(EXIT_PATIENCE)?;
        let stderr = process.take_errors();
        let Some(code) = status.and_then(|s| s.code()) else {
            return Ok(Raw::Broken(Verdict::crash(describe_status(status), stderr)));
        };
        let stdout = String::from_utf8_lossy(&process.output);
        let printed: Vec<String> = stdout.lines().map(str::to_owned).collect();
        Ok(Raw::Response(shell_response(meta, code, printed, &stderr)))
    }
}

/// A piece of the source of a test.
pub struct Part {
    pub name: String,
    pub text: String,
}

/// The scripts an engine evaluates for a test, in order. For a module test that
/// is the harness only, as the test itself is no script.
pub fn assemble(suite: &Suite, path: &str, meta: &Metadata, mode: Mode) -> io::Result<Vec<Part>> {
    let read = |path: PathBuf| {
        fs::read(&path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
    };
    let mut parts = Vec::new();
    if mode == Mode::Strict {
        parts.push(Part {
            name: "strict mode".to_owned(),
            text: "\"use strict\";\n".to_owned(),
        });
    }
    for file in suite.includes(meta) {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        parts.push(Part {
            name: format!("harness/{name}"),
            text: read(file)? + "\n",
        });
    }
    if mode != Mode::Module {
        parts.push(Part {
            name: format!("test/{path}"),
            text: read(suite.test_path(path))?,
        });
    }
    Ok(parts)
}

/// A statement that imports a module and prints the error if that fails.
fn import_of(path: &str) -> String {
    let mut literal = String::new();
    crate::json::write_str(&mut literal, path);
    format!(
        "import({literal}).catch(function (e) {{\n  \
           var object = e !== null && typeof e === 'object';\n  \
           print('{MODULE_ERROR}' + (object ? e.constructor.name + ': ' + e.message : String(e)));\n\
         }});\n"
    )
}

/// Reconstructs a response from what a shell shows. The phase is unknown, so
/// it is taken to be the expected one.
fn shell_response(meta: &Metadata, code: i32, printed: Vec<String>, stderr: &str) -> Response {
    let module_error = printed.iter().find_map(|l| l.strip_prefix(MODULE_ERROR));
    let error = match module_error {
        Some(error) => Some(error.to_owned()),
        None if code == 0 => None,
        None => Some(error_line(stderr).unwrap_or_else(|| format!("exit code {code}"))),
    };
    let Some(error) = error else {
        return Response {
            outcome: Outcome::Ok,
            error_name: None,
            message: None,
            printed,
        };
    };
    let phase = meta.negative.as_ref().map(|n| n.phase);
    let (name, message) = match error.split_once(':') {
        Some((name, message)) if is_error_name(name) => (Some(name), message.trim()),
        None if is_error_name(&error) => (Some(error.as_str()), ""),
        _ => (None, error.as_str()),
    };
    Response {
        outcome: phase.unwrap_or(Outcome::Runtime),
        error_name: name.map(str::to_owned),
        message: Some(message.to_owned()),
        printed,
    }
}

fn is_error_name(name: &str) -> bool {
    name.ends_with("Error") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The line of stderr that names the error, from the error's name on.
fn error_line(stderr: &str) -> Option<String> {
    let line = stderr.lines().find_map(|line| {
        let words = line.split_whitespace();
        let start = words
            .map(|word| word.as_ptr() as usize - line.as_ptr() as usize)
            .find(|&at| {
                let word = line[at..].split([' ', '\t']).next().unwrap_or("");
                is_error_name(word.trim_end_matches(':'))
            })?;
        Some(line[start..].trim_end())
    });
    line.or_else(|| stderr.lines().find(|l| !l.trim().is_empty()))
        .map(str::to_owned)
}

/// The line of a crashed engine's stderr that says most.
fn crash_headline(stderr: &str) -> Option<String> {
    let mut lines = stderr.lines().filter(|l| !l.trim().is_empty());
    let mut rest = lines.clone();
    // Rust: "thread 'main' panicked at src/x.rs:1:2:", then the message.
    while let Some(line) = rest.next() {
        if let Some((_, place)) = line.split_once("panicked at ") {
            let message = rest.next().unwrap_or("");
            return Some(
                format!("panicked at {place} {message}")
                    .trim_end()
                    .to_owned(),
            );
        }
    }
    let telling = |line: &&str| {
        let line = line.to_ascii_lowercase();
        ["overflow", "fatal", "assert", "error"]
            .iter()
            .any(|word| line.contains(word))
    };
    let line = lines.clone().find(telling).or_else(|| lines.next())?;
    Some(line.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontmatter::parse;

    #[test]
    fn crash_headlines() {
        let panic = "note\n\nthread 'main' (12) panicked at crates/a/src/b.rs:3:4:\nindex out of bounds\nnote: run with";
        assert_eq!(
            crash_headline(panic).unwrap(),
            "panicked at crates/a/src/b.rs:3:4: index out of bounds"
        );
        let overflow =
            "\nthread 'main' (1) has overflowed its stack\nfatal runtime error: stack overflow";
        assert_eq!(
            crash_headline(overflow).unwrap(),
            "thread 'main' (1) has overflowed its stack"
        );
        assert_eq!(crash_headline("a\nb").unwrap(), "a");
        assert_eq!(crash_headline(" \n"), None);
    }

    #[test]
    fn shell_errors() {
        let meta = Metadata::default();
        let run = |code, printed: &str, stderr| {
            let printed = printed.lines().map(str::to_owned).collect();
            let r = shell_response(&meta, code, printed, stderr);
            (
                r.outcome,
                r.error_name.unwrap_or_default(),
                r.message.unwrap_or_default(),
            )
        };
        let own = |o, n: &str, m: &str| (o, n.to_owned(), m.to_owned());
        assert_eq!(run(0, "hi", "TypeError: ignored"), own(Outcome::Ok, "", ""));
        assert_eq!(
            run(1, "", "f.js:1\n\nUncaught TypeError: x: y\n  at"),
            own(Outcome::Runtime, "TypeError", "x: y")
        );
        assert_eq!(
            run(1, "", "Test262Error\n"),
            own(Outcome::Runtime, "Test262Error", "")
        );
        assert_eq!(run(1, "", "oops"), own(Outcome::Runtime, "", "oops"));
        assert_eq!(run(7, "", ""), own(Outcome::Runtime, "", "exit code 7"));
        assert_eq!(
            run(0, "Test262:ModuleError:SyntaxError: x", ""),
            own(Outcome::Runtime, "SyntaxError", "x")
        );
    }

    #[test]
    fn shell_phase_is_assumed() {
        let meta =
            parse("/*---\nnegative:\n  phase: resolution\n  type: SyntaxError\n---*/").unwrap();
        let response = shell_response(&meta, 1, Vec::new(), "SyntaxError: x");
        assert_eq!(judge(&meta, &response), Ok(()));
        let response = shell_response(&meta, 0, Vec::new(), "");
        assert!(judge(&meta, &response).is_err());
    }
}
