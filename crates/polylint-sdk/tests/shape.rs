//! The facade's shape-independent behaviour: request validation, path checks and the worker
//! budget. These run under every feature shape, `--no-default-features` included.

mod common;

use std::path::PathBuf;

use polylint_sdk::{Error, FormatRequest, LintRequest, Linter, TrustMode};

fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

#[test]
fn only_and_skip_together_are_refused_by_a_lint_run() {
    let dir = common::lint_project();
    let error = linter()
        .lint(
            LintRequest::new(["."])
                .root(dir.path())
                .only(["ruff"])
                .skip(["ruff"])
                .no_cache(true),
        )
        .expect_err("a selection that removes everything it kept must be refused");
    match error {
        Error::InvalidRequest { message } => {
            assert!(message.contains("only") && message.contains("skip"), "{message}");
        }
        other => panic!("expected Error::InvalidRequest, got {other:?}"),
    }
}

#[test]
fn only_and_skip_together_are_refused_by_a_format_run() {
    let dir = common::python_project();
    let error = linter()
        .format(
            FormatRequest::new(["."])
                .root(dir.path())
                .only(["ruff"])
                .skip(["ruff"])
                .no_cache(true),
        )
        .expect_err("a selection that removes everything it kept must be refused");
    assert!(matches!(error, Error::InvalidRequest { .. }), "{error:?}");
}

#[test]
fn a_missing_explicit_config_is_a_paths_error() {
    let dir = common::lint_project();
    let error = linter()
        .lint(
            LintRequest::new(["."])
                .root(dir.path())
                .config("no-such-poly.toml")
                .no_cache(true),
        )
        .expect_err("an explicit config that does not exist must fail the call");
    match error {
        Error::Paths { missing } => {
            assert_eq!(missing, vec![PathBuf::from("no-such-poly.toml")]);
        }
        other => panic!("expected Error::Paths, got {other:?}"),
    }
}

#[test]
fn a_one_worker_budget_still_runs_a_call() {
    // An empty tree needs no engine and no component, so this exercises the one-slot pool in
    // every build shape rather than relying on a linked family.
    let dir = common::project(&[]);
    let run = Linter::builder(TrustMode::Unenforced)
        .offline(true)
        .workers(1)
        .build()
        .lint(LintRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect("a run under a one-slot worker budget");
    assert_eq!(run.checked, 0, "an empty tree verifies no file");
    assert!(run.results.is_empty(), "and reports nothing: {run:?}");
}
