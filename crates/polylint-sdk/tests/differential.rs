//! The facade is a facade: the same fixtures through it and through `poly_core`'s own entry
//! points produce the same run.

mod common;

use std::path::PathBuf;

use poly_core::{FormatRun, LintRun, RunOptions};
use polylint_sdk::{FormatRequest, LintRequest, Linter, TrustMode};

fn lint_through_core(root: &std::path::Path, paths: &[PathBuf]) -> LintRun {
    let config = common::config(root);
    let options = RunOptions {
        no_cache: true,
        force_exclude: config.force_exclude,
        root: Some(root.to_path_buf()),
        ..RunOptions::default()
    };
    poly_core::lint_run(paths, &config, &options, false, false).expect("the baseline lint run")
}

fn format_through_core(root: &std::path::Path, paths: &[PathBuf]) -> FormatRun {
    let config = common::config(root);
    let options = RunOptions {
        no_cache: true,
        force_exclude: config.force_exclude,
        root: Some(root.to_path_buf()),
        ..RunOptions::default()
    };
    poly_core::format_run(paths, &config, &options, false, false).expect("the baseline format run")
}

fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

#[test]
fn a_lint_run_matches_poly_core() {
    let dir = common::lint_project();
    let paths = [PathBuf::from(".")];
    let expected = lint_through_core(dir.path(), &paths);
    let actual = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect("the facade's lint run");
    assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    assert_eq!(actual.checked, 2, "both fixture files are Python ruff lints");
    assert!(
        actual.results.iter().any(|result| !result.diagnostics.is_empty()),
        "the fixture proves a finding survives the facade"
    );
}

#[test]
fn a_format_run_matches_poly_core() {
    let dir = common::python_project();
    let paths = [PathBuf::from(".")];
    let expected = format_through_core(dir.path(), &paths);
    let actual = linter()
        .format(FormatRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect("the facade's format run");
    assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    assert_eq!(actual.checked, 2, "both fixture files are Python");
    assert!(
        actual.results.iter().any(|result| result.changed),
        "the unformatted fixture proves a change survives the facade"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/unformatted.py")).unwrap(),
        "x  =  1\n",
        "a dry run writes nothing"
    );
}

#[test]
fn an_explicit_config_and_a_set_override_reach_the_run() {
    let dir = common::lint_project();
    let shared = common::project(&[("shared.toml", "")]);
    let config = shared.path().join("shared.toml");
    let run = linter()
        .lint(
            LintRequest::new(["src"])
                .root(dir.path())
                .config(&config)
                .overrides(["discovery.generated = false"])
                .no_cache(true),
        )
        .expect("a run with an explicit config and an override");
    assert_eq!(run.checked, 2);
}

#[test]
fn a_config_named_elsewhere_is_still_parsed() {
    let dir = common::lint_project();
    let shared = common::project(&[("shared.toml", "[broken")]);
    let error = linter()
        .lint(
            LintRequest::new(["src"])
                .root(dir.path())
                .config(shared.path().join("shared.toml"))
                .no_cache(true),
        )
        .expect_err("an unparseable explicit config must fail the call");
    assert!(matches!(error, polylint_sdk::Error::Config { .. }), "{error:?}");
}
