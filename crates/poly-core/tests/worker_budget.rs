//! Concurrent rooted runs share a process-wide worker budget, and a later unrooted run's `jobs`
//! is honoured instead of silently ignored (ADR 0103).
//!
//! The engines below count the files being linted at once rather than the process's threads: the
//! budget bounds worker tasks, and a pool's thread count is only what it uses to run them.
#![cfg(feature = "all-engines")]

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, MutexGuard, Once, PoisonError};
use std::thread;
use std::time::Duration;

use poly_config::RunContext;
use poly_config::trust::TrustMode;
use poly_core::config::{Config, EngineConfig};
use poly_core::engine::{Engine, SourceFile};
use poly_core::{Capabilities, Diagnostic, Language, RunOptions, register_engine_provider};
use tempfile::TempDir;

/// How long one lint call holds its in-flight slot, so overlapping tasks are observable.
const HOLD: Duration = Duration::from_millis(15);
/// Files per root: enough calls for the runs to overlap for longer than the scheduler's noise.
const FILES: usize = 24;
/// Concurrent rooted runs in the budget test.
const RUNS: usize = 3;
/// The process budget those runs share.
const BUDGET: usize = 2;

static BUDGET_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static BUDGET_MAX: AtomicUsize = AtomicUsize::new(0);
static JOBS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static JOBS_MAX: AtomicUsize = AtomicUsize::new(0);

/// An engine that records how many of its lint calls are running at once.
struct Probe {
    name: &'static str,
    languages: &'static [Language],
    in_flight: &'static AtomicUsize,
    max: &'static AtomicUsize,
}

impl Engine for Probe {
    fn name(&self) -> &'static str {
        self.name
    }

    fn languages(&self) -> &'static [Language] {
        self.languages
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            lint: true,
            format: false,
            fix: false,
            project: false,
        }
    }

    fn version(&self) -> &str {
        "0"
    }

    fn lint(&self, _src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max.fetch_max(now, Ordering::SeqCst);
        thread::sleep(HOLD);
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

fn provider(language: &Language) -> Vec<Box<dyn Engine>> {
    match language {
        // C for the budget test, Elixir for the jobs test, so their counters never mix even
        // though both tests run in this binary.
        Language::C => vec![Box::new(Probe {
            name: "probe-budget",
            languages: &[Language::C],
            in_flight: &BUDGET_IN_FLIGHT,
            max: &BUDGET_MAX,
        })],
        Language::Elixir => vec![Box::new(Probe {
            name: "probe-jobs",
            languages: &[Language::Elixir],
            in_flight: &JOBS_IN_FLIGHT,
            max: &JOBS_MAX,
        })],
        _ => Vec::new(),
    }
}

/// Register the provider once for this test binary, before any run consults the registry.
fn install_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| register_engine_provider(provider).expect("the provider is registered before any run"));
}

/// Clear `POLY_JOBS` for the test's whole body, restoring it on drop.
///
/// The budget and the `jobs` cap are what the test asserts, so a developer's environment must not
/// lower them behind it. Both tests in this binary take the lock, so they run one at a time.
fn without_poly_jobs() -> PolyJobsGuard {
    static LOCK: Mutex<()> = Mutex::new(());
    let lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let previous = std::env::var_os(poly_config::JOBS_ENV);
    // SAFETY: the lock serialises every test in this binary that touches the environment.
    unsafe {
        std::env::remove_var(poly_config::JOBS_ENV);
    }
    PolyJobsGuard { _lock: lock, previous }
}

struct PolyJobsGuard {
    _lock: MutexGuard<'static, ()>,
    previous: Option<OsString>,
}

impl Drop for PolyJobsGuard {
    fn drop(&mut self) {
        // SAFETY: the guard still holds the lock every test that touches the environment takes.
        unsafe {
            match self.previous.take() {
                Some(value) => std::env::set_var(poly_config::JOBS_ENV, value),
                None => std::env::remove_var(poly_config::JOBS_ENV),
            }
        }
    }
}

/// A directory of `files` files with `extension`, for a rooted run to lint.
fn repo(extension: &str, files: usize) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for index in 0..files {
        fs::write(root.path().join(format!("file{index}.{extension}")), "int x;\n").unwrap();
    }
    root
}

#[test]
fn concurrent_rooted_runs_never_exceed_the_process_worker_budget() {
    let _env = without_poly_jobs();
    install_provider();
    BUDGET_MAX.store(0, Ordering::SeqCst);

    let barrier = Arc::new(Barrier::new(RUNS));
    let handles: Vec<_> = (0..RUNS)
        .map(|_| {
            let root = repo("c", FILES);
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let context = Arc::new(RunContext::builder(TrustMode::Unenforced).workers(BUDGET).build());
                let options = RunOptions {
                    root: Some(root.path().to_path_buf()),
                    jobs: Some(1),
                    no_cache: true,
                    context: Some(context),
                    ..RunOptions::default()
                };
                barrier.wait();
                poly_core::lint(&[PathBuf::from(".")], &Config::default(), &options, false, false).expect("lint run");
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("run thread");
    }

    let peak = BUDGET_MAX.load(Ordering::SeqCst);
    assert!(
        peak <= BUDGET,
        "{peak} worker tasks were in flight in total, above the budget of {BUDGET}"
    );
    // A peak of one would also satisfy the bound while proving nothing about concurrency: the
    // runs were meant to overlap and be limited, not serialised.
    assert!(
        peak >= 2,
        "the runs never overlapped (peak {peak}), so the budget bound is vacuous"
    );
}

#[test]
fn a_second_unrooted_run_gets_the_workers_its_jobs_asks_for() {
    let _env = without_poly_jobs();
    install_provider();
    let root = repo("ex", FILES);

    let run = |jobs: usize, max: &AtomicUsize| {
        max.store(0, Ordering::SeqCst);
        let options = RunOptions {
            jobs: Some(jobs),
            no_cache: true,
            ..RunOptions::default()
        };
        poly_core::lint(&[root.path().to_path_buf()], &Config::default(), &options, false, false).expect("lint run");
        max.load(Ordering::SeqCst)
    };

    let first = run(1, &JOBS_MAX);
    let second = run(3, &JOBS_MAX);
    assert!(first <= 1, "a one-worker run had {first} tasks in flight");
    assert!(
        second > 1,
        "the second run's `jobs = 3` was ignored: {second} task(s) ran at once on the global pool"
    );
}
