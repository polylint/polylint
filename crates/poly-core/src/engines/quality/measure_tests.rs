//! [`measure`]: every symbol is listed regardless of thresholds, with the numbers the lint
//! findings carry for the symbols over them (ADR 0093).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::settings::Settings;
use super::{ANONYMOUS, Measured, QualityEngine, SymbolKind, SymbolMetrics, measure};
use crate::config::{EngineConfig, GlobalDefaults};
use crate::engine::{Diagnostic, Engine, SourceFile};
use crate::language::Language;

const GO: &str = "package main\n\nfunc deep(item int, other int) {\n\tif item > 0 {\n\t\tfor item > 1 {\n\t\t\tif item > 2 {\n\t\t\t\tif item > 3 {\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n\nfunc tiny(a int) int {\n\treturn a\n}\n\ntype Wide struct {\n\ta int\n\tb int\n}\n";

fn config(options: &[(&str, i64)]) -> EngineConfig {
    EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 4,
        options: options
            .iter()
            .map(|(key, value)| ((*key).to_owned(), toml::Value::Integer(*value)))
            .collect(),
    }
}

fn file(path: &str, language: Language, content: &str) -> SourceFile {
    SourceFile {
        path: PathBuf::from(path),
        language,
        content: Arc::from(content),
    }
}

fn measured(src: &SourceFile) -> Measured {
    measure(src, &Settings::from_config(&config(&[])))
}

fn symbol<'m>(measured: &'m Measured, name: &str) -> &'m SymbolMetrics {
    measured
        .symbols
        .as_ref()
        .expect("the language has a structural model")
        .iter()
        .find(|symbol| symbol.name == name)
        .unwrap_or_else(|| panic!("no symbol named {name}: {measured:?}"))
}

/// The largest `value` per `(code, symbol)` among the findings, since nesting reports one finding
/// per deeper node.
fn largest_values(diagnostics: &[Diagnostic]) -> BTreeMap<(String, String), usize> {
    let mut largest = BTreeMap::new();
    for diagnostic in diagnostics {
        let (Some(code), Some(symbol), Some(value)) = (
            diagnostic.code.clone(),
            diagnostic.metadata.get("symbol").cloned(),
            diagnostic
                .metadata
                .get("value")
                .and_then(|value| value.parse::<usize>().ok()),
        ) else {
            continue;
        };
        let entry = largest.entry((code, symbol)).or_insert(0);
        *entry = (*entry).max(value);
    }
    largest
}

#[test]
fn lists_every_function_and_type_whatever_the_thresholds() {
    let measured = measured(&file("f.go", Language::Go, GO));
    let names: Vec<&str> = measured
        .symbols
        .as_ref()
        .expect("go has a structural model")
        .iter()
        .map(|symbol| symbol.name.as_str())
        .collect();
    assert_eq!(names, ["deep", "tiny", "Wide"]);
    assert_eq!(measured.lines, 21);
    assert_eq!(symbol(&measured, "Wide").kind, SymbolKind::Type);
    assert_eq!(symbol(&measured, "tiny").kind, SymbolKind::Function);
}

#[test]
fn reports_the_numbers_the_lint_findings_carry() {
    let src = file("f.go", Language::Go, GO);
    let measured = measured(&src);
    let lint = QualityEngine
        .lint(
            &src,
            &config(&[
                ("function_too_long_lines", 0),
                ("type_too_long_lines", 0),
                ("too_many_parameters_count", 0),
                ("nesting_too_deep_depth", 0),
                ("cyclomatic_complexity_max", 0),
            ]),
        )
        .unwrap();
    let found = largest_values(&lint);
    for (code, name, expected) in [
        ("function-too-long", "deep", symbol(&measured, "deep").lines),
        ("function-too-long", "tiny", symbol(&measured, "tiny").lines),
        ("type-too-long", "Wide", symbol(&measured, "Wide").lines),
        (
            "too-many-parameters",
            "deep",
            symbol(&measured, "deep").params.expect("params"),
        ),
        (
            "too-many-parameters",
            "tiny",
            symbol(&measured, "tiny").params.expect("params"),
        ),
        (
            "cyclomatic-complexity",
            "deep",
            symbol(&measured, "deep").cyclomatic.expect("cyclomatic"),
        ),
        (
            "cyclomatic-complexity",
            "tiny",
            symbol(&measured, "tiny").cyclomatic.expect("cyclomatic"),
        ),
        (
            "nesting-too-deep",
            "deep",
            symbol(&measured, "deep").max_nesting.expect("max_nesting"),
        ),
    ] {
        assert_eq!(
            found.get(&(code.to_owned(), name.to_owned())),
            Some(&expected),
            "{code} of {name}"
        );
    }
    assert_eq!(symbol(&measured, "deep").lines, 10);
    assert_eq!(symbol(&measured, "deep").params, Some(2));
    assert_eq!(symbol(&measured, "deep").cyclomatic, Some(5));
    assert_eq!(symbol(&measured, "deep").max_nesting, Some(4));
    assert_eq!(symbol(&measured, "tiny").cyclomatic, Some(1));
    assert_eq!(symbol(&measured, "tiny").max_nesting, Some(0));
}

#[test]
fn a_type_carries_no_function_metrics() {
    let measured = measured(&file("f.go", Language::Go, GO));
    let wide = symbol(&measured, "Wide");
    assert_eq!((wide.params, wide.cyclomatic, wide.max_nesting), (None, None, None));
    assert_eq!(wide.lines, 4);
}

#[test]
fn spans_are_one_based_and_symbols_follow_source_order() {
    let measured = measured(&file("f.go", Language::Go, GO));
    let tiny = symbol(&measured, "tiny");
    assert_eq!((tiny.span.start_line, tiny.span.start_col), (14, 1));
    assert_eq!(tiny.span.end_line, 16);
}

#[test]
fn an_anonymous_function_is_listed_under_the_closed_name() {
    let source = "fn outer() {\n    let double = |x: i32| if x > 0 { x * 2 } else { 0 };\n    double(1);\n}\n";
    let measured = measured(&file("f.rs", Language::Rust, source));
    let symbols = measured.symbols.expect("rust has a structural model");
    let closure = symbols
        .iter()
        .find(|symbol| symbol.name == ANONYMOUS)
        .expect("the closure is listed");
    assert_eq!(closure.kind, SymbolKind::Function);
    assert_eq!(closure.params, None);
    assert_eq!(closure.cyclomatic, Some(2));
    assert!(symbols.iter().any(|symbol| symbol.name == "outer"));
}

#[test]
fn a_function_a_lint_rule_defers_is_still_measured() {
    let source = "def f(a, b):\n    if a:\n        return 1\n    elif b:\n        return 2\n    return 3\n";
    let src = file("f.py", Language::Python, source);
    let f = measured(&src);
    let f = symbol(&f, "f");
    assert_eq!((f.params, f.cyclomatic, f.max_nesting), (Some(2), Some(3), Some(1)));
    let lint = QualityEngine
        .lint(&src, &config(&[("cyclomatic_complexity_max", 0)]))
        .unwrap();
    assert!(
        lint.iter().all(|d| d.code.as_deref() != Some("cyclomatic-complexity")),
        "ruff owns the Python rule, so lint reports none"
    );
}

#[test]
fn a_language_without_a_structural_model_has_lines_only() {
    let measured = measured(&file("f.json", Language::Json, "{\n  \"a\": 1\n}\n"));
    assert_eq!(measured.lines, 3);
    assert_eq!(measured.symbols, None);
}

#[test]
fn a_file_over_max_parse_bytes_has_lines_only() {
    let src = file("f.go", Language::Go, GO);
    let limited = measure(&src, &Settings::from_config(&config(&[("max_parse_bytes", 10)])));
    assert_eq!(limited.lines, 21);
    assert_eq!(limited.symbols, None);
}

#[test]
fn measuring_is_unaffected_by_the_lint_switches() {
    let src = file("f.go", Language::Go, GO);
    let off = EngineConfig {
        options: [("enabled".to_owned(), toml::Value::Boolean(false))]
            .into_iter()
            .collect(),
        ..config(&[])
    };
    assert_eq!(measure(&src, &Settings::from_config(&off)), measured(&src));
}

#[test]
fn a_measurement_round_trips_through_the_cache_encoding() {
    let measured = measured(&file("f.go", Language::Go, GO));
    let bytes = serde_json::to_vec(&measured).unwrap();
    assert_eq!(serde_json::from_slice::<Measured>(&bytes).unwrap(), measured);
}

/// A Go closure takes the name of the variable it is bound to, never its bare result type:
/// `var f = func() int` reports `f`, not `int`.
#[test]
fn a_go_closure_takes_its_binding_name() {
    let measured = measured(&file(
        "f.go",
        Language::Go,
        "package p\n\nvar f = func() int { return 1 }\nvar g = func() {}\n\nfunc outer() {\n\th := func() {}\n\t_ = h\n}\n",
    ));
    let names: Vec<&str> = measured
        .symbols
        .as_ref()
        .expect("go has a structural model")
        .iter()
        .map(|symbol| symbol.name.as_str())
        .collect();
    for bound in ["f", "g", "h"] {
        assert!(names.contains(&bound), "`{bound}` names its closure: {names:?}");
    }
    assert!(!names.contains(&"int"), "the result type is not a name: {names:?}");
}

/// A binding declaring more than one value leaves the closure anonymous rather than guessing
/// which of the names it would take.
#[test]
fn a_multi_value_go_binding_leaves_the_closure_anonymous() {
    let measured = measured(&file(
        "f.go",
        Language::Go,
        "package p\n\nvar a, b = func() int { return 1 }, func() int { return 2 }\n",
    ));
    let names: Vec<&str> = measured
        .symbols
        .as_ref()
        .expect("go has a structural model")
        .iter()
        .map(|symbol| symbol.name.as_str())
        .collect();
    assert_eq!(names, ["<anonymous>", "<anonymous>"], "{names:?}");
}

/// Ruby's `each do |x| … end` block owns its body's complexity even though no definition names it.
#[test]
fn a_ruby_block_is_measured_as_a_scope() {
    let measured = measured(&file(
        "f.rb",
        Language::Ruby,
        "def f\n  xs.each do |x|\n    puts x if x\n  end\nend\n",
    ));
    let names: Vec<&str> = measured
        .symbols
        .as_ref()
        .expect("ruby has a structural model")
        .iter()
        .map(|symbol| symbol.name.as_str())
        .collect();
    assert!(names.contains(&"f"), "{names:?}");
    assert!(
        names.len() > 1,
        "the block is a scope of its own, not folded into `f`: {names:?}"
    );
}
