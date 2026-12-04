//! Tool presence probing: spawn the binary once, then query its
//! version string. Cached for the process lifetime via the per-tool
//! `OnceLock`s in [`super::spec`].

use std::process::Command;

use super::spec::ToolSpec;

/// Determine if the tool described by `spec` is present on `PATH` and return
/// its version string.
///
/// Returns `Some(version_string)` on success, `None` when the binary cannot
/// be spawned (not on `PATH` or not executable) or does not answer in time; callers cache
/// that negative result.
///
/// The probe is inexpensive: it spawns the binary once with null I/O (just
/// to confirm it exists), then runs the version command. Callers cache the
/// result in the per-tool `OnceLock` so this function runs at most once per
/// process.
pub(crate) fn probe_tool(spec: &ToolSpec) -> Option<String> {
    probe_at(spec, spec.probe_binary(), spec.version_binary)
}

/// [`probe_tool`] for a binary other than the one named on `PATH`: `probe_binary`
/// is spawned to confirm it runs, `version_binary` answers `spec.version_args`.
pub(crate) fn probe_at(spec: &ToolSpec, probe_binary: &str, version_binary: &str) -> Option<String> {
    // A probe that hangs (including by timing out) means the tool is not usable:
    // reporting it present would make every file wait out its full deadline.
    crate::tool_run::run(
        &mut Command::new(probe_binary),
        probe_binary,
        None,
        crate::tool_run::Budget::Probe,
    )
    .ok()?;

    let output = crate::tool_run::run(
        Command::new(version_binary).args(spec.version_args),
        version_binary,
        None,
        crate::tool_run::Budget::Probe,
    )
    .ok()?;
    // A shim can spawn successfully and still refuse the tool: rustup's proxy answers `rustfmt
    // --version` with "not installed for the toolchain" and a non-zero status. Treating that as
    // present planned the formatter for every file and spawned a doomed child per file, which cost
    // minutes on a large tree; unavailable is the honest answer, and the run reports it as degraded.
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let raw = if stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr).trim().to_string()
    } else {
        stdout
    };
    Some(if raw.is_empty() {
        format!("{probe_binary}:found")
    } else {
        raw
    })
}
