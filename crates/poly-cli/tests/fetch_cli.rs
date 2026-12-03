//! `poly fetch` end to end: the manifest of a fixture repository, with no network, and the offline check.
#![cfg(all(unix, not(feature = "dev-lock")))]

use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");
const TFLINT_URL: &str = "https://github.com/terraform-linters/tflint/releases/download/v0.1.0/tflint_linux_amd64.zip";
const TFLINT_SHA: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

/// A repository that locks `tflint` and leaves `golangci-lint` unlocked, beside a cache no earlier run touched.
struct Sandbox {
    repo: TempDir,
    cache: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let repo = tempfile::tempdir().expect("tempdir");
        let root = repo.path();
        std::fs::create_dir(root.join(".git")).expect("mark the repository root");
        std::fs::write(root.join("ok.py"), "x = 1\n").expect("write ok.py");
        std::fs::write(
            root.join("poly.toml"),
            "[tools.tflint]\nenabled = true\ninstall = \"auto\"\n\n[tools.golangci-lint]\nenabled = true\ninstall = \"auto\"\n",
        )
        .expect("write poly.toml");
        std::fs::write(
            root.join("poly.lock"),
            format!(
                "version = 1\n\n[[tools]]\nname = \"tflint\"\nversion = \"0.1.0\"\n\n[[tools.assets]]\nplatform = \"linux-x86_64\"\n\
                 url = \"{TFLINT_URL}\"\nsha256 = \"{TFLINT_SHA}\"\nmember = \"tflint\"\n"
            ),
        )
        .expect("write poly.lock");
        Self {
            repo,
            cache: tempfile::tempdir().expect("tempdir"),
        }
    }

    /// Runs `poly fetch` with every route to the network closed: a proxy nothing listens on.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(POLY)
            .arg("fetch")
            .args(args)
            .env_remove("POLY_OFFLINE")
            .env("POLY_CACHE_HOME", self.cache.path())
            .env("POLY_COMPONENT_CACHE", self.cache.path().join("components"))
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .current_dir(self.repo.path())
            .output()
            .expect("run poly")
    }
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stdout)))
}

#[test]
fn plan_lists_a_locked_tool_with_its_digest_and_an_unlocked_one_as_unresolved() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&[
        "--plan",
        "--platform",
        "x86_64-unknown-linux-gnu",
        "--format",
        "json",
        ".",
    ]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let manifest = json(&output);
    assert_eq!(manifest["schema_version"], 1);
    let tools: Vec<&Value> = manifest["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|artifact| artifact["kind"] == "tool")
        .collect();
    assert_eq!(tools.len(), 1, "{manifest}");
    assert_eq!(tools[0]["name"], "tflint");
    assert_eq!(tools[0]["version"], "0.1.0");
    assert_eq!(tools[0]["sha256"], TFLINT_SHA);
    assert_eq!(tools[0]["url"], TFLINT_URL);
    assert!(
        tools[0]["dest"]
            .as_str()
            .unwrap()
            .ends_with("tools/tflint/0.1.0/tflint")
    );
    let unresolved = manifest["unresolved"].as_array().unwrap();
    assert!(
        unresolved.iter().any(|entry| entry["kind"] == "tool"
            && entry["name"] == "golangci-lint"
            && entry["reason"].as_str().unwrap().contains("not locked")),
        "{manifest}"
    );
    assert!(manifest.get("results").is_none());
}

#[test]
fn offline_fetch_exits_2_and_names_the_missing_tool() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&[
        "--offline",
        "--platform",
        "x86_64-unknown-linux-gnu",
        "--format",
        "json",
        ".",
    ]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document = json(&output);
    let failed: Vec<&Value> = document["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|result| result["action"] == "failed")
        .collect();
    assert_eq!(failed.len(), 1, "{document}");
    assert_eq!(failed[0]["name"], "tflint");
}

#[test]
fn a_target_with_no_tool_platform_leaves_the_tool_unresolved() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&[
        "--plan",
        "--platform",
        "riscv64-unknown-nowhere",
        "--format",
        "json",
        ".",
    ]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let manifest = json(&output);
    assert!(
        manifest["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|artifact| artifact["kind"] != "tool")
    );
    assert!(
        manifest["unresolved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "tflint"
                && entry["reason"].as_str().unwrap().contains("riscv64-unknown-nowhere")),
        "{manifest}"
    );
}
