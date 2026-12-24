//! Running many tests in parallel.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::engine::{Config, Engine, Launch, Status, Verdict};
use crate::frontmatter::Metadata;
use crate::suite::{Mode, Suite, Test};

/// One mode of one test.
pub struct Run<'a> {
    pub test: &'a Test,
    pub mode: Mode,
    pub verdict: Verdict,
    pub time: Duration,
}

impl Run<'_> {
    pub fn passed(&self) -> bool {
        self.verdict.status == Status::Pass
    }

    pub fn features(&self) -> &[String] {
        self.test.meta.as_ref().map_or(&[], |meta| &meta.features)
    }
}

/// Whether the engine cannot be put into the state the test requires.
pub fn is_unsupported(meta: &Metadata, config: &Config) -> bool {
    matches!(config.launch, Launch::Shell { .. }) && meta.flags.can_block_is_false
}

/// Runs all modes of `tests` on `threads` engines. The result has the order of
/// `tests`. An error means that the engine could not be run.
pub fn run_all<'a>(
    suite: &Suite,
    config: &Config,
    tests: &'a [Test],
    threads: usize,
) -> io::Result<Vec<Run<'a>>> {
    let jobs: Vec<(&Test, Mode)> = tests
        .iter()
        .flat_map(|test| test.modes().iter().map(move |mode| (test, *mode)))
        .collect();
    let threads = threads.clamp(1, jobs.len().max(1));
    let progress = Progress::default();
    let next = AtomicUsize::new(0);

    let work = |slot: usize| -> io::Result<Vec<(usize, Run<'a>)>> {
        let mut engine = Engine::new(suite, config, slot);
        let mut runs: Vec<(usize, Run)> = Vec::new();
        loop {
            if let Some(crash) = engine.late_crash()?
                && let Some((_, last)) = runs.last_mut()
            {
                if last.passed() {
                    progress.failed.fetch_add(1, Ordering::Relaxed);
                }
                last.verdict = crash;
            }
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(test, mode)) = jobs.get(index) else {
                return Ok(runs);
            };
            let start = Instant::now();
            let verdict = match &test.meta {
                Ok(meta) => engine.run(&test.path, meta, mode)?,
                Err(e) => Verdict::new(Status::Fail, format!("bad metadata: {e}")),
            };
            let run = Run {
                test,
                mode,
                verdict,
                time: start.elapsed(),
            };
            if !run.passed() {
                progress.failed.fetch_add(1, Ordering::Relaxed);
            }
            progress.done.fetch_add(1, Ordering::Relaxed);
            runs.push((index, run));
        }
    };

    let mut runs = thread::scope(|scope| {
        let (finished, wait) = mpsc::channel::<()>();
        let handles: Vec<_> = (0..threads)
            .map(|slot| {
                let work = &work;
                let progress = &progress;
                let next = &next;
                let finished = finished.clone();
                scope.spawn(move || {
                    let result = work(slot);
                    if result.is_err() {
                        // Let the others stop early.
                        next.store(usize::MAX / 2, Ordering::Relaxed);
                        progress.aborted.store(true, Ordering::Relaxed);
                    }
                    drop(finished);
                    result
                })
            })
            .collect();
        drop(finished);
        progress.show_until(&wait, jobs.len());
        let mut all = Vec::with_capacity(jobs.len());
        for handle in handles {
            all.extend(handle.join().expect("runner thread panicked")?);
        }
        io::Result::Ok(all)
    })?;
    runs.sort_unstable_by_key(|(index, _)| *index);
    Ok(runs.into_iter().map(|(_, run)| run).collect())
}

#[derive(Default)]
struct Progress {
    done: AtomicUsize,
    failed: AtomicUsize,
    aborted: AtomicBool,
}

impl Progress {
    /// Shows a status line, on terminals only, until all senders are gone.
    fn show_until(&self, finished: &mpsc::Receiver<()>, total: usize) {
        let mut stderr = io::stderr();
        let visible = stderr.is_terminal();
        let start = Instant::now();
        while finished.recv_timeout(Duration::from_millis(200))
            == Err(mpsc::RecvTimeoutError::Timeout)
        {
            if visible && !self.aborted.load(Ordering::Relaxed) {
                let done = self.done.load(Ordering::Relaxed);
                let failed = self.failed.load(Ordering::Relaxed);
                let rate = done as f64 / start.elapsed().as_secs_f64();
                let _ = write!(
                    stderr,
                    "\r\x1b[K{done}/{total} done, {failed} failed, {rate:.0}/s"
                );
                let _ = stderr.flush();
            }
        }
        if visible {
            let _ = write!(stderr, "\r\x1b[K");
        }
    }
}
