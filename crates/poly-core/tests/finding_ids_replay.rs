//! A warm run replays a file's findings from the lines the cold run recorded (ADR 0087), so its
//! fingerprints match the cold run's instead of being recomputed from a re-read.
#![cfg(feature = "engine-python")]

use std::path::{Path, PathBuf};

use poly_core::{Config, Diagnostic, RunOptions};

/// Only ruff: the cross-cutting tiers would fetch a grammar pack under the cache home, which this
/// test is not about.
fn config(cache: &Path) -> Config {
    let mut config = Config {
        cache_dir: Some(cache.to_path_buf()),
        rules_builtin_pack: false,
        ..Config::default()
    };
    for engine in ["quality", "astgrep", "typos"] {
        config.engines.insert(
            engine.to_owned(),
            poly_config::v2::EngineTable {
                enabled: Some(false),
                ..Default::default()
            },
        );
    }
    config
}

fn lint(file: &Path, cache: &Path) -> Vec<Diagnostic> {
    let opts = RunOptions {
        explicit_config: true,
        root: file.parent().map(Path::to_path_buf),
        ..RunOptions::default()
    };
    poly_core::lint_run(&[file.to_path_buf()], &config(cache), &opts, false, false)
        .expect("lint")
        .results
        .into_iter()
        .flat_map(|result| result.diagnostics)
        .collect()
}

fn stamps(diagnostics: &[Diagnostic]) -> Vec<(Option<String>, Option<String>)> {
    diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.rule_id.clone(), diagnostic.fingerprint.clone()))
        .collect()
}

fn write_project(dir: &Path, source: &str) -> PathBuf {
    std::fs::create_dir_all(dir.join(".git")).expect("checkout");
    let file = dir.join("main.py");
    std::fs::write(&file, source).expect("write");
    file
}

#[test]
fn a_replayed_file_keeps_its_rule_ids_and_fingerprints() {
    let project = tempfile::tempdir().expect("tempdir");
    let cache = tempfile::tempdir().expect("tempdir");
    // Two identical findings on identical lines, so the occurrence ordinal is exercised too.
    let file = write_project(project.path(), "def f():\n    x = 1\n\n\ndef g():\n    x = 1\n");

    let cold = lint(&file, cache.path());
    let warm = lint(&file, cache.path());

    let locals = |found: &[Diagnostic]| {
        found
            .iter()
            .filter(|diagnostic| diagnostic.rule_id.as_deref() == Some("ruff/F841"))
            .count()
    };
    assert_eq!(locals(&cold), 2, "both unused locals are reported: {cold:?}");
    assert!(cold.iter().all(|diagnostic| diagnostic.fingerprint.is_some()));
    assert_eq!(stamps(&cold), stamps(&warm), "a replay stamps what the cold run did");
}
