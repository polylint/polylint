//! What a run under `--config` reports about the config that governed it.
#![cfg(feature = "all-engines")]

use std::path::Path;
use std::process::Command;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

fn config_hash(root: &Path, extra: &[&str]) -> String {
    let output = Command::new(POLY)
        .args([
            "lint",
            "--format",
            "json",
            "--sandbox",
            "--workspace",
            "never",
            "--no-cache",
        ])
        .args(extra)
        .arg("sample.py")
        .current_dir(root)
        .output()
        .expect("run poly");
    let document: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("not JSON ({error}): {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(document["summary"]["checked"], 1, "{document}");
    assert_eq!(document["results"][0]["diagnostics"][0]["code"], "F401", "{document}");
    assert_eq!(document["configs"].as_array().map(Vec::len), Some(1), "{document}");
    document["configs"][0]["hash"].as_str().expect("a hash").to_owned()
}

#[test]
fn an_explicit_config_reports_the_hash_of_its_policy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let policy = "[discovery]\nforce_exclude = true\n";
    std::fs::write(dir.path().join("sample.py"), "import pathlib\n").expect("write source");
    std::fs::write(dir.path().join("poly.toml"), policy).expect("write config");
    let trusted = elsewhere.path().join("trusted.toml");
    std::fs::write(&trusted, policy).expect("write explicit config");
    let explicit = ["--config", trusted.to_str().expect("utf-8 path")];

    let discovered = config_hash(dir.path(), &[]);
    assert_ne!(discovered, "unresolved");
    assert_eq!(config_hash(dir.path(), &explicit), discovered);

    std::fs::write(&trusted, "[discovery]\nforce_exclude = false\n").expect("edit explicit config");
    assert_ne!(config_hash(dir.path(), &explicit), discovered);
}

/// The identity is the file's policy, so neither the spelling of its path nor `./` in a rule directory moves it.
#[test]
fn the_hash_does_not_depend_on_how_the_config_path_is_spelled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = dir.path().join("policy");
    std::fs::create_dir_all(shared.join("policy/rules")).expect("create rule directory");
    std::fs::write(dir.path().join("sample.py"), "import pathlib\n").expect("write source");
    for policy in [
        "[rules]\ndirs = [\"policy/rules\"]\n",
        "[engines.astgrep]\nrule_dirs = [\"./policy/rules\"]\n",
    ] {
        let file = shared.join("poly.toml");
        std::fs::write(&file, policy).expect("write config");
        let absolute = config_hash(dir.path(), &["--config", file.to_str().expect("utf-8 path")]);
        assert_eq!(config_hash(dir.path(), &["--config", "policy/poly.toml"]), absolute);

        std::fs::copy(&file, dir.path().join("poly.toml")).expect("copy config");
        assert_eq!(
            config_hash(dir.path(), &["--config", "poly.toml"]),
            absolute,
            "{policy}"
        );
        assert_eq!(config_hash(dir.path(), &[]), absolute, "{policy}");
        std::fs::remove_file(dir.path().join("poly.toml")).expect("remove config");
    }
}
