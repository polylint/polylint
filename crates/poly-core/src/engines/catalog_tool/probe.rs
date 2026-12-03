//! Presence and version probes of catalog tools.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use poly_engine_api::tool_executor::{ToolOutput, ToolRunConfig};

/// Per-process cache of `binary name -> Some(version) | None (absent)`.
fn probe_cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Probe a binary's presence (and best-effort version), memoised for the process
/// lifetime. `None` means the binary is not available.
///
/// A run whose context sets tool settings asks its own executor instead of the host `PATH` and
/// memoises in its own [`ProbeMemo`](poly_engine_api::tool_executor::ProbeMemo): presence is
/// whatever that executor answers.
pub(super) fn probe_binary(binary: &str) -> Option<String> {
    if let Some(config) = ToolRunConfig::current() {
        return config.probes().get_or_probe(&format!("catalog:{binary}"), || {
            run_version(binary).ok().map(|out| version_text(&out))
        });
    }
    if let Some(cached) = probe_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(binary)
    {
        return cached.clone();
    }
    let result = which::which(binary).ok().map(|_| version_of(binary));
    probe_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(binary.to_string(), result.clone());
    result
}

/// Best-effort `--version` string for a present binary; `"found"` when the tool
/// does not answer `--version`.
fn version_of(binary: &str) -> String {
    run_version(binary)
        .ok()
        .map(|out| version_text(&out))
        .unwrap_or_else(|| "found".to_string())
}

/// Start `binary --version` through the tool runner.
fn run_version(binary: &str) -> anyhow::Result<ToolOutput> {
    crate::tool_run::run(
        Command::new(binary).arg("--version"),
        binary,
        None,
        crate::tool_run::Budget::Probe,
    )
}

/// The version line a `--version` run printed, or `"found"` when it printed none.
fn version_text(out: &ToolOutput) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let text = if stdout.is_empty() {
        String::from_utf8_lossy(&out.stderr).trim().to_string()
    } else {
        stdout
    };
    if text.is_empty() { "found".to_string() } else { text }
}
