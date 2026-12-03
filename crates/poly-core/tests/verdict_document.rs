//! The `verdict` of a document built from a run, and the `kind` of every skip, error and
//! degraded tool in it.
#![cfg(feature = "all-engines")]

use std::collections::BTreeMap;
use std::path::PathBuf;

use poly_core::report::{LintDocument, VerdictStatus};
use poly_core::runner::{LintError, LintResult, LintRun, SkippedFile};
use poly_core::{Diagnostic, DiscoveryReport, Severity};

fn error_finding() -> Diagnostic {
    let mut finding = Diagnostic::new("ruff", Severity::Error, "syntax error");
    finding.code = Some("E999".to_owned());
    finding.metadata = BTreeMap::new();
    finding
}

fn run() -> LintRun {
    LintRun {
        components: Default::default(),
        degraded: Vec::new(),
        suppressed: Vec::new(),
        configs: Vec::new(),
        results: vec![LintResult {
            suppressed: Vec::new(),
            config: 0,
            path: PathBuf::from("a.py"),
            fix_withheld_generated: false,
            fixed: 0,
            skipped: None,
            error: None,
            diagnostics: vec![error_finding()],
            debug: None,
        }],
        skipped: vec![SkippedFile::new("Cargo.lock", poly_core::LOCKFILE_SKIP)],
        errors: vec![LintError::new("b.py", "boom")],
        checked: 2,
        discovery: DiscoveryReport::default(),
        timings: None,
    }
}

/// Errors in some files and findings in others: both are reported.
#[test]
fn errors_and_findings_report_both() {
    let document = LintDocument::from_run(&run());
    assert_eq!(document.verdict.status, VerdictStatus::NotVerified);
    assert!(document.verdict.findings);
    let json = serde_json::to_value(&document).unwrap();
    assert_eq!(
        json["verdict"],
        serde_json::json!({
            "status": "not_verified",
            "findings": true,
            "reasons": [{"kind": "run_errors", "detail": "the run failed on 1 file", "count": 1}],
        })
    );
}

#[test]
fn every_skip_and_error_carries_a_kind_beside_its_text() {
    let json = serde_json::to_value(LintDocument::from_run(&run())).unwrap();
    assert_eq!(
        json["skipped"],
        serde_json::json!([{"path": "Cargo.lock", "reason": "lock file", "kind": "lockfile"}])
    );
    assert_eq!(
        json["errors"],
        serde_json::json!([{"path": "b.py", "message": "boom", "kind": "run_error"}])
    );
}

#[test]
fn the_budget_the_document_is_built_under_reaches_its_verdict() {
    let mut run = run();
    run.errors.clear();
    run.results.clear();
    assert_eq!(LintDocument::from_run(&run).verdict.status, VerdictStatus::Clean);
    let strict = LintDocument::from_run_with_budget(&run, Some(0));
    assert_eq!(strict.verdict.status, VerdictStatus::NotVerified);
    assert!(!strict.verdict.findings);
}
