//! A run over an in-memory [`SourceTree`] (ADR 0102): in-process engines see the same
//! bytes they see on disk, the config cascade reads the tree, and a file only an engine
//! that needs a real path could check is reported rather than passed over.
#![cfg(feature = "all-engines")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poly_config::LocalPathResolver;
use poly_core::{
    Config, FsTree, LintRun, MemTree, NEEDS_FILESYSTEM_SKIP, RunOptions, SourceTree, format_run, is_withdrawal_reason,
    lint_run,
};

/// Two files with real ruff findings and one clean file, so a run proves both sides.
const SOURCES: &[(&str, &str)] = &[
    ("unused.py", "import os\nimport sys\n\nprint(sys.version)\n"),
    ("style.py", "def f( a,b ):\n    return a+b\n"),
    ("clean.py", "x = 1\n"),
];

fn mem_tree() -> MemTree {
    let mut tree = MemTree::new();
    for (name, content) in SOURCES {
        tree.insert(Path::new("proj").join(name), *content);
    }
    tree
}

fn disk_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, content) in SOURCES {
        std::fs::write(dir.path().join(name), content).expect("write fixture");
    }
    dir
}

fn options(tree: Option<Arc<dyn SourceTree>>) -> RunOptions {
    RunOptions {
        no_cache: true,
        jobs: Some(1),
        explicit_config: true,
        source_tree: tree,
        ..RunOptions::default()
    }
}

/// The findings of one run, keyed by file name and stripped of the tree the path was
/// spelled in — the only thing the two runs are allowed to differ in.
fn findings(run: &LintRun) -> BTreeMap<String, Vec<String>> {
    run.results
        .iter()
        .map(|result| {
            let name = result
                .path
                .file_name()
                .expect("a file name")
                .to_string_lossy()
                .into_owned();
            let found = result
                .diagnostics
                .iter()
                .map(|diagnostic| {
                    let span = diagnostic
                        .span
                        .as_ref()
                        .map(|span| (span.start_line, span.start_col, span.end_line, span.end_col));
                    format!(
                        "{:?} {:?} {span:?} {}",
                        diagnostic.code, diagnostic.severity, diagnostic.title
                    )
                })
                .collect();
            (name, found)
        })
        .collect()
}

fn formatted(run: &poly_core::FormatRun) -> BTreeMap<String, Option<String>> {
    run.results
        .iter()
        .map(|result| {
            let name = result
                .path
                .file_name()
                .expect("a file name")
                .to_string_lossy()
                .into_owned();
            (name, result.formatted.clone())
        })
        .collect()
}

#[test]
fn lint_over_a_mem_tree_matches_the_same_files_on_disk() {
    let disk = disk_tree();
    let config = Config::from_toml_str("", disk.path(), &LocalPathResolver).expect("config");
    let from_disk = lint_run(&[disk.path().to_path_buf()], &config, &options(None), false, false).expect("disk run");

    let tree = mem_tree();
    let mem_config = Config::from_toml_str("", Path::new("proj"), &LocalPathResolver).expect("config");
    let from_mem = lint_run(
        &[PathBuf::from("proj")],
        &mem_config,
        &options(Some(Arc::new(tree))),
        false,
        false,
    )
    .expect("mem run");

    let disk_findings = findings(&from_disk);
    assert!(
        disk_findings.values().any(|found| !found.is_empty()),
        "the fixture must produce findings, or the comparison proves nothing: {disk_findings:?}"
    );
    assert_eq!(
        disk_findings,
        findings(&from_mem),
        "an in-process engine must see the same bytes through either tree"
    );
    assert_eq!(
        from_disk.checked, from_mem.checked,
        "the same files are counted as linted"
    );
}

#[test]
fn format_over_a_mem_tree_matches_the_same_files_on_disk() {
    let disk = disk_tree();
    let config = Config::from_toml_str("", disk.path(), &LocalPathResolver).expect("config");
    let from_disk = format_run(&[disk.path().to_path_buf()], &config, &options(None), false, false).expect("disk run");

    let tree = mem_tree();
    let mem_config = Config::from_toml_str("", Path::new("proj"), &LocalPathResolver).expect("config");
    let from_mem = format_run(
        &[PathBuf::from("proj")],
        &mem_config,
        &options(Some(Arc::new(tree))),
        false,
        false,
    )
    .expect("mem run");

    let disk_formatted = formatted(&from_disk);
    assert!(
        disk_formatted.values().any(Option::is_some),
        "the fixture must produce reformatting, or the comparison proves nothing: {disk_formatted:?}"
    );
    assert_eq!(
        disk_formatted,
        formatted(&from_mem),
        "an in-process formatter must see the same bytes through either tree"
    );
}

/// A file only a subprocess-backed engine could check is reported with the shared reason,
/// not dropped: a mem-tree run must not look more complete than it was.
#[test]
fn a_file_only_a_filesystem_engine_covers_is_skipped_with_the_reason() {
    let config =
        Config::from_toml_str("[tools.buf]\nenabled = true\n", Path::new("proj"), &LocalPathResolver).expect("config");
    let tree = MemTree::new().with(
        "proj/a.proto",
        "syntax = \"proto3\";\n\nmessage A { string name = 1; }\n",
    );
    let run = lint_run(
        &[PathBuf::from("proj")],
        &config,
        &options(Some(Arc::new(tree))),
        false,
        false,
    )
    .expect("mem run");

    let skip = run
        .skipped
        .iter()
        .find(|skip| skip.path == Path::new("proj/a.proto"))
        .unwrap_or_else(|| panic!("a.proto must be reported skipped, got {:?}", run.skipped));
    assert_eq!(skip.reason, NEEDS_FILESYSTEM_SKIP);
    assert!(
        !is_withdrawal_reason(&skip.reason),
        "a limit of the run must be charged to --deny-skips"
    );
    assert_eq!(run.checked, 0, "nothing actually linted the file");
}

/// The nested config and the sources travel in one tree: the nested `poly.toml` is read
/// from memory and governs its own subtree, exactly as it would on disk.
#[test]
fn a_nested_config_from_the_mem_tree_governs_its_sources() {
    let tree = MemTree::new()
        .with("proj/poly.toml", "[workspace]\nroot = true\n")
        .with(
            "proj/packages/py/poly.toml",
            "[per-file-ignores]\n\"*.py\" = [\"F401\"]\n",
        )
        .with("proj/root.py", "import os\n")
        .with("proj/packages/py/nested.py", "import os\n");

    let root_config = Config::from_toml_str("[workspace]\nroot = true\n", Path::new("proj"), &LocalPathResolver)
        .expect("root config");
    let opts = RunOptions {
        explicit_config: false,
        ..options(Some(Arc::new(tree)))
    };
    let run = lint_run(&[PathBuf::from("proj")], &root_config, &opts, false, false).expect("mem run");

    let of = |name: &str| {
        run.results
            .iter()
            .find(|result| result.path == Path::new(name))
            .map_or(0, |result| result.diagnostics.len())
    };
    assert!(
        of("proj/root.py") > 0,
        "the root file takes the root config's ruff defaults"
    );
    assert_eq!(
        of("proj/packages/py/nested.py"),
        0,
        "the in-memory nested config's per-file-ignores must suppress F401"
    );
    assert!(
        run.configs.len() >= 2,
        "the nested config must be registered in the run's config set: {:?}",
        run.configs.len()
    );
}

/// A local `extends` base and a `poly.local.toml` in the same tree resolve through it, exactly as
/// they do on disk: the base supplies the ignore, the override narrows the line width.
#[test]
fn extends_and_a_local_override_from_the_mem_tree_are_honoured() {
    let tree = MemTree::new()
        .with("proj/poly.toml", "[workspace]\nroot = true\n")
        .with("proj/pkg/poly.toml", "extends = [\"./base.toml\"]\n")
        .with("proj/pkg/base.toml", "[per-file-ignores]\n\"*.py\" = [\"F401\"]\n")
        .with("proj/pkg/poly.local.toml", "[defaults]\nline_length = 30\n")
        .with("proj/pkg/a.py", "import os\n")
        .with(
            "proj/pkg/narrow.py",
            "value = some_function(argument_one, argument_two, argument_three)\n",
        );
    let root_config =
        Config::from_toml_str("[workspace]\nroot = true\n", Path::new("proj"), &LocalPathResolver).expect("config");
    let opts = RunOptions {
        explicit_config: false,
        ..options(Some(Arc::new(tree)))
    };

    let lint = lint_run(&[PathBuf::from("proj/pkg/a.py")], &root_config, &opts, false, false).expect("lint");
    assert_eq!(
        lint.results.first().map_or(0, |result| result.diagnostics.len()),
        0,
        "the extends base read from the tree must suppress F401: {:?}",
        lint.results
    );

    let formatted = format_run(
        &[PathBuf::from("proj/pkg/narrow.py")],
        &root_config,
        &opts,
        false,
        false,
    )
    .expect("format")
    .results
    .first()
    .and_then(|result| result.formatted.clone())
    .expect("the narrow line width from poly.local.toml must rewrap the call");
    assert!(
        formatted.lines().count() > 1,
        "the call must wrap at the 30-column override, got {formatted:?}"
    );
}

/// Naming an `FsTree` explicitly is naming the default: the result is unchanged.
#[test]
fn an_explicit_fs_tree_changes_nothing() {
    let disk = disk_tree();
    let config = Config::from_toml_str("", disk.path(), &LocalPathResolver).expect("config");
    let default = lint_run(&[disk.path().to_path_buf()], &config, &options(None), false, false).expect("run");
    let explicit = lint_run(
        &[disk.path().to_path_buf()],
        &config,
        &options(Some(Arc::new(FsTree))),
        false,
        false,
    )
    .expect("run");
    assert_eq!(findings(&default), findings(&explicit));
    assert_eq!(default.checked, explicit.checked);
}
