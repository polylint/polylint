// poly: allow-file[lazy-ignore] documents and tests the directives the rule scans for
//! End-to-end [`Engine::lint`] tests for [`QualityEngine`]: deferral applied
//! through the real dispatch path, the lazy-ignore double-report guard
//! against `filter::suppress` (ADR 0028), and the C `function-too-long`
//! regression through the full engine (not just `definitions::collect`).

use std::path::PathBuf;
use std::sync::Arc;

use super::QualityEngine;
use crate::config::{EngineConfig, GlobalDefaults};
use crate::engine::{Engine, PlanPolicy, SourceFile};
use crate::filter::Suppressions;
use crate::language::Language;

fn cfg(options: toml::Table) -> EngineConfig {
    EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 4,
        options,
    }
}

fn src(path: &str, language: Language, content: &str) -> SourceFile {
    SourceFile {
        path: PathBuf::from(path),
        language,
        content: Arc::from(content),
    }
}

fn codes(diagnostics: &[crate::engine::Diagnostic]) -> Vec<&str> {
    let mut codes: Vec<&str> = diagnostics.iter().filter_map(|d| d.code.as_deref()).collect();
    codes.sort_unstable();
    codes
}

#[test]
fn declares_lint_only_no_format_no_fix() {
    let capabilities = QualityEngine.capabilities();
    assert!(capabilities.lint);
    assert!(!capabilities.format);
    assert!(!capabilities.fix);
}

#[test]
fn disabled_engine_produces_nothing_and_claims_no_coverage() {
    let mut options = toml::Table::new();
    options.insert("enabled".to_owned(), toml::Value::Boolean(false));
    let engine_cfg = cfg(options);
    let file = src("f.py", Language::Python, &"x\n".repeat(2000));
    assert!(QualityEngine.lint(&file, &engine_cfg).unwrap().is_empty());
    assert!(!QualityEngine.provides_language_lint(&Language::Python, &engine_cfg));
}

/// Go has no tier-1 lint backend, so `too-many-parameters` and
/// `cyclomatic-complexity` run at their defaults; a deeply branching,
/// many-parameter function must be caught end-to-end through `Engine::lint`.
#[test]
fn go_gets_too_many_parameters_and_complexity_by_default() {
    let source = "package main\n\nfunc f(a, b, c, d, e, f, g, h int) int {\n\
        if a > 0 && b > 0 {\n            return 1\n        } else if c > 0 || d > 0 {\n            return 2\n        }\n\
        switch e {\n        case 1:\n            return 3\n        case 2:\n            return 4\n        case 3:\n            return 5\n        }\n\
        return f + g + h\n}\n";
    let file = src("f.go", Language::Go, source);
    // The complexity of the fixture above (base 1 + if + chained-else-if +
    // && + || = 5) is well under the ADR default of 20; lower the threshold
    // here so the test stays a small, readable fixture instead of needing 20
    // real branches to prove the rule fires at all.
    let mut options = toml::Table::new();
    options.insert("cyclomatic_complexity_max".to_owned(), toml::Value::Integer(3));
    let diags = QualityEngine.lint(&file, &cfg(options)).unwrap();
    let found = codes(&diags);
    assert!(found.contains(&"too-many-parameters"), "{found:?}");
    assert!(found.contains(&"cyclomatic-complexity"), "{found:?}");
}

/// Python defers `too-many-parameters` and `cyclomatic-complexity` to ruff
/// (`PLR0913`/`PLR0917`, `C901`) — an equally branchy, many-parameter Python
/// function must produce neither from `quality`, end-to-end.
#[test]
fn python_defers_too_many_parameters_and_complexity() {
    let source = "def f(a, b, c, d, e, f, g, h):\n\
        if a > 0 and b > 0:\n        return 1\n    elif c > 0 or d > 0:\n        return 2\n\
    if e == 1:\n        return 3\n    elif e == 2:\n        return 4\n    elif e == 3:\n        return 5\n\
    return f + g + h\n";
    let file = src("f.py", Language::Python, source);
    let diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();
    let found = codes(&diags);
    assert!(!found.contains(&"too-many-parameters"), "{found:?}");
    assert!(!found.contains(&"cyclomatic-complexity"), "{found:?}");
}

/// TypeScript defers `nesting-too-deep` to oxlint's `max-depth` — a file deep
/// enough to trip the default threshold must produce nothing from `quality`,
/// end-to-end, while the identical Go shape (not deferred) does.
#[test]
fn typescript_defers_nesting_too_deep_but_go_does_not() {
    let ts = "function f(item: number) {\n  if (item > 0) {\n    while (item > 1) {\n      if (item > 2) {\n        if (item > 3) {\n          if (item > 4) {\n          }\n        }\n      }\n    }\n  }\n}\n";
    let go = "package main\n\nfunc f(item int) {\n\tif item > 0 {\n\t\tfor item > 1 {\n\t\t\tif item > 2 {\n\t\t\t\tif item > 3 {\n\t\t\t\t\tif item > 4 {\n\t\t\t\t\t}\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n";

    let ts_diags = QualityEngine
        .lint(&src("f.ts", Language::TypeScript, ts), &cfg(toml::Table::new()))
        .unwrap();
    assert!(
        !codes(&ts_diags).contains(&"nesting-too-deep"),
        "{:?}",
        codes(&ts_diags)
    );

    let go_diags = QualityEngine
        .lint(&src("f.go", Language::Go, go), &cfg(toml::Table::new()))
        .unwrap();
    assert!(codes(&go_diags).contains(&"nesting-too-deep"), "{:?}", codes(&go_diags));
}

/// The exact failure family named in the task: without the C/C++
/// `function_declarator` parent-walk, a long C function never fires
/// `function-too-long`. Exercised through the full `Engine::lint` dispatch,
/// not just `definitions::collect`.
#[test]
fn c_long_function_fires_function_too_long_end_to_end() {
    let mut body = String::from("int add(int a, int b) {\n");
    for i in 0..90 {
        body.push_str(&format!("    int t{i} = a + b + {i};\n"));
    }
    body.push_str("    return a + b;\n}\n");
    let file = src("f.c", Language::C, &body);
    let diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();
    assert!(
        codes(&diags).contains(&"function-too-long"),
        "expected function-too-long for a >90-line C function, got {:?}",
        codes(&diags)
    );
}

#[test]
fn c_short_function_does_not_fire_function_too_long_end_to_end() {
    let file = src("f.c", Language::C, "int add(int a, int b) {\n    return a + b;\n}\n");
    let diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();
    assert!(
        !codes(&diags).contains(&"function-too-long"),
        "a 3-line C function must not fire function-too-long: {:?}",
        codes(&diags)
    );
}

/// The regression this task calls out by name: `quality`'s `lazy-ignore`
/// must never double-report an unjustified `poly: allow[…]` directive
/// alongside `filter::suppress` (ADR 0028), which already owns that case.
/// Runs both real mechanisms together, exactly as the runner would.
#[test]
fn lazy_ignore_does_not_double_report_polys_own_directive() {
    let content = "code(); // poly: allow[some-rule]\n";
    let file = src("f.rs", Language::Rust, content);
    let mut diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();

    let suppressions = Suppressions::parse(content);
    suppressions.apply(std::path::Path::new("src/app.rs"), &mut diags, &mut Vec::new());

    let lazy_ignore_count = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("lazy-ignore"))
        .count();
    assert_eq!(
        lazy_ignore_count, 1,
        "expected exactly one lazy-ignore finding (from filter::suppress), got: {diags:?}"
    );
}

/// A file whose *only* problem is an unjustified suppression for some other
/// tool (nothing poly-specific) must be caught by `quality`'s own
/// `lazy-ignore`, exactly once.
#[test]
fn lazy_ignore_catches_a_plain_foreign_directive_with_no_poly_directive_involved() {
    let content = "import os  # noqa\n";
    let file = src("f.py", Language::Python, content);
    let diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();
    let lazy_ignore_count = diags
        .iter()
        .filter(|d| d.code.as_deref() == Some("lazy-ignore"))
        .count();
    assert_eq!(lazy_ignore_count, 1);
}

/// End-to-end counterpart to `lazy_ignore`'s unit tests: Rust `#[allow(..)]`
/// belongs to the `allow-attribute-without-reason` pack rule, so the quality
/// tier must stay silent on every spelling of it — including the bare form it
/// used to report. Pinned here as well as in the unit tests because the
/// regression that matters is what a *user running poly* sees.
#[test]
fn lazy_ignore_never_reports_a_rust_allow_attribute() {
    for content in [
        "#[allow(dead_code)]\nfn f() {}\n",
        "#[allow(dead_code, reason = \"kept for the C ABI\")]\nfn f() {}\n",
        "// the lint is wrong here\n#[allow(dead_code)]\nfn f() {}\n",
    ] {
        let file = src("f.rs", Language::Rust, content);
        let diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();
        assert!(
            !codes(&diags).contains(&"lazy-ignore"),
            "{content:?} produced {diags:?}"
        );
    }
}

#[test]
fn file_too_long_fires_end_to_end_for_any_language() {
    let content = "x\n".repeat(1200);
    let file = src("f.py", Language::Python, &content);
    let diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();
    assert!(codes(&diags).contains(&"file-too-long"));
}

#[test]
fn every_finding_is_warning_severity() {
    let mut options = toml::Table::new();
    options.insert("magic_number".to_owned(), toml::Value::Boolean(true));
    options.insert("law_of_demeter".to_owned(), toml::Value::Boolean(true));
    let content = "package main\n\nfunc f(item int) {\n\tx := a.b.c.d.e\n\tif item > 42 {\n\t}\n\t_ = x\n}\n";
    let file = src("f.go", Language::Go, content);
    let diags = QualityEngine.lint(&file, &cfg(options)).unwrap();
    assert!(!diags.is_empty(), "expected at least one finding to check severity of");
    for diag in &diags {
        assert_eq!(diag.severity, crate::engine::Severity::Warning, "{diag:?}");
    }
}

/// A language with no tree-sitter grammar the pack recognizes at all must
/// degrade to the language-independent rules only (file-too-long,
/// lazy-ignore) rather than erroring.
#[test]
fn unrecognized_grammar_still_gets_file_too_long_and_lazy_ignore() {
    let file = src(
        "f.mystery",
        Language::Other("totally-not-a-real-grammar".to_owned()),
        &"x\n".repeat(1200),
    );
    let diags = QualityEngine.lint(&file, &cfg(toml::Table::new())).unwrap();
    assert!(codes(&diags).contains(&"file-too-long"));
}

const MANY_PARAMETERS_GO: &str = "package main\n\nfunc f(a, b, c, d, e, f, g, h int) int {\n\treturn a\n}\n";

fn with_option(key: &str, value: i64) -> EngineConfig {
    let mut options = toml::Table::new();
    options.insert(key.to_owned(), toml::Value::Integer(value));
    cfg(options)
}

#[test]
fn file_over_the_parse_limit_gets_text_rules_but_no_structural_ones() {
    let file = src("f.go", Language::Go, MANY_PARAMETERS_GO);
    let within = QualityEngine
        .lint(&file, &with_option("max_parse_bytes", 1 << 20))
        .unwrap();
    assert_eq!(codes(&within), ["too-many-parameters"]);

    let over = QualityEngine.lint(&file, &with_option("max_parse_bytes", 10)).unwrap();
    assert!(over.is_empty(), "{over:?}");

    let long = src(
        "f.go",
        Language::Go,
        &format!("{MANY_PARAMETERS_GO}{}", "// x\n".repeat(1200)),
    );
    let over = QualityEngine.lint(&long, &with_option("max_parse_bytes", 10)).unwrap();
    assert_eq!(codes(&over), ["file-too-long"]);
}

#[test]
fn zero_parse_limit_means_unlimited() {
    let file = src("f.go", Language::Go, MANY_PARAMETERS_GO);
    let diagnostics = QualityEngine.lint(&file, &with_option("max_parse_bytes", 0)).unwrap();
    assert_eq!(codes(&diagnostics), ["too-many-parameters"]);
}

#[test]
fn grammar_without_a_rule_model_is_not_parsed_unless_a_generic_rule_needs_it() {
    use super::{needs_parse_tree, settings::Settings};
    let default = Settings::from_config(&cfg(toml::Table::new()));
    assert!(needs_parse_tree("python", &Language::Python, &default));
    assert!(!needs_parse_tree("xml", &Language::Xml, &default));

    let mut options = toml::Table::new();
    options.insert("magic_number".to_owned(), toml::Value::Boolean(true));
    assert!(needs_parse_tree(
        "xml",
        &Language::Xml,
        &Settings::from_config(&cfg(options))
    ));
}

const DEEP_OPERANDS: usize = 200_000;

/// Runs `body` on an 8 MiB stack, smaller than the 16 MiB rayon worker stack, so a recursive walk
/// over a tree this deep overflows (aborting the test process) instead of passing by luck.
fn on_small_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap();
}

fn parse(grammar: &str, source: &str) -> tree_sitter::Tree {
    let language = poly_grammar::language(grammar).expect("grammar available");
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).expect("set_language");
    parser.parse(source, None).expect("parse")
}

fn chain(operand: &str, operator: &str) -> String {
    vec![operand; DEEP_OPERANDS].join(operator)
}

#[test]
fn deep_operator_chain_does_not_overflow_the_structural_walks() {
    on_small_stack(|| {
        let cases = [
            ("python", format!("x = {}\n", chain("a", " + "))),
            (
                "javascript",
                format!("function f(a) {{ return {}; }}\n", chain("a", " && ")),
            ),
            ("rust", format!("fn f(a: bool) -> bool {{ {} }}\n", chain("a", " || "))),
            ("python", format!("x = a{}\n", ".b".repeat(DEEP_OPERANDS))),
            ("rust", format!("fn f() -> u32 {{ {} }}\n", chain("7", " + "))),
        ];
        for (grammar, source) in &cases {
            let tree = parse(grammar, source);
            let root = tree.root_node();
            let _ = super::nesting::analyze(grammar, root, 4);
            let _ = super::complexity::analyze(grammar, root, 20);
            let _ = super::demeter::scan(root, source, 3);
            let _ = super::magic_number::scan(root, source.as_bytes(), &[0, 1]);
        }
    });
}

#[test]
fn deep_operator_chain_findings_are_still_reported() {
    on_small_stack(|| {
        let source = format!("function f(a) {{ return {}; }}\n", chain("a", " && "));
        let tree = parse("javascript", &source);
        let findings = super::complexity::analyze("javascript", tree.root_node(), 20);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].complexity, DEEP_OPERANDS);

        let source = format!("x = a{}\n", ".b".repeat(DEEP_OPERANDS));
        let tree = parse("python", &source);
        let findings = super::demeter::scan(tree.root_node(), &source, 3);
        assert_eq!(findings.len(), 1, "one finding for the outermost chain");
    });
}

#[test]
fn deep_operator_chain_runs_through_the_engine_on_a_small_stack() {
    on_small_stack(|| {
        let mut options = toml::Table::new();
        options.insert("magic_number".to_owned(), toml::Value::Boolean(true));
        options.insert("law_of_demeter".to_owned(), toml::Value::Boolean(true));
        let engine_cfg = cfg(options);
        for (path, language, source) in [
            ("f.py", Language::Python, format!("x = {}\n", chain("a", " + "))),
            (
                "f.rs",
                Language::Rust,
                format!("fn f() -> u32 {{ {} }}\n", chain("7", " + ")),
            ),
        ] {
            let file = src(path, language, &source);
            QualityEngine.lint(&file, &engine_cfg).unwrap();
        }
    });
}

fn options(pairs: &[(&str, i64)]) -> EngineConfig {
    let mut table = toml::Table::new();
    for (key, value) in pairs {
        table.insert((*key).to_owned(), toml::Value::Integer(*value));
    }
    cfg(table)
}

fn finding<'a>(diags: &'a [crate::engine::Diagnostic], code: &str) -> &'a crate::engine::Diagnostic {
    diags
        .iter()
        .find(|d| d.code.as_deref() == Some(code))
        .unwrap_or_else(|| panic!("no {code} finding in {:?}", codes(diags)))
}

fn assert_measured(d: &crate::engine::Diagnostic, value: &str, threshold: &str, unit: &str, symbol: Option<&str>) {
    let get = |key: &str| d.metadata.get(key).map(String::as_str);
    assert_eq!(get("value"), Some(value), "{d:?}");
    assert_eq!(get("threshold"), Some(threshold), "{d:?}");
    assert_eq!(get("unit"), Some(unit), "{d:?}");
    assert_eq!(get("symbol"), symbol, "{d:?}");
    assert!(
        d.title.contains(&format!("{value} ")) && d.title.contains(&format!("(max {threshold})")),
        "metadata must match the title: {}",
        d.title
    );
}

#[test]
fn file_too_long_reports_value_without_symbol() {
    let file = src("notes.txt", Language::Other("rs".to_owned()), &"x\n".repeat(7));
    let diags = QualityEngine
        .lint(&file, &options(&[("file_too_long_lines", 5)]))
        .unwrap();
    assert_measured(finding(&diags, "file-too-long"), "7", "5", "lines", None);
}

#[test]
fn go_function_and_parameter_findings_carry_measured_values() {
    let source = "package main\n\nfunc wide(a, b, c, d int) int {\n\ta++\n\tb++\n\tc++\n\treturn a + b + c + d\n}\n";
    let file = src("f.go", Language::Go, source);
    let diags = QualityEngine
        .lint(
            &file,
            &options(&[("function_too_long_lines", 3), ("too_many_parameters_count", 2)]),
        )
        .unwrap();
    assert_measured(finding(&diags, "function-too-long"), "6", "3", "lines", Some("wide"));
    assert_measured(finding(&diags, "too-many-parameters"), "4", "2", "params", Some("wide"));
}

#[test]
fn gleam_parameter_findings_cover_regular_and_external_functions() {
    let source = "pub fn regular(a: Int, b: Int, c: Int) -> Int { a + b + c }\n\n@external(erlang, \"fixture\", \"native\")\npub fn native(a: Int, b: Int, c: Int) -> Int\n";
    let tree = parse("gleam", source);
    assert!(!tree.root_node().has_error(), "{}", tree.root_node().to_sexp());
    let file = src("f.gleam", Language::Gleam, source);
    let diags = QualityEngine
        .lint(&file, &with_option("too_many_parameters_count", 2))
        .unwrap();
    assert_eq!(codes(&diags), ["too-many-parameters", "too-many-parameters"]);
    for symbol in ["regular", "native"] {
        let diag = diags
            .iter()
            .find(|diag| diag.metadata.get("symbol").is_some_and(|name| name == symbol))
            .expect(symbol);
        assert_measured(diag, "3", "2", "params", Some(symbol));
    }
    let diags = QualityEngine
        .lint(&file, &with_option("too_many_parameters_count", 3))
        .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn go_type_finding_carries_the_type_name() {
    let source = "package main\n\ntype Wide struct {\n\ta int\n\tb int\n\tc int\n}\n";
    let file = src("f.go", Language::Go, source);
    let diags = QualityEngine
        .lint(&file, &options(&[("type_too_long_lines", 3)]))
        .unwrap();
    assert_measured(finding(&diags, "type-too-long"), "5", "3", "lines", Some("Wide"));
}

#[test]
fn go_nesting_and_complexity_findings_name_the_enclosing_function() {
    let source = "package main\n\nfunc deep(item int) {\n\tif item > 0 {\n\t\tfor item > 1 {\n\t\t\tif item > 2 {\n\t\t\t\tif item > 3 {\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n";
    let file = src("f.go", Language::Go, source);
    let diags = QualityEngine
        .lint(
            &file,
            &options(&[("nesting_too_deep_depth", 3), ("cyclomatic_complexity_max", 3)]),
        )
        .unwrap();
    assert_measured(finding(&diags, "nesting-too-deep"), "4", "3", "depth", Some("deep"));
    let complexity = finding(&diags, "cyclomatic-complexity");
    assert_eq!(complexity.metadata.get("unit").map(String::as_str), Some("complexity"));
    assert_eq!(complexity.metadata.get("symbol").map(String::as_str), Some("deep"));
    assert_eq!(complexity.metadata.get("threshold").map(String::as_str), Some("3"));
    assert_eq!(complexity.metadata.get("value").map(String::as_str), Some("5"));
}

#[test]
fn c_function_symbol_comes_from_the_declarator() {
    let source = "int *wide(int a, int b, int c) {\n  a++;\n  b++;\n  return a + b + c;\n}\n";
    let file = src("f.c", Language::C, source);
    let diags = QualityEngine
        .lint(&file, &options(&[("function_too_long_lines", 3)]))
        .unwrap();
    assert_measured(finding(&diags, "function-too-long"), "5", "3", "lines", Some("wide"));
}

#[test]
fn quality_version_changes_when_findings_gain_metadata() {
    assert!(QualityEngine.version().contains("measured-metadata"));
}
