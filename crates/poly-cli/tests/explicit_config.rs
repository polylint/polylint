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
