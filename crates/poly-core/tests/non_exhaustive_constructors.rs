//! The `#[non_exhaustive]` report types are built through their constructors.

use std::path::{Path, PathBuf};

use poly_core::report::RunSummary;
use poly_core::{
    DegradedTool, Diagnostic, Language, LintError, Severity, SkippedFile, SuppressedDiagnostic, SuppressionReason,
};

#[test]
fn skipped_file_new_keeps_path_and_reason() {
    let skip = SkippedFile::new("a/b.txt", "no engine");

    assert_eq!(skip.path, PathBuf::from("a/b.txt"));
    assert_eq!(skip.reason, "no engine");
}

#[test]
fn lint_error_new_keeps_path_and_message() {
    let error = LintError::new("a.rs", "boom");

    assert_eq!(error.path, PathBuf::from("a.rs"));
    assert_eq!(error.message, "boom");
}

#[test]
fn degraded_tool_new_keeps_every_field() {
    let degraded = DegradedTool::new("rustfmt", Language::Rust, "not found", vec![PathBuf::from("a.rs")]);

    assert_eq!(degraded.tool, "rustfmt");
    assert_eq!(degraded.language, Language::Rust);
    assert_eq!(degraded.reason, "not found");
    assert_eq!(degraded.files, vec![PathBuf::from("a.rs")]);
}

#[test]
fn run_summary_new_keeps_every_count() {
    let summary = RunSummary::new(1, 2, 3, 4);

    assert_eq!(
        (
            summary.checked,
            summary.skipped,
            summary.errored,
            summary.missing_components
        ),
        (1, 2, 3, 4)
    );
}

#[test]
fn suppressed_diagnostic_new_takes_the_diagnostic_code() {
    let diagnostic = Diagnostic::new("ruff", Severity::Error, "t").with_code("F401".to_owned());

    let suppressed = SuppressedDiagnostic::new(Path::new("a.py"), &diagnostic, SuppressionReason::PerFileIgnore);

    assert_eq!(suppressed.path, PathBuf::from("a.py"));
    assert_eq!(suppressed.code.as_deref(), Some("F401"));
    assert_eq!(suppressed.reason, SuppressionReason::PerFileIgnore);
}
