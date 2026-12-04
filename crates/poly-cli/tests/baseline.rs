//! `poly baseline write` and `poly lint --baseline`, end to end (ADR 0108).
//!
//! The fixture uses the opt-in `typos` engine: a misspelling is a finding whose fingerprint
//! follows the normalised line text, so moving the line keeps the fingerprint and editing the
//! line changes it. `--fail-on warning` makes those warnings gate, which is otherwise the default
//! error-only gate.
#![cfg(all(unix, feature = "all-engines"))]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// A repository whose only finding is the misspelling on the first line.
fn repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("poly.toml"), "[engines.typos]\nenabled = true\n").expect("write config");
    std::fs::write(dir.path().join("a.py"), "# teh\nx = 1\n").expect("write fixture");
    dir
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

fn baseline(root: &Path, extra: &[&str]) {
    let mut args = vec!["baseline", "write", "-o", "poly.baseline.json"];
    args.extend_from_slice(extra);
    let output = poly(root, &args);
    assert!(output.status.success(), "baseline write failed: {}", combined(&output));
}

/// Lint `paths` as JSON against the baseline and return the document.
fn lint(root: &Path, paths: &[&str]) -> (Value, Output) {
    lint_with(root, &[], paths)
}

/// [`lint`], with extra flags such as `--exclude` or `--max-warnings` before the paths.
fn lint_with(root: &Path, extra: &[&str], paths: &[&str]) -> (Value, Output) {
    let mut args = vec![
        "lint",
        "--format",
        "json",
        "--workspace",
        "never",
        "--no-cache",
        "--fail-on",
        "warning",
        "--baseline",
        "poly.baseline.json",
        "--baseline-fail-on",
        "new",
    ];
    args.extend_from_slice(extra);
    args.extend_from_slice(paths);
    let output = poly(root, &args);
    let document: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (document, output)
}

fn baseline_findings(root: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(root.join("poly.baseline.json")).expect("read baseline");
    let document: Value = serde_json::from_str(&text).expect("baseline is JSON");
    document["findings"].as_array().expect("findings array").clone()
}

#[test]
fn an_unchanged_tree_reports_no_new_findings_and_passes() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    assert_eq!(baseline_findings(dir.path()).len(), 1, "the misspelling is recorded");

    let (document, output) = lint(dir.path(), &["a.py"]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(document["summary"]["new"], 0, "{document}");
    assert_eq!(document["summary"]["existing"], 1, "{document}");
    assert_eq!(document["baseline"]["configs_match"], true, "{document}");
    assert_eq!(document["baseline"]["scope_match"], true, "{document}");
    assert_eq!(document["results"][0]["diagnostics"][0]["baseline"], "existing");
}

#[test]
fn moving_unrelated_lines_keeps_a_finding_existing() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::write(dir.path().join("a.py"), "# a new header\n\n# teh\nx = 1\n").expect("move the finding down");

    let (document, output) = lint(dir.path(), &["a.py"]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(document["summary"]["new"], 0, "{document}");
    assert_eq!(document["summary"]["existing"], 1, "{document}");
}

#[test]
fn editing_the_offending_line_makes_the_finding_new() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::write(dir.path().join("a.py"), "# teh word\nx = 1\n").expect("edit the line around the finding");

    let (document, output) = lint(dir.path(), &["a.py"]);
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
    assert_eq!(document["summary"]["new"], 1, "{document}");
    assert_eq!(document["summary"]["existing"], 0, "{document}");
    assert_eq!(document["summary"]["fixed_since_baseline"], 1, "{document}");
    assert_eq!(document["results"][0]["diagnostics"][0]["baseline"], "new");
    assert_eq!(
        document["verdict"]["status"], "findings",
        "a new warning past --fail-on is what exits 1, so the document cannot say clean: {document}"
    );
    assert_eq!(document["verdict"]["findings"], true, "{document}");
}

#[test]
fn a_new_warning_over_max_warnings_is_findings_in_the_document() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    // Two of the three identical lines are occurrences the baseline never recorded.
    std::fs::write(dir.path().join("a.py"), "# teh\n# teh\n# teh\nx = 1\n").expect("add new findings");

    let (document, output) = lint_with(dir.path(), &["--max-warnings", "1"], &["a.py"]);
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
    assert_eq!(document["summary"]["new"], 2, "{document}");
    assert_eq!(
        document["verdict"]["status"], "findings",
        "--max-warnings decides the exit code, so the document states the same outcome: {document}"
    );
}

#[test]
fn a_finding_in_an_excluded_file_is_outside_scope_not_fixed() {
    let dir = repo();
    std::fs::write(dir.path().join("b.py"), "# teh\nx = 1\n").expect("a second file with a finding");
    baseline(dir.path(), &["a.py", "b.py"]);
    assert_eq!(baseline_findings(dir.path()).len(), 2, "both files are recorded");

    // The baseline's scope still names `b.py`; only discovery's exclusion keeps it unchecked.
    let (document, output) = lint_with(dir.path(), &["--exclude", "b.py"], &["a.py", "b.py"]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(
        document["summary"]["fixed_since_baseline"], 0,
        "the excluded file was never checked, so its absence proves nothing: {document}"
    );
    assert_eq!(document["baseline"]["outside_scope"], 1, "{document}");
    assert_eq!(
        document["summary"]["existing"], 1,
        "the file that was checked still matches"
    );
}

#[test]
fn a_fixed_finding_appears_under_fixed_since_baseline() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::write(dir.path().join("a.py"), "# the\nx = 1\n").expect("fix the misspelling");

    let (document, output) = lint(dir.path(), &["a.py"]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(document["summary"]["new"], 0, "{document}");
    assert_eq!(document["summary"]["fixed_since_baseline"], 1, "{document}");
    assert_eq!(document["fixed_since_baseline"][0]["path"], "a.py", "{document}");
    assert!(
        document["fixed_since_baseline"][0]["rule_id"].as_str().is_some(),
        "the entry stays readable without decoding the fingerprint: {document}"
    );
}

#[test]
fn two_identical_findings_are_distinguished_and_removing_the_first_shifts_the_second() {
    let dir = repo();
    std::fs::write(dir.path().join("a.py"), "# teh\n# teh\nx = 1\n").expect("two identical lines");
    baseline(dir.path(), &["a.py"]);

    let findings = baseline_findings(dir.path());
    assert_eq!(findings.len(), 2, "both findings are recorded: {findings:?}");
    assert_ne!(
        findings[0]["fingerprint"], findings[1]["fingerprint"],
        "the occurrence ordinal keeps identical findings apart"
    );

    let (unchanged, _) = lint(dir.path(), &["a.py"]);
    assert_eq!(unchanged["summary"]["existing"], 2, "{unchanged}");

    // Deleting the first line leaves one finding whose normalised line text is unchanged, so it is
    // the *second* occurrence's fingerprint that disappears: the remaining finding now holds the
    // ordinal the first one had. One entry reads existing, the other fixed, and none is new.
    std::fs::write(dir.path().join("a.py"), "# teh\nx = 1\n").expect("remove the first of the two");
    let (shifted, output) = lint(dir.path(), &["a.py"]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(shifted["summary"]["new"], 0, "{shifted}");
    assert_eq!(shifted["summary"]["existing"], 1, "{shifted}");
    assert_eq!(shifted["summary"]["fixed_since_baseline"], 1, "{shifted}");
}

#[test]
fn renaming_a_file_makes_its_findings_new() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::rename(dir.path().join("a.py"), dir.path().join("b.py")).expect("rename the file");

    let (document, output) = lint(dir.path(), &["b.py"]);
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
    assert_eq!(document["summary"]["new"], 1, "{document}");
    assert_eq!(document["summary"]["existing"], 0, "{document}");
    assert_eq!(document["baseline"]["scope_match"], false, "{document}");
}

#[test]
fn a_run_over_a_larger_scope_classifies_the_extra_findings_new() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::write(dir.path().join("b.py"), "# teh\n").expect("a second file with the same finding");

    let (document, output) = lint(dir.path(), &["a.py", "b.py"]);
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
    assert_eq!(document["summary"]["new"], 1, "{document}");
    assert_eq!(document["summary"]["existing"], 1, "{document}");
    assert_eq!(document["baseline"]["scope_match"], false, "{document}");
}

#[test]
fn a_config_change_is_a_note_not_an_error() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::write(
        dir.path().join("poly.toml"),
        "[engines.typos]\nenabled = true\n\n[workspace]\nrun = \"never\"\n",
    )
    .expect("change the configuration");

    let (document, output) = lint(dir.path(), &["a.py"]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(document["baseline"]["configs_match"], false, "{document}");
    assert!(
        combined(&output).contains("the configuration changed since the baseline was written"),
        "{}",
        combined(&output)
    );
}

#[test]
fn baseline_write_is_byte_stable_and_free_of_absolute_paths() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    let first = std::fs::read_to_string(dir.path().join("poly.baseline.json")).expect("read baseline");

    baseline(dir.path(), &["--update", "a.py"]);
    let second = std::fs::read_to_string(dir.path().join("poly.baseline.json")).expect("read baseline");
    assert_eq!(first, second, "two writes of an unchanged tree are byte-identical");

    assert!(
        !first.contains(&*dir.path().to_string_lossy()),
        "paths are relative to the baseline's directory, never absolute:\n{first}"
    );
    assert!(first.ends_with('\n'), "the file ends in one newline");
    assert_eq!(
        first.parse::<Value>().expect("JSON")["scope"],
        serde_json::json!(["a.py"]),
        "the scope records the paths the baseline was written over"
    );
}

#[test]
fn a_second_write_without_update_refuses_to_replace_the_baseline() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    let output = poly(dir.path(), &["baseline", "write", "-o", "poly.baseline.json", "a.py"]);
    assert_eq!(output.status.code(), Some(2), "{}", combined(&output));
    assert!(combined(&output).contains("--update"), "{}", combined(&output));
}

#[test]
fn the_written_baseline_validates_against_its_published_schema() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    let text = std::fs::read_to_string(dir.path().join("poly.baseline.json")).expect("read baseline");
    let document: Value = serde_json::from_str(&text).expect("baseline is JSON");
    let schema: Value =
        serde_json::from_str(poly_core::baseline::BASELINE_SCHEMA).expect("the embedded schema is JSON");
    let validator = jsonschema::options().build(&schema).expect("the schema compiles");
    let errors: Vec<String> = validator
        .iter_errors(&document)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    assert!(
        errors.is_empty(),
        "the baseline violates its schema: {errors:#?}\n{text}"
    );

    // `poly config schema --kind baseline` prints the same committed file.
    let printed = poly(dir.path(), &["config", "schema", "--kind", "baseline"]);
    let printed: Value = serde_json::from_slice(&printed.stdout).expect("schema is JSON");
    assert_eq!(printed, schema);
}

#[test]
fn suppressed_findings_are_not_recorded() {
    let dir = repo();
    std::fs::write(
        dir.path().join("a.py"),
        "# poly: allow[typo] upstream spells the vendor key this way\n# teh\nx = 1\n",
    )
    .expect("suppress the finding");
    baseline(dir.path(), &["a.py"]);
    assert!(
        baseline_findings(dir.path()).is_empty(),
        "a suppressed finding is an instruction, not something the baseline repeats"
    );
}

#[test]
fn update_prunes_the_entries_the_run_no_longer_matches() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::write(dir.path().join("a.py"), "# the\nx = 1\n").expect("fix the misspelling");

    let output = poly(
        dir.path(),
        &["baseline", "write", "--update", "-o", "poly.baseline.json", "a.py"],
    );
    assert!(output.status.success(), "{}", combined(&output));
    assert!(
        combined(&output).contains("pruned 1 finding"),
        "the update names what it pruned: {}",
        combined(&output)
    );
    assert!(baseline_findings(dir.path()).is_empty(), "the fixed entry is gone");
}

#[test]
fn the_baseline_file_is_excluded_from_a_whole_tree_run() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    let output = poly(
        dir.path(),
        &["lint", "--format", "json", "--workspace", "never", "--no-cache", "."],
    );
    // The exit code is not what this test is about: a core-only test build reports the `web`
    // component missing for `poly.toml`. The document is still produced.
    let document: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert!(
        document["discovery"]["rules"]
            .as_array()
            .is_some_and(|rules| rules.iter().any(|rule| rule["pattern"] == "poly.baseline.json")),
        "poly's own file is excluded, not formatted: {document}"
    );
    assert!(
        !document["results"]
            .as_array()
            .is_some_and(|results| results.iter().any(|entry| entry["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("poly.baseline.json")))),
        "the baseline is not linted as source: {document}"
    );
    assert!(
        !document["skipped"]
            .as_array()
            .is_some_and(|skipped| skipped.iter().any(|entry| entry["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("poly.baseline.json")))),
        "an excluded file is not a skip and charges no budget: {document}"
    );
}

#[test]
fn baseline_alone_never_changes_the_exit_code() {
    let dir = repo();
    baseline(dir.path(), &["a.py"]);
    std::fs::write(dir.path().join("a.py"), "# teh word\nx = 1\n").expect("a new finding");
    // The default `--baseline-fail-on all` keeps today's gate: the new finding fails the run.
    let output = poly(
        dir.path(),
        &[
            "lint",
            "--workspace",
            "never",
            "--no-cache",
            "--fail-on",
            "warning",
            "--baseline",
            "poly.baseline.json",
            "a.py",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
}
