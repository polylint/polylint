//! The whole-project phase's result is part of the `json` / `toon` document, so a
//! consumer reading stdout alone can tell why the run exited 1.
//!
//! Driven through the shipped binary, which a core-only build cannot run: a dev build embeds no
//! component lock, so a discovered file fails as `incompatible` before the phase's verdict counts.
#![cfg(all(unix, feature = "bundled-mcp"))]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

fn repo(config: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    // A plain `.txt` file: this is a whole-project test, so the per-file tier must not be the
    // thing that decides the exit code. A core-only build embeds no component lock, and a Python
    // file there fails the run as `incompatible` before the phase's verdict is reached.
    std::fs::write(dir.path().join("ok.txt"), "plain text\n").expect("write");
    std::fs::write(dir.path().join("poly.toml"), config).expect("write config");
    dir
}

fn lint(repo: &Path, trust: bool, args: &[&str]) -> Output {
    let mut command = Command::new(POLY);
    command
        .args(["lint", "--no-cache", "."])
        .args(args)
        .current_dir(repo)
        .env("POLY_CACHE_HOME", repo.join(".cache-home"))
        .env("POLY_CONFIG_HOME", repo.join(".config-home"))
        .env("POLY_OFFLINE", "1")
        .env("NO_COLOR", "1")
        .env_remove("POLY_TRUST");
    if trust {
        command.env("POLY_TRUST", "1");
    }
    command.output().expect("poly invocation")
}

fn document(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is one JSON document: {e}\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

/// Both configs exclude `poly.toml`: a dev build embeds no component lock to lint it with.
const FAILING: &str = r#"
[discovery]
exclude = ["poly.toml"]
[hooks.pre-commit.commands.fail]
run = '''printf '\033[31mboom\033[0m\n'; false'''
workspace = true
"#;

const PASSING: &str = r#"
[discovery]
exclude = ["poly.toml"]
[hooks.pre-commit.commands.fine]
run = "true"
workspace = true
"#;

#[test]
fn a_failing_tool_is_in_the_json_document_and_matches_the_exit_code() {
    let dir = repo(FAILING);
    let output = lint(dir.path(), true, &["--workspace", "always", "--format", "json"]);
    assert_eq!(output.status.code(), Some(1));
    let doc = document(&output);
    assert_eq!(doc["summary"]["errored"], 0);
    let phase = &doc["whole_project"];
    assert_eq!(phase["passed"], false);
    let tool = &phase["tools"][0];
    assert_eq!(tool["id"], "fail");
    assert_eq!(tool["failed"], true);
    assert_eq!(tool["output"], "boom\n");
}

#[test]
fn a_passing_tool_is_listed_and_the_exit_code_is_zero() {
    let dir = repo(PASSING);
    let output = lint(dir.path(), true, &["--workspace", "always", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let phase = &document(&output)["whole_project"];
    assert_eq!(phase["passed"], true);
    assert_eq!(phase["tools"][0]["failed"], false);
}

#[test]
fn the_toon_document_carries_the_phase_too() {
    let dir = repo(FAILING);
    let output = lint(dir.path(), true, &["--workspace", "always", "--format", "toon"]);
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("whole_project"), "{stdout}");
    assert!(stdout.contains("boom"), "{stdout}");
}

#[test]
fn a_fix_run_carries_the_phase_after_it_ran_sequentially() {
    let dir = repo(FAILING);
    let output = lint(
        dir.path(),
        true,
        &["--workspace", "always", "--fix", "--format", "json"],
    );
    assert_eq!(output.status.code(), Some(1));
    let phase = &document(&output)["whole_project"];
    assert_eq!(phase["fixed"], true);
    assert_eq!(phase["tools"][0]["id"], "fail");
}

#[test]
fn a_run_without_the_phase_has_no_whole_project_key() {
    let dir = repo(FAILING);
    let output = lint(dir.path(), true, &["--workspace", "never", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(document(&output).get("whole_project").is_none());
}

#[test]
fn a_trust_withheld_phase_is_recorded_as_untrusted() {
    let dir = repo(FAILING);
    let output = lint(dir.path(), false, &["--workspace", "always", "--format", "json"]);
    let phase = &document(&output)["whole_project"];
    assert!(
        phase["untrusted"].as_str().is_some_and(|s| s.contains("untrusted")),
        "{phase}"
    );
    assert_eq!(phase["tools"].as_array().map(Vec::len), Some(0));
}
