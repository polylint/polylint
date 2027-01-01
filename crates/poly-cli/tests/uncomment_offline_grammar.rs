//! `uncomment` reads its grammar through poly's own resolver, so an offline run neither downloads one
//! nor passes a file it had no grammar for.
//!
//! Each case is a fresh process: the grammar memo and the offline switch are process-global. Every
//! proxy variable points at a loopback listener, so an attempted acquisition is counted.
#![cfg(feature = "all-engines")]

use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// `import os` is ruff's finding, which needs no grammar; the comment is uncomment's.
const SOURCE: &str = "import os\n\n# import sys\n";

fn counting_proxy() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stream.is_ok() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    (format!("http://{address}"), hits)
}

/// Copy the regular files of `from` whose name `keep` accepts; an absent directory has none.
fn copy_files(from: &Path, to: &Path, keep: impl Fn(&str) -> bool) {
    std::fs::create_dir_all(to).expect("create cache directory");
    for entry in std::fs::read_dir(from).into_iter().flatten() {
        let entry = entry.expect("entry");
        if entry.file_type().expect("type").is_file() && keep(&entry.file_name().to_string_lossy()) {
            std::fs::copy(entry.path(), to.join(entry.file_name())).expect("copy file");
        }
    }
}

/// A read-only grammar cache at `base` holding the release-approved manifest and the Python grammar,
/// copied from the cache the test run already uses.
fn seed_python_grammar(base: &Path) -> std::path::PathBuf {
    poly_grammar::try_language("python").expect("the test run can provide the Python grammar");
    let libs = poly_grammar::cache_dir().expect("grammar cache");
    let version = libs.parent().expect("version directory");
    let target = base
        .join("tree-sitter-language-pack")
        .join(version.file_name().expect("version name"));
    copy_files(version, &target, |_| true);
    copy_files(&version.join("ledger"), &target.join("ledger"), |_| true);
    copy_files(&libs, &target.join("libs"), |name| name.contains("tree_sitter_python."));
    let seeded = target.join("libs").join(format!(
        "{}tree_sitter_python{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let mut permissions = std::fs::metadata(&seeded).expect("metadata").permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&seeded, permissions).expect("make the grammar read-only");
    seeded
}

/// Lint [`SOURCE`] with ruff and uncomment in a fresh process; the exit code and the JSON document.
fn lint(repo: &Path, grammars: &Path, proxy: &str, offline: bool) -> (Option<i32>, Value) {
    let mut command = Command::new(POLY);
    command
        .args([
            "lint",
            "--no-cache",
            "--workspace",
            "never",
            "--format",
            "json",
            "--only",
            "ruff",
            "--only",
            "uncomment",
            "main.py",
        ])
        .current_dir(repo)
        .env("POLY_GRAMMAR_CACHE", grammars)
        .env_remove("POLY_GRAMMAR_MIRROR")
        .env_remove("POLY_OFFLINE");
    for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
        command.env(name, proxy).env(name.to_lowercase(), proxy);
    }
    command.env_remove("NO_PROXY").env_remove("no_proxy");
    if offline {
        command.env("POLY_OFFLINE", "1");
    }
    let output = command.output().expect("poly invocation");
    let document = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    (output.status.code(), document)
}

fn engines(document: &Value) -> Vec<&str> {
    let mut engines: Vec<&str> = document["results"][0]["diagnostics"]
        .as_array()
        .expect("the file has findings")
        .iter()
        .map(|diagnostic| diagnostic["engine"].as_str().expect("engine"))
        .collect();
    engines.sort_unstable();
    engines
}

#[test]
fn a_missing_grammar_fails_the_file_offline_without_hiding_other_findings() {
    let repo = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(repo.path().join(".git")).expect("create .git");
    std::fs::write(repo.path().join("poly.toml"), "[engines.uncomment]\nenabled = true\n").expect("write config");
    std::fs::write(repo.path().join("main.py"), SOURCE).expect("write source");
    let grammars = tempfile::tempdir().expect("tempdir");
    let library = seed_python_grammar(grammars.path());
    let (proxy, requests) = counting_proxy();

    let (code, document) = lint(repo.path(), grammars.path(), &proxy, true);
    assert_ne!(code, Some(2), "{document:#}");
    assert_eq!(engines(&document), ["ruff", "uncomment"]);
    assert_eq!(document["summary"]["checked"], 1, "{document:#}");

    std::fs::remove_file(&library).expect("remove the grammar");
    let (code, document) = lint(repo.path(), grammars.path(), &proxy, true);
    assert_eq!(code, Some(2), "{document:#}");
    assert_eq!(engines(&document), ["ruff"]);
    assert_eq!(document["summary"]["checked"], 0, "{document:#}");
    assert_eq!(document["summary"]["errored"], 1, "{document:#}");
    let error = document["errors"][0]["message"].as_str().expect("message");
    assert!(
        error.contains("uncomment") && error.contains("grammar 'python' is not downloaded"),
        "{error}"
    );
    assert!(
        document["errors"][0]["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("main.py"))
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "an offline run tried to acquire a grammar"
    );

    // The control: without the offline switch the same run does ask, so the zero above means something.
    let (code, document) = lint(repo.path(), grammars.path(), &proxy, false);
    assert_eq!(code, Some(2), "{document:#}");
    assert_ne!(requests.load(Ordering::SeqCst), 0, "the request counter never fired");
}
