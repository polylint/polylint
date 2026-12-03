//! One call: prepare a run, execute it, and forget what the run memoised.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use poly_config::LocalPathResolver;
use poly_core::{Config, FormatRun, LintRun, RunOptions};

use crate::error::Error;
use crate::linter::Inner;
use crate::request::RunSpec;

/// Lint `spec`; see [`Linter::lint`](crate::Linter::lint).
pub(crate) fn lint(inner: &Inner, spec: &RunSpec, fix: bool, debug: bool) -> Result<LintRun, Error> {
    let prepared = Prepared::new(inner, spec)?;
    let _memo = MemoReset;
    let run =
        poly_core::lint_run(&prepared.paths, &prepared.config, &prepared.options, fix, debug).map_err(Error::run)?;
    check_components(&run.components)?;
    Ok(run)
}

/// Format `spec`; see [`Linter::format`](crate::Linter::format).
pub(crate) fn format(inner: &Inner, spec: &RunSpec, write: bool, debug: bool) -> Result<FormatRun, Error> {
    let prepared = Prepared::new(inner, spec)?;
    let _memo = MemoReset;
    let run = poly_core::format_run(&prepared.paths, &prepared.config, &prepared.options, write, debug)
        .map_err(Error::run)?;
    check_components(&run.components)?;
    Ok(run)
}

/// What a run needs before it starts: the config, the paths and the options, prepared the way the
/// CLI prepares them.
struct Prepared {
    config: Config,
    paths: Vec<PathBuf>,
    options: RunOptions,
}

impl Prepared {
    fn new(inner: &Inner, spec: &RunSpec) -> Result<Self, Error> {
        let paths = check_paths(&spec.paths, spec.root.as_deref())?;
        let context = Arc::new(inner.context(spec)?);
        // The load reads the context's trust mode, offline flag and overrides, so it happens with
        // the context pinned exactly as the run's own workers will have it.
        let config = {
            let _entered = context.enter();
            load_config(spec)?
        };
        let options = RunOptions {
            no_cache: spec.no_cache,
            jobs: spec.jobs,
            exclude: spec.exclude.clone(),
            force_exclude: config.force_exclude,
            explicit_config: spec.config.is_some(),
            only: spec.only.clone(),
            skip: spec.skip.clone(),
            root: spec.root.clone(),
            context: Some(context),
            cache_store: inner.cache(),
            ..RunOptions::default()
        };
        Ok(Self { config, paths, options })
    }
}

/// The config governing `spec`'s root, or the explicit file when it names one.
fn load_config(spec: &RunSpec) -> Result<Config, Error> {
    let resolver = LocalPathResolver;
    let loaded = match &spec.config {
        Some(path) => Config::load_file_with(&anchored(spec.root.as_deref(), path), &resolver),
        None => {
            let start = spec.root.clone().unwrap_or_else(|| PathBuf::from("."));
            Config::load_with(&start, &resolver)
        }
    };
    loaded.map_err(|error| match find_io(&error) {
        Some(io) => Error::Io {
            message: format!("{error:#}"),
            kind: io.kind(),
        },
        None => Error::config(error),
    })
}

/// The request's paths, refused when any does not exist.
///
/// An empty list is the whole root, as `poly lint` with no arguments means the working directory.
fn check_paths(paths: &[PathBuf], root: Option<&Path>) -> Result<Vec<PathBuf>, Error> {
    let paths = if paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        paths.to_vec()
    };
    let missing: Vec<PathBuf> = paths
        .iter()
        .filter(|path| !anchored(root, path).exists())
        .cloned()
        .collect();
    if missing.is_empty() {
        Ok(paths)
    } else {
        Err(Error::paths(missing))
    }
}

/// `path` as the run will read it: a relative path resolves against `root`, exactly as the runner
/// joins it (ADR 0073).
fn anchored(root: Option<&Path>, path: &Path) -> PathBuf {
    match root {
        Some(root) if path.is_relative() => root.join(path),
        _ => path.to_path_buf(),
    }
}

/// A needed component the run could not use is a failed call, not a smaller report: the run did
/// not verify the files that component serves. `[components] on_missing = "skip"` is how a caller
/// asks for skips instead.
fn check_components(report: &poly_core::components::ComponentsReport) -> Result<(), Error> {
    match report.missing.iter().find(|missing| missing.blocking) {
        Some(missing) => Err(Error::component(&missing.name, &missing.reason)),
        None => Ok(()),
    }
}

/// The first `std::io::Error` in `error`'s context chain.
fn find_io(error: &anyhow::Error) -> Option<&std::io::Error> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// Forgets the per-run memo state when the call ends, successfully or not.
///
/// `poly_core` clears the memos at the start of every run, which is enough for the CLI's one run
/// per process. A long-lived `Linter` would otherwise leave the last run's config lookups (and a
/// shared component's memos) sitting in the process between calls, so each call ends where it
/// started. Dropping one run's memos can only cost a concurrent run a lookup it would have
/// memoised; it never changes the answer for an unchanged tree.
struct MemoReset;

impl Drop for MemoReset {
    fn drop(&mut self) {
        poly_core::host_hooks::forget_run_memos();
    }
}
