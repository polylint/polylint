//! One call: prepare a run, execute it, and forget what the run memoised.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use poly_config::LocalPathResolver;
use poly_core::{Config, FormatRun, LintRun, RunEvents, RunOptions};

use crate::error::{Error, find};
use crate::inventory::{Collector, FileInventory};
use crate::linter::Inner;
use crate::request::RunSpec;

/// Lint `spec`; see [`Linter::lint`](crate::Linter::lint).
pub(crate) fn lint(inner: &Inner, spec: &RunSpec, fix: bool, debug: bool) -> Result<LintRun, Error> {
    lint_observed(inner, spec, fix, debug, None)
}

/// Lint `spec` and list its files; see [`Linter::lint_with_inventory`](crate::Linter::lint_with_inventory).
pub(crate) fn lint_with_inventory(
    inner: &Inner,
    spec: &RunSpec,
    fix: bool,
    debug: bool,
    limit: usize,
) -> Result<(LintRun, FileInventory), Error> {
    let collector = Arc::new(Collector::new(limit));
    let run = lint_observed(
        inner,
        spec,
        fix,
        debug,
        Some(Arc::clone(&collector) as Arc<dyn RunEvents>),
    )?;
    let inventory = collector.finish(&run, spec.root.as_deref());
    Ok((run, inventory))
}

fn lint_observed(
    inner: &Inner,
    spec: &RunSpec,
    fix: bool,
    debug: bool,
    events: Option<Arc<dyn RunEvents>>,
) -> Result<LintRun, Error> {
    // The guard is taken first: preparing the run reads configs, which fills the same memos a run
    // does, so a failed prepare must restore the boundary too.
    let _memo = MemoReset;
    let mut prepared = Prepared::new(inner, spec)?;
    prepared.options.events = events;
    let run =
        poly_core::lint_run(&prepared.paths, &prepared.config, &prepared.options, fix, debug).map_err(Error::run)?;
    check_components(&run.components)?;
    Ok(run)
}

/// Format `spec`; see [`Linter::format`](crate::Linter::format).
pub(crate) fn format(inner: &Inner, spec: &RunSpec, write: bool, debug: bool) -> Result<FormatRun, Error> {
    let _memo = MemoReset;
    let prepared = Prepared::new(inner, spec)?;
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
        validate(spec)?;
        let paths = check_paths(spec)?;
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

/// Refuse a request the CLI's argument parser also refuses.
///
/// `only` narrows the run to a set and `skip` removes from it; together they can leave the run
/// checking nothing, which is exactly the silent green result a report over no files already
/// means. `poly_host_services::run::validate` refuses the same combination for the MCP surface.
fn validate(spec: &RunSpec) -> Result<(), Error> {
    if spec.only.is_empty() || spec.skip.is_empty() {
        return Ok(());
    }
    Err(Error::invalid_request(
        "`only` and `skip` cannot be combined: pass one of them",
    ))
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
    loaded.map_err(|error| match find::<std::io::Error>(&error) {
        Some(io) => Error::io(io.kind(), error),
        None => Error::config(error),
    })
}

/// The request's paths, refused when any named path does not exist or resolves outside the root.
///
/// An empty list is the whole root, as `poly lint` with no arguments means the working directory.
/// The explicit config file is one of the named paths for the existence check: a caller that names
/// one that does not exist made the same mistake as one that names a missing source directory, and
/// both are [`Error::Paths`] rather than an I/O failure the run only reports later. It is not
/// subject to containment, because a config shared across repositories legitimately lives
/// elsewhere.
///
/// Containment compares canonical paths, so an absolute path, a `..` that climbs out of the root
/// and a symlink that points out of it are all [`Error::OutsideRoot`]; a `..` that stays inside
/// the root is fine. It runs after the existence check because only an existing path
/// canonicalises. An embedder that builds the list from untrusted input (a pull request's changed
/// files) relies on this, since `write` and `fix` rewrite what the list names. The CLI does not
/// contain its arguments: a user running `poly lint ../x` means it.
///
/// The CLI and the MCP server make the existence check through
/// `poly_host_services::paths::missing_paths_message`; the facade cannot depend on that crate (ADR
/// 0110) and must anchor a relative path at the request's root, so it answers with the typed list
/// instead of the shared message.
fn check_paths(spec: &RunSpec) -> Result<Vec<PathBuf>, Error> {
    let paths = if spec.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        spec.paths.clone()
    };
    let missing: Vec<PathBuf> = paths
        .iter()
        .chain(spec.config.iter())
        .filter(|path| !anchored(spec.root.as_deref(), path).exists())
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(Error::paths(missing));
    }
    let outside = outside_root(spec, &paths)?;
    if outside.is_empty() {
        Ok(paths)
    } else {
        Err(Error::outside_root(outside))
    }
}

/// The `paths` whose canonical form is not under the request's canonical root, as given.
fn outside_root(spec: &RunSpec, paths: &[PathBuf]) -> Result<Vec<PathBuf>, Error> {
    let root = canonical(spec.root.as_deref().unwrap_or_else(|| Path::new(".")))?;
    let mut outside = Vec::new();
    for path in paths {
        if !canonical(&anchored(spec.root.as_deref(), path))?.starts_with(&root) {
            outside.push(path.clone());
        }
    }
    Ok(outside)
}

/// `path` with `..` and symlinks resolved; it exists, so a failure is a real I/O error.
fn canonical(path: &Path) -> Result<PathBuf, Error> {
    std::fs::canonicalize(path).map_err(|error| {
        let kind = error.kind();
        Error::io(
            kind,
            anyhow::Error::new(error).context(format!("resolving {}", path.display())),
        )
    })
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

/// Forgets the per-run memo state when the call ends, successfully or not.
///
/// `poly_core` clears the memos at the start of every run, which is enough for the CLI's one run
/// per process. A long-lived `Linter` would otherwise leave the last run's config lookups (and a
/// shared component's memos) sitting in the process between calls, so each call ends where it
/// started. This is the same boundary the runner itself takes: the host hooks' memos, the
/// tree-sitter tier's `.clang-format` lookups and rustfmt's `Cargo.toml` editions. Dropping one
/// run's memos can only cost a concurrent run a lookup it would have memoised; it never changes
/// the answer for an unchanged tree.
struct MemoReset;

impl Drop for MemoReset {
    fn drop(&mut self) {
        poly_core::engines::forget_run_memos();
    }
}
