//! Fixtures for the adapter's integration tests.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// A temporary directory holding `files`, each written beneath it (`"src/app.py"` creates `src`).
pub fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("a temporary directory");
    for (path, contents) in files {
        let path = dir.path().join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the fixture's parent directory");
        }
        std::fs::write(&path, contents).expect("the fixture file");
    }
    dir
}

/// An empty config file outside the fixture, so a run is pinned to one config instead of
/// discovering whatever `poly.toml` sits above the test process.
///
/// The directory is returned with the path so it outlives the run.
pub fn config() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary config directory");
    let path = dir.path().join("poly.toml");
    std::fs::write(&path, "").expect("the empty config file");
    (dir, path)
}

/// `path` as the wire request spells it: an absolute string.
pub fn wire_path(path: &Path) -> String {
    path.display().to_string()
}
