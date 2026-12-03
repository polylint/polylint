//! End-to-end coverage of `--changed-since <rev> [--to <rev>]` on `poly lint` and `poly fmt`.
//!
//! Every fixture is a real git repository in a tempdir holding unformatted Python, so "was this
//! file selected?" is observable from the file itself: ruff rewrites it under `fmt --fix`.
//! Each selection test pairs an unchanged file with the changed ones, so a run that did nothing
//! cannot pass.
#![cfg(unix)]
// The helpers serve tests gated on `all-engines`, which a core build compiles out.
#![cfg_attr(not(feature = "all-engines"), allow(dead_code))]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

const UNFORMATTED: &str = "x   =    1\n";
const FORMATTED: &str = "x = 1\n";
/// Still unformatted, but different from `UNFORMATTED`, so a commit that edits a file changes it.
const EDITED_UNFORMATTED: &str = "y   =    2\n";
const EDITED_FORMATTED: &str = "y = 2\n";

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn write(root: &Path, name: &str, body: &str) {
    std::fs::write(root.join(name), body).expect("write fixture file");
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).expect("read fixture file")
}

fn poly(root: &Path, args: &[&str]) -> Output {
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

/// A repository whose base commit holds `a.py`, `b.py`, `gone.py` and the excluded `skip.py`,
/// all unformatted. Returns it with the base commit's SHA.
fn repo() -> (TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    write(root, "poly.toml", "[discovery]\nexclude = [\"skip.py\"]\n");
    for name in ["a.py", "b.py", "gone.py", "skip.py"] {
        write(root, name, UNFORMATTED);
    }
    let base = commit_all(root, "base");
    (dir, base)
}

/// The second commit: edits `a.py` and `skip.py`, adds `c.py`, deletes `gone.py`.
fn change(root: &Path) -> String {
    write(root, "a.py", EDITED_UNFORMATTED);
    write(root, "skip.py", EDITED_UNFORMATTED);
    write(root, "c.py", UNFORMATTED);
    std::fs::remove_file(root.join("gone.py")).expect("delete gone.py");
    commit_all(root, "change")
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn fmt_changes_only_the_files_changed_since_the_revision() {
    let (dir, base) = repo();
    let root = dir.path();
    change(root);

    let output = poly(root, &["fmt", "--fix", "--no-cache", "--changed-since", &base]);
    let text = combined(&output);

    assert_eq!(
        read(root, "a.py"),
        EDITED_FORMATTED,
        "a changed file is formatted:\n{text}"
    );
    assert_eq!(read(root, "c.py"), FORMATTED, "an added file is formatted:\n{text}");
    assert_eq!(
        read(root, "b.py"),
        UNFORMATTED,
        "an unchanged file is left alone:\n{text}"
    );
    assert_eq!(
        read(root, "skip.py"),
        EDITED_UNFORMATTED,
        "a changed but excluded file stays excluded:\n{text}"
    );
    assert!(!root.join("gone.py").exists(), "a deleted file is not resurrected");
    assert!(
        !text.contains("gone.py"),
        "a deleted file is not reported as missing:\n{text}"
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn to_selects_the_end_of_the_range() {
    let (dir, base) = repo();
    let root = dir.path();
    write(root, "a.py", EDITED_UNFORMATTED);
    let first = commit_all(root, "first");
    write(root, "b.py", EDITED_UNFORMATTED);
    commit_all(root, "second");

    let output = poly(
        root,
        &["fmt", "--fix", "--no-cache", "--changed-since", &base, "--to", &first],
    );
    let text = combined(&output);

    assert_eq!(read(root, "a.py"), EDITED_FORMATTED, "in the range:\n{text}");
    assert_eq!(
        read(root, "b.py"),
        EDITED_UNFORMATTED,
        "changed after `--to`, so out of the range:\n{text}"
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn uncommitted_modifications_are_not_part_of_the_range() {
    let (dir, base) = repo();
    let root = dir.path();
    change(root);
    write(root, "b.py", EDITED_UNFORMATTED);
    write(root, "untracked.py", UNFORMATTED);

    let output = poly(root, &["fmt", "--fix", "--no-cache", "--changed-since", &base]);
    let text = combined(&output);

    assert_eq!(
        read(root, "b.py"),
        EDITED_UNFORMATTED,
        "unstaged edit is skipped:\n{text}"
    );
    assert_eq!(
        read(root, "untracked.py"),
        UNFORMATTED,
        "untracked file is skipped:\n{text}"
    );
    assert_eq!(
        read(root, "a.py"),
        EDITED_FORMATTED,
        "the committed change ran:\n{text}"
    );
}

#[test]
fn an_empty_range_lints_nothing_and_says_so() {
    let (dir, base) = repo();
    let root = dir.path();

    let output = poly(root, &["lint", "--no-cache", "--changed-since", &base]);

    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("note: no changed files between {base} and HEAD")),
        "got:\n{stderr}"
    );
}

#[test]
fn an_empty_range_still_emits_the_document() {
    let (dir, base) = repo();
    let root = dir.path();

    let output = poly(
        root,
        &["lint", "--no-cache", "--changed-since", &base, "--format", "json"],
    );

    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("a structured run always emits a document");
    assert_eq!(value["summary"]["checked"], 0, "{value}");
    assert_eq!(value["results"], serde_json::json!([]), "{value}");
}

#[test]
fn a_range_that_only_deletes_files_counts_as_empty() {
    let (dir, base) = repo();
    let root = dir.path();
    std::fs::remove_file(root.join("gone.py")).expect("delete gone.py");
    commit_all(root, "delete");

    let output = poly(root, &["fmt", "--no-cache", "--changed-since", &base]);

    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("note: no changed files between"),
        "got:\n{}",
        combined(&output)
    );
}

#[test]
fn an_unknown_revision_exits_2_and_writes_nothing() {
    let (dir, _) = repo();
    let root = dir.path();

    let output = poly(root, &["fmt", "--fix", "--no-cache", "--changed-since", "no-such-rev"]);

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("error: --changed-since: revision `no-such-rev` does not resolve to a commit"),
        "got:\n{}",
        combined(&output)
    );
    assert_eq!(read(root, "a.py"), UNFORMATTED);
}

#[test]
fn a_directory_outside_a_repository_exits_2() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "poly.toml", "");
    write(dir.path(), "a.py", UNFORMATTED);

    let output = poly(dir.path(), &["lint", "--no-cache", "--changed-since", "HEAD"]);

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("is not inside a git repository"),
        "got:\n{}",
        combined(&output)
    );
}

#[test]
fn a_shallow_clone_without_the_revision_exits_2() {
    let (origin, _) = repo();
    change(origin.path());
    let clone = tempfile::tempdir().expect("tempdir");
    let url = format!("file://{}", origin.path().display());
    git(clone.path(), &["clone", "-q", "--depth", "1", &url, "work"]);
    let work = clone.path().join("work");

    let output = poly(&work, &["lint", "--no-cache", "--changed-since", "HEAD~1"]);

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("shallow clone"),
        "got:\n{}",
        combined(&output)
    );
}

#[test]
fn named_paths_and_changed_since_are_mutually_exclusive() {
    let (dir, base) = repo();

    let output = poly(dir.path(), &["lint", "--changed-since", &base, "a.py"]);

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot be used with"),
        "got:\n{}",
        combined(&output)
    );
}

#[test]
fn to_requires_changed_since() {
    let (dir, _) = repo();

    let output = poly(dir.path(), &["lint", "--to", "HEAD"]);

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--changed-since"),
        "got:\n{}",
        combined(&output)
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn a_change_scoped_lint_skips_the_whole_project_phase_with_the_path_scoped_note() {
    let (dir, base) = repo();
    let root = dir.path();
    change(root);

    let output = poly(root, &["lint", "--no-cache", "--changed-since", &base]);

    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("note: whole-project phase skipped for path-scoped run (pass --workspace always to include it)"),
        "got:\n{}",
        combined(&output)
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn workspace_always_runs_the_whole_project_phase_for_a_change_scoped_lint() {
    let (dir, base) = repo();
    let root = dir.path();
    change(root);

    let output = poly(
        root,
        &["lint", "--no-cache", "--workspace", "always", "--changed-since", &base],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stderr.contains("note: whole-project phase covers the entire repository, not just the named paths"),
        "got:\n{}",
        combined(&output)
    );
    assert!(!stderr.contains("whole-project phase skipped"), "got:\n{stderr}");
}
