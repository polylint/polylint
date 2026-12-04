//! `poly fmt` exit-code matrix. A successful `--fix` exits 0; `--exit-nonzero-on-fix`
//! makes a rewrite exit 1; a dry run that finds drift exits 1; a file the formatter
//! cannot parse is a skip, which only `--deny-skips` turns into exit 2.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");

fn repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.py"), "x=1\n").expect("write a.py");
    std::fs::write(dir.path().join("clean.py"), "x = 1\n").expect("write clean.py");
    dir
}

fn poly(root: &Path, args: &[&str]) -> Output {
    Command::new(POLY)
        .args(args)
        .current_dir(root)
        .output()
        .expect("run poly")
}

fn rewritten(root: &Path) -> bool {
    std::fs::read_to_string(root.join("a.py")).expect("read a.py") == "x = 1\n"
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn fix_that_changed_files_exits_zero() {
    let dir = repo();
    let output = poly(dir.path(), &["fmt", "--fix", "a.py"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(rewritten(dir.path()));
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn fix_with_exit_nonzero_on_fix_that_changed_files_exits_one() {
    let dir = repo();
    let output = poly(dir.path(), &["fmt", "--fix", "--exit-nonzero-on-fix", "a.py"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(rewritten(dir.path()), "the files are still rewritten");
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn dry_run_with_changes_exits_one_and_writes_nothing() {
    let dir = repo();
    let output = poly(dir.path(), &["fmt", "a.py"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(!rewritten(dir.path()));
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn clean_tree_exits_zero_in_every_mode() {
    let dir = repo();
    for args in [
        vec!["fmt", "clean.py"],
        vec!["fmt", "--fix", "clean.py"],
        vec!["fmt", "--fix", "--exit-nonzero-on-fix", "clean.py"],
    ] {
        let output = poly(dir.path(), &args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {}", stderr(&output));
    }
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn a_file_the_formatter_cannot_parse_is_skipped_not_failed() {
    let dir = repo();
    std::fs::write(dir.path().join("bad.py"), "def (:\n").expect("write bad.py");
    let output = poly(dir.path(), &["fmt", "--fix", "--exit-nonzero-on-fix", "bad.py"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "an unparseable file is a skip, not a failure: {}",
        stderr(&output)
    );
    let combined = format!("{}{}", String::from_utf8_lossy(&output.stdout), stderr(&output));
    assert!(combined.contains("source does not parse as Python"), "{combined}");
    // The coverage gate still charges it: a skipped file is not a verified one.
    let gated = poly(dir.path(), &["fmt", "--deny-skips", "bad.py"]);
    assert_eq!(gated.status.code(), Some(2), "{}", stderr(&gated));
}

#[test]
fn exit_nonzero_on_fix_requires_fix() {
    let dir = repo();
    let output = poly(dir.path(), &["fmt", "--exit-nonzero-on-fix", "a.py"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!rewritten(dir.path()));
}

#[test]
fn removed_exit_zero_on_fix_is_rejected() {
    let dir = repo();
    let output = poly(dir.path(), &["fmt", "--fix", "--exit-zero-on-fix", "a.py"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!rewritten(dir.path()), "a rejected run must not write");
}

#[test]
fn check_is_removed_with_a_hint() {
    let dir = repo();
    let output = poly(dir.path(), &["fmt", "--check", "a.py"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("drop --check"), "{}", stderr(&output));
    assert!(!rewritten(dir.path()));
}

/// Bytes no formatter can read are a skip with a reason. They used to be a run error, so a
/// single non-UTF-8 fixture anywhere in a tree made `poly fmt` unpassable.
#[test]
fn invalid_utf8_is_a_skip_not_a_run_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("bad.rs"), b"fn main() {}\n\xff\xfe\n").expect("write fixture");

    let output = poly(dir.path(), &["fmt", "--format", "json", "bad.rs"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "undecodable bytes are a skip, not a failure: {}",
        stderr(&output)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    assert_eq!(
        document["errors"].as_array().map(Vec::len),
        Some(0),
        "no run error: {}",
        output.stdout.len()
    );
    assert!(
        document["skipped"][0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("not valid UTF-8 at byte 13")),
        "the skip names the byte: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        document["skipped"][0]["kind"],
        serde_json::Value::from("invalid_utf8"),
        "the reason keeps its machine kind"
    );

    let gated = poly(dir.path(), &["fmt", "--deny-skips", "bad.rs"]);
    assert_eq!(gated.status.code(), Some(2), "the coverage gate still charges it");
}

/// A file the canonical Rust formatter cannot parse is a skip, the same contract a Python file
/// gets from `ruff`. Gated on a real `rustfmt`, since the tier-2 fallback is a different engine.
#[test]
fn a_rust_file_the_native_formatter_cannot_parse_is_skipped() {
    let available = Command::new("rustfmt")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !available {
        eprintln!("skipping: rustfmt is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("bad.rs"), "fn main( {\n").expect("write fixture");

    let output = poly(dir.path(), &["fmt", "--fix", "bad.rs"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "an unparseable Rust file is a skip, not a failure: {}",
        stderr(&output)
    );
    let combined = format!("{}{}", String::from_utf8_lossy(&output.stdout), stderr(&output));
    assert!(combined.contains("source does not parse as Rust"), "{combined}");

    let gated = poly(dir.path(), &["fmt", "--deny-skips", "bad.rs"]);
    assert_eq!(gated.status.code(), Some(2), "{}", stderr(&gated));
}

/// The other half of the contract: a tool that never reached the input — here the rustup proxy
/// with the pinned toolchain's `rustfmt` component missing — must still fail the file.
#[cfg(unix)]
#[test]
fn a_native_tool_that_cannot_run_still_fails_the_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("bin dir");
    let rustfmt = bin.join("rustfmt");
    std::fs::write(
        &rustfmt,
        "#!/bin/sh\ncase \"$1\" in --version) echo 'rustfmt 9.9.9'; exit 0;; esac\n\
         cat >/dev/null\necho \"error: 'rustfmt' is not installed for the toolchain 'nightly-2026-11-18'.\" >&2\nexit 1\n",
    )
    .expect("write fake rustfmt");
    std::fs::set_permissions(&rustfmt, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::fs::write(dir.path().join("bad.rs"), "fn main() {}\n").expect("write fixture");

    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let output = Command::new(POLY)
        .args(["fmt", "--format", "json", "bad.rs"])
        .current_dir(dir.path())
        .env("PATH", path)
        .output()
        .expect("run poly");

    assert_eq!(
        output.status.code(),
        Some(2),
        "a tool that never ran is not a file that does not parse: {}",
        stderr(&output)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    let message = document["errors"][0]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("the failure is reported: {}", String::from_utf8_lossy(&output.stdout)));
    assert!(message.contains("not installed for the toolchain"), "{message}");
}

// Needs engine components a lockless core test build cannot fetch; the full build covers it.
#[cfg(feature = "all-engines")]
#[test]
fn an_empty_file_stays_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("empty.rs"), "").expect("write");
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_poly"))
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("run poly")
    };
    let check = run(&["fmt", "empty.rs"]);
    assert_eq!(
        check.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
    run(&["fmt", "--fix", "empty.rs"]);
    assert_eq!(std::fs::read(dir.path().join("empty.rs")).expect("read"), b"");
}
