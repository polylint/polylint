//! `--fail-on` and `--max-warnings`: a severity gate on `poly lint`, end to end.
//!
//! The fixture holds exactly two warning-severity findings (two misspellings under the opt-in
//! `typos` engine) and no errors, so the default run is clean and every other exit code comes
//! from the gate.
#![cfg(all(unix, feature = "all-engines"))]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// A repo whose only findings are two `typos` warnings.
fn repo_with_two_warnings() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("poly.toml"), "[engines.typos]\nenabled = true\n").expect("write config");
    std::fs::write(dir.path().join("a.py"), "# teh recieve\nx = 1\n").expect("write fixture");
    dir
}

fn lint(root: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["lint", "--workspace", "never", "--no-cache"];
    args.extend_from_slice(extra);
    args.push("a.py");
    Command::new(POLY)
        .args(args)
        .current_dir(root)
        .output()
        .expect("run poly")
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn warnings_alone_pass_by_default() {
    let dir = repo_with_two_warnings();
    let output = lint(dir.path(), &[]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
}

#[test]
fn fail_on_error_is_the_default_gate() {
    let dir = repo_with_two_warnings();
    let output = lint(dir.path(), &["--fail-on", "error"]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
}

#[test]
fn fail_on_warning_fails_a_run_with_only_warnings() {
    let dir = repo_with_two_warnings();
    let output = lint(dir.path(), &["--fail-on", "warning"]);
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
}

#[test]
fn fail_on_info_also_fails_on_warnings() {
    let dir = repo_with_two_warnings();
    let output = lint(dir.path(), &["--fail-on", "info"]);
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
}

#[test]
fn fail_on_refuses_a_value_that_is_not_a_severity() {
    let dir = repo_with_two_warnings();
    let output = lint(dir.path(), &["--fail-on", "new"]);
    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(combined(&output).contains("--fail-on"), "{}", combined(&output));
}

#[test]
fn max_warnings_passes_at_the_limit_and_fails_above_it() {
    let dir = repo_with_two_warnings();
    let at = lint(dir.path(), &["--max-warnings", "2"]);
    assert_eq!(at.status.code(), Some(0), "{}", combined(&at));
    let above = lint(dir.path(), &["--max-warnings", "1"]);
    assert_eq!(above.status.code(), Some(1), "{}", combined(&above));
    let none = lint(dir.path(), &["--max-warnings", "0"]);
    assert_eq!(none.status.code(), Some(1), "{}", combined(&none));
}

#[test]
fn a_run_that_did_not_verify_exits_2_under_any_gate() {
    let dir = repo_with_two_warnings();
    std::fs::write(dir.path().join("App.csproj"), "<Project/>\n").expect("write fixture");
    let output = Command::new(POLY)
        .args([
            "lint",
            "--workspace",
            "never",
            "--no-cache",
            "--fail-on",
            "warning",
            "--max-skips",
            "0",
            "a.py",
            "App.csproj",
        ])
        .current_dir(dir.path())
        .output()
        .expect("run poly");
    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(combined(&output).contains("skipped (limit 0)"), "{}", combined(&output));
}

#[test]
fn the_gate_names_what_it_counted_on_stderr() {
    let dir = repo_with_two_warnings();
    let output = lint(dir.path(), &["--max-warnings", "1"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("error: 2 warnings exceed --max-warnings 1"),
        "stderr: {stderr}"
    );
    let output = lint(dir.path(), &["--fail-on", "warning"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("error: 2 findings at or above warning (--fail-on warning)"),
        "stderr: {stderr}"
    );
}
