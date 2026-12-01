//! `--changed-since <rev> [--to <rev>]`: narrow a run to the files a revision range changed.

use std::path::PathBuf;
use std::process::ExitCode;

use crate::{CommonArgs, EXIT_NOT_VERIFIED};

/// The end of the range when `--to` is not given.
const DEFAULT_TO: &str = "HEAD";

/// The files `--changed-since` selects, as paths relative to the working directory where they
/// sit under it. `Ok(None)` when the flag is absent.
///
/// Every failure, and a range that changed nothing, is an `Err` carrying the exit code the run
/// ends with: 2 for a range that could not be resolved, 0 (after a note) for an empty one. A run
/// that cannot name its files never falls back to linting everything.
pub(crate) fn selected_paths(common: &CommonArgs) -> Result<Option<Vec<PathBuf>>, ExitCode> {
    let Some(rev) = common.changed_since.as_deref() else {
        return Ok(None);
    };
    let to = common.to.as_deref().unwrap_or(DEFAULT_TO);
    let cwd = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .map_err(|e| fail(&format!("resolving the working directory: {e}")))?;
    let changed = poly_hooks::git::changed_since(rev, to, &cwd).map_err(|e| fail(&e.to_string()))?;
    if changed.two_dot_fallback {
        eprintln!("note: `{rev}` and `{to}` share no merge base; compared them directly (`{rev}..{to}`)");
    }
    if changed.files.is_empty() {
        eprintln!("note: no changed files between {rev} and {to}");
        return Err(ExitCode::SUCCESS);
    }
    let paths = changed
        .files
        .into_iter()
        .map(|file| file.strip_prefix(&cwd).map(PathBuf::from).unwrap_or(file))
        .collect();
    Ok(Some(paths))
}

fn fail(message: &str) -> ExitCode {
    eprintln!("error: --changed-since: {message}");
    ExitCode::from(EXIT_NOT_VERIFIED)
}
