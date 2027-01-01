//! `Linter::lint_with_inventory`: every discovered file has one disposition, the totals agree with
//! the run, and a bounded list says it is incomplete.

mod common;

use std::path::Path;

use polylint_sdk::{FileDisposition, FileInventory, LintRequest, Linter, TrustMode};

fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

/// One clean file, one with a finding, one excluded, one an engine fails on (its directory's
/// ast-grep config is malformed) and one poly has no lint rules for.
fn project() -> tempfile::TempDir {
    common::project(&[
        ("broken/poly.toml", "[engines.astgrep]\ngo_forbidden_calls = [1]\n"),
        ("broken/failing.go", "package broken\n"),
        ("clean.py", "answer = 42\n"),
        ("sample.py", "import pathlib\n"),
        ("vendored/skipped.py", "import os\n"),
        ("notes.zig", "// nothing here\n"),
    ])
}

fn request(root: &Path) -> LintRequest {
    LintRequest::new(["."])
        .root(root)
        // The config file itself would need the web component.
        .exclude(["vendored/skipped.py", "poly.toml"])
        .no_cache(true)
}

fn listed(inventory: &FileInventory) -> Vec<(String, FileDisposition)> {
    inventory
        .files
        .iter()
        .map(|file| (file.path.to_string_lossy().replace('\\', "/"), file.disposition))
        .collect()
}

#[test]
fn every_discovered_file_is_listed_and_the_totals_match_the_run() {
    use FileDisposition::{Checked, Errored, Skipped};

    let dir = project();
    let (run, inventory) = linter()
        .lint_with_inventory(request(dir.path()), 100)
        .expect("a lint run with an inventory");

    let expected = [
        ("broken/failing.go", Errored),
        ("clean.py", Checked),
        ("notes.zig", Skipped),
        ("sample.py", Checked),
    ]
    .map(|(path, disposition)| (path.to_owned(), disposition));
    assert_eq!(listed(&inventory), expected);
    assert!(inventory.is_complete(), "{inventory:?}");

    assert_eq!((inventory.checked, inventory.skipped, inventory.errored), (2, 1, 1));
    assert_eq!(inventory.checked, run.checked);
    assert_eq!(inventory.skipped, run.skipped.len(), "{:?}", run.skipped);
    assert_eq!(inventory.errored, run.errors.len(), "{:?}", run.errors);
    assert_eq!(run.discovery.excluded_files, 2, "{:?}", run.discovery);

    let with_findings: Vec<_> = run.results.iter().map(|result| result.path.clone()).collect();
    assert_eq!(with_findings, [Path::new("sample.py")], "the clean file has no result");
}

#[test]
fn a_bounded_inventory_keeps_the_first_paths_and_says_it_is_incomplete() {
    let dir = project();
    for (limit, names) in [(2, vec!["broken/failing.go", "clean.py"]), (0, vec![])] {
        let (run, inventory) = linter()
            .lint_with_inventory(request(dir.path()), limit)
            .expect("a lint run with a bounded inventory");
        let paths: Vec<String> = listed(&inventory).into_iter().map(|(path, _)| path).collect();
        assert_eq!(paths, names, "limit {limit}");
        assert_eq!(inventory.omitted, 4 - names.len(), "limit {limit}");
        assert!(!inventory.is_complete(), "limit {limit}");
        assert_eq!((inventory.checked, inventory.skipped, inventory.errored), (2, 1, 1));
        assert_eq!(inventory.checked, run.checked);
    }
}

#[test]
fn an_inventory_lists_cached_files_and_leaves_the_run_unchanged() {
    let dir = common::project(&[
        ("poly.toml", "[cache]\ndir = \".cache\"\n"),
        ("src/clean.py", "answer = 42\n"),
        ("src/sample.py", "import pathlib\n"),
    ]);
    let request = || LintRequest::new(["src"]).root(dir.path());
    let plain = linter().lint(request()).expect("a plain lint run");
    let (run, inventory) = linter()
        .lint_with_inventory(request(), 100)
        .expect("a lint run with an inventory");
    assert_eq!(format!("{run:?}"), format!("{plain:?}"));
    assert_eq!(inventory.files.len(), 2, "{inventory:?}");
    assert_eq!(inventory.checked, 2, "{inventory:?}");
}

#[test]
fn a_path_requested_twice_is_listed_once_and_omits_nothing() {
    let dir = project();
    let request = LintRequest::new(["clean.py", "clean.py"])
        .root(dir.path())
        .no_cache(true);
    let (run, inventory) = linter()
        .lint_with_inventory(request, 1)
        .expect("a lint run with an inventory");
    assert_eq!(listed(&inventory), [("clean.py".to_owned(), FileDisposition::Checked)]);
    assert_eq!(inventory.omitted, 0);
    assert!(inventory.is_complete(), "{inventory:?}");
    assert_eq!(inventory.checked, run.checked);
}
