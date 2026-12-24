//! `poly fmt` for Ruby with rbcop: its safe autocorrections, chosen by the `formatter` option, and
//! the consistency of that choice with which cops `lint` reports.

use std::path::PathBuf;

use poly_engine_api::config::{EngineConfig, GlobalDefaults};
use poly_engine_api::engine::{Engine, FormatOutput, SourceFile};
use poly_engine_api::language::Language;
use poly_engines_rbcop::RbcopEngine;

const CONFIG: &str = "AllCops:\n  NewCops: enable\n";

/// Ruby that no cop but the one a test is about reports.
const HEADER: &str = "# frozen_string_literal: true\n\n";

fn cfg(formatter: Option<&str>) -> EngineConfig {
    let mut options = toml::Table::new();
    if let Some(formatter) = formatter {
        options.insert("formatter".to_owned(), toml::Value::String(formatter.to_owned()));
    }
    EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 2,
        options,
    }
}

/// A repository holding `config` when there is one, and the path of a Ruby file in it.
fn repo(config: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".git")).unwrap();
    if let Some(config) = config {
        std::fs::write(repo.path().join(".rubocop.yml"), config).unwrap();
    }
    let path = repo.path().join("a.rb");
    (repo, path)
}

fn source(path: PathBuf, content: &str) -> SourceFile {
    SourceFile {
        path,
        language: Language::Ruby,
        content: content.into(),
    }
}

fn format(config: Option<&str>, formatter: Option<&str>, content: &str) -> FormatOutput {
    let (_repo, path) = repo(config);
    RbcopEngine.format(&source(path, content), &cfg(formatter)).unwrap()
}

fn formatted(output: FormatOutput) -> Option<String> {
    match output {
        FormatOutput::Formatted(text) => Some(text),
        FormatOutput::Unchanged => None,
    }
}

#[test]
fn auto_formats_with_rbcop_where_a_rubocop_config_governs() {
    let out = format(Some(CONFIG), None, &format!("{HEADER}puts([1,2])\n"));
    assert_eq!(
        formatted(out).as_deref(),
        Some(format!("{HEADER}puts([1, 2])\n").as_str())
    );
}

#[test]
fn auto_leaves_a_file_without_a_rubocop_config_to_rubyfmt() {
    let content = format!("{HEADER}puts([1,2])\n");
    assert!(formatted(format(None, None, &content)).is_none());
    assert!(formatted(format(None, Some("auto"), &content)).is_none());
}

#[test]
fn rbcop_formats_without_a_rubocop_config_when_asked_to() {
    let out = format(None, Some("rbcop"), &format!("{HEADER}puts([1,2])\n"));
    assert_eq!(
        formatted(out).as_deref(),
        Some(format!("{HEADER}puts([1, 2])\n").as_str())
    );
}

#[test]
fn rubyfmt_keeps_every_file_even_under_a_rubocop_config() {
    let content = format!("{HEADER}puts([1,2])\n");
    assert!(formatted(format(Some(CONFIG), Some("rubyfmt"), &content)).is_none());
}

#[test]
fn the_project_config_decides_which_corrections_apply() {
    let config = "Layout/SpaceAfterComma:\n  Enabled: false\nStyle/StringLiterals:\n  EnforcedStyle: double_quotes\n";
    let out = format(Some(config), None, &format!("{HEADER}puts([1,2])\nputs 'a'\n"));
    assert_eq!(
        formatted(out).as_deref(),
        Some(format!("{HEADER}puts([1,2])\nputs \"a\"\n").as_str())
    );
}

#[test]
fn an_unsafe_correction_is_not_applied() {
    // `Lint/BooleanSymbol` corrects only under RuboCop's `-A`.
    assert!(formatted(format(Some(CONFIG), None, &format!("{HEADER}puts :true\n"))).is_none());
}

#[test]
fn an_offence_without_a_correction_is_left_for_lint() {
    let content = format!("{HEADER}def a\n  1\nend\n\ndef a\n  2\nend\n");
    assert!(formatted(format(Some(CONFIG), None, &content)).is_none());
}

#[test]
fn formatting_reaches_a_fixed_point() {
    let once = formatted(format(Some(CONFIG), None, &format!("{HEADER}puts([1,2], {{a: 1}})\n"))).expect("corrected");
    assert!(formatted(format(Some(CONFIG), None, &once)).is_none(), "{once:?}");
}

#[test]
fn a_file_excluded_by_the_config_is_not_formatted() {
    let config = "AllCops:\n  Exclude:\n    - \"a.rb\"\n";
    assert!(formatted(format(Some(config), None, &format!("{HEADER}puts([1,2])\n"))).is_none());
}

#[test]
fn unparsable_ruby_is_left_alone() {
    assert!(formatted(format(Some(CONFIG), None, "def foo(\n")).is_none());
}

#[test]
fn crlf_input_keeps_its_line_ends() {
    let out = formatted(format(
        Some(CONFIG),
        None,
        &format!("{HEADER}puts([1,2])\r\n").replace("\n\n", "\r\n\r\n"),
    ));
    assert_eq!(
        out.as_deref(),
        Some("# frozen_string_literal: true\r\n\r\nputs([1, 2])\r\n")
    );
}

#[test]
fn an_unknown_formatter_is_an_error() {
    let (_repo, path) = repo(Some(CONFIG));
    let error = RbcopEngine
        .format(&source(path, "x = 1\n"), &cfg(Some("rubocop")))
        .unwrap_err();
    assert!(error.to_string().contains("rubocop"), "{error}");
}

fn codes(config: Option<&str>, formatter: Option<&str>, content: &str) -> Vec<String> {
    let (_repo, path) = repo(config);
    RbcopEngine
        .lint(&source(path, content), &cfg(formatter))
        .unwrap()
        .into_iter()
        .filter_map(|d| d.code)
        .collect()
}

const DECIDED_BY_RUBYFMT: &str = "# frozen_string_literal: true\n\nputs \"hi\"\nHASH = {a: 1}.freeze\n";

#[test]
fn lint_reports_the_style_rbcop_formats_and_not_the_style_rubyfmt_decides() {
    let decided = ["Style/StringLiterals", "Layout/SpaceInsideHashLiteralBraces"];
    for (config, formatter, reported) in [
        (None, None, false),
        (Some(CONFIG), None, true),
        (Some(CONFIG), Some("rubyfmt"), false),
        (None, Some("rbcop"), true),
        (None, Some("rubyfmt"), false),
    ] {
        let found = codes(config, formatter, DECIDED_BY_RUBYFMT);
        for cop in decided {
            assert_eq!(
                found.iter().any(|code| code == cop),
                reported,
                "{cop} for config {config:?}, formatter {formatter:?}: {found:?}"
            );
        }
    }
}
