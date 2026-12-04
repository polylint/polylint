//! A mem-tree run must not pass over a file only a filesystem-backed engine could check.
//!
//! The engine here is the native-tool tier, whose tool runs as a subprocess and therefore needs a
//! real path. A stub `rustfmt` is put on `PATH` so the test does not depend on the host toolchain;
//! nothing else in this binary probes that tool, so the per-process probe cache sees the stub.

#![cfg(feature = "all-engines")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use poly_config::LocalPathResolver;
use poly_core::{Config, MemTree, NEEDS_FILESYSTEM_SKIP, RunOptions, SourceTree, format_run, is_withdrawal_reason};

fn options(tree: Option<Arc<dyn SourceTree>>) -> RunOptions {
    RunOptions {
        no_cache: true,
        jobs: Some(1),
        explicit_config: true,
        source_tree: tree,
        ..RunOptions::default()
    }
}

/// A `rustfmt` that reports a version and otherwise echoes stdin, so the native tier plans it.
fn stub_rustfmt() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("rustfmt");
    std::fs::write(
        &path,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'rustfmt 1.0.0'; exit 0; fi\ncat\n",
    )
    .expect("write stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    dir
}

#[test]
fn a_file_only_a_filesystem_engine_covers_is_skipped_with_the_reason() {
    let stub = stub_rustfmt();
    let previous = std::env::var_os("PATH").unwrap_or_default();
    let mut path = stub.path().to_path_buf().into_os_string();
    path.push(":");
    path.push(previous);
    // SAFETY: this binary contains this one test, and it sets PATH before the first probe.
    unsafe { std::env::set_var("PATH", path) };

    let config = Config::from_toml_str(
        "[engines.rustfmt]\nenabled = true\n",
        Path::new("proj"),
        &LocalPathResolver,
    )
    .expect("config");
    let tree = MemTree::new().with("proj/a.rs", "fn main(){let x=1;}\n");
    let run = format_run(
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
        .find(|skip| skip.path == Path::new("proj/a.rs"))
        .unwrap_or_else(|| panic!("a.rs must be reported skipped, got {:?}", run.skipped));
    assert_eq!(skip.reason, NEEDS_FILESYSTEM_SKIP);
    assert!(
        !is_withdrawal_reason(&skip.reason),
        "a limit of the run must be charged to --deny-skips"
    );
    assert_eq!(run.checked, 0, "nothing actually formatted the file");
}
