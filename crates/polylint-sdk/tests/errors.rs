//! One failure per [`Error`] variant: each is produced by what it names, not by a string match.

mod common;

use std::io::ErrorKind;

use polylint_sdk::{Error, LintRequest, Linter, RunControl, Stopped, TrustMode};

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
