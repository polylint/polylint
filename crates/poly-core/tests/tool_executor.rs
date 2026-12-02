//! A run that carries a [`ToolExecutor`] starts its native tools and their probes through it, takes
//! its budgets from its context, and shares nothing with an overlapping run (ADR 0084).
#![cfg(feature = "all-engines")]

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

use poly_config::RunContext;
use poly_config::trust::TrustMode;
use poly_core::{Config, LintResult, RunOptions};
use poly_engine_api::tool_executor::{
    RunContextToolsExt, ToolBudget, ToolBudgets, ToolExecutor, ToolInvocation, ToolKind, ToolOutput,
};
use tempfile::{TempDir, tempdir};

const SCRIPT: &str = "#!/bin/sh\necho $1\n";

/// An executor that answers every call with a canned `shellcheck` and records what it was asked.
#[derive(Debug)]
struct Recording {
    message: &'static str,
    calls: Mutex<Vec<(ToolKind, String, ToolBudget)>>,
}

impl Recording {
    fn new(message: &'static str) -> Arc<Self> {
        Arc::new(Self {
            message,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn kinds(&self) -> Vec<ToolKind> {
        self.calls.lock().unwrap().iter().map(|call| call.0).collect()
    }

    fn budgets_of(&self, kind: ToolKind) -> Vec<ToolBudget> {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|call| call.0 == kind).map(|call| call.2).collect()
    }

    fn programs(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|call| call.1.clone()).collect()
    }
}

impl ToolExecutor for Recording {
    fn run(&self, call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
        self.calls
            .lock()
            .unwrap()
            .push((call.kind, call.program.to_string_lossy().into_owned(), call.budget));
        if call.kind == ToolKind::Probe {
            return Ok(ToolOutput::exited(0, b"ShellCheck 0.10.0\n".to_vec(), Vec::new()));
        }
        let file = call
            .args
            .iter()
            .rev()
            .find(|arg| !arg.to_string_lossy().starts_with("--"))
            .map_or_else(|| "-".to_owned(), |arg| arg.to_string_lossy().into_owned());
        let comment = format!(
            r#"{{"comments":[{{"file":{file:?},"line":2,"endLine":2,"column":6,"endColumn":8,"level":"warning","code":2086,"message":{:?}}}]}}"#,
            self.message
        );
        Ok(ToolOutput::exited(1, comment.into_bytes(), Vec::new()))
    }
}

fn repo() -> TempDir {
    let repo = tempdir().unwrap();
    fs::write(repo.path().join("poly.toml"), "[workspace]\nroot = true\n").unwrap();
    fs::write(repo.path().join("run.sh"), SCRIPT).unwrap();
    repo
}

fn context(executor: &Arc<Recording>, budgets: ToolBudgets) -> Arc<RunContext> {
    let executor: Arc<dyn ToolExecutor> = Arc::clone(executor) as Arc<dyn ToolExecutor>;
    Arc::new(
        RunContext::builder(TrustMode::Unenforced)
            .tool_executor(executor)
            .tool_budgets(budgets)
            .build(),
    )
}

fn lint_under(root: &Path, context: Option<Arc<RunContext>>, barrier: &Barrier) -> Vec<LintResult> {
    let config = Config::load(root).expect("load root config");
    let options = RunOptions {
        no_cache: true,
        jobs: Some(1),
        context,
        ..RunOptions::default()
    };
    barrier.wait();
    poly_core::lint(&[root.to_path_buf()], &config, &options, false, false).expect("lint run")
}

fn shellcheck_titles(results: &[LintResult]) -> Vec<String> {
    results
        .iter()
        .flat_map(|result| &result.diagnostics)
        .filter(|diagnostic| diagnostic.engine == "shellcheck")
        .map(|diagnostic| diagnostic.title.clone())
        .collect()
}

#[test]
fn a_context_pinned_on_the_calling_thread_reaches_the_workers() {
    let repo = repo();
    let executor = Recording::new("pinned finding");
    let context = context(&executor, ToolBudgets::default());
    let config = Config::load(repo.path()).expect("load root config");
    let options = RunOptions {
        no_cache: true,
        jobs: Some(2),
        ..RunOptions::default()
    };

    let _entered = context.enter();
    let results = poly_core::lint(&[repo.path().to_path_buf()], &config, &options, false, false).expect("lint run");

    assert_eq!(shellcheck_titles(&results), ["pinned finding"]);
    assert!(
        !executor.calls.lock().unwrap().is_empty(),
        "the pinned context's executor must serve the worker threads"
    );
}

#[test]
fn a_run_lints_and_probes_through_its_executor() {
    let repo = repo();
    let executor = Recording::new("canned finding");
    let results = lint_under(
        repo.path(),
        Some(context(&executor, ToolBudgets::default())),
        &Barrier::new(1),
    );
    assert_eq!(shellcheck_titles(&results), ["canned finding"]);
    let kinds = executor.kinds();
    assert!(kinds.contains(&ToolKind::Probe), "the probe must reach the executor");
    assert!(
        kinds.iter().any(|kind| *kind != ToolKind::Probe),
        "the lint call must reach the executor"
    );
    assert!(
        executor
            .programs()
            .iter()
            .all(|program| OsStr::new(program) == "shellcheck"),
        "only shellcheck is started for a shell file: {:?}",
        executor.programs()
    );
}

#[test]
fn a_run_budget_replaces_the_kind_default_without_touching_the_environment() {
    let repo = repo();
    let executor = Recording::new("canned finding");
    let per_file = ToolBudget::new(Some(Duration::from_secs(7)), 1234);
    let probe = ToolBudget::new(Some(Duration::from_secs(3)), 99);
    let mut budgets = ToolBudgets::all(per_file);
    budgets.probe = Some(probe);
    let before = std::env::var("POLY_TOOL_TIMEOUT_SECS").ok();
    lint_under(repo.path(), Some(context(&executor, budgets)), &Barrier::new(1));
    let probes = executor.budgets_of(ToolKind::Probe);
    assert!(!probes.is_empty() && probes.iter().all(|budget| *budget == probe));
    for kind in [ToolKind::PerFile, ToolKind::Unit] {
        let budgets = executor.budgets_of(kind);
        assert!(
            budgets.iter().all(|budget| *budget == per_file),
            "{kind:?}: {budgets:?}"
        );
    }
    assert_eq!(std::env::var("POLY_TOOL_TIMEOUT_SECS").ok(), before);
}

#[test]
fn a_run_without_an_executor_never_reaches_one_from_an_earlier_run() {
    let repo = repo();
    let executor = Recording::new("canned finding");
    lint_under(
        repo.path(),
        Some(context(&executor, ToolBudgets::default())),
        &Barrier::new(1),
    );
    let calls = executor.kinds().len();
    let results = lint_under(repo.path(), None, &Barrier::new(1));
    assert!(
        !shellcheck_titles(&results).contains(&"canned finding".to_owned()),
        "a run without an executor starts the host's tools"
    );
    assert_eq!(
        executor.kinds().len(),
        calls,
        "the earlier executor is not called again"
    );
}

#[test]
fn overlapping_runs_each_use_their_own_executor() {
    let first = (repo(), Recording::new("from the first"));
    let second = (repo(), Recording::new("from the second"));
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = [&first, &second]
        .into_iter()
        .map(|(repo, executor)| {
            let root = repo.path().to_path_buf();
            let context = context(executor, ToolBudgets::default());
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || shellcheck_titles(&lint_under(&root, Some(context), &barrier)))
        })
        .collect();
    let titles: Vec<_> = handles.into_iter().map(|handle| handle.join().unwrap()).collect();
    assert_eq!(titles, [["from the first"], ["from the second"]]);
    assert!(!first.1.kinds().is_empty() && !second.1.kinds().is_empty());
}
