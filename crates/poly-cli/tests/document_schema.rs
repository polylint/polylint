//! `poly config schema --kind …` and the documents it describes (ADR 0083).
//!
//! The documents are produced by the real binary over a small repository, so a field added to a
//! document without its schema fails here as well as in the drift test of `poly-core`.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

fn poly(root: &Path, args: &[&str]) -> Output {
    Command::new(POLY)
        .args(args)
        .current_dir(root)
        .output()
        .expect("run poly")
}

fn json_of(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// A repo with a clean file, an unreadable one (an error entry), and one no engine covers (a skip).
fn repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("ok.py"), "x = 1\n").expect("write ok.py");
    std::fs::write(dir.path().join("bad.py"), b"x = 1\n\xff\xfe not utf-8\n").expect("write bad.py");
    std::fs::write(
        dir.path().join("App.csproj"),
        "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n",
    )
    .expect("write App.csproj");
    dir
}

fn schema(kind: &str) -> Value {
    json_of(&poly(Path::new("."), &["config", "schema", "--kind", kind]))
}

fn assert_valid(schema: &Value, document: &Value) {
    let validator = jsonschema::options().build(schema).expect("the schema compiles");
    let errors: Vec<String> = validator
        .iter_errors(document)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    assert!(
        errors.is_empty(),
        "the document violates its schema: {errors:#?}\n{document}"
    );
}

#[test]
fn lint_document_validates_against_its_schema() {
    let dir = repo();
    let output = poly(
        dir.path(),
        &[
            "lint",
            "--format",
            "json",
            "--workspace",
            "never",
            "--no-cache",
            "ok.py",
            "bad.py",
            "App.csproj",
        ],
    );
    let document = json_of(&output);
    assert_eq!(document["schema_version"], 1);
    assert_eq!(document["poly_version"], env!("CARGO_PKG_VERSION"));
    assert_valid(&schema("lint-document"), &document);
}

#[test]
fn format_document_validates_against_its_schema() {
    let dir = repo();
    let output = poly(
        dir.path(),
        &["fmt", "--format", "json", "--no-cache", "ok.py", "bad.py", "App.csproj"],
    );
    let document = json_of(&output);
    assert_eq!(document["schema_version"], 1);
    assert_eq!(document["poly_version"], env!("CARGO_PKG_VERSION"));
    assert_valid(&schema("format-document"), &document);
}

#[test]
fn a_document_that_drops_the_version_does_not_validate() {
    let dir = repo();
    let output = poly(
        dir.path(),
        &[
            "lint",
            "--format",
            "json",
            "--workspace",
            "never",
            "--no-cache",
            "ok.py",
        ],
    );
    let mut document = json_of(&output);
    document.as_object_mut().expect("an object").remove("schema_version");
    let validator = jsonschema::options().build(&schema("lint-document")).expect("compiles");
    assert!(!validator.is_valid(&document));
}

#[test]
fn the_default_kind_is_the_poly_toml_schema() {
    let default = json_of(&poly(Path::new("."), &["config", "schema"]));
    assert_eq!(default, schema("poly-toml"));
    assert_ne!(default, schema("lint-document"));
}

#[test]
fn document_schemas_are_the_committed_files() {
    for (kind, file) in [
        ("lint-document", "lint-document.v1.schema.json"),
        ("format-document", "format-document.v1.schema.json"),
    ] {
        let path = format!("{}/../../schemas/{file}", env!("CARGO_MANIFEST_DIR"));
        let committed: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("JSON");
        assert_eq!(schema(kind), committed, "{kind}");
    }
}

#[test]
fn schema_output_writes_the_document_schema_to_a_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("out.json");
    let output = poly(
        dir.path(),
        &[
            "config",
            "schema",
            "--kind",
            "lint-document",
            "--output",
            target.to_str().expect("utf-8"),
        ],
    );
    assert!(output.status.success());
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&target).expect("read")).expect("JSON");
    assert_eq!(written, schema("lint-document"));
}
