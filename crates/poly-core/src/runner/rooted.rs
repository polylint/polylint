//! A run rooted at [`RunOptions::root`] instead of the process working directory
//! (ADR 0073), or carrying its own [`RunOptions::context`] (ADR 0083).
//!
//! The run is what a `poly` child started in the root would do: its paths are
//! resolved against the root, every working-directory read below the runner
//! answers the root ([`poly_engine_api::run_root`]), and the paths and messages
//! it reports are spelled relative to the root again, as the child's are.
//!
//! The run executes on a pool of its own whose every worker has the root and the context
//! entered for its whole life, so no task of it, stolen or not, can see another run's
//! root or context, and no other run's task can see this one's.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;

use poly_engine_api::run_root;

use super::types::{FormatRun, LintRun, RunOptions};
use super::{DegradedTool, SkippedFile, SuppressedDiagnostic, WORKER_STACK_SIZE};
use crate::discover::DiscoveryReport;

/// Whether the run `opts` describes executes on a pool of its own rather than the global one.
pub(super) fn owns_pool(opts: &RunOptions) -> bool {
    opts.root.is_some() || opts.context.is_some() || opts.source_tree.is_some()
}

/// Run `body` over `paths` as the run `opts` describes: unchanged when it names no
/// root, context or tree, else on a pool of its own with them pinned, over the root-joined
/// paths, with the result spelled relative to the root.
pub(super) fn run<T: Relativize + Send>(
    opts: &RunOptions,
    paths: &[PathBuf],
    body: impl FnOnce(&[PathBuf]) -> anyhow::Result<T> + Send,
) -> anyhow::Result<T> {
    if !owns_pool(opts) {
        return body(paths);
    }
    let root: Option<Arc<Path>> = opts.root.as_deref().map(Arc::from);
    let joined: Vec<PathBuf> = match &root {
        Some(root) => paths.iter().map(|path| root.join(path)).collect(),
        None => paths.to_vec(),
    };
    let (pinned_root, pinned_context, pinned_tree) = (root.clone(), opts.context.clone(), opts.source_tree.clone());
    let mut builder = rayon::ThreadPoolBuilder::new()
        .stack_size(WORKER_STACK_SIZE)
        .start_handler(move |_| pin(pinned_root.clone(), pinned_context.clone(), pinned_tree.clone()));
    if let Some(jobs) = poly_config::sandbox::effective_jobs(opts.jobs).filter(|&jobs| jobs > 0) {
        builder = builder.num_threads(jobs);
    }
    let pool = builder
        .build()
        .map_err(|error| anyhow::anyhow!("cannot start the worker pool for the run: {error}"))?;
    // The closure may run on the calling thread rather than on a pooled worker; entering the tree
    // here covers that thread, and the start handler covers every worker the pool spawns.
    let _tree = opts.source_tree.clone().map(crate::source_tree::enter);
    let mut done = pool.install(|| body(&joined))?;
    if let Some(root) = &root {
        done.relativize(&Prefix::new(root));
    }
    Ok(done)
}

/// Pin the run's root, context and tree on the calling thread for the rest of its life.
fn pin(
    root: Option<Arc<Path>>,
    context: Option<Arc<poly_config::RunContext>>,
    tree: Option<Arc<dyn crate::source_tree::SourceTree>>,
) {
    if let Some(root) = root {
        run_root::pin(root);
    }
    if let Some(context) = context {
        poly_config::run_context::pin(context);
    }
    if let Some(tree) = tree {
        crate::source_tree::pin(tree);
    }
}

/// Call `body` over `paths` as [`run`] would see them, on the calling thread with the root,
/// context and tree entered, for a question asked before a run (no pool, nothing re-spelled).
pub(super) fn probe<T>(opts: &RunOptions, paths: &[PathBuf], body: impl FnOnce(&[PathBuf]) -> T) -> T {
    let _context = match &opts.context {
        Some(context) => Some(context.enter()),
        None if owns_pool(opts) => Some(poly_config::RunContext::leave()),
        None => None,
    };
    let _tree = match &opts.source_tree {
        Some(tree) => Some(crate::source_tree::enter(Arc::clone(tree))),
        None if owns_pool(opts) => Some(crate::source_tree::leave()),
        None => None,
    };
    let Some(root) = opts.root.as_deref() else {
        return body(paths);
    };
    let joined: Vec<PathBuf> = paths.iter().map(|path| root.join(path)).collect();
    let _entered = run_root::enter(Some(Arc::from(root)));
    body(&joined)
}

/// The root as it prefixes a path and as it appears inside a message.
pub(super) struct Prefix<'a> {
    root: &'a Path,
    text: String,
}

impl<'a> Prefix<'a> {
    fn new(root: &'a Path) -> Self {
        let mut text = root.display().to_string();
        if !text.ends_with(MAIN_SEPARATOR) {
            text.push(MAIN_SEPARATOR);
        }
        Self { root, text }
    }

    pub(super) fn path(&self, path: &mut PathBuf) {
        if let Ok(relative) = path.strip_prefix(self.root) {
            *path = relative.to_path_buf();
        }
    }

    pub(super) fn text(&self, text: &mut String) {
        if text.contains(&self.text) {
            *text = text.replace(&self.text, "");
        }
    }
}

/// A run result whose paths and messages can be re-spelled relative to the root.
pub(super) trait Relativize {
    /// Re-spell every path under the root, and every mention of it in a message,
    /// relative to it.
    fn relativize(&mut self, prefix: &Prefix<'_>);
}

impl Relativize for LintRun {
    fn relativize(&mut self, prefix: &Prefix<'_>) {
        for result in &mut self.results {
            prefix.path(&mut result.path);
            for diagnostic in result.diagnostics.iter_mut() {
                prefix.text(&mut diagnostic.title);
                if let Some(description) = &mut diagnostic.description {
                    prefix.text(description);
                }
            }
            suppressed(&mut result.suppressed, prefix);
            optional(&mut result.skipped, prefix);
            optional(&mut result.error, prefix);
        }
        for error in &mut self.errors {
            prefix.path(&mut error.path);
            prefix.text(&mut error.message);
        }
        skipped(&mut self.skipped, prefix);
        suppressed(&mut self.suppressed, prefix);
        degraded(&mut self.degraded, prefix);
        discovery(&mut self.discovery, prefix);
    }
}

impl Relativize for FormatRun {
    fn relativize(&mut self, prefix: &Prefix<'_>) {
        for result in &mut self.results {
            prefix.path(&mut result.path);
            optional(&mut result.skipped, prefix);
            optional(&mut result.error, prefix);
        }
        for error in &mut self.errors {
            prefix.path(&mut error.path);
            prefix.text(&mut error.message);
        }
        skipped(&mut self.skipped, prefix);
        degraded(&mut self.degraded, prefix);
        discovery(&mut self.discovery, prefix);
    }
}

fn optional(text: &mut Option<String>, prefix: &Prefix<'_>) {
    if let Some(text) = text {
        prefix.text(text);
    }
}

fn degraded(entries: &mut [DegradedTool], prefix: &Prefix<'_>) {
    for path in entries.iter_mut().flat_map(|entry| entry.files.iter_mut()) {
        prefix.path(path);
    }
}

fn skipped(entries: &mut [SkippedFile], prefix: &Prefix<'_>) {
    for entry in entries {
        prefix.path(&mut entry.path);
        prefix.text(&mut entry.reason);
    }
}

fn suppressed(entries: &mut [SuppressedDiagnostic], prefix: &Prefix<'_>) {
    for entry in entries {
        prefix.path(&mut entry.path);
    }
}

fn discovery(report: &mut DiscoveryReport, prefix: &Prefix<'_>) {
    for sample in &mut report.unrecognized_samples {
        prefix.path(sample);
    }
    for sample in &mut report.pruned_samples {
        prefix.path(&mut sample.path);
    }
    for rule in &mut report.rules {
        for sample in &mut rule.directory_samples {
            prefix.path(&mut sample.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rooted_path_and_message_read_as_the_child_spells_them() {
        let root = std::env::temp_dir().join("poly-rooted-test");
        let prefix = Prefix::new(&root);
        let mut path = root.join("src").join("a.py");
        prefix.path(&mut path);
        assert_eq!(path, Path::new("src").join("a.py"));

        let mut outside = PathBuf::from("/elsewhere/b.py");
        prefix.path(&mut outside);
        assert_eq!(outside, PathBuf::from("/elsewhere/b.py"));

        let mut message = format!("reading {}: denied", root.join("a.py").display());
        prefix.text(&mut message);
        assert_eq!(message, "reading a.py: denied");
    }

    #[test]
    fn a_run_without_a_root_runs_on_the_given_paths_unchanged() {
        let paths = vec![PathBuf::from("a.py")];
        let seen = run(&RunOptions::default(), &paths, |given| {
            Ok(Seen(given.to_vec(), run_root::get().is_none()))
        })
        .unwrap();
        assert_eq!(seen.0, paths);
        assert!(seen.1, "an unrooted run enters no root");
    }

    #[test]
    fn a_rooted_run_sees_its_root_on_every_worker_and_reports_relative_paths() {
        let root = tempfile::tempdir().unwrap();
        let opts = RunOptions {
            root: Some(root.path().to_path_buf()),
            jobs: Some(2),
            ..RunOptions::default()
        };
        let paths = vec![PathBuf::from("a.py")];
        let seen = run(&opts, &paths, |given| {
            use rayon::prelude::*;
            let rooted = (0..64)
                .into_par_iter()
                .all(|_| run_root::get().as_deref() == Some(root.path()));
            Ok(Seen(given.to_vec(), rooted))
        })
        .unwrap();
        assert!(seen.1, "every worker of the run sees its root");
        assert_eq!(seen.0, vec![PathBuf::from("a.py")], "reported relative to the root");
        assert!(run_root::get().is_none(), "the caller's thread is left unrooted");
    }

    /// The paths a body received and whether its workers saw the expected root.
    struct Seen(Vec<PathBuf>, bool);

    impl Relativize for Seen {
        fn relativize(&mut self, prefix: &Prefix<'_>) {
            for path in &mut self.0 {
                prefix.path(path);
            }
        }
    }
}
