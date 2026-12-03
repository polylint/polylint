//! One handle, many calls: sequential and concurrent runs behave like separate runs, and the
//! per-run memos are gone when a call returns.
//!
//! Everything lives in one test on purpose. The memos and the run epoch are process-wide, so a
//! second test in this binary running concurrently would make the empty-memo assertion report
//! another test's state.

mod common;

use std::path::Path;

use poly_core::RunOptions;
use polylint_sdk::{FormatRequest, LintRequest, Linter, TrustMode};

fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

fn lint(linter: &Linter, root: &Path) -> poly_core::LintRun {
    linter
        .lint(LintRequest::new(["."]).root(root).no_cache(true))
        .expect("a lint run over the fixture")
}

fn format(linter: &Linter, root: &Path) -> poly_core::FormatRun {
    linter
        .format(FormatRequest::new(["."]).root(root).no_cache(true))
        .expect("a format run over the fixture")
}

#[test]
fn one_handle_matches_separate_runs_and_leaves_no_memos() {
    let first = common::lint_project();
    let second = common::project(&[("src/other.py", "def f(  a ):\n  return a\n")]);

    // Separate handles, one call each: what a fresh process would report.
    let separate_first = lint(&linter(), first.path());
    let separate_second = lint(&linter(), second.path());
    let separate_format = format(&linter(), second.path());

    // The memo accessor observes a real memo first: a raw poly_core run leaves the entries the
    // facade is expected to drop.
    let config = common::config(first.path());
    let options = RunOptions {
        no_cache: true,
        root: Some(first.path().to_path_buf()),
        ..RunOptions::default()
    };
    poly_core::lint_run(&[std::path::PathBuf::from(".")], &config, &options, false, false)
        .expect("the baseline lint run");
    assert!(
        poly_core::host_hooks::memo_entries() > 0,
        "the raw run filled the memo the facade must clear"
    );

    let handle = linter();

    // Sequential: the second call must see the second tree, not the first one's memos.
    for _ in 0..3 {
        assert_eq!(
            format!("{:?}", lint(&handle, first.path())),
            format!("{separate_first:?}")
        );
        assert_eq!(
            format!("{:?}", lint(&handle, second.path())),
            format!("{separate_second:?}")
        );
        assert_eq!(
            poly_core::host_hooks::memo_entries(),
            0,
            "a finished call leaves no per-run memo behind"
        );
    }
    assert_eq!(
        format!("{:?}", format(&handle, second.path())),
        format!("{separate_format:?}")
    );
    assert_eq!(poly_core::host_hooks::memo_entries(), 0);

    // Concurrent: overlapping calls on one handle report the same thing as separate ones.
    let roots = [first.path().to_path_buf(), second.path().to_path_buf()];
    let expected = [format!("{separate_first:?}"), format!("{separate_second:?}")];
    let results: Vec<(usize, String)> = std::thread::scope(|scope| {
        let runners: Vec<_> = (0..8)
            .map(|index| {
                let handle = handle.clone();
                let root = roots[index % 2].clone();
                scope.spawn(move || (index % 2, format!("{:?}", lint(&handle, &root))))
            })
            .collect();
        runners
            .into_iter()
            .map(|runner| runner.join().expect("a run on its own thread"))
            .collect()
    });
    for (fixture, actual) in results {
        assert_eq!(
            actual, expected[fixture],
            "concurrent run {fixture} matches its separate run"
        );
    }
    assert_eq!(
        poly_core::host_hooks::memo_entries(),
        0,
        "the last concurrent call drops the memos too"
    );
}

#[test]
fn the_handle_is_send_sync_and_cloneable() {
    fn assert_traits<T: Send + Sync + Clone>() {}
    assert_traits::<Linter>();
}
