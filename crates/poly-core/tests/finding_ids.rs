//! Every finding of a real run carries a rule id and a fingerprint that survives moving the finding.
#![cfg(feature = "engine-python")]

use std::path::Path;

use poly_core::{Config, Diagnostic, RunOptions};

fn lint(root: &Path, source: &str) -> Vec<Diagnostic> {
    std::fs::create_dir_all(root.join(".git")).expect("checkout");
    std::fs::write(root.join("main.py"), source).expect("write");
    let opts = RunOptions {
        explicit_config: true,
        no_cache: true,
        root: Some(root.to_path_buf()),
        ..RunOptions::default()
    };
    let run = poly_core::lint_run(
        &[Path::new("main.py").to_path_buf()],
        &Config::default(),
        &opts,
        false,
        false,
    )
    .expect("lint");
    run.results.into_iter().flat_map(|result| result.diagnostics).collect()
}

fn of_rule(diagnostics: Vec<Diagnostic>, rule_id: &str) -> Vec<Diagnostic> {
    diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.rule_id.as_deref() == Some(rule_id))
        .collect()
}

fn unused_imports(diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    of_rule(diagnostics, "ruff/F401")
}

#[test]
fn findings_carry_ids_and_fingerprints_that_ignore_line_moves_and_the_checkout() {
    let first = tempfile::tempdir().expect("tempdir");
    let second = tempfile::tempdir().expect("tempdir");
    let all = lint(first.path(), "import os\n");
    assert!(
        all.iter()
            .all(|d| d.rule_id.as_deref().is_some_and(|id| !id.is_empty()) && d.fingerprint.is_some()),
        "every finding is stamped: {all:?}"
    );
    let plain = unused_imports(all);
    assert_eq!(plain.len(), 1, "ruff reports the unused import");

    let moved = unused_imports(lint(second.path(), "x = 1\ny = 2\nimport os\n"));
    assert_eq!(moved.len(), 1);
    assert_eq!(
        plain[0].fingerprint, moved[0].fingerprint,
        "same finding, other line and checkout"
    );

    let edited = unused_imports(lint(second.path(), "import sys\n"));
    assert_ne!(plain[0].fingerprint, edited[0].fingerprint, "the line text changed");
}

#[test]
fn identical_findings_in_one_file_get_different_fingerprints() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = "def f():\n    x = 1\n\n\ndef g():\n    x = 1\n";
    let found = of_rule(lint(dir.path(), source), "ruff/F841");
    let prints: Vec<_> = found.iter().filter_map(|d| d.fingerprint.clone()).collect();
    assert_eq!(prints.len(), found.len());
    let unique: std::collections::BTreeSet<_> = prints.iter().collect();
    assert_eq!(unique.len(), prints.len(), "distinct: {prints:?}");
    assert!(found.len() >= 2, "both assignments are reported: {found:?}");
}
