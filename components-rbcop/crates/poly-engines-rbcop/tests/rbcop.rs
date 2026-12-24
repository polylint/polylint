//! Insta fixtures and config behaviour for the rbcop Ruby linter backend.
//!
//! - known-bad Ruby fixture snapshot asserting cop codes, severities and spans
//! - nearest `.rubocop.yml` discovery, disabling a cop, `AllCops: Exclude` handling, and config warnings

use std::path::PathBuf;

use poly_engine_api::config::{EngineConfig, GlobalDefaults};
use poly_engine_api::engine::{Engine, Severity, SourceFile};
use poly_engine_api::language::Language;
use poly_engines_rbcop::{RbcopEngine, engines_for};

fn engine_cfg() -> EngineConfig {
    EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 2,
        options: toml::Table::new(),
    }
}

fn make_src(path: PathBuf, content: &str) -> SourceFile {
    SourceFile {
        path,
        language: Language::Ruby,
        content: content.into(),
    }
}

fn render(diagnostics: &[poly_engine_api::engine::Diagnostic]) -> String {
    let mut out = String::new();
    for d in diagnostics {
        let location = match d.span {
            Some(span) => format!(
                "{}:{}-{}:{}",
                span.start_line, span.start_col, span.end_line, span.end_col
            ),
            None => "-".to_owned(),
        };
        let severity = match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
            Severity::Hint => "hint",
        };
        out.push_str(&format!(
            "{} {} {} [{}]\n",
            severity,
            d.code.as_deref().unwrap_or("-"),
            location,
            d.title
        ));
    }
    out
}

#[test]
fn known_bad_ruby_snapshot() {
    let engine = RbcopEngine;
    let src = make_src(PathBuf::from("known_bad.rb"), "x = [1,2]\n");
    let diagnostics = engine.lint(&src, &engine_cfg()).unwrap();
    assert!(!diagnostics.is_empty(), "the known-bad fixture must produce findings");
    insta::assert_snapshot!("rbcop_known_bad_diagnostics", render(&diagnostics));
}

#[test]
fn the_provider_serves_ruby_only() {
    let ruby = engines_for(&Language::Ruby);
    assert_eq!(ruby.iter().map(|e| e.name()).collect::<Vec<_>>(), ["rbcop"]);
    assert!(engines_for(&Language::Python).is_empty());
}

#[test]
fn nearest_config_is_honoured_and_can_disable_a_cop() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".git")).unwrap();
    std::fs::create_dir_all(repo.path().join("app")).unwrap();
    std::fs::write(
        repo.path().join(".rubocop.yml"),
        "AllCops:\n  NewCops: enable\nLayout/SpaceAfterComma:\n  Enabled: false\n",
    )
    .unwrap();
    let path = repo.path().join("app/a.rb");
    std::fs::write(&path, "x = [1,2]\n").unwrap();
    let diagnostics = RbcopEngine.lint(&make_src(path, "x = [1,2]\n"), &engine_cfg()).unwrap();
    assert!(
        diagnostics
            .iter()
            .all(|d| d.code.as_deref() != Some("Layout/SpaceAfterComma")),
        "{diagnostics:?}"
    );
}

#[test]
fn all_cops_exclude_skips_the_file() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".git")).unwrap();
    std::fs::write(
        repo.path().join(".rubocop.yml"),
        "AllCops:\n  NewCops: enable\n  Exclude:\n    - \"ignored.rb\"\n",
    )
    .unwrap();
    let path = repo.path().join("ignored.rb");
    std::fs::write(&path, "x = [1,2]\n").unwrap();
    let diagnostics = RbcopEngine.lint(&make_src(path, "x = [1,2]\n"), &engine_cfg()).unwrap();
    assert!(
        diagnostics.is_empty(),
        "excluded file must not be linted: {diagnostics:?}"
    );
}

#[test]
fn invalid_config_reports_one_error_diagnostic() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".git")).unwrap();
    std::fs::write(repo.path().join(".rubocop.yml"), "AllCops: [unclosed\n").unwrap();
    let path = repo.path().join("a.rb");
    std::fs::write(&path, "x = 1\n").unwrap();
    let diagnostics = RbcopEngine.lint(&make_src(path, "x = 1\n"), &engine_cfg()).unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].code.as_deref(), Some("config"));
    assert_eq!(diagnostics[0].severity, Severity::Error);
}

#[test]
fn config_warnings_are_reported_and_linting_continues() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".git")).unwrap();
    std::fs::write(repo.path().join(".rubocop.yml"), "require: ./helper.rb\n").unwrap();
    std::fs::write(repo.path().join("helper.rb"), "module Helper; end\n").unwrap();
    let path = repo.path().join("a.rb");
    std::fs::write(&path, "x = [1,2]\n").unwrap();
    let diagnostics = RbcopEngine.lint(&make_src(path, "x = [1,2]\n"), &engine_cfg()).unwrap();
    let warning = diagnostics
        .iter()
        .find(|d| d.code.as_deref() == Some("config-warning"))
        .expect("a config warning");
    assert_eq!(warning.severity, Severity::Warning);
    assert!(warning.title.contains("not run"), "{}", warning.title);
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code.as_deref() == Some("Layout/SpaceAfterComma")),
        "linting continues after a config warning: {diagnostics:?}"
    );
}

fn cfg_with_fail_level(level: &str) -> EngineConfig {
    let mut options = toml::Table::new();
    options.insert("fail_level".to_owned(), toml::Value::String(level.to_owned()));
    EngineConfig {
        options,
        ..engine_cfg()
    }
}

fn severity_of(diagnostics: &[poly_engine_api::engine::Diagnostic], code: &str) -> Severity {
    diagnostics
        .iter()
        .find(|d| d.code.as_deref() == Some(code))
        .unwrap_or_else(|| panic!("{code} not reported: {diagnostics:?}"))
        .severity
}

#[test]
fn convention_offences_fail_by_default_like_rubocop() {
    // RuboCop's default `--fail-level` is `refactor`: a convention offence exits 1.
    let src = make_src(PathBuf::from("a.rb"), "x = [1,2]\n");
    let diagnostics = RbcopEngine.lint(&src, &engine_cfg()).unwrap();
    assert_eq!(severity_of(&diagnostics, "Layout/SpaceAfterComma"), Severity::Error);
    assert_eq!(severity_of(&diagnostics, "Lint/UselessAssignment"), Severity::Error);
}

#[test]
fn fail_level_warning_keeps_convention_offences_non_fatal() {
    let src = make_src(PathBuf::from("a.rb"), "x = [1,2]\n");
    let diagnostics = RbcopEngine.lint(&src, &cfg_with_fail_level("warning")).unwrap();
    assert_eq!(severity_of(&diagnostics, "Layout/SpaceAfterComma"), Severity::Warning);
    assert_eq!(severity_of(&diagnostics, "Lint/UselessAssignment"), Severity::Error);
}

#[test]
fn an_unknown_fail_level_is_reported_instead_of_ignored() {
    let src = make_src(PathBuf::from("a.rb"), "x = 1\n");
    let diagnostics = RbcopEngine.lint(&src, &cfg_with_fail_level("sometimes")).unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].code.as_deref(), Some("config"));
    assert!(diagnostics[0].title.contains("sometimes"), "{}", diagnostics[0].title);
}

/// The cop codes reported for `code` in a repository holding `config`, when there is one, with
/// rubyfmt formatting the file: rbcop formats a file the config governs unless told otherwise.
fn codes_in_repo(config: Option<&str>, code: &str) -> Vec<String> {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".git")).unwrap();
    if let Some(config) = config {
        std::fs::write(repo.path().join(".rubocop.yml"), config).unwrap();
    }
    let path = repo.path().join("a.rb");
    std::fs::write(&path, code).unwrap();
    RbcopEngine
        .lint(&make_src(path, code), &rubyfmt_cfg())
        .unwrap()
        .into_iter()
        .filter_map(|d| d.code)
        .collect()
}

fn rubyfmt_cfg() -> EngineConfig {
    let mut options = toml::Table::new();
    options.insert("formatter".to_owned(), toml::Value::String("rubyfmt".to_owned()));
    EngineConfig {
        options,
        ..engine_cfg()
    }
}

const FORMATTED_BY_RUBYFMT: &str =
    "# frozen_string_literal: true\n\nputs \"hi\"\nHASH = {a: 1}.freeze\nputs \"#{\"x\"}\"\n";

#[test]
fn cops_rubyfmt_decides_are_not_reported_by_default() {
    for config in [None, Some("AllCops:\n  NewCops: enable\n")] {
        let codes = codes_in_repo(config, FORMATTED_BY_RUBYFMT);
        for decided in [
            "Style/StringLiterals",
            "Style/StringLiteralsInInterpolation",
            "Layout/SpaceInsideHashLiteralBraces",
        ] {
            assert!(!codes.iter().any(|c| c == decided), "{decided} reported: {codes:?}");
        }
    }
}

#[test]
fn layout_cops_rubyfmt_does_not_decide_still_run() {
    let long = format!(
        "# frozen_string_literal: true\n\nputs \"{}\"\nx = [1,2]\nputs x\n",
        "a".repeat(130)
    );
    let codes = codes_in_repo(None, &long);
    for kept in ["Layout/LineLength", "Layout/SpaceAfterComma"] {
        assert!(codes.iter().any(|c| c == kept), "{kept} missing: {codes:?}");
    }
}

#[test]
fn a_project_config_naming_a_cop_keeps_it_on() {
    for config in [
        "Style/StringLiterals:\n  Enabled: true\n",
        "Style/StringLiterals:\n  EnforcedStyle: single_quotes\n",
        "\"Style/StringLiterals\":\n  Enabled: true\n",
    ] {
        let codes = codes_in_repo(Some(config), FORMATTED_BY_RUBYFMT);
        assert!(codes.iter().any(|c| c == "Style/StringLiterals"), "{config}: {codes:?}");
        assert!(
            !codes.iter().any(|c| c == "Layout/SpaceInsideHashLiteralBraces"),
            "an unnamed decided cop stays off: {codes:?}"
        );
    }
}

#[test]
fn a_cop_named_in_an_inherited_config_keeps_it_on() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".git")).unwrap();
    std::fs::write(repo.path().join(".rubocop.yml"), "inherit_from: .rubocop_style.yml\n").unwrap();
    std::fs::write(
        repo.path().join(".rubocop_style.yml"),
        "Style/StringLiterals:\n  Enabled: true\n",
    )
    .unwrap();
    let path = repo.path().join("a.rb");
    std::fs::write(&path, FORMATTED_BY_RUBYFMT).unwrap();
    let codes: Vec<_> = RbcopEngine
        .lint(&make_src(path, FORMATTED_BY_RUBYFMT), &rubyfmt_cfg())
        .unwrap()
        .into_iter()
        .filter_map(|d| d.code)
        .collect();
    assert!(codes.iter().any(|c| c == "Style/StringLiterals"), "{codes:?}");
}
