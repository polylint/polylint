//! An embedder supplies the component lock at runtime: [`LinterBuilder::component_lock`].

mod common;

use std::path::Path;

use alef_component_runtime::target::host_target;
use polylint_sdk::{Error, LintRequest, Linter, TrustMode};

/// The contract hash no real component carries, so a lock entry naming it never matches this build.
const WRONG_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// A project whose one file the `web` component serves.
fn web_project() -> tempfile::TempDir {
    common::project(&[("app.js", "const value = 1;\n")])
}

/// A lock with a `web` entry for this host that provides the `poly` contract at `contract_hash`.
fn web_lock(contract_hash: &str) -> String {
    let target = host_target().expect("tests run on a target components are published for");
    serde_json::json!({
        "schema_version": 2,
        "public_keys": {},
        "artifacts": [{
            "identity": {
                "crate_name": "poly-engines-web-component",
                "component": "web",
                "version": "0.0.0",
                "target": target,
                "feature_hash": "11".repeat(32),
                "contract_hash": "11".repeat(32),
            },
            "provides": [{
                "contract": "poly",
                "interface_version": 1,
                "contract_hash": contract_hash,
                "implementation": "Web",
            }],
            "mode": "download",
            "url": "file:///nonexistent/web.tar.gz",
            "sha256": "ab".repeat(32),
            "size": 1,
            "manifest_sha256": "11".repeat(32),
            "key_id": "",
        }],
    })
    .to_string()
}

fn write_lock(dir: &Path, lock: &str) -> std::path::PathBuf {
    let path = dir.join("poly-components.lock.json");
    std::fs::write(&path, lock).expect("the lock fixture");
    path
}

/// The message of the one component error a lint of `app.js` under `lock` ends in.
fn component_error(lock: Option<&Path>) -> String {
    let project = web_project();
    let mut builder = Linter::builder(TrustMode::Unenforced).offline(true);
    if let Some(lock) = lock {
        builder = builder.component_lock(lock);
    }
    let error = builder
        .build()
        .lint(LintRequest::new(["."]).root(project.path()).no_cache(true))
        .expect_err("web is not usable, so the run fails closed");
    match error {
        Error::Component { id, message } => {
            assert_eq!(id, "web");
            message
        }
        other => panic!("expected Error::Component, got {other:?}"),
    }
}

#[test]
fn a_run_without_a_lock_fails_closed_as_incompatible() {
    let message = component_error(None);
    assert!(message.starts_with("incompatible: web:"), "{message}");
    assert!(message.contains("embeds no component lock"), "{message}");
}

#[test]
fn the_supplied_lock_replaces_the_missing_embedded_one() {
    let dir = tempfile::tempdir().unwrap();
    let lock = write_lock(dir.path(), r#"{"schema_version":2,"public_keys":{},"artifacts":[]}"#);
    let message = component_error(Some(&lock));
    assert!(
        !message.contains("embeds no component lock"),
        "the lock was read: {message}"
    );
    assert!(message.contains("no artifact for this target"), "{message}");
}

#[test]
fn a_lock_that_cannot_be_read_is_reported_with_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("absent.lock.json");
    let message = component_error(Some(&missing));
    assert!(message.contains("cannot read the component lock"), "{message}");
    assert!(message.contains("absent.lock.json"), "{message}");
}

#[test]
fn a_component_built_for_another_contract_reads_incompatible_without_a_download() {
    let dir = tempfile::tempdir().unwrap();
    let lock = write_lock(dir.path(), &web_lock(WRONG_HASH));
    let message = component_error(Some(&lock));
    assert!(message.starts_with("incompatible: web:"), "{message}");
    assert!(message.contains("different `poly` contract"), "{message}");
    assert!(message.contains(WRONG_HASH), "{message}");
}

#[test]
fn the_supplied_lock_is_used_whichever_call_names_it_first() {
    let dir = tempfile::tempdir().unwrap();
    let lock = write_lock(dir.path(), &web_lock(WRONG_HASH));
    let project = web_project();
    let linter = Linter::builder(TrustMode::Unenforced)
        .component_lock(&lock)
        .components(polylint_sdk::ComponentServices::new())
        .offline(true)
        .build();
    let error = linter
        .lint(LintRequest::new(["."]).root(project.path()).no_cache(true))
        .expect_err("web is incompatible");
    assert!(
        matches!(&error, Error::Component { message, .. } if message.contains("different `poly` contract")),
        "{error:?}"
    );
}
