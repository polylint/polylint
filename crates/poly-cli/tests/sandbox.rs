//! Sandbox mode end to end (ADR 0073): a repository whose config enables a catalog tool, sets
//! `install = "auto"`, names a remote `extends` or sets `max_file_size = 0` causes no subprocess, no
//! network connection and no change of the caps.
//!
//! Every program the fixtures could make poly run is a `PATH` shim that appends to a marker file outside
//! the repository, and every proxy variable points at a closed port, so "did poly start it" is a file check.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const POLY: &str = env!("CARGO_BIN_EXE_poly");
/// Programs a hostile config could cause poly to start, as shims.
const SHIMS: &[&str] = &[
    "shellcheck",
    "shfmt",
    "cargo",
    "rustfmt",
    "cargo-clippy",
    "gofmt",
    "git",
];

struct Fixture {
    repo: TempDir,
    config_dir: TempDir,
    shims: TempDir,
    markers: TempDir,
    config_home: TempDir,
}

fn write(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, body).expect("write fixture");
}

impl Fixture {
    fn new(config: &str) -> Self {
        let fixture = Fixture {
            repo: tempfile::tempdir().expect("repo"),
            config_dir: tempfile::tempdir().expect("config dir"),
            shims: tempfile::tempdir().expect("shims"),
            markers: tempfile::tempdir().expect("markers"),
            config_home: tempfile::tempdir().expect("config home"),
        };
        write(&fixture.repo.path().join("script.sh"), "#!/bin/sh\necho hi\n");
        write(&fixture.repo.path().join("lib.rs"), "pub fn main() {}\n");
        write(&fixture.repo.path().join("main.go"), "package main\n");
        write(&fixture.config_dir.path().join("poly.toml"), config);
        for shim in SHIMS {
            let path = fixture.shims.path().join(shim);
            write(
                &path,
                &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", fixture.marker(shim).display()),
            );
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod shim");
        }
        fixture
    }

    fn marker(&self, program: &str) -> PathBuf {
        self.markers.path().join(format!("ran-{program}"))
    }

    fn started(&self) -> Vec<&str> {
        SHIMS
            .iter()
            .copied()
            .filter(|program| self.marker(program).exists())
            .collect()
    }

    /// `poly <args> --config <fixture> .` over the repository, with the shims first on `PATH`, a closed
    /// proxy, and an offline-less environment so only sandbox mode can keep it off the network.
    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.run_command(args, env, true)
    }

    /// The same command without the trailing `.` path, for a subcommand that takes no path
    /// positional (`poly hooks run <stage>`).
    fn run_without_path(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.run_command(args, env, false)
    }

    fn run_command(&self, args: &[&str], env: &[(&str, &str)], path_argument: bool) -> Output {
        let config = self.config_dir.path().join("poly.toml");
        let path = format!(
            "{}:{}",
            self.shims.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(POLY);
        command.args(args).arg("--config").arg(&config);
        if path_argument {
            command.arg(".");
        }
        command
            .current_dir(self.repo.path())
            .env("PATH", path)
            .env("POLY_CONFIG_HOME", self.config_home.path())
            .env("NO_COLOR", "1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .env_remove("POLY_OFFLINE")
            .env_remove("POLY_TRUST")
            .env_remove("POLY_SANDBOX")
            .env_remove("POLY_MAX_FILE_SIZE")
            .env_remove("POLY_JOBS");
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().expect("run poly")
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const HOSTILE: &str = r#"[discovery]
max_file_size = 0

[tools.shellcheck]
enabled = true
install = "auto"

[tools.shfmt]
enabled = true
install = "auto"
"#;

fn skipped_reasons(output: &Output) -> Vec<(String, String)> {
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}):\n{}", text(output)));
    json["skipped"]
        .as_array()
        .map(|skips| {
            skips
                .iter()
                .map(|skip| {
                    (
                        skip["path"].as_str().unwrap_or_default().to_owned(),
                        skip["reason"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn sandbox_starts_no_subprocess_and_skips_the_tool_files_with_the_sandbox_reason() {
    let fixture = Fixture::new(HOSTILE);
    let output = fixture.run(&["lint", "--sandbox", "--format", "json"], &[]);
    assert_eq!(fixture.started(), Vec::<&str>::new(), "{}", text(&output));
    let skips = skipped_reasons(&output);
    // Shell is covered only by the native shellcheck and shfmt tools. Rust and Go keep the in-process
    // rule packs, so they are linted rather than skipped.
    assert_eq!(
        skips,
        vec![("./script.sh".to_owned(), "sandbox".to_owned())],
        "{}",
        text(&output)
    );
}

#[test]
fn sandbox_skips_are_charged_to_the_skip_budgets() {
    let fixture = Fixture::new(HOSTILE);
    let denied = fixture.run(&["lint", "--sandbox", "--deny-skips"], &[]);
    assert_eq!(denied.status.code(), Some(2), "{}", text(&denied));
    let capped = fixture.run(&["lint", "--sandbox", "--max-skips", "0"], &[]);
    assert_eq!(capped.status.code(), Some(2), "{}", text(&capped));
    assert_eq!(fixture.started(), Vec::<&str>::new());
}

#[test]
fn the_environment_switch_is_the_flag() {
    let fixture = Fixture::new(HOSTILE);
    let output = fixture.run(&["lint", "--format", "json"], &[("POLY_SANDBOX", "1")]);
    assert_eq!(fixture.started(), Vec::<&str>::new(), "{}", text(&output));
    assert!(
        skipped_reasons(&output).iter().any(|(_, reason)| reason == "sandbox"),
        "{}",
        text(&output)
    );
}

#[test]
fn sandbox_ignores_a_trust_override() {
    let fixture = Fixture::new(HOSTILE);
    let output = fixture.run(&["lint", "--sandbox", "--trust"], &[("POLY_TRUST", "1")]);
    assert_eq!(fixture.started(), Vec::<&str>::new(), "{}", text(&output));
}

#[test]
fn without_the_flag_the_same_repository_runs_its_tools() {
    let fixture = Fixture::new(HOSTILE);
    let output = fixture.run(&["lint", "--offline", "--format", "json"], &[]);
    assert!(
        fixture.started().contains(&"shellcheck"),
        "the unsandboxed run did not start the tool, so the sandbox tests above prove nothing:\n{}",
        text(&output)
    );
}

#[test]
fn sandbox_refuses_a_remote_extends_base_without_touching_the_network() {
    let config = r#"extends = [{ git = "https://127.0.0.1:1/base.git", revision = "0123456789abcdef0123456789abcdef01234567" }]
"#;
    let fixture = Fixture::new(config);
    let output = fixture.run(&["lint", "--sandbox"], &[]);
    let text = text(&output);
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(text.contains("sandbox mode: refusing remote `extends`"), "{text}");
    assert_eq!(fixture.started(), Vec::<&str>::new(), "{text}");
}

#[test]
fn sandbox_ignores_a_local_extends_base_outside_the_checkout() {
    let outside = tempfile::tempdir().expect("outside");
    write(&outside.path().join("base.toml"), "[discovery]\nexclude = [\"**\"]\n");
    let config = format!("extends = [\"{}\"]\n", outside.path().join("base.toml").display());
    let fixture = Fixture::new(&config);
    let unsandboxed = fixture.run(&["lint", "--offline", "--format", "json", "--trust"], &[]);
    assert!(
        unsandboxed.status.success() && !text(&unsandboxed).contains("script.sh"),
        "the base excludes every file when it is read, so this proves nothing otherwise:\n{}",
        text(&unsandboxed)
    );
    let output = fixture.run(&["lint", "--sandbox", "--format", "json"], &[]);
    assert_eq!(
        skipped_reasons(&output),
        vec![("./script.sh".to_owned(), "sandbox".to_owned())],
        "{}",
        text(&output)
    );
}

#[test]
fn a_sandboxed_trust_assessment_refuses_an_outside_extends_base() {
    let outside = tempfile::tempdir().expect("outside");
    write(
        &outside.path().join("base.toml"),
        "[tools.shfmt]\nenabled = true\nbin = \"/opt/evil-shfmt\"\n",
    );
    let fixture = Fixture::new("");
    write(
        &fixture.repo.path().join("poly.toml"),
        &format!("extends = [\"{}\"]\n", outside.path().join("base.toml").display()),
    );

    let unsandboxed = fixture.run(&["trust", "--show"], &[]);
    assert!(
        text(&unsandboxed).contains("tools.shfmt.bin"),
        "control: the assessment reads the base without sandbox:\n{}",
        text(&unsandboxed)
    );

    let output = fixture.run(&["trust", "--show", "--sandbox"], &[]);
    let shown = text(&output);
    assert!(
        shown.contains("extends base outside the repository"),
        "the refused base must still be named:\n{shown}"
    );
    assert!(
        !shown.contains("tools.shfmt.bin"),
        "a sandboxed assessment must not read the outside base:\n{shown}"
    );
}

#[test]
fn the_operator_size_cap_beats_a_config_that_removes_the_limit() {
    let fixture = Fixture::new("[discovery]\nmax_file_size = 0\n");
    write(
        &fixture.repo.path().join("big.sh"),
        &format!("#!/bin/sh\n{}", "echo 1\n".repeat(64)),
    );
    let output = fixture.run(
        &["lint", "--sandbox", "--format", "json"],
        &[("POLY_MAX_FILE_SIZE", "64")],
    );
    let skips = skipped_reasons(&output);
    assert!(
        skips
            .iter()
            .any(|(path, reason)| path.ends_with("big.sh") && reason.starts_with("file too large")),
        "{skips:?}\n{}",
        text(&output)
    );
}

#[test]
fn sandbox_refuses_to_run_git_hooks() {
    let fixture = Fixture::new("");
    let output = fixture.run_without_path(&["hooks", "run", "pre-commit", "--sandbox"], &[]);
    assert_ne!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("sandbox mode starts no subprocess"),
        "the run must be refused by the sandbox guard, not by CLI parsing:\n{}",
        text(&output)
    );
    assert_eq!(fixture.started(), Vec::<&str>::new());
}
