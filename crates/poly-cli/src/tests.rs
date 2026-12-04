//! Tests for the CLI surface: flags, gates, report emission and outcome labels.

use super::*;
use crate::component_notes::component_lines;
use poly_core::components::{ComponentsReport, MissingComponent};
use poly_core::{Diagnostic, LintResult, Severity};

#[test]
fn a_skipped_component_is_a_warning_and_a_blocking_one_an_error() {
    let missing = |name: &str, blocking| MissingComponent {
        name: name.into(),
        kind: "offline".into(),
        reason: format!("component not installed: {name} (offline)"),
        blocking,
    };
    let report = ComponentsReport {
        missing: vec![missing("python", false), missing("web", true)],
        ..ComponentsReport::default()
    };
    let lines = component_lines(&report);
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].starts_with("warning: component not installed: python (offline)"),
        "{lines:?}"
    );
    assert!(lines[0].contains("skipped, not checked"), "{lines:?}");
    assert_eq!(lines[1], "error: component not installed: web (offline)");
    assert!(report_blocking_components(&report));
    let only_skipped = ComponentsReport {
        missing: vec![missing("python", false)],
        ..ComponentsReport::default()
    };
    assert!(!report_blocking_components(&only_skipped));
}

fn diag(severity: Severity) -> Diagnostic {
    Diagnostic::new("test", severity, "test finding")
}

#[test]
fn a_failing_whole_project_phase_is_not_a_clean_outcome() {
    assert_eq!(lint_outcome(&Verdict::Clean, true), "clean");
    assert_eq!(
        lint_outcome(&Verdict::Clean, false),
        "findings",
        "the run exits 1, so its metric must not say clean"
    );
    assert_eq!(lint_outcome(&Verdict::Findings, true), "findings");
    assert_eq!(lint_outcome(&Verdict::Findings, false), "findings");
    assert_eq!(
        lint_outcome(&Verdict::NotVerified(vec!["skipped".into()]), true),
        "error"
    );
}

fn result(diagnostics: Vec<Diagnostic>) -> LintResult {
    LintResult {
        suppressed: Vec::new(),
        path: PathBuf::from("test.rs"),
        config: 0,
        diagnostics,
        fix_withheld_generated: false,
        fixed: 0,
        skipped: None,
        error: None,
        debug: None,
    }
}

/// A `LintResult` whose path is valid to the OS but cannot be encoded as
/// JSON — the real trigger for a render failure, since a Linux checkout may
/// legally hold a non-UTF-8 filename and poly's discovery walks it.
#[cfg(unix)]
fn unrenderable_result() -> LintResult {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    LintResult {
        suppressed: Vec::new(),
        path: PathBuf::from(OsString::from_vec(vec![b'b', b'a', b'd', 0xff, b'.', b'p', b'y'])),
        config: 0,
        diagnostics: vec![diag(Severity::Warning)],
        fix_withheld_generated: false,
        fixed: 0,
        skipped: None,
        error: None,
        debug: None,
    }
}

/// The false-pass this guards: the renderer used to swallow the failure and
/// return `[]`, and the exit code is computed from the run rather than the
/// render — so a warning-only run exited `0` with an empty document, which is
/// byte-identical to a clean run. The exit code must now say the run failed.
#[cfg(unix)]
#[test]
fn structured_render_failure_yields_the_not_verified_exit_code() {
    let results = vec![unrenderable_result()];

    let rendered = report::report_lint_json(&results);
    assert!(rendered.is_err(), "a non-UTF-8 path must fail to render as JSON");
    assert_eq!(
        emit_structured(rendered),
        Err(EXIT_NOT_VERIFIED),
        "a failed render must not report success"
    );
}

#[cfg(unix)]
#[test]
fn structured_toon_render_failure_yields_the_not_verified_exit_code() {
    let rendered = report::report_lint_toon(&[unrenderable_result()]);
    assert!(rendered.is_err(), "a non-UTF-8 path must fail to render as TOON");
    assert_eq!(emit_structured(rendered), Err(EXIT_NOT_VERIFIED));
}

#[test]
fn a_rendered_document_is_emitted_and_reports_success() {
    let rendered = report::report_lint_json(&[result(vec![diag(Severity::Warning)])]);
    assert_eq!(emit_structured(rendered), Ok(()));
}
