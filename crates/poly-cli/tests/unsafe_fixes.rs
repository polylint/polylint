//! End-to-end coverage for fix applicability: `poly lint --fix` applies safe fixes only, reports every
//! fix with its applicability, and `--unsafe-fixes` opts into the unsafe ones.
#![cfg(all(unix, feature = "all-engines"))]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// `unused` is assigned and never read: ruff's F841 fix deletes the assignment, which it marks unsafe
/// because the right-hand side may have side effects.
const UNUSED_LOCAL: &str = "def compute():\n    return 1\n\n\ndef run():\n    unused = compute()\n    return 2\n";

fn repo(config: Option<&str>) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("unsafe.py"), UNUSED_LOCAL).expect("write unsafe.py");
    if let Some(config) = config {
        std::fs::write(dir.path().join("poly.toml"), config).expect("write poly.toml");
    }
    dir
}

fn poly(root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(POLY);
    command.args(["lint", "--workspace", "never", "--no-cache"]);
    command.args(args);
    command.arg("unsafe.py");
    command.current_dir(root).output().expect("run poly")
}

fn contents(root: &Path) -> String {
    std::fs::read_to_string(root.join("unsafe.py")).expect("read back")
}

fn f841(output: &Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&output.stdout);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("JSON: {e}\n{text}"));
    value["results"]
        .as_array()
        .expect("results")
        .iter()
        .flat_map(|result| result["diagnostics"].as_array().cloned().unwrap_or_default())
        .find(|diagnostic| diagnostic["code"] == "F841")
        .unwrap_or_else(|| panic!("an F841 finding in:\n{text}"))
}

#[test]
fn json_reports_the_unsafe_fix_with_its_applicability() {
    let dir = repo(None);
    let finding = f841(&poly(dir.path(), &["--format", "json"]));

    assert_eq!(finding["fixes"][0]["applicability"], "unsafe", "got: {finding}");
    assert!(
        finding.get("fix").is_none(),
        "the alias carries safe fixes only: {finding}"
    );
}

#[test]
fn fix_leaves_an_unsafe_fix_alone() {
    let dir = repo(None);
    poly(dir.path(), &["--fix"]);

    assert_eq!(contents(dir.path()), UNUSED_LOCAL);
}

#[test]
fn fix_with_unsafe_fixes_applies_it() {
    let dir = repo(None);
    poly(dir.path(), &["--fix", "--unsafe-fixes"]);

    assert!(
        !contents(dir.path()).contains("unused ="),
        "got:\n{}",
        contents(dir.path())
    );
}

#[test]
fn unsafe_fixes_without_fix_is_refused() {
    let dir = repo(None);
    let output = poly(dir.path(), &["--unsafe-fixes"]);

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(contents(dir.path()), UNUSED_LOCAL);
}

#[test]
fn the_engine_option_still_applies_unsafe_fixes_without_the_flag() {
    let dir = repo(Some("version = 2\n\n[lint.python.ruff]\nunsafe_fixes = true\n"));
    poly(dir.path(), &["--fix"]);

    assert!(
        !contents(dir.path()).contains("unused ="),
        "got:\n{}",
        contents(dir.path())
    );
}
