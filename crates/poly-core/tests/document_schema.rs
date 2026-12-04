//! The committed JSON Schemas of the lint and format documents must match the types (ADR 0086).
//!
//! Compared as parsed JSON: `poly fmt` owns the committed files' layout. Regenerate with
//! `UPDATE_SCHEMA=1 cargo test -p poly-core --test document_schema`.
#![cfg(feature = "schemars")]

use poly_core::baseline::{BASELINE_SCHEMA, Baseline};
use poly_core::report::{
    FORMAT_DOCUMENT_SCHEMA, FormatDocument, LINT_DOCUMENT_SCHEMA, LintDocument, SCHEMA_VERSION, generated_schema,
};
use serde_json::Value;

const SCHEMAS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../schemas");

fn check(file: &str, embedded: &str, generated: Value) {
    let path = format!("{SCHEMAS_DIR}/{file}");
    if std::env::var_os("UPDATE_SCHEMA").is_some() {
        let mut text = serde_json::to_string_pretty(&generated).expect("schema renders");
        text.push('\n');
        std::fs::write(&path, text).expect("write schema");
        return;
    }
    let committed: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read schema")).expect("JSON");
    let embedded: Value = serde_json::from_str(embedded).expect("the embedded schema is JSON");
    assert_eq!(
        committed, embedded,
        "{file} differs from the copy embedded in the binary; rebuild"
    );
    assert_eq!(
        generated, committed,
        "schemas/{file} is stale; regenerate with `UPDATE_SCHEMA=1 cargo test -p poly-core --test document_schema`"
    );
}

#[test]
fn committed_lint_document_schema_matches_generated() {
    check(
        "lint-document.v1.schema.json",
        LINT_DOCUMENT_SCHEMA,
        generated_schema::<LintDocument>(),
    );
}

#[test]
fn committed_format_document_schema_matches_generated() {
    check(
        "format-document.v1.schema.json",
        FORMAT_DOCUMENT_SCHEMA,
        generated_schema::<FormatDocument>(),
    );
}

#[test]
fn committed_baseline_schema_matches_generated() {
    check(
        "baseline.v1.schema.json",
        BASELINE_SCHEMA,
        generated_schema::<Baseline>(),
    );
}

#[test]
fn the_baseline_schema_names_its_version() {
    let schema = generated_schema::<Baseline>();
    assert_eq!(schema["properties"]["schema_version"]["const"], 1);
}

#[test]
fn the_file_names_carry_the_schema_version() {
    assert_eq!(
        SCHEMA_VERSION, 1,
        "bumping the version adds new .v<N> files, see ADR 0086"
    );
}

#[test]
fn both_schemas_require_the_versions() {
    for schema in [generated_schema::<LintDocument>(), generated_schema::<FormatDocument>()] {
        let required = schema["required"].as_array().expect("required list");
        for name in ["schema_version", "poly_version"] {
            assert!(
                required.iter().any(|entry| entry == name),
                "{name} is required: {schema}"
            );
        }
        assert_eq!(schema["properties"]["schema_version"]["const"], 1);
    }
}
