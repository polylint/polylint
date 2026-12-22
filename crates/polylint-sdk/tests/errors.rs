//! One failure per [`Error`] variant: each is produced by what it names, not by a string match.

mod common;

use std::io::ErrorKind;

use polylint_sdk::{Error, FormatRequest, LintRequest, Linter, RunControl, Stopped, TrustMode};

/// A linter with no network, so a missing component is unavailable rather than downloaded.
fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

#[test]
fn a_config_that_does_not_parse_is_a_config_error() {
    let dir = common::project(&[("app.py", "x = 1\n"), ("poly.toml", "[engines.ruff\nenabled = true\n")]);
    let error = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect_err("an unparseable config must fail the call");
    match error {
        Error::Config { message, .. } => {
            assert!(
                message.contains("poly.toml"),
                "the config error names its file: {message}"
            );
        }
        other => panic!("expected Error::Config, got {other:?}"),
    }
}

#[test]
fn a_missing_named_path_is_a_paths_error() {
    let dir = common::lint_project();
    let error = linter()
        .lint(LintRequest::new(["src/absent.py"]).root(dir.path()).no_cache(true))
        .expect_err("a missing named path must fail the call");
    match error {
        Error::Paths { missing } => {
            assert_eq!(missing, vec![std::path::PathBuf::from("src/absent.py")]);
        }
        other => panic!("expected Error::Paths, got {other:?}"),
    }
}

/// A repository `repo` beside a `sibling` directory holding a file a request must never reach.
fn repo_beside_sibling() -> (tempfile::TempDir, std::path::PathBuf) {
    let base = common::project(&[("sibling/victim.py", "x   =   1\n"), ("repo/src/app.py", "y = 2\n")]);
    let root = base.path().join("repo");
    (base, root)
}

/// What the request paths are for each escaping case: a `..` climb, an absolute path and a `..`
/// that leaves and re-enters.
fn escaping_paths(base: &std::path::Path) -> Vec<(&'static str, std::path::PathBuf)> {
    vec![
        ("parent climb", "../sibling".into()),
        ("parent climb to a file", "../sibling/victim.py".into()),
        ("climb out and back in", "src/../../sibling".into()),
        ("absolute", base.join("sibling")),
        ("absolute file", base.join("sibling/victim.py")),
    ]
}

#[test]
fn a_lint_path_outside_the_root_is_an_outside_root_error() {
    let (base, root) = repo_beside_sibling();
    for (case, path) in escaping_paths(base.path()) {
        let error = linter()
            .lint(LintRequest::new([path.clone()]).root(&root).no_cache(true))
            .expect_err(case);
        match error {
            Error::OutsideRoot { paths } => assert_eq!(paths, vec![path], "{case}"),
            other => panic!("{case}: expected Error::OutsideRoot, got {other:?}"),
        }
    }
}

#[test]
fn a_format_path_outside_the_root_is_refused_and_leaves_the_file_alone() {
    let (base, root) = repo_beside_sibling();
    for (case, path) in escaping_paths(base.path()) {
        let error = linter()
            .format(
                FormatRequest::new([path.clone()])
                    .root(&root)
                    .no_cache(true)
                    .write(true),
            )
            .expect_err(case);
        match error {
            Error::OutsideRoot { paths } => assert_eq!(paths, vec![path], "{case}"),
            other => panic!("{case}: expected Error::OutsideRoot, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(base.path().join("sibling/victim.py")).expect("the victim"),
            "x   =   1\n",
            "{case}: the file outside the root was rewritten"
        );
    }
}

#[test]
fn only_the_escaping_paths_are_named_when_a_request_mixes_them_with_in_root_ones() {
    let (_base, root) = repo_beside_sibling();
    let error = linter()
        .lint(LintRequest::new(["src", "../sibling"]).root(&root).no_cache(true))
        .expect_err("one escaping path fails the call");
    match error {
        Error::OutsideRoot { paths } => assert_eq!(paths, vec![std::path::PathBuf::from("../sibling")]),
        other => panic!("expected Error::OutsideRoot, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_argument_that_points_out_of_the_root_is_an_outside_root_error() {
    let (base, root) = repo_beside_sibling();
    std::os::unix::fs::symlink(base.path().join("sibling"), root.join("link")).expect("the symlink");
    let error = linter()
        .lint(LintRequest::new(["link"]).root(&root).no_cache(true))
        .expect_err("a symlink out of the root is outside it");
    assert!(matches!(error, Error::OutsideRoot { .. }), "{error:?}");
}

#[test]
fn in_root_paths_still_run_whatever_their_spelling() {
    let (_base, root) = repo_beside_sibling();
    let canonical = std::fs::canonicalize(&root).expect("the root");
    let cases = [
        ("relative", std::path::PathBuf::from("src")),
        ("dot segments", "src/../src/./app.py".into()),
        ("absolute inside", root.join("src/app.py")),
        ("absolute through the canonical root", canonical.join("src")),
        ("whole root", ".".into()),
    ];
    for (case, path) in cases {
        linter()
            .lint(LintRequest::new([path]).root(&root).no_cache(true))
            .unwrap_or_else(|error| panic!("{case}: {error:?}"));
    }
}

#[test]
fn a_missing_path_outside_the_root_is_still_a_paths_error() {
    let (_base, root) = repo_beside_sibling();
    let error = linter()
        .lint(LintRequest::new(["../absent"]).root(&root).no_cache(true))
        .expect_err("a missing path must fail the call");
    assert!(matches!(error, Error::Paths { .. }), "{error:?}");
}

#[test]
fn an_explicit_config_outside_the_root_is_allowed() {
    let (base, root) = repo_beside_sibling();
    std::fs::write(base.path().join("shared.toml"), "").expect("the shared config");
    linter()
        .lint(
            LintRequest::new(["src"])
                .root(&root)
                .config(base.path().join("shared.toml"))
                .no_cache(true),
        )
        .expect("a config shared across repositories is not a path to contain");
}

#[test]
fn a_missing_component_is_a_component_error() {
    let dir = common::project(&[
        ("app.js", "const value = 1;\n"),
        ("poly.toml", "[components]\ninstall = \"never\"\n"),
    ]);
    let error = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect_err("an unavailable component must fail the call when on_missing is fail");
    match error {
        Error::Component { id, message } => {
            assert_eq!(id, "web", "JavaScript is served by the web component");
            assert!(!message.is_empty(), "the component error says why");
        }
        other => panic!("expected Error::Component, got {other:?}"),
    }
}

#[test]
fn an_unknown_engine_name_is_an_engine_error() {
    let dir = common::lint_project();
    let error = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).only(["ruffs"]).no_cache(true))
        .expect_err("a selection nothing answers to must fail the call");
    match error {
        Error::Engine { engine, path, .. } => {
            assert_eq!(engine, "ruffs");
            assert_eq!(path, None, "a plan-level failure does not name a file");
        }
        other => panic!("expected Error::Engine, got {other:?}"),
    }
}

#[test]
fn a_config_that_cannot_be_read_is_an_io_error() {
    use std::error::Error as _;

    let dir = common::project(&[("app.py", "x = 1\n")]);
    std::fs::write(dir.path().join("poly.toml"), [0xff_u8, 0xfe]).expect("the fixture config");
    let error = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect_err("an unreadable config must fail the call");
    match &error {
        Error::Io { kind, .. } => {
            assert_eq!(*kind, ErrorKind::InvalidData);
            // The cause is kept, not flattened into the message: the chain still reaches the
            // `std::io::Error` the run failed on.
            let mut source = error.source().expect("an i/o error keeps its cause");
            loop {
                if let Some(io) = source.downcast_ref::<std::io::Error>() {
                    assert_eq!(io.kind(), ErrorKind::InvalidData);
                    break;
                }
                source = source.source().expect("the chain ends at a std::io::Error");
            }
        }
        other => panic!("expected Error::Io, got {other:?}"),
    }
}

#[test]
fn a_cancelled_run_is_a_stopped_error() {
    let dir = common::lint_project();
    let control = RunControl::default();
    control.cancel();
    let error = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).control(control).no_cache(true))
        .expect_err("a cancelled run must fail the call");
    match error {
        Error::Stopped(stopped) => assert_eq!(stopped, Stopped::Cancelled),
        other => panic!("expected Error::Stopped, got {other:?}"),
    }
}

#[test]
fn a_root_config_whose_extends_base_is_missing_is_a_config_error() {
    let dir = common::project(&[("app.py", "x = 1\n"), ("poly.toml", "extends = [\"./absent.toml\"]\n")]);
    let error = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect_err("a config whose base does not exist must fail the call");
    match error {
        Error::Config { message, .. } => {
            assert!(
                message.contains("extends"),
                "the config error names the base: {message}"
            );
        }
        other => panic!("expected Error::Config, got {other:?}"),
    }
}

#[test]
fn every_error_exposes_its_cause_where_one_exists() {
    use std::error::Error as _;

    let dir = common::project(&[("app.py", "x = 1\n"), ("poly.toml", "[broken")]);
    let error = linter()
        .lint(LintRequest::new(["."]).root(dir.path()).no_cache(true))
        .expect_err("an unparseable config must fail the call");
    assert!(
        error.source().is_some(),
        "a config error keeps the parse error as its source"
    );
    assert!(!error.to_string().is_empty(), "every error renders");
}
