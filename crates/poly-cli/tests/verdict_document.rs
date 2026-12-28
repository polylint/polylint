//! The `verdict` object of the `--format json` document against the process exit code.
//!
//! For a run whose exit code depends only on the run, `verdict.status` is the outcome the exit
//! code reports: `clean` 0, `findings` 1, `not_verified` 2. A run that is not verified still says
//! whether it found anything, and every skip carries a machine `kind` beside its prose reason.
#![cfg(unix)]
// The helpers serve tests gated on `all-engines`, which a core build compiles out.
#![cfg_attr(not(feature = "all-engines"), allow(dead_code))]

use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// No poly engine claims `.csproj`, so naming it records a `no_engine` skip.
const CSPROJ: &str = "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n";

fn repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let write = |name: &str, body: &str| std::fs::write(dir.path().join(name), body).expect("write fixture");
    write("App.csproj", CSPROJ);
    write("clean.py", "x = 1\n");
    write("drift.py", "x=1\n");
    dir
}

/// The exit code and the stdout document of `poly <args>`.
fn run(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(POLY)
        .args(args)
        .current_dir(root)
        .output()
        .expect("run poly");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let document = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("not JSON ({e}):\n{stdout}"));
    (output.status.code().expect("exit code"), document)
}

fn reason_kinds(document: &Value) -> Vec<&str> {
    document["verdict"]["reasons"]
        .as_array()
        .expect("reasons")
        .iter()
        .map(|reason| reason["kind"].as_str().expect("kind"))
        .collect()
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn a_clean_run_is_status_clean_and_exits_zero() {
    let dir = repo();
    let (code, document) = run(
        dir.path(),
        &["lint", "--format", "json", "--workspace", "never", "clean.py"],
    );
    assert_eq!(code, 0);
    assert_eq!(document["verdict"]["status"], "clean");
    assert_eq!(document["verdict"]["findings"], false);
    assert!(reason_kinds(&document).is_empty());
}

#[cfg(feature = "all-engines")]
#[test]
fn clean_lint_reports_uncached_ruff_execution_only_in_debug_json() {
    let dir = repo();
    let mut args = vec![
        "lint",
        "--offline",
        "--workspace",
        "never",
        "--only",
        "ruff",
        "--no-cache",
        "--format",
        "json",
        "clean.py",
    ];
    let (code, compact) = run(dir.path(), &args);
    let empty = serde_json::json!([]);
    assert_eq!(code, 0);
    assert_eq!(compact["summary"]["checked"], 1);
    assert_eq!(compact["summary"]["skipped"], 0);
    assert_eq!(compact["summary"]["errored"], 0);
    assert_eq!(compact["verdict"]["status"], "clean");
    assert_eq!(compact["results"], empty);

    args.push("--debug");
    let (code, debug) = run(dir.path(), &args);
    assert_eq!(code, 0);
    assert_eq!(debug["summary"], compact["summary"]);
    assert_eq!(debug["verdict"], compact["verdict"]);
    assert_eq!(debug["errors"], empty);
    assert_eq!(debug["skipped"], empty);
    let results = debug["results"].as_array().expect("debug file results");
    assert_eq!(
        results.len(),
        1,
        "debug JSON must retain the clean file's engine evidence"
    );
    let file = &results[0];
    assert_eq!(file["path"], "clean.py");
    assert_eq!(file["diagnostics"], empty);
    let engines = file["debug"]["engines"].as_array().expect("per-file engine executions");
    assert_eq!(engines.len(), 1);
    assert_eq!(engines[0]["engine"], "ruff");
    assert_eq!(engines[0]["cache_hit"], false);
}

#[cfg(feature = "all-engines")]
#[test]
fn formatting_drift_is_status_findings_and_exits_one() {
    let dir = repo();
    let (code, document) = run(dir.path(), &["fmt", "--format", "json", "drift.py"]);
    assert_eq!(code, 1);
    assert_eq!(document["verdict"]["status"], "findings");
    assert_eq!(document["verdict"]["findings"], true);
}

#[cfg(feature = "all-engines")]
#[test]
fn a_skip_is_free_without_a_budget_and_carries_its_kind() {
    let dir = repo();
    let (code, document) = run(
        dir.path(),
        &["lint", "--format", "json", "--workspace", "never", "App.csproj"],
    );
    assert_eq!(code, 0);
    assert_eq!(document["verdict"]["status"], "clean");
    assert_eq!(document["skipped"][0]["kind"], "no_engine");
    assert_eq!(
        document["skipped"][0]["reason"],
        "no matching engine for this file type"
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn skips_over_the_budget_are_not_verified_and_exit_two() {
    let dir = repo();
    let args = [
        "lint",
        "--format",
        "json",
        "--workspace",
        "never",
        "--deny-skips",
        "App.csproj",
    ];
    let (code, document) = run(dir.path(), &args);
    assert_eq!(code, 2);
    assert_eq!(document["verdict"]["status"], "not_verified");
    assert_eq!(reason_kinds(&document), ["skips_over_budget"]);
    assert_eq!(document["verdict"]["reasons"][0]["count"], 1);
}

/// Drift in one file and a charged skip in another: the status is `not_verified`, as the exit
/// code is, and `findings` still says there was drift.
#[cfg(feature = "all-engines")]
#[test]
fn a_not_verified_run_still_reports_its_findings() {
    let dir = repo();
    let args = ["fmt", "--format", "json", "--deny-skips", "App.csproj", "drift.py"];
    let (code, document) = run(dir.path(), &args);
    assert_eq!(code, 2);
    assert_eq!(document["verdict"]["status"], "not_verified");
    assert_eq!(document["verdict"]["findings"], true);
    assert_eq!(reason_kinds(&document), ["skips_over_budget"]);
}
