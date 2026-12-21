//! Autofixes, per-file warnings and the rule catalog of the rbcop backend, over its in-process
//! library API (`rbcop::lint` with recorded edits, `rbcop::cops`).

use std::path::PathBuf;

use poly_engine_api::config::{EngineConfig, GlobalDefaults};
use poly_engine_api::engine::{Applicability, Diagnostic, Engine, Severity, SourceFile};
use poly_engine_api::language::Language;
use poly_engines_rbcop::RbcopEngine;

fn engine_cfg() -> EngineConfig {
    EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 2,
        options: toml::Table::new(),
    }
}

fn lint(content: &str) -> Vec<Diagnostic> {
    let src = SourceFile {
        path: PathBuf::from("fixture.rb"),
        language: Language::Ruby,
        content: content.into(),
    };
    RbcopEngine.lint(&src, &engine_cfg()).unwrap()
}

fn code<'a>(diagnostics: &'a [Diagnostic], code: &str) -> &'a Diagnostic {
    diagnostics
        .iter()
        .find(|d| d.code.as_deref() == Some(code))
        .unwrap_or_else(|| panic!("no {code} in {diagnostics:?}"))
}

fn apply(content: &str, diagnostic: &Diagnostic, applicability: Applicability) -> String {
    let fix = diagnostic
        .fixes
        .iter()
        .find(|f| f.applicability == applicability)
        .unwrap_or_else(|| panic!("no {applicability:?} fix in {diagnostic:?}"));
    let mut edits = fix.edits.clone();
    edits.sort_by_key(|e| std::cmp::Reverse(e.start_byte));
    let mut out = content.to_owned();
    for edit in edits {
        out.replace_range(edit.start_byte..edit.end_byte, &edit.replacement);
    }
    out
}

#[test]
fn the_engine_declares_fix_support() {
    assert!(RbcopEngine.capabilities().fix);
}

#[test]
fn a_safe_cop_offers_a_safe_fix_that_corrects_the_source() {
    let source = "x = [1,2]\n";
    let diagnostics = lint(source);
    let diagnostic = code(&diagnostics, "Layout/SpaceAfterComma");
    assert_eq!(apply(source, diagnostic, Applicability::Safe), "x = [1, 2]\n");
    assert!(!diagnostic.fix.is_empty(), "a safe fix is the default fix");
}

#[test]
fn an_unsafe_cop_offers_only_an_unsafe_fix() {
    let source = "x = :true\n";
    let diagnostics = lint(source);
    let diagnostic = code(&diagnostics, "Lint/BooleanSymbol");
    assert!(diagnostic.fix.is_empty(), "an unsafe fix is not the default fix");
    assert_eq!(apply(source, diagnostic, Applicability::Unsafe), "x = true\n");
}

#[test]
fn a_cop_without_a_correction_offers_no_fix() {
    let diagnostics = lint("def a\n  1\nend\ndef a\n  2\nend\n");
    let diagnostic = code(&diagnostics, "Lint/DuplicateMethods");
    assert!(diagnostic.fixes.is_empty(), "{diagnostic:?}");
}

#[test]
fn a_source_cops_see_differently_gets_no_fixes() {
    // rbcop reports byte offsets into its LF-normalised text, which are not the file's bytes.
    let diagnostics = lint("x = [1,2]\r\n");
    let diagnostic = code(&diagnostics, "Layout/SpaceAfterComma");
    assert!(diagnostic.fixes.is_empty(), "{diagnostic:?}");
}

#[test]
fn per_file_warnings_are_reported_and_linting_continues() {
    let diagnostics = lint("# rubocop:disable SpaceAfterComma\nx = [1,2]\n");
    let warning = code(&diagnostics, "file-warning");
    assert_eq!(warning.severity, Severity::Warning);
    assert!(
        warning.title.contains("no department given for SpaceAfterComma"),
        "{}",
        warning.title
    );
    assert!(warning.span.is_none());
    code(&diagnostics, "Lint/MissingCopEnableDirective");
}

#[test]
fn a_clean_file_has_no_warnings() {
    assert!(lint("# frozen_string_literal: true\n\nputs([1, 2])\n").is_empty());
}

#[test]
fn the_rule_catalog_lists_every_cop_once_with_its_default_severity() {
    let catalog = RbcopEngine.rule_catalog().expect("rbcop lists its rules");
    let rules = catalog.rules();
    let mut codes: Vec<_> = rules.iter().map(|r| r.code.as_str()).collect();
    assert!(codes.len() > 400, "{} rules", codes.len());
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), rules.len(), "codes are unique");
    for (cop, severity) in [
        ("Layout/SpaceAfterComma", Severity::Warning),
        ("Lint/DuplicateMethods", Severity::Error),
        ("Style/StringLiterals", Severity::Warning),
    ] {
        let rule = rules.iter().find(|r| r.code == cop).unwrap_or_else(|| panic!("{cop}"));
        assert_eq!(rule.default_severity, severity, "{cop}");
        assert_eq!(rule.language, None);
    }
}
