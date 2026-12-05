use std::path::PathBuf;

use poly_engine_api::engine::{Severity, Span};

use super::*;

fn finding(engine: &str, code: Option<&str>, line: u32) -> Diagnostic {
    Diagnostic::new(engine, Severity::Warning, "msg")
        .with_code(code.map(str::to_owned))
        .with_span(Span {
            start_line: line,
            start_col: 1,
            end_line: line,
            end_col: 2,
        })
}

fn result(path: PathBuf, diagnostics: Vec<Diagnostic>) -> LintResult {
    LintResult {
        path,
        diagnostics,
        suppressed: Vec::new(),
        fix_withheld_generated: false,
        fixed: 0,
        skipped: None,
        error: None,
        config: 0,
        debug: None,
    }
}

fn stamped(dir: &Path, name: &str, text: &str, diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    std::fs::write(dir.join(name), text).unwrap();
    let mut results = vec![result(dir.join(name), diagnostics)];
    stamp(&mut results, Some(dir), &LineCache::default());
    results.remove(0).diagnostics
}

/// Stamp `diagnostics` for `name` from a table built over `text`, exactly as the runner does for a
/// file it just linted, so the assertions can compare it with [`stamped`]'s read.
fn stamped_from_lines(dir: &Path, name: &str, text: &str, diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    std::fs::write(dir.join(name), text).unwrap();
    let cache = LineCache::default();
    cache.insert(&dir.join(name), Arc::new(source_lines(&diagnostics, text)));
    let mut results = vec![result(dir.join(name), diagnostics)];
    stamp(&mut results, Some(dir), &cache);
    results.remove(0).diagnostics
}

// `/home/...` is not an absolute path on Windows, so these inputs cannot be made
// platform-neutral without changing what the test asserts.
#[cfg(unix)]
#[test]
fn a_target_outside_the_root_is_relative_to_it_with_parent_components() {
    assert_eq!(
        slash_path(
            Path::new("/home/alice/project/a.py"),
            Some(Path::new("/home/alice/tools"))
        ),
        "../project/a.py"
    );
    assert_eq!(
        slash_path(Path::new("/home/alice/project/a.py"), Some(Path::new("/home/alice"))),
        "project/a.py"
    );
}

// `/home/...` is not an absolute path on Windows, so these inputs cannot be made
// platform-neutral without changing what the test asserts.
#[cfg(unix)]
#[test]
fn equivalent_run_root_spellings_agree_on_the_relative_path() {
    let project = Path::new("/work/project/a.py");
    let plain = relative_to(Path::new("/work/tools"), project);
    let dotted = relative_to(Path::new("/work/tools/../tools"), project);
    assert_eq!(plain, dotted);
    assert_eq!(plain, PathBuf::from("../project/a.py"));

    let inside = Path::new("/work/tools/src/a.py");
    assert_eq!(
        relative_to(Path::new("/work/tools/../tools"), inside),
        PathBuf::from("src/a.py")
    );
    assert_eq!(
        slash_path(inside, Some(Path::new("/work/tools"))),
        slash_path(inside, Some(Path::new("/work/tools/../tools")))
    );
}

fn fingerprints(diagnostics: &[Diagnostic]) -> Vec<String> {
    diagnostics.iter().map(|d| d.fingerprint.clone().unwrap()).collect()
}

#[test]
fn rule_id_joins_engine_and_code() {
    let dir = tempfile::tempdir().unwrap();
    let out = stamped(
        dir.path(),
        "a.py",
        "import os\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    assert_eq!(out[0].rule_id.as_deref(), Some("ruff/F401"));
}

#[test]
fn a_finding_without_a_code_gets_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let out = stamped(dir.path(), "a.sh", "ls\n", vec![finding("shellcheck", None, 1)]);
    assert_eq!(out[0].rule_id.as_deref(), Some("shellcheck/unknown"));
}

#[test]
fn an_engine_set_rule_id_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let own = finding("ruff", Some("F401"), 1).with_rule_id("custom/id".to_owned());
    let out = stamped(dir.path(), "a.py", "import os\n", vec![own]);
    assert_eq!(out[0].rule_id.as_deref(), Some("custom/id"));
}

#[test]
fn the_two_biome_engines_get_distinct_ids() {
    let dir = tempfile::tempdir().unwrap();
    let css = stamped(dir.path(), "a.css", "a{}\n", vec![finding("biome", Some("x"), 1)]);
    let graphql = stamped(
        dir.path(),
        "a.graphql",
        "type A\n",
        vec![finding("biome", Some("x"), 1)],
    );
    assert_eq!(css[0].rule_id.as_deref(), Some("biome:css/x"));
    assert_eq!(graphql[0].rule_id.as_deref(), Some("biome:graphql/x"));
}

#[test]
fn single_language_engines_are_not_qualified() {
    assert!(!multi_language_engines().contains("ruff"));
    assert!(multi_language_engines().contains("biome"));
}

#[test]
fn the_fingerprint_survives_lines_moving_and_unrelated_edits() {
    let dir = tempfile::tempdir().unwrap();
    let before = stamped(
        dir.path(),
        "a.py",
        "import os\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    let after = stamped(
        dir.path(),
        "a.py",
        "# a\n# b\n\timport   os  \n",
        vec![finding("ruff", Some("F401"), 3)],
    );
    assert_eq!(fingerprints(&before), fingerprints(&after));
    assert!(before[0].fingerprint.as_deref().unwrap().starts_with("poly1:"));
}

#[test]
fn the_fingerprint_changes_with_the_line_text_the_path_and_the_rule() {
    let dir = tempfile::tempdir().unwrap();
    let base = stamped(
        dir.path(),
        "a.py",
        "import os\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    let edited = stamped(
        dir.path(),
        "a.py",
        "import sys\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    let renamed = stamped(
        dir.path(),
        "b.py",
        "import os\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    let other_rule = stamped(
        dir.path(),
        "a.py",
        "import os\n",
        vec![finding("ruff", Some("F811"), 1)],
    );
    for other in [edited, renamed, other_rule] {
        assert_ne!(fingerprints(&base), fingerprints(&other));
    }
}

#[test]
fn identical_findings_on_identical_lines_are_told_apart_in_source_order() {
    let dir = tempfile::tempdir().unwrap();
    let out = stamped(
        dir.path(),
        "a.py",
        "import os\nx = 1\nimport os\n",
        vec![finding("ruff", Some("F401"), 1), finding("ruff", Some("F401"), 3)],
    );
    let prints = fingerprints(&out);
    assert_ne!(prints[0], prints[1]);
    let single = stamped(
        dir.path(),
        "a.py",
        "import os\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    assert_eq!(prints[0], fingerprints(&single)[0], "the first occurrence is index 0");
}

#[test]
fn the_fingerprint_is_the_same_wherever_the_run_root_is() {
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let a = stamped(
        one.path(),
        "a.py",
        "import os\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    let b = stamped(
        two.path(),
        "a.py",
        "import os\n",
        vec![finding("ruff", Some("F401"), 1)],
    );
    assert_eq!(fingerprints(&a), fingerprints(&b));
}

#[test]
fn a_finding_without_a_span_or_file_still_gets_both_fields() {
    let mut results = vec![result(
        PathBuf::from("/nonexistent-dir/a.py"),
        vec![Diagnostic::new("ruff", Severity::Error, "t")],
    )];
    stamp(&mut results, None, &LineCache::default());
    let d = &results[0].diagnostics[0];
    assert_eq!(d.rule_id.as_deref(), Some("ruff/unknown"));
    assert!(d.fingerprint.is_some());
}

#[test]
fn a_fingerprint_an_engine_sent_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let sent = finding("ruff", Some("F401"), 1).with_fingerprint("theirs".to_owned());
    let out = stamped(dir.path(), "a.py", "import os\n", vec![sent]);
    assert!(out[0].fingerprint.as_deref().unwrap().starts_with("poly1:"));
}

#[test]
fn a_recorded_line_table_stamps_the_same_fingerprints_as_reading_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let text = "import os\n\timport   sys \nimport os\n";
    let diagnostics = || {
        vec![
            finding("ruff", Some("F401"), 1),
            finding("ruff", Some("F401"), 2),
            finding("ruff", Some("F401"), 3),
        ]
    };
    let read = stamped(dir.path(), "a.py", text, diagnostics());
    let recorded = stamped_from_lines(dir.path(), "a.py", text, diagnostics());
    assert_eq!(fingerprints(&read), fingerprints(&recorded));
    assert_eq!(read[1].rule_id, recorded[1].rule_id);
}

#[test]
fn a_table_missing_a_finding_line_falls_back_to_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let text = "import os\nimport sys\n";
    let diagnostics = || vec![finding("ruff", Some("F401"), 1), finding("ruff", Some("F401"), 2)];
    let read = stamped(dir.path(), "a.py", text, diagnostics());
    let partial = SourceLines::new([(1, normalize_line("import os"))]);
    let cache = LineCache::default();
    cache.insert(&dir.path().join("a.py"), Arc::new(partial));
    let mut results = vec![result(dir.path().join("a.py"), diagnostics())];
    stamp(&mut results, Some(dir.path()), &cache);
    assert_eq!(fingerprints(&read), fingerprints(&results[0].diagnostics));
}

#[test]
fn a_line_past_the_end_of_the_file_is_recorded_as_empty() {
    let text = "one\n";
    let lines = source_lines(&[finding("ruff", Some("F401"), 9)], text);
    assert_eq!(lines.get(9), Some(""));
}

#[test]
fn the_path_is_spelled_with_forward_slashes_relative_to_the_root() {
    let root = Path::new("/r");
    assert_eq!(slash_path(Path::new("/r/./src/a.py"), Some(root)), "src/a.py");
    assert_eq!(slash_path(Path::new("src/a.py"), Some(root)), "src/a.py");
}
