//! The SARIF writer, checked against the official 2.1.0 JSON schema and, field by field, against
//! the document the issue specifies.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Limits, SarifContext, render};
use crate::components::ComponentsReport;
use crate::discover::DiscoveryReport;
use crate::engine::{Diagnostic, Severity, Span};
use crate::language::Language;
use crate::runner::{
    DegradedTool, LintError, LintResult, LintRun, SkippedFile, SuppressedDiagnostic, SuppressionReason,
};

const SCHEMA: &str = include_str!("sarif-schema-2.1.0.json");
const ROOT: &str = "/work/repo";

fn context(execution_successful: bool) -> SarifContext<'static> {
    SarifContext {
        tool_version: "9.9.9",
        root: Path::new(ROOT),
        execution_successful,
        phase_error: None,
    }
}

fn diagnostic(engine: &str, code: Option<&str>, severity: Severity, title: &str, span: Option<Span>) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(engine, severity, title);
    diagnostic.code = code.map(str::to_owned);
    diagnostic.span = span;
    diagnostic.metadata = BTreeMap::new();
    diagnostic
}

fn span(start_line: u32, start_col: u32, end_line: u32, end_col: u32) -> Option<Span> {
    Some(Span {
        start_line,
        start_col,
        end_line,
        end_col,
    })
}

fn result(path: &str, diagnostics: Vec<Diagnostic>) -> LintResult {
    LintResult {
        path: PathBuf::from(path),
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

fn run(results: Vec<LintResult>) -> LintRun {
    LintRun {
        results,
        errors: Vec::new(),
        checked: 1,
        skipped: Vec::new(),
        suppressed: Vec::new(),
        degraded: Vec::new(),
        configs: Vec::new(),
        discovery: DiscoveryReport::default(),
        components: ComponentsReport::default(),
        timings: None,
    }
}

fn sarif(run: &LintRun) -> Value {
    sarif_with(run, &context(true), &Limits::GITHUB)
}

fn sarif_with(run: &LintRun, context: &SarifContext<'_>, limits: &Limits) -> Value {
    let text = render(run, context, limits).expect("render");
    serde_json::from_str(&text).expect("the output is one JSON document")
}

fn assert_valid(document: &Value) {
    let schema: Value = serde_json::from_str(SCHEMA).expect("vendored schema parses");
    let validator = jsonschema::validator_for(&schema).expect("schema compiles");
    let errors: Vec<String> = validator
        .iter_errors(document)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    assert!(errors.is_empty(), "schema violations:\n{}", errors.join("\n"));
}

fn results(document: &Value) -> &Vec<Value> {
    document["runs"][0]["results"].as_array().expect("results array")
}

fn notifications(document: &Value) -> Vec<Value> {
    document["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn the_vendored_schema_rejects_a_document_without_a_version() {
    let schema: Value = serde_json::from_str(SCHEMA).expect("schema parses");
    let validator = jsonschema::validator_for(&schema).expect("schema compiles");
    assert!(!validator.is_valid(&json!({ "runs": [] })));
    assert!(validator.is_valid(&json!({ "version": "2.1.0", "runs": [] })));
}

#[test]
fn a_single_finding_produces_exactly_the_specified_document() {
    let mut finding = diagnostic(
        "ruff",
        Some("E501"),
        Severity::Warning,
        "Line too long",
        span(3, 5, 3, 90),
    );
    finding.url = Some("https://docs.astral.sh/ruff/rules/line-too-long".to_owned());
    finding.description = Some("Lines should be short.".to_owned());
    let document = sarif(&run(vec![result("src/app.py", vec![finding])]));

    assert_valid(&document);
    assert_eq!(
        document,
        json!({
            "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
            "version": "2.1.0",
            "runs": [{
                "tool": { "driver": {
                    "name": "poly",
                    "version": "9.9.9",
                    "informationUri": "https://github.com/polylint/polylint",
                    "rules": [{
                        "id": "ruff:E501",
                        "helpUri": "https://docs.astral.sh/ruff/rules/line-too-long",
                        "defaultConfiguration": { "level": "warning" },
                        "properties": { "severity": "warning" }
                    }]
                }},
                "columnKind": "unicodeCodePoints",
                "invocations": [{ "executionSuccessful": true }],
                "results": [{
                    "ruleId": "ruff:E501",
                    "ruleIndex": 0,
                    "level": "warning",
                    "message": { "text": "Line too long" },
                    "locations": [{ "physicalLocation": {
                        "artifactLocation": { "uri": "src/app.py" },
                        "region": { "startLine": 3, "startColumn": 5, "endLine": 3, "endColumn": 90 }
                    }}],
                    "properties": {
                        "engine": "ruff",
                        "severity": "warning",
                        "description": "Lines should be short."
                    },
                    "suppressions": []
                }]
            }]
        })
    );
}

#[test]
fn a_clean_run_is_a_valid_log_with_no_results() {
    let document = sarif(&run(Vec::new()));

    assert_valid(&document);
    assert_eq!(results(&document), &Vec::<Value>::new());
    assert_eq!(document["runs"][0]["tool"]["driver"]["rules"], json!([]));
}

#[test]
fn poly_severities_map_to_sarif_levels_and_keep_the_original() {
    let cases = [
        (Severity::Error, "error", "error"),
        (Severity::Warning, "warning", "warning"),
        (Severity::Info, "note", "info"),
        (Severity::Hint, "note", "hint"),
    ];
    for (severity, level, original) in cases {
        let finding = diagnostic("typos", Some("typo"), severity, "t", span(1, 1, 1, 2));
        let document = sarif(&run(vec![result("a.md", vec![finding])]));

        assert_valid(&document);
        let first = &results(&document)[0];
        assert_eq!(first["level"], level, "level of {original}");
        assert_eq!(first["properties"]["severity"], original, "severity of {original}");
        let rule = &document["runs"][0]["tool"]["driver"]["rules"][0];
        assert_eq!(rule["defaultConfiguration"]["level"], level, "rule level of {original}");
        assert_eq!(rule["properties"]["severity"], original, "rule severity of {original}");
    }
}

#[test]
fn a_finding_without_a_span_starts_on_line_one() {
    let finding = diagnostic("ruff", Some("F401"), Severity::Error, "unused", None);
    let document = sarif(&run(vec![result("a.py", vec![finding])]));

    assert_valid(&document);
    assert_eq!(
        results(&document)[0]["locations"][0]["physicalLocation"],
        json!({ "artifactLocation": { "uri": "a.py" }, "region": { "startLine": 1 } })
    );
}

#[test]
fn a_finding_without_a_code_uses_the_engine_unknown_rule() {
    let finding = diagnostic("typos", None, Severity::Warning, "typo", span(1, 1, 1, 2));
    let document = sarif(&run(vec![result("a.md", vec![finding])]));

    assert_valid(&document);
    assert_eq!(results(&document)[0]["ruleId"], "typos/unknown");
    assert_eq!(document["runs"][0]["tool"]["driver"]["rules"][0]["id"], "typos/unknown");
}

#[test]
fn rules_are_deduplicated_sorted_and_indexed_from_each_result() {
    let b = diagnostic("ruff", Some("F401"), Severity::Error, "b", span(1, 1, 1, 2));
    let a = diagnostic(
        "biome",
        Some("css/noDuplicateProperties"),
        Severity::Warning,
        "a",
        span(1, 1, 1, 2),
    );
    let b_again = diagnostic("ruff", Some("F401"), Severity::Error, "b2", span(2, 1, 2, 2));
    let document = sarif(&run(vec![result("x.py", vec![b, a, b_again])]));

    assert_valid(&document);
    let ids: Vec<&str> = document["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .expect("rules")
        .iter()
        .map(|rule| rule["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["biome:css/noDuplicateProperties", "ruff:F401"]);
    for entry in results(&document) {
        let index = usize::try_from(entry["ruleIndex"].as_u64().expect("ruleIndex")).expect("fits");
        assert_eq!(ids[index], entry["ruleId"].as_str().expect("ruleId"));
    }
}

#[test]
fn a_rule_reports_the_most_severe_level_seen() {
    let low = diagnostic("ruff", Some("X1"), Severity::Hint, "low", span(1, 1, 1, 2));
    let high = diagnostic("ruff", Some("X1"), Severity::Error, "high", span(2, 1, 2, 2));
    let document = sarif(&run(vec![result("x.py", vec![low, high])]));

    let rule = &document["runs"][0]["tool"]["driver"]["rules"][0];
    assert_eq!(rule["defaultConfiguration"]["level"], "error");
    assert_eq!(rule["properties"]["severity"], "error");
}

// The cases are POSIX absolute paths, which Windows does not treat as absolute.
#[cfg(unix)]
#[test]
fn an_absolute_path_outside_the_root_keeps_every_component() {
    let cases = [
        ("/work/other/a.py", "../other/a.py"),
        ("/work/a.py", "../a.py"),
        ("/work/repo-other/a.py", "../repo-other/a.py"),
    ];
    for (input, uri) in cases {
        let finding = diagnostic("ruff", Some("E1"), Severity::Error, "t", span(1, 1, 1, 2));
        let document = sarif(&run(vec![result(input, vec![finding])]));

        assert_valid(&document);
        let location = &results(&document)[0]["locations"][0]["physicalLocation"]["artifactLocation"];
        assert_eq!(location, &json!({ "uri": uri }), "uri of {input}");
        assert_eq!(
            normalize(&Path::new(ROOT).join(uri)),
            PathBuf::from(input),
            "the uri of {input} resolves back to it"
        );
    }
}

/// Resolve `.` and `..` components the way a consumer of the relative URI would.
// Only the POSIX-absolute case above uses it; the Windows path shapes have their own tests.
#[cfg(unix)]
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[test]
fn paths_are_relative_forward_slashed_and_percent_encoded() {
    let cases = [
        ("src/a.py", "src/a.py"),
        ("./src/a.py", "src/a.py"),
        ("/work/repo/src/a.py", "src/a.py"),
        ("src/my file#1.py", "src/my%20file%231.py"),
        ("src/ünï.py", "src/%C3%BCn%C3%AF.py"),
    ];
    for (input, uri) in cases {
        let finding = diagnostic("ruff", Some("E1"), Severity::Error, "t", span(1, 1, 1, 2));
        let document = sarif(&run(vec![result(input, vec![finding])]));

        assert_valid(&document);
        let location = &results(&document)[0]["locations"][0]["physicalLocation"]["artifactLocation"];
        assert_eq!(location, &json!({ "uri": uri }), "uri of {input}");
    }
}

#[test]
fn no_base_uri_is_declared() {
    let finding = diagnostic("ruff", Some("E1"), Severity::Error, "t", span(1, 1, 1, 2));
    let document = sarif(&run(vec![result("a.py", vec![finding])]));

    assert!(document["runs"][0].get("originalUriBaseIds").is_none());
    assert!(
        !document.to_string().contains(ROOT),
        "the checkout path leaks into the log"
    );
}

fn suppressed(path: &str, code: Option<&str>, reason: SuppressionReason) -> SuppressedDiagnostic {
    let mut finding = Diagnostic::new("ruff", Severity::Warning, "Line too long");
    finding.code = code.map(str::to_owned);
    finding.span = span(2, 1, 2, 9);
    SuppressedDiagnostic::new(Path::new(path), &finding, reason)
}

#[test]
fn suppressed_findings_are_results_that_carry_suppressions() {
    let mut run = run(Vec::new());
    run.suppressed = vec![
        suppressed("a.py", Some("E501"), SuppressionReason::InlineSuppression),
        suppressed("b.py", Some("E501"), SuppressionReason::PerFileIgnore),
        suppressed("c.py", None, SuppressionReason::DefaultPathExclusion),
    ];
    let document = sarif(&run);

    assert_valid(&document);
    let summary: Vec<(String, String, Value)> = results(&document)
        .iter()
        .map(|entry| {
            (
                entry["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
                    .as_str()
                    .expect("uri")
                    .to_owned(),
                entry["ruleId"].as_str().expect("ruleId").to_owned(),
                entry["suppressions"].clone(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "a.py".to_owned(),
                "ruff:E501".to_owned(),
                json!([{ "kind": "inSource" }])
            ),
            (
                "b.py".to_owned(),
                "ruff:E501".to_owned(),
                json!([{ "kind": "external" }])
            ),
            (
                "c.py".to_owned(),
                "ruff/unknown".to_owned(),
                json!([{ "kind": "external" }])
            ),
        ]
    );
}

#[test]
fn active_findings_carry_an_empty_suppressions_array() {
    let finding = diagnostic("ruff", Some("E1"), Severity::Error, "t", span(1, 1, 1, 2));
    let document = sarif(&run(vec![result("a.py", vec![finding])]));

    assert_valid(&document);
    assert_eq!(results(&document)[0]["suppressions"], json!([]));
}

#[test]
fn a_mixed_run_never_mixes_a_missing_and_a_present_suppressions_key() {
    let mut mixed = run(vec![result(
        "a.py",
        vec![diagnostic(
            "ruff",
            Some("E1"),
            Severity::Error,
            "active",
            span(1, 1, 1, 2),
        )],
    )]);
    mixed.suppressed = vec![suppressed("b.py", Some("E1"), SuppressionReason::InlineSuppression)];
    let document = sarif(&mixed);

    assert_valid(&document);
    for entry in results(&document) {
        assert!(entry["suppressions"].is_array(), "{entry}");
    }
}

#[test]
fn a_relative_help_uri_is_not_emitted() {
    let mut relative = diagnostic("astgrep", Some("no-print"), Severity::Warning, "t", span(1, 1, 1, 2));
    relative.url = Some("docs/no-print.md".to_owned());
    let mut absolute = diagnostic(
        "astgrep",
        Some("no-print-docs"),
        Severity::Warning,
        "t",
        span(1, 1, 1, 2),
    );
    absolute.url = Some("https://example.com/no-print".to_owned());
    let document = sarif(&run(vec![result("a.rs", vec![relative, absolute])]));

    assert_valid(&document);
    let rules = document["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .expect("rules");
    assert_eq!(rules[0].get("helpUri"), None, "{rules:?}");
    assert_eq!(
        rules[1]["helpUri"], "https://example.com/no-print",
        "the same rule's absolute link is kept"
    );
}

#[test]
fn literal_braces_in_a_message_are_doubled() {
    let finding = diagnostic(
        "ruff",
        Some("E1"),
        Severity::Error,
        "Use {0} literally",
        span(1, 1, 1, 2),
    );
    let document = sarif(&run(vec![result("a.py", vec![finding])]));

    assert_eq!(results(&document)[0]["message"]["text"], "Use {{0}} literally");
}

#[test]
fn a_region_never_ends_before_it_starts() {
    let finding = diagnostic("ruff", Some("E1"), Severity::Error, "t", span(1, 9, 1, 4));
    let document = sarif(&run(vec![result("a.py", vec![finding])]));

    assert_valid(&document);
    let region = &results(&document)[0]["locations"][0]["physicalLocation"]["region"];
    assert_eq!(region["startColumn"], 9);
    assert_eq!(region["endColumn"], 9);
}

#[test]
fn two_languages_share_a_rule_code_but_not_a_descriptor() {
    let rust = diagnostic(
        "astgrep",
        Some("no-print"),
        Severity::Warning,
        "print",
        span(1, 1, 1, 2),
    );
    let python = rust.clone();
    let document = sarif(&run(vec![result("a.rs", vec![rust]), result("a.py", vec![python])]));

    assert_valid(&document);
    let ids: Vec<&str> = document["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .expect("rules")
        .iter()
        .map(|rule| rule["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["astgrep:no-print (python)", "astgrep:no-print (rust)"]);
    let indices: Vec<u64> = results(&document)
        .iter()
        .map(|entry| entry["ruleIndex"].as_u64().expect("index"))
        .collect();
    assert_ne!(indices[0], indices[1], "{indices:?}");
}

#[test]
fn a_phase_error_fails_the_invocation_and_is_a_notification() {
    let mut context = context(true);
    context.phase_error = Some("cargo clippy exited 101");
    let document = sarif_with(&run(Vec::new()), &context, &Limits::GITHUB);

    assert_valid(&document);
    assert_eq!(document["runs"][0]["invocations"][0]["executionSuccessful"], false);
    assert!(
        notifications(&document).iter().any(|entry| entry["message"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("cargo clippy exited 101"))),
        "{:?}",
        notifications(&document)
    );
}

#[test]
fn the_github_limits_are_the_documented_25000_each() {
    assert_eq!(Limits::GITHUB.results, 25_000);
    assert_eq!(Limits::GITHUB.rules, 25_000);
}

#[test]
fn run_errors_skips_and_degraded_tools_become_notifications() {
    let mut run = run(vec![result("a.py", Vec::new())]);
    run.errors = vec![LintError {
        path: PathBuf::from("bad.py"),
        message: "file is not valid UTF-8".to_owned(),
    }];
    run.skipped = vec![SkippedFile {
        path: PathBuf::from("App.csproj"),
        reason: "no engine covers this file".to_owned(),
    }];
    run.degraded = vec![DegradedTool {
        tool: "shellcheck".to_owned(),
        language: Language::Shell,
        reason: "not found".to_owned(),
        files: vec![PathBuf::from("run.sh"), PathBuf::from("b.sh")],
    }];
    let document = sarif_with(&run, &context(false), &Limits::GITHUB);

    assert_valid(&document);
    assert_eq!(document["runs"][0]["invocations"][0]["executionSuccessful"], false);
    assert_eq!(
        notifications(&document),
        vec![
            json!({
                "level": "error",
                "message": { "text": "bad.py: file is not valid UTF-8" },
                "locations": [{ "physicalLocation": { "artifactLocation": { "uri": "bad.py" } } }]
            }),
            json!({
                "level": "note",
                "message": { "text": "skipped App.csproj: no engine covers this file" },
                "locations": [{ "physicalLocation": { "artifactLocation": { "uri": "App.csproj" } } }]
            }),
            json!({
                "level": "warning",
                "message": { "text": "shellcheck not found: 2 shell files were handled without it" }
            }),
        ]
    );
}

#[test]
fn a_verified_run_has_no_notifications_key() {
    let document = sarif(&run(Vec::new()));

    assert!(
        document["runs"][0]["invocations"][0]
            .get("toolExecutionNotifications")
            .is_none()
    );
}

#[test]
fn the_output_does_not_depend_on_result_order() {
    let findings: Vec<Diagnostic> = (1..=3)
        .map(|line| {
            diagnostic(
                "ruff",
                Some("E1"),
                Severity::Error,
                &format!("t{line}"),
                span(line, 1, line, 2),
            )
        })
        .collect();
    let forward = render(
        &run(vec![result("a.py", findings.clone())]),
        &context(true),
        &Limits::GITHUB,
    )
    .expect("render");
    let mut reversed_findings = findings;
    reversed_findings.reverse();
    let reversed = render(
        &run(vec![result("a.py", reversed_findings)]),
        &context(true),
        &Limits::GITHUB,
    )
    .expect("render");

    assert_eq!(forward, reversed, "the same findings render the same bytes");
}

#[test]
fn findings_that_differ_only_in_description_still_render_the_same_bytes() {
    let mut first = diagnostic("ruff", Some("E1"), Severity::Error, "t", span(1, 1, 1, 2));
    first.description = Some("first".to_owned());
    let mut second = first.clone();
    second.description = Some("second".to_owned());
    let forward_runner = || run(vec![result("a.py", vec![first.clone(), second.clone()])]);
    let backward_runner = || run(vec![result("a.py", vec![second.clone(), first.clone()])]);

    assert_eq!(
        render(&forward_runner(), &context(true), &Limits::GITHUB).expect("render"),
        render(&backward_runner(), &context(true), &Limits::GITHUB).expect("render"),
    );
}

#[test]
fn too_many_results_drop_the_lowest_severity_first_and_say_so() {
    let limits = Limits { results: 2, rules: 100 };
    let findings = vec![
        diagnostic("ruff", Some("H"), Severity::Hint, "hint", span(1, 1, 1, 2)),
        diagnostic("ruff", Some("E"), Severity::Error, "error b", span(9, 1, 9, 2)),
        diagnostic("ruff", Some("W"), Severity::Warning, "warning", span(2, 1, 2, 2)),
        diagnostic("ruff", Some("E"), Severity::Error, "error a", span(4, 1, 4, 2)),
    ];
    let document = sarif_with(&run(vec![result("a.py", findings)]), &context(true), &limits);

    assert_valid(&document);
    let kept: Vec<&str> = results(&document)
        .iter()
        .map(|entry| entry["message"]["text"].as_str().expect("text"))
        .collect();
    assert_eq!(kept, ["error a", "error b"]);
    let rule_ids: Vec<&str> = document["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .expect("rules")
        .iter()
        .map(|rule| rule["id"].as_str().expect("id"))
        .collect();
    assert_eq!(rule_ids, ["ruff:E"]);
    assert_eq!(
        notifications(&document),
        vec![json!({
            "level": "warning",
            "message": { "text": "SARIF output truncated: kept 2 of 4 results (limit 2 results, 100 rules)" }
        })]
    );
}

#[test]
fn too_many_rules_drop_the_results_of_the_surplus_rules() {
    let limits = Limits { results: 100, rules: 1 };
    let findings = vec![
        diagnostic("ruff", Some("B"), Severity::Error, "b", span(2, 1, 2, 2)),
        diagnostic("ruff", Some("A"), Severity::Error, "a", span(1, 1, 1, 2)),
        diagnostic("ruff", Some("A"), Severity::Error, "a2", span(3, 1, 3, 2)),
    ];
    let document = sarif_with(&run(vec![result("a.py", findings)]), &context(true), &limits);

    assert_valid(&document);
    let kept: Vec<&str> = results(&document)
        .iter()
        .map(|entry| entry["message"]["text"].as_str().expect("text"))
        .collect();
    assert_eq!(kept, ["a", "a2"]);
    assert_eq!(
        document["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .expect("rules")
            .len(),
        1
    );
}

#[test]
fn a_run_within_the_limits_records_no_truncation() {
    let findings = vec![diagnostic("ruff", Some("E"), Severity::Error, "e", span(1, 1, 1, 2))];
    let document = sarif_with(
        &run(vec![result("a.py", findings)]),
        &context(true),
        &Limits { results: 1, rules: 1 },
    );

    assert!(notifications(&document).is_empty());
}
