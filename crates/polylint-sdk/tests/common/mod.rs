//! Fixtures shared by the facade's integration tests.
//!
//! Each integration test is its own binary and uses a subset of these helpers, so the unused half
//! in any one binary is expected.
#![allow(dead_code)]

use std::path::Path;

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

/// A Python project: one file ruff formats a change into and one it does not.
pub fn python_project() -> TempDir {
    // No `poly.toml`: the default config is what `poly` uses, and a TOML file in the tree would
    // route to the web component in a build that does not link it.
    project(&[("src/unformatted.py", "x  =  1\n"), ("src/clean.py", "y = 2\n")])
}

/// A project with two Python files a lint run reports on.
pub fn lint_project() -> TempDir {
    project(&[
        ("src/unused.py", "import os\n\nvalue = 1\n"),
        ("src/clean.py", "value = 2\n"),
    ])
}

/// The config a run over `root` resolves, loaded the way `poly` loads it.
pub fn config(root: &Path) -> poly_core::Config {
    poly_core::Config::load_with(root, &poly_config::LocalPathResolver).expect("the fixture's config")
}
