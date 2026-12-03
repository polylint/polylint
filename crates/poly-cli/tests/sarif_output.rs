//! End-to-end coverage for `poly lint --format sarif`: the log validates against the bundled
//! SARIF 2.1.0 schema, and every command that is not `lint` rejects the format.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");
const SCHEMA: &str = include_str!("../../poly-core/src/report/sarif/sarif-schema-2.1.0.json");

fn poly(root: &Path, args: &[&str]) -> Output {
    Command::new(POLY)
        .args(args)
        .current_dir(root)
        .output()
        .expect("run poly")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Parse stdout as the single SARIF document and check it against the schema.
fn validated_log(output: &Output) -> Value {
    let log: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not one JSON document ({error}): {}", stdout(output)));
    let schema: Value = serde_json::from_str(SCHEMA).expect("bundled schema parses");
    let validator = jsonschema::validator_for(&schema).expect("bundled schema compiles");
    let errors: Vec<String> = validator.iter_errors(&log).map(|error| error.to_string()).collect();
    assert!(errors.is_empty(), "SARIF schema violations: {errors:#?}\n{log:#}");
    log
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn lint_writes_a_schema_valid_log_with_relative_results() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("a.py"), "import os\n").expect("write a.py");
    let output = poly(
        dir.path(),
        &["lint", "--workspace", "never", "--no-cache", "--format", "sarif", "."],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let log = validated_log(&output);
    assert_eq!(log["version"], "2.1.0");
    let run = &log["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "poly");
    assert_eq!(run["invocations"][0]["executionSuccessful"], true);
    let results = run["results"].as_array().expect("results");
    assert!(!results.is_empty(), "the unused import is reported: {log:#}");
    for result in results {
        let uri = result["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
            .as_str()
            .expect("uri");
        assert_eq!(uri, "a.py");
        assert!(result["locations"][0]["physicalLocation"]["region"]["startLine"].as_u64() >= Some(1));
        let index = usize::try_from(result["ruleIndex"].as_u64().expect("ruleIndex")).expect("index");
        assert_eq!(run["tool"]["driver"]["rules"][index]["id"], result["ruleId"]);
    }
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn lint_of_a_clean_tree_writes_a_valid_log_without_results() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("ok.py"), "x = 1\n").expect("write ok.py");
    let output = poly(
        dir.path(),
        &["lint", "--workspace", "never", "--no-cache", "--format", "sarif", "."],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let log = validated_log(&output);
    assert_eq!(log["runs"][0]["results"], Value::Array(Vec::new()));
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn a_run_over_its_skip_budget_makes_the_invocation_unsuccessful() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("bad.py"), b"x = 1\n\xff\xfe not utf-8\n").expect("write bad.py");
    let output = poly(
        dir.path(),
        &[
            "lint",
            "--workspace",
            "never",
            "--no-cache",
            "--max-skips",
            "0",
            "--format",
            "sarif",
            "bad.py",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let log = validated_log(&output);
    let invocation = &log["runs"][0]["invocations"][0];
    assert_eq!(invocation["executionSuccessful"], false);
    let notifications = invocation["toolExecutionNotifications"]
        .as_array()
        .expect("notifications");
    assert!(
        notifications.iter().any(|n| n["message"]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("skipped bad.py"))),
        "the skipped file is a notification: {invocation:#}"
    );
}

#[test]
fn commands_other_than_lint_reject_sarif() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("a.py"), "x = 1\n").expect("write a.py");
    let cache = dir.path().join("cache");
    for args in [
        vec!["fmt", "--format", "sarif", "a.py"],
        vec![
            "cache",
            "--format",
            "sarif",
            "--cache-dir",
            cache.to_str().expect("utf-8"),
        ],
        vec!["components", "list", "--format", "sarif"],
        vec!["rules", "list", "--format", "sarif"],
    ] {
        let output = poly(dir.path(), &args);
        let text = stderr(&output);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {text}");
        assert!(text.contains("only supported by `poly lint`"), "{args:?}: {text}");
        assert!(
            stdout(&output).is_empty(),
            "{args:?} wrote to stdout: {}",
            stdout(&output)
        );
    }
}
