//! `poly lint --only` / `--skip` end to end: arg parsing → runner → report →
//! exit code.
//!
//! Two properties carry the flag, and neither is visible from a unit test.
//!
//! A narrowed run must stay usable under `--deny-skips`. Filtering empties the
//! plan for every language the caller did not name, and an empty plan already
//! meant "no matching engine for this file type" — a reason that is false here
//! and that `--deny-skips` turns into exit 2. A gate is the *first* place
//! someone reaches for `--only`, so failing there would make the flag useless
//! exactly where it is wanted.
//!
//! And naming engines must not drag in the whole-project phase. `--only typos`
//! exists to be cheap; escalating to `cargo clippy` would defeat it.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

/// A Python file and a Rust file: under `--only ruff` the first is checked and
/// the second is left unselected, which is the pair every assertion here needs.
fn repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let write = |name: &str, body: &str| std::fs::write(dir.path().join(name), body).expect("write fixture");
    write("a.py", "x = 1\n");
    write("main.rs", "fn main() {}\n");
    dir
}

fn poly(root: &Path, args: &[&str]) -> Output {
    Command::new(POLY)
        .args(args)
        .current_dir(root)
        .output()
        .expect("run poly")
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn a_narrowed_run_is_not_charged_for_what_it_deselected() {
    let dir = repo();
    let output = poly(dir.path(), &["lint", "--only", "ruff", "--deny-skips", "."]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a deselected file must not fail the skip budget: {}",
        combined(&output)
    );
}

/// The budget still fires on a file poly genuinely cannot check, so narrowing
/// suppresses only its own reason and not the gate itself.
#[test]
fn the_skip_budget_still_fires_on_an_unhandled_file() {
    let dir = repo();
    std::fs::write(dir.path().join("App.csproj"), "<Project />\n").expect("write fixture");
    let output = poly(dir.path(), &["lint", "--only", "ruff", "--deny-skips", "App.csproj"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "an unmatched explicit path must still fail: {}",
        combined(&output)
    );
}

#[test]
fn naming_engines_skips_the_whole_project_phase_and_says_so() {
    let dir = repo();
    let output = poly(dir.path(), &["lint", "--only", "typos", "."]);
    let text = combined(&output);
    assert!(
        text.contains("whole-project phase skipped"),
        "the run must state that it dropped the phase: {text}"
    );
}

#[test]
fn an_unknown_engine_name_fails_instead_of_checking_nothing() {
    let dir = repo();
    let output = poly(dir.path(), &["lint", "--only", "ruffs", "."]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a typo must not read as a clean run: {}",
        combined(&output)
    );
    let text = combined(&output);
    assert!(text.contains("ruffs"), "the error must quote the input back: {text}");
}

/// `--only` and `--skip` ask opposite questions, so clap rejects the pair rather
/// than letting one silently win.
#[test]
fn only_and_skip_are_mutually_exclusive() {
    let dir = repo();
    let output = poly(dir.path(), &["lint", "--only", "ruff", "--skip", "typos", "."]);
    assert_ne!(output.status.code(), Some(0), "{}", combined(&output));
}

/// The list form is one flag, comma-separated — the shape the issue asked for.
// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn a_comma_separated_list_selects_every_name_in_it() {
    let dir = repo();
    let output = poly(dir.path(), &["lint", "--only", "ruff,typos", "--deny-skips", "."]);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
}

/// Every engine the `web` component serves. A `poly.toml` in the walk is a TOML file, so it is the
/// cheapest way to make a run discover files whose engines live in that component.
const WEB_ENGINES: &str = "adrlint,malva,markup_fmt,oxc,rumdl,skif,taplo,yaml";

/// A Python file with an unused import beside a `poly.toml`, whose TOML the `web` component would lint.
fn repo_with_poly_toml() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("poly.toml"), "[discovery]\nexclude = []\n").expect("write poly.toml");
    std::fs::write(dir.path().join("a.py"), "import os\n").expect("write a.py");
    dir
}

/// This core build embeds no component lock, so a needed component is incompatible and the run exits 2.
#[test]
fn a_toml_file_needs_the_web_component_which_a_lockless_build_cannot_serve() {
    let dir = repo_with_poly_toml();
    let output = poly(dir.path(), &["lint", "--no-cache", "--workspace", "never", "."]);
    let text = combined(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(text.contains("incompatible: web"), "{text}");
}

/// With `--on-missing skip` a build that embeds no lock skips the files a component would serve, instead of
/// failing them, so a bundled release binary can still gate a tree that holds such files.
#[test]
fn on_missing_skip_skips_a_component_a_lockless_build_cannot_serve() {
    let dir = repo_with_poly_toml();
    let output = poly(
        dir.path(),
        &[
            "lint",
            "--no-cache",
            "--workspace",
            "never",
            "--on-missing",
            "skip",
            ".",
        ],
    );
    let text = combined(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "only the unused import is reported: {text}"
    );
    assert!(text.contains("F401"), "{text}");
}

/// A component whose every engine is skipped is not needed, so nothing asks the missing lock for it.
// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn skipping_every_engine_of_a_component_does_not_need_it() {
    let dir = repo_with_poly_toml();
    let output = poly(
        dir.path(),
        &["lint", "--no-cache", "--workspace", "never", "--skip", WEB_ENGINES, "."],
    );
    let text = combined(&output);
    assert!(!text.contains("incompatible"), "{text}");
    assert_eq!(
        output.status.code(),
        Some(1),
        "the unused import is still found: {text}"
    );
    assert!(text.contains("F401"), "{text}");
}

/// `--only` naming no engine of the component drops it the same way.
// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn only_naming_no_engine_of_a_component_does_not_need_it() {
    let dir = repo_with_poly_toml();
    let output = poly(
        dir.path(),
        &["lint", "--no-cache", "--workspace", "never", "--only", "ruff", "."],
    );
    let text = combined(&output);
    assert!(!text.contains("incompatible"), "{text}");
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("F401"), "{text}");
}

/// Skipping one engine of a component that still has others selected must keep it needed.
#[test]
fn skipping_only_some_engines_of_a_component_still_needs_it() {
    let dir = repo_with_poly_toml();
    let output = poly(
        dir.path(),
        &["lint", "--no-cache", "--workspace", "never", "--skip", "adrlint", "."],
    );
    let text = combined(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(text.contains("incompatible: web"), "{text}");
}

fn summary(output: &Output) -> serde_json::Value {
    let document: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {}", combined(output)));
    document
}

/// An explicit path the selection leaves without an engine is one skipped file, not one per code path
/// that notices it.
#[test]
fn an_explicit_path_left_unselected_is_skipped_once() {
    let dir = repo();
    let output = poly(dir.path(), &["lint", "--only", "ruff", "--format", "json", "main.rs"]);
    let document = summary(&output);
    assert_eq!(document["summary"]["skipped"], 1, "{document}");
    assert_eq!(document["skipped"].as_array().map(Vec::len), Some(1), "{document}");

    std::fs::write(dir.path().join("README.md"), "# hi\n").expect("write");
    let output = poly(
        dir.path(),
        &["lint", "--only", "ruff", "--format", "json", "main.rs", "README.md"],
    );
    let document = summary(&output);
    assert_eq!(document["summary"]["skipped"], 2, "{document}");
}

/// A file the selected engine ran on is not also reported as skipped.
// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn a_file_the_selected_engine_ran_on_is_counted_as_checked() {
    let dir = repo();
    std::fs::write(dir.path().join("poly.toml"), "[lint.uncomment]\nenabled = true\n").expect("write");
    std::fs::write(dir.path().join("b.py"), "# a comment\nx = 1\n").expect("write");
    let output = poly(dir.path(), &["lint", "--only", "uncomment", "--format", "json", "b.py"]);
    let document = summary(&output);
    assert_eq!(document["summary"]["checked"], 1, "{document}");
    assert_eq!(document["summary"]["skipped"], 0, "{document}");
}

#[test]
fn only_quality_counts_files_with_a_reported_finding() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("poly.toml"), "[engines.quality]\nfile_too_long_lines = 2\n").expect("write config");
    std::fs::write(root.join("app.py"), "def total():\n    a = 1\n    return a\n").expect("write Python fixture");
    let output = poly(
        root,
        &[
            "lint",
            "--workspace",
            "never",
            "--offline",
            "--no-cache",
            "--only",
            "quality",
            "--deny-skips",
            "--format",
            "json",
            "app.py",
        ],
    );
    let document = summary(&output);
    let diagnostics = document["results"][0]["diagnostics"].as_array().expect("diagnostics");
    assert!(
        diagnostics.iter().any(|entry| entry["code"] == "file-too-long"),
        "quality must run and report its finding: {document}"
    );
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(document["summary"]["checked"], 1, "{document}");
    assert_eq!(document["summary"]["skipped"], 0, "{document}");
}

#[cfg(feature = "all-engines")]
#[test]
fn only_quality_counts_c_without_upgrading_default_lint_coverage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("a.c"), "int main(void) { return 0; }\n").expect("write C fixture");
    let lint = ["lint", "--workspace", "never", "--no-cache", "--format", "json"];
    let default = summary(&poly(root, &[lint.as_slice(), &["a.c"]].concat()));
    assert_eq!(default["summary"]["checked"], 0, "{default}");
    assert_eq!(default["summary"]["skipped"], 1, "{default}");

    let output = poly(
        root,
        &[lint.as_slice(), &["--only", "quality", "--deny-skips", "a.c"]].concat(),
    );
    let selected = summary(&output);
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    assert_eq!(selected["summary"]["checked"], 1, "{selected}");
    assert_eq!(selected["summary"]["skipped"], 0, "{selected}");
}

#[test]
fn only_quality_denies_skips_when_no_rule_can_check_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("poly.toml"),
        "[engines.quality]\nmax_parse_bytes = 16\nfile_too_long = false\nlazy_ignore = false\nuncollected_test_file = false\n",
    )
    .expect("write config");
    std::fs::write(root.join("large.c"), "int main(void) { return 0; }\n").expect("write C fixture");
    // The index only trusts a recorded stat after the fixture's mtime and ctime age past its racy window.
    std::thread::sleep(std::time::Duration::from_millis(2_300));

    let args = [
        "lint",
        "--workspace",
        "never",
        "--offline",
        "--only",
        "quality",
        "--deny-skips",
        "--format",
        "json",
        "large.c",
    ];
    for pass in ["cold", "cached"] {
        let output = Command::new(POLY)
            .args(args)
            .current_dir(root)
            .env("POLY_CACHE_HOME", root.join("cache"))
            .env("RUST_LOG", "poly_core=debug")
            .output()
            .expect("run poly");
        let document = summary(&output);
        assert_eq!(document["summary"]["checked"], 0, "{pass}: {document}");
        assert_eq!(document["summary"]["skipped"], 1, "{pass}: {document}");
        assert_eq!(output.status.code(), Some(2), "{pass}: {}", combined(&output));
        let stderr = String::from_utf8_lossy(&output.stderr);
        let hits = if pass == "cached" { "stat_hits=1" } else { "stat_hits=0" };
        assert!(
            stderr
                .lines()
                .any(|line| line.contains("stat index resolution") && line.contains(hits)),
            "{pass}: {stderr}"
        );
    }
}
