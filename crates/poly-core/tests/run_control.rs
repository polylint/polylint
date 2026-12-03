//! A run that carries a [`poly_config::RunControl`] stops when it is cancelled or its deadline
//! passes, returns `Stopped` instead of a partial report, and writes nothing once stopped (ADR 0100).
#![cfg(feature = "all-engines")]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poly_config::trust::TrustMode;
use poly_config::{FilesExamined, RunContext, RunControl, Stopped};
use poly_core::{Config, RunOptions};
use tempfile::{TempDir, tempdir};

/// Source that ruff will reformat, so "was it rewritten?" is a byte comparison.
const UNFORMATTED: &str = "x = {  'a':1 }\n";
const FILES: usize = 1500;

fn name(index: usize) -> String {
    format!("f{index:05}.py")
}

fn repo(files: usize) -> TempDir {
    let repo = tempdir().unwrap();
    fs::write(repo.path().join("poly.toml"), "[workspace]\nroot = true\n").unwrap();
    for index in 0..files {
        fs::write(repo.path().join(name(index)), UNFORMATTED).unwrap();
    }
    repo
}

fn options(control: RunControl) -> RunOptions {
    let context = RunContext::builder(TrustMode::Unenforced).control(control).build();
    RunOptions {
        no_cache: true,
        jobs: Some(1),
        context: Some(Arc::new(context)),
        ..RunOptions::default()
    }
}

fn rewritten(root: &Path, index: usize) -> bool {
    fs::read_to_string(root.join(name(index))).unwrap() != UNFORMATTED
}

fn rewritten_count(root: &Path, files: usize) -> usize {
    (0..files).filter(|&index| rewritten(root, index)).count()
}

#[test]
fn a_past_deadline_stops_a_lint_before_its_first_file() {
    let repo = repo(3);
    let config = Config::load(repo.path()).unwrap();
    let control = RunControl::default().with_deadline(Instant::now());
    let error = poly_core::lint_run(&[repo.path().to_path_buf()], &config, &options(control), false, false)
        .expect_err("a run past its deadline must not return a report");
    assert_eq!(
        error.downcast_ref::<Stopped>(),
        Some(&Stopped::DeadlineExceeded),
        "{error:#}"
    );
    assert_eq!(error.downcast_ref::<FilesExamined>(), Some(&FilesExamined(0)));
}

#[test]
fn a_cancelled_format_writes_nothing() {
    let repo = repo(3);
    let config = Config::load(repo.path()).unwrap();
    let control = RunControl::default();
    control.cancel();
    let error = poly_core::format_run(&[repo.path().to_path_buf()], &config, &options(control), true, false)
        .expect_err("a cancelled run must not return a report");
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");
    assert_eq!(rewritten_count(repo.path(), 3), 0);
}

#[test]
fn a_run_without_a_control_is_unaffected() {
    let repo = repo(3);
    let config = Config::load(repo.path()).unwrap();
    let run = poly_core::format_run(
        &[repo.path().to_path_buf()],
        &config,
        &options(RunControl::default()),
        true,
        false,
    )
    .expect("a default control never stops");
    assert_eq!(run.checked, 3);
    assert_eq!(rewritten_count(repo.path(), 3), 3);
}

#[test]
fn cancelling_from_another_thread_stops_between_files_and_stops_writes() {
    let repo = repo(FILES);
    let config = Config::load(repo.path()).unwrap();
    let control = RunControl::default();
    let canceller = std::thread::spawn({
        let (control, root) = (control.clone(), repo.path().to_path_buf());
        move || {
            let started = Instant::now();
            while !rewritten_count(&root, 5).gt(&0) && started.elapsed() < Duration::from_secs(60) {
                std::thread::yield_now();
            }
            control.cancel();
        }
    });
    let error = poly_core::format_run(&[repo.path().to_path_buf()], &config, &options(control), true, false)
        .expect_err("a cancelled run must not return a report");
    canceller.join().unwrap();
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");
    let FilesExamined(examined) = *error.downcast_ref::<FilesExamined>().expect("the count rides along");
    assert!(examined > 0 && examined < FILES, "examined {examined} of {FILES}");
    let settled = rewritten_count(repo.path(), FILES);
    assert!(settled < FILES, "the run stopped before it touched every file");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        rewritten_count(repo.path(), FILES),
        settled,
        "nothing is written after the run returned"
    );
}
