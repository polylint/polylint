//! `poly components status`, `sync` and `import` for tier-2 grammars (ADR 0159), on a pack cache
//! that is empty and private to the test, so nothing is fetched and nothing outside it is read.
#![cfg(all(unix, feature = "all-engines", not(feature = "dev-lock")))]

use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

struct Sandbox {
    repo: TempDir,
    pack_cache: TempDir,
    components: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let repo = tempfile::tempdir().expect("tempdir");
        std::fs::write(repo.path().join("Main.hs"), "module Main where\n").expect("write Main.hs");
        Self {
            repo,
            pack_cache: tempfile::tempdir().expect("tempdir"),
            components: tempfile::tempdir().expect("tempdir"),
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(POLY)
            .args(args)
            .env_remove("POLY_OFFLINE")
            .env_remove("POLY_COMPONENT_DEV_LOCK")
            .env_remove("POLY_COMPONENT_MIRROR")
            .env_remove("TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL")
            .env("POLY_COMPONENT_CACHE", self.components.path())
            .env("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", self.pack_cache.path())
            .current_dir(self.repo.path())
            .output()
            .expect("run poly")
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn status_lists_the_grammar_a_path_needs_and_exits_1_when_it_is_missing() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["components", "status", ".", "--format", "json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let document: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("json");
    assert_eq!(
        document["grammars"],
        serde_json::json!([{ "name": "haskell", "state": "missing", "usable": false }])
    );
}

#[test]
fn status_pretty_names_the_grammar_and_the_way_out() {
    let output = Sandbox::new().run(&["components", "status", "."]);
    let text = stdout(&output);
    assert!(text.contains("grammar haskell"), "{text}");
    assert!(text.contains("missing"), "{text}");
    assert!(text.contains("poly components sync"), "{text}");
}

#[test]
fn a_directory_without_tier_two_files_reports_no_grammars() {
    let sandbox = Sandbox::new();
    std::fs::remove_file(sandbox.repo.path().join("Main.hs")).expect("remove");
    std::fs::write(sandbox.repo.path().join("ok.py"), "x = 1\n").expect("write");
    let output = sandbox.run(&["components", "status", ".", "--format", "json"]);
    let document: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("json");
    assert!(document.get("grammars").is_none(), "{document}");
}

#[test]
fn offline_sync_only_checks_and_exits_2_for_a_missing_grammar() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["--offline", "components", "sync", ".", "--format", "json"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let document: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("json");
    let results = document["results"].as_array().expect("results");
    assert!(
        results
            .iter()
            .any(|row| row["name"] == "grammar haskell" && row["action"] == "failed"),
        "{document}"
    );
    assert_eq!(
        std::fs::read_dir(sandbox.pack_cache.path()).expect("read").count(),
        0,
        "an offline sync must not write the pack cache"
    );
}

#[test]
fn importing_an_archive_that_is_not_the_embedded_one_installs_nothing() {
    let sandbox = Sandbox::new();
    let archive = sandbox.repo.path().join("parsers.tar.zst");
    std::fs::write(&archive, b"not the archive this release embeds").expect("write");
    let output = sandbox.run(&["components", "import", archive.to_str().expect("utf-8")]);
    assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
    assert_eq!(
        std::fs::read_dir(sandbox.pack_cache.path()).expect("read").count(),
        0,
        "a refused archive must not write the pack cache"
    );
}
