//! `poly metrics`: the per-symbol metrics document end to end (ADR 0095).
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

const GO: &str = "package main\n\nfunc tiny(a int) int {\n\treturn a\n}\n\nfunc branchy(a, b int) int {\n\tif a > 0 && b > 0 {\n\t\treturn 1\n\t}\n\treturn 0\n}\n";

fn repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("checkout");
    std::fs::write(dir.path().join("main.go"), GO).expect("write main.go");
    std::fs::write(dir.path().join("notes.json"), "{\n  \"a\": 1\n}\n").expect("write notes.json");
    dir
}

fn poly(root: &Path, args: &[&str]) -> Output {
    Command::new(POLY)
        .args(args)
        .env_remove("POLY_OFFLINE")
        .env("POLY_CACHE_HOME", root.join(".poly-cache-home"))
        .current_dir(root)
        .output()
        .expect("run poly")
}

fn document(output: &Output) -> serde_json::Value {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("stdout is the JSON document")
}

#[test]
fn prints_every_function_with_its_measurements_as_json() {
    let dir = repo();
    let output = poly(dir.path(), &["metrics", "--format", "json", "--no-cache"]);
    let document = document(&output);
    assert_eq!(document["schema_version"], 1);
    let files = document["files"].as_array().expect("files");
    assert_eq!(files.len(), 2, "{document:#}");
    let go = files
        .iter()
        .find(|file| file["path"].as_str().is_some_and(|path| path.ends_with("main.go")))
        .expect("main.go");
    assert_eq!(go["language"], "go");
    assert_eq!(go["lines"], 12);
    let symbols = go["symbols"].as_array().expect("symbols");
    assert_eq!(symbols.len(), 2);
    assert_eq!(symbols[0]["name"], "tiny");
    assert_eq!(symbols[0]["kind"], "function");
    assert_eq!(symbols[0]["cyclomatic"], 1);
    assert_eq!(symbols[1]["name"], "branchy");
    assert_eq!(symbols[1]["params"], 2);
    assert_eq!(symbols[1]["cyclomatic"], 3);
    assert_eq!(symbols[1]["max_nesting"], 1);
}

#[test]
fn a_language_without_a_structural_model_is_listed_with_lines_only() {
    let dir = repo();
    let document = document(&poly(dir.path(), &["metrics", "--no-cache", "notes.json"]));
    let file = &document["files"][0];
    assert_eq!(file["lines"], 3);
    assert!(file.get("symbols").is_none(), "{file}");
}

#[test]
fn json_is_the_default_format_and_toon_is_accepted() {
    let dir = repo();
    let default = poly(dir.path(), &["metrics", "--no-cache", "main.go"]);
    assert_eq!(document(&default)["files"][0]["language"], "go");
    let toon = poly(dir.path(), &["metrics", "--format", "toon", "--no-cache", "main.go"]);
    assert!(toon.status.success());
    assert!(String::from_utf8_lossy(&toon.stdout).contains("schema_version"));
}

#[test]
fn a_missing_path_fails_the_run() {
    let dir = repo();
    let output = poly(dir.path(), &["metrics", "absent.go"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn the_cached_second_run_prints_the_same_document() {
    let dir = repo();
    let first = poly(dir.path(), &["metrics", "main.go"]);
    let second = poly(dir.path(), &["metrics", "main.go"]);
    assert_eq!(document(&first), document(&second));
}
