//! A run that carries its own [`poly_config::RunContext`] reads that context, not the process's,
//! and overlapping runs in one process do not see each other's (ADR 0083).
#![cfg(feature = "all-engines")]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;

use poly_config::RunContext;
use poly_config::trust::TrustMode;
use poly_core::{Config, RunOptions};
use tempfile::{TempDir, tempdir};

/// Source that ruff will reformat, so "was it rewritten?" is a byte comparison.
const UNFORMATTED: &str = "x = {  'a':1 }\n";

/// A repo whose nested project has one file `app.py` to format.
fn repo() -> TempDir {
    let repo = tempdir().unwrap();
    let root = repo.path();
    fs::write(root.join("poly.toml"), "[workspace]\nroot = true\n").unwrap();
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(root.join("pkg/poly.toml"), "[discovery]\nexclude = []\n").unwrap();
    fs::write(root.join("pkg/app.py"), UNFORMATTED).unwrap();
    repo
}

fn context(overrides: &[&str]) -> Arc<RunContext> {
    let layers = overrides.iter().map(|set| poly_config::parse_set(set).unwrap());
    Arc::new(RunContext::builder(TrustMode::Unenforced).overrides(layers).build())
}

/// Format `root` as a run carrying `context`, once `barrier` releases every run.
fn format_under(root: &Path, context: Option<Arc<RunContext>>, barrier: &Barrier) {
    let config = Config::load(root).expect("load root config");
    let options = RunOptions {
        no_cache: true,
        jobs: Some(1),
        context,
        ..RunOptions::default()
    };
    barrier.wait();
    poly_core::format(&[root.to_path_buf()], &config, &options, true, false).expect("format run");
}

fn rewritten(root: &Path) -> bool {
    fs::read_to_string(root.join("pkg/app.py")).unwrap() != UNFORMATTED
}

#[test]
fn overlapping_runs_apply_only_their_own_overrides() {
    let excluded = repo();
    let included = repo();
    let barrier = Arc::new(Barrier::new(2));
    let runs = [
        (
            excluded.path().to_path_buf(),
            Some(context(&["discovery.exclude=[\"**/app.py\"]"])),
        ),
        (included.path().to_path_buf(), Some(context(&[]))),
    ];
    let handles: Vec<_> = runs
        .into_iter()
        .map(|(root, context)| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || format_under(&root, context, &barrier))
        })
        .collect();
    for handle in handles {
        handle.join().expect("run thread");
    }
    assert!(
        !rewritten(excluded.path()),
        "the run whose context excludes app.py must leave it alone"
    );
    assert!(
        rewritten(included.path()),
        "the run without that override must format app.py"
    );
}

#[test]
fn a_run_without_a_context_ignores_the_overrides_of_a_run_with_one() {
    let with = repo();
    let without = repo();
    let barrier = Barrier::new(1);
    format_under(
        with.path(),
        Some(context(&["discovery.exclude=[\"**/app.py\"]"])),
        &barrier,
    );
    format_under(without.path(), None, &barrier);
    assert!(!rewritten(with.path()));
    assert!(rewritten(without.path()));
}
