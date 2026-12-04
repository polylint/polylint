//! Commands that never read a grammar must run when the grammar cache root is unusable.
//!
//! `poly doctor` and `poly config` are how a user inspects an environment whose grammar cache
//! cannot be used, so making grammar preparation fatal for them would leave no way to diagnose it.
//! These shell out to the built binary because the guarantee is about which commands reach
//! `poly_grammar::prepare` at all, before any subcommand work begins.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// A repo directory holding a minimal `poly.toml`, marked as a repository root so the
/// hierarchical cascade (ADR 0018) resolves it.
fn repo() -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    std::fs::write(tmp.path().join("poly.toml"), "").expect("write poly.toml");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git");
    tmp
}

/// A grammar cache root that cannot be created: a path *below* a regular file, so
/// `create_dir_all` fails with `ENOTDIR` for any user, root included.
fn unusable_cache_root(dir: &Path) -> PathBuf {
    let blocked = dir.join("not-a-directory");
    std::fs::write(&blocked, "").expect("write blocking file");
    blocked.join("grammars")
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(POLY)
        .args(args)
        .current_dir(cwd)
        .env("POLY_GRAMMAR_CACHE", unusable_cache_root(cwd))
        .output()
        .expect("poly invocation")
}

/// The control: a command that reads grammars still refuses the unusable root, which proves the
/// environment variable is in effect and the diagnostic assertions below are not vacuous.
#[test]
fn lint_refuses_an_unusable_grammar_cache() {
    let repo = repo();
    std::fs::write(repo.path().join("main.py"), "x = 1\n").expect("write source");

    let output = run(repo.path(), &["lint", "--workspace", "never", "main.py"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("grammar cache unavailable"), "{stderr}");
}

/// Metrics parses each file for its symbols, so it reads grammars like lint does and must set up
/// the cache (and a mirror) the same way — the allowlist behind [`needs_grammar_cache`] is what
/// keeps it from silently using the pack's own cache directory instead.
#[test]
fn metrics_refuses_an_unusable_grammar_cache() {
    let repo = repo();
    std::fs::write(repo.path().join("main.py"), "x = 1\n").expect("write source");

    let output = run(repo.path(), &["metrics", "main.py"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("grammar cache unavailable"), "{stderr}");
}

#[test]
fn config_show_runs_with_an_unusable_grammar_cache() {
    let repo = repo();
    let output = run(repo.path(), &["config", "show"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "poly config show failed: {stderr}");
    assert!(
        !stderr.contains("grammar cache"),
        "config show must not prepare the grammar cache: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.trim().is_empty(), "config show prints the effective config");
}

#[test]
fn doctor_runs_with_an_unusable_grammar_cache() {
    let repo = repo();
    let output = run(repo.path(), &["doctor", "--format", "json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("grammar cache"),
        "doctor must not prepare the grammar cache: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str::<serde_json::Value>(&stdout).expect("doctor --format json is valid JSON");
}
