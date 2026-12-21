//! The engine's cache-key version must embed the locked rbcop crate version.

use poly_engine_api::engine::Engine;
use poly_engines_rbcop::RbcopEngine;

fn locked_version() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let text = std::fs::read_to_string(&path).expect("read components-rbcop/Cargo.lock");
    let mut in_package = false;
    for line in text.lines() {
        if line == "[[package]]" {
            in_package = false;
        } else if line == "name = \"polylint-rbcop\"" {
            in_package = true;
        } else if in_package && let Some(version) = line.strip_prefix("version = \"") {
            return version.trim_end_matches('"').to_owned();
        }
    }
    panic!("polylint-rbcop not found in Cargo.lock");
}

#[test]
fn engine_version_tracks_rbcop_crate() {
    let locked = locked_version();
    assert!(
        RbcopEngine.version().contains(&locked),
        "RbcopEngine::version() = {:?} must embed rbcop {locked}",
        RbcopEngine.version()
    );
}
