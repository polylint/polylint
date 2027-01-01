//! End-to-end coverage of `--report-scope files|hunks|lines [--hunk-context N]` on `poly lint`.
//!
//! The main fixture is a real git repository whose Python file starts with eight unused imports, so
//! ruff reports one `F401` per line. A commit edits one of them, which makes "which findings are
//! reported" observable by line number.
#![cfg(unix)]
// The helpers serve tests gated on `all-engines`, which a core build compiles out.
#![cfg_attr(not(feature = "all-engines"), allow(dead_code))]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// The base file: unused imports on lines 1 to 8, then a use of nothing.
fn base_source() -> String {
    let mut source = (1..=8)
        .map(|n| format!("import mod_{n}\n"))
        .collect::<Vec<_>>()
        .concat();
    source.push_str("x = 1\n");
    source
}

/// The base file with line 5 replaced, which is the only line the change touches.
fn edited_source() -> String {
    base_source().replace("import mod_5\n", "import mod_five\n")
}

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

/// A repository holding `name` with the given source, and the base commit's SHA.
fn repo(name: &str, source: &str) -> (TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("poly.toml"), "").expect("write poly.toml");
    std::fs::write(root.join(name), source).expect("write source");
    let base = commit_all(root, "base");
    (dir, base)
}

/// The repository after the change commit: line 5 of `a.py` is edited.
fn changed_repo() -> (TempDir, String) {
    let (dir, base) = repo("a.py", &base_source());
    std::fs::write(dir.path().join("a.py"), edited_source()).expect("edit source");
    commit_all(dir.path(), "edit line 5");
    (dir, base)
}

fn lint_json(root: &Path, base: &str, extra: &[&str]) -> (Output, Value) {
    let mut args = vec!["lint", "--no-cache", "--format", "json", "--changed-since", base];
    args.extend_from_slice(extra);
    let output = poly(root, &args);
    let document = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", combined(&output)));
    (output, document)
}

/// `(file, start line)` of every `F401` finding, sorted.
fn unused_import_lines(document: &Value) -> Vec<(String, u64)> {
    let mut found: Vec<(String, u64)> = document["results"]
        .as_array()
        .expect("results")
        .iter()
        .flat_map(|result| {
            let path = result["path"].as_str().expect("path").to_string();
            result["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|finding| finding["code"] == "F401")
                .map(move |finding| (path.clone(), finding["span"]["start_line"].as_u64().expect("span")))
                .collect::<Vec<_>>()
        })
        .collect();
    found.sort();
    found
}

fn out_of_scope(document: &Value) -> u64 {
    document["scope"]["out_of_scope"].as_u64().expect("scope.out_of_scope")
}

fn lines_of(found: &[(String, u64)]) -> Vec<u64> {
    found.iter().map(|(_, line)| *line).collect()
}

#[cfg(feature = "all-engines")]
#[test]
fn lines_reports_exactly_the_findings_on_changed_lines_and_counts_the_rest() {
    let (dir, base) = changed_repo();

    let (output, document) = lint_json(dir.path(), &base, &["--report-scope", "lines"]);

    assert_eq!(
        lines_of(&unused_import_lines(&document)),
        vec![5],
        "{}",
        combined(&output)
    );
    assert_eq!(out_of_scope(&document), 7, "{}", combined(&output));
    assert_eq!(document["scope"]["report_scope"], "lines");
    assert_eq!(document["scope"]["hunk_context"], 0);
    assert_eq!(
        document["results"][0]["diagnostics"][0]["in_scope"],
        true,
        "{}",
        combined(&output)
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn an_unstaged_edit_above_the_change_does_not_hide_its_finding() {
    let (dir, base) = changed_repo();
    // Three unstaged lines above the committed edit shift every finding down by three.
    let shifted = format!("x = 0\ny = 0\nz = 0\n{}", edited_source());
    std::fs::write(dir.path().join("a.py"), shifted).expect("unstaged edit");

    let (output, document) = lint_json(dir.path(), &base, &["--report-scope", "lines"]);

    assert_eq!(
        lines_of(&unused_import_lines(&document)),
        vec![8],
        "{}",
        combined(&output)
    );
    assert!(out_of_scope(&document) > 0, "{}", combined(&output));
}

#[cfg(feature = "all-engines")]
#[test]
fn hunks_with_context_adds_the_findings_within_that_many_lines() {
    let (dir, base) = changed_repo();

    let (output, document) = lint_json(dir.path(), &base, &["--report-scope", "hunks", "--hunk-context", "2"]);

    assert_eq!(
        lines_of(&unused_import_lines(&document)),
        vec![3, 4, 5, 6, 7],
        "{}",
        combined(&output)
    );
    assert_eq!(out_of_scope(&document), 3, "{}", combined(&output));
    assert_eq!(document["scope"]["hunk_context"], 2);
}

#[cfg(feature = "all-engines")]
#[test]
fn hunks_without_context_reports_only_the_hunk() {
    let (dir, base) = changed_repo();

    let (output, document) = lint_json(dir.path(), &base, &["--report-scope", "hunks"]);

    assert_eq!(
        lines_of(&unused_import_lines(&document)),
        vec![5],
        "{}",
        combined(&output)
    );
    assert_eq!(out_of_scope(&document), 7);
}

#[cfg(feature = "all-engines")]
#[test]
fn a_renamed_and_partially_edited_file_maps_to_the_right_lines() {
    let (dir, base) = repo("old.py", &base_source());
    let root = dir.path();
    git(root, &["mv", "old.py", "new.py"]);
    std::fs::write(root.join("new.py"), edited_source()).expect("edit source");
    commit_all(root, "rename and edit line 5");

    let (output, document) = lint_json(root, &base, &["--report-scope", "lines"]);

    assert_eq!(
        unused_import_lines(&document),
        vec![("new.py".to_string(), 5)],
        "{}",
        combined(&output)
    );
    assert_eq!(out_of_scope(&document), 7, "{}", combined(&output));
}

#[cfg(feature = "all-engines")]
#[test]
fn a_run_with_every_finding_out_of_scope_exits_0_and_counts_them() {
    let (dir, base) = repo("a.py", &base_source());
    let root = dir.path();
    std::fs::write(root.join("a.py"), base_source().replace("x = 1\n", "x = 2\n")).expect("edit source");
    commit_all(root, "edit the last line");

    let (_, unscoped) = lint_json(root, &base, &[]);
    let (output, document) = lint_json(root, &base, &["--report-scope", "lines"]);

    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert!(unused_import_lines(&document).is_empty(), "{}", combined(&output));
    assert!(document["results"].as_array().expect("results").is_empty());
    assert!(out_of_scope(&document) >= 8, "{}", combined(&output));
    assert_eq!(
        out_of_scope(&document),
        unscoped["results"][0]["diagnostics"]
            .as_array()
            .expect("findings")
            .len() as u64,
        "every unscoped finding is counted"
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn scoped_debug_retains_engine_evidence_when_every_finding_is_out_of_scope() {
    let source = "import mod_1\n\nx = 1\n";
    let (dir, base) = repo("a.py", source);
    let root = dir.path();
    std::fs::write(root.join("a.py"), source.replace("x = 1", "x = 2")).expect("edit source");
    commit_all(root, "edit the last line");

    let (output, unscoped) = lint_json(root, &base, &["--only", "ruff"]);
    assert_eq!(unscoped["summary"]["checked"], 1, "{}", combined(&output));
    assert_eq!(unused_import_lines(&unscoped), vec![("a.py".to_string(), 1)]);
    assert_eq!(
        unscoped["results"][0]["diagnostics"]
            .as_array()
            .expect("findings")
            .len(),
        1
    );

    let empty = serde_json::json!([]);
    for mode in ["lines", "hunks"] {
        let args = ["--only", "ruff", "--report-scope", mode];
        let (output, compact) = lint_json(root, &base, &args);
        assert_eq!(output.status.code(), Some(0), "{mode}: {}", combined(&output));
        assert_eq!(compact["summary"]["checked"], 1, "{mode}: {}", combined(&output));
        assert_eq!(out_of_scope(&compact), 1, "{mode}: {}", combined(&output));
        assert_eq!(compact["results"], empty, "{mode}: {}", combined(&output));

        let (output, debug) = lint_json(root, &base, &["--only", "ruff", "--report-scope", mode, "--debug"]);
        assert_eq!(output.status.code(), Some(0), "{mode}: {}", combined(&output));
        assert_eq!(debug["summary"], compact["summary"], "{mode}: {}", combined(&output));
        assert_eq!(out_of_scope(&debug), 1, "{mode}: {}", combined(&output));
        let results = debug["results"].as_array().expect("debug file results");
        assert_eq!(results.len(), 1, "{mode}: {}", combined(&output));
        let file = &results[0];
        assert_eq!(file["path"], "a.py");
        assert_eq!(file["diagnostics"], empty);
        let engines = file["debug"]["engines"].as_array().expect("per-file engine executions");
        assert_eq!(engines.len(), 1);
        assert_eq!(engines[0]["engine"], "ruff");
        assert_eq!(engines[0]["cache_hit"], false);
    }
}

#[cfg(feature = "all-engines")]
#[test]
fn a_run_with_a_finding_in_scope_exits_1() {
    let (dir, base) = changed_repo();

    let (output, _) = lint_json(dir.path(), &base, &["--report-scope", "lines"]);

    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
}

#[cfg(feature = "all-engines")]
#[test]
fn output_is_unchanged_without_report_scope() {
    let (dir, base) = changed_repo();

    let (output, document) = lint_json(dir.path(), &base, &[]);

    assert_eq!(unused_import_lines(&document).len(), 8, "{}", combined(&output));
    assert!(document.get("scope").is_none(), "no scope block: {}", combined(&output));
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("in_scope"),
        "no per-finding marker: {}",
        combined(&output)
    );
}

#[cfg(feature = "all-engines")]
#[test]
fn files_scope_reports_every_finding_of_a_changed_file_and_the_scope_block() {
    let (dir, base) = changed_repo();

    let (output, document) = lint_json(dir.path(), &base, &["--report-scope", "files"]);

    assert_eq!(unused_import_lines(&document).len(), 8, "{}", combined(&output));
    assert_eq!(out_of_scope(&document), 0);
    assert_eq!(document["scope"]["report_scope"], "files");
}

#[cfg(feature = "all-engines")]
#[test]
fn toon_output_carries_the_scope_block() {
    let (dir, base) = changed_repo();

    let output = poly(
        dir.path(),
        &[
            "lint",
            "--no-cache",
            "--format",
            "toon",
            "--changed-since",
            &base,
            "--report-scope",
            "lines",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(stdout.contains("scope:"), "got:\n{}", combined(&output));
    assert!(stdout.contains("out_of_scope: 7"), "got:\n{}", combined(&output));
    assert!(stdout.contains("report_scope: lines"), "got:\n{}", combined(&output));
}

#[test]
fn hunk_context_is_an_error_for_lines_and_files() {
    let (dir, base) = changed_repo();

    for mode in ["lines", "files"] {
        let output = poly(
            dir.path(),
            &[
                "lint",
                "--changed-since",
                &base,
                "--report-scope",
                mode,
                "--hunk-context",
                "2",
            ],
        );

        assert_eq!(output.status.code(), Some(2), "{mode}: {}", combined(&output));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--hunk-context only applies to --report-scope hunks"),
            "{mode}: got:\n{}",
            combined(&output)
        );
    }
}

#[test]
fn hunk_context_requires_report_scope() {
    let (dir, base) = changed_repo();

    let output = poly(dir.path(), &["lint", "--changed-since", &base, "--hunk-context", "2"]);

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--report-scope"),
        "got:\n{}",
        combined(&output)
    );
}

#[test]
fn report_scope_requires_changed_since() {
    let (dir, _) = changed_repo();

    let output = poly(dir.path(), &["lint", "--report-scope", "lines"]);

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--changed-since"),
        "got:\n{}",
        combined(&output)
    );
}

#[test]
fn report_scope_conflicts_with_fix() {
    let (dir, base) = changed_repo();

    let output = poly(
        dir.path(),
        &["lint", "--changed-since", &base, "--report-scope", "lines", "--fix"],
    );

    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot be used with"),
        "got:\n{}",
        combined(&output)
    );
}
