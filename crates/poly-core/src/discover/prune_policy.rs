//! The built-in pruned-directory set and the lazily loaded git-tracked evidence behind it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Tool-cache and environment directory names pruned from every walk, whether
/// or not git tracks anything in them (`node_modules`, `.git`, virtualenvs,
/// linter and test caches, `.polylint`).
///
/// None of it is source the user authored, so no linter or formatter should
/// touch it, and pruning it at the walk boundary avoids descending into large
/// generated subtrees. `[discovery] no_prune` is the explicit opt-out.
const ALWAYS_PRUNED_DIRECTORIES: &[&str] = &[
    "node_modules",
    ".git",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".ruff_cache",
    ".pytest_cache",
    ".tox",
    ".gradle",
    ".next",
    ".nuxt",
    ".polylint",
];

/// Directory names that are build output in most ecosystems and ordinary source
/// in others (`deploy/build/`, a committed `vendor/` or Hex `deps/`).
///
/// These are pruned only when git tracks nothing inside them: a tracked
/// directory is source by definition, an untracked one is output. Outside a git
/// repository there is no such evidence, so they are pruned unconditionally.
const CONDITIONALLY_PRUNED_DIRECTORIES: &[&str] = &["build", "dist", "target", "deps", "vendor", "coverage"];

/// The git-tracked directories among [`CONDITIONALLY_PRUNED_DIRECTORIES`] under one root, loaded
/// at most once. `None` inside means the root is not in a git repository (or git cannot run).
pub(crate) type TrackedDirs = Arc<std::sync::OnceLock<Option<std::collections::HashSet<PathBuf>>>>;

/// One [`TrackedDirs`] cell per walk root, shared by the config scan, discovery and file listings
/// of a run so the whole run spawns at most one `git ls-files` per root.
#[derive(Debug, Default)]
pub(crate) struct TrackedDirsCache(Mutex<HashMap<PathBuf, TrackedDirs>>);

impl TrackedDirsCache {
    /// The shared cell for `root`, created empty on first request.
    pub(crate) fn for_root(&self, root: &Path) -> TrackedDirs {
        let mut cells = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(cells.entry(root.to_path_buf()).or_default())
    }
}

/// The decision rule for [`super::keep_walk_entry`]: which nested directories a walk
/// drops, built once per walk root.
///
/// The set of git-tracked directories among [`CONDITIONALLY_PRUNED_DIRECTORIES`]
/// is loaded by one `git ls-files` per root on [`PrunePolicy::prepare`], before a
/// parallel walk starts: resolving it from inside the walk would park every worker
/// that meets a conditionally pruned directory on the cell until git returns. The
/// cell is shared across the run's walks of the same root, so the whole run pays at
/// most one git process per root.
#[derive(Debug)]
pub(crate) struct PrunePolicy {
    root: PathBuf,
    no_prune: Vec<String>,
    tracked: TrackedDirs,
}

impl PrunePolicy {
    pub(crate) fn new(root: &Path, no_prune: &[String], tracked: TrackedDirs) -> Self {
        Self {
            root: root.to_path_buf(),
            no_prune: no_prune.to_vec(),
            tracked,
        }
    }

    /// Resolve the git-tracked evidence now, on the calling thread.
    ///
    /// A parallel walk calls this before [`ignore::WalkBuilder::build_parallel`]: the lookup
    /// spawns `git ls-files`, and worker threads that met a conditionally pruned directory would
    /// otherwise block on the shared cell until it returned. The cell is shared per root, so a
    /// later walk of the same root finds the answer already there and pays nothing.
    ///
    /// Only a root that directly holds one of these directories is resolved here; a tree without
    /// one pays no git process, and a nested-only match is still resolved lazily by the first walk
    /// that meets it.
    pub(crate) fn prepare(&self) {
        if CONDITIONALLY_PRUNED_DIRECTORIES
            .iter()
            .any(|name| self.root.join(name).is_dir())
        {
            self.tracked.get_or_init(|| tracked_conditional_directories(&self.root));
        }
    }

    /// Whether the walk keeps the directory `name` at `path`.
    pub(super) fn keeps_directory(&self, name: &std::ffi::OsStr, path: &Path) -> bool {
        if self.no_prune.iter().any(|kept| name == kept.as_str()) {
            return true;
        }
        if ALWAYS_PRUNED_DIRECTORIES.iter().any(|pruned| name == *pruned) {
            return false;
        }
        if CONDITIONALLY_PRUNED_DIRECTORIES.iter().any(|pruned| name == *pruned) {
            return self
                .tracked
                .get_or_init(|| tracked_conditional_directories(&self.root))
                .as_ref()
                .is_some_and(|tracked| tracked.contains(path));
        }
        true
    }
}

/// Every directory under `root` that is named like one of
/// [`CONDITIONALLY_PRUNED_DIRECTORIES`] and holds at least one git-tracked file,
/// as `root`-joined paths. `None` when `root` is not in a git repository (or git
/// cannot run), in which case the caller has no evidence to keep anything.
///
/// Git is asked only for paths under such a directory; if that pathspec call
/// fails the full listing is used instead.
fn tracked_conditional_directories(root: &Path) -> Option<std::collections::HashSet<PathBuf>> {
    // Sandbox mode starts no subprocess, so there is no evidence to keep a conditionally pruned directory.
    if poly_config::sandbox::enabled() {
        return None;
    }
    let mut narrowed = std::process::Command::new("git");
    narrowed.arg("-C").arg(root).args(["ls-files", "-z", "--"]);
    for name in CONDITIONALLY_PRUNED_DIRECTORIES {
        narrowed.arg(format!(":(glob)**/{name}/**"));
    }
    let output = match narrowed.output() {
        Ok(output) if output.status.success() => output,
        _ => std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "-z"])
            .output()
            .ok()
            .filter(|output| output.status.success())?,
    };
    Some(conditional_directories_in(root, &output.stdout))
}

/// The [`CONDITIONALLY_PRUNED_DIRECTORIES`]-named directories that appear as a parent segment of a
/// path in NUL-separated `git ls-files -z` output, as `root`-joined paths.
fn conditional_directories_in(root: &Path, listing: &[u8]) -> std::collections::HashSet<PathBuf> {
    let mut directories = std::collections::HashSet::new();
    for raw in listing.split(|byte| *byte == 0).filter(|path| !path.is_empty()) {
        let Ok(relative) = std::str::from_utf8(raw) else {
            continue;
        };
        let mut end = 0;
        let mut segments = relative.split('/').peekable();
        while let Some(segment) = segments.next() {
            if segments.peek().is_none() {
                break;
            }
            end += segment.len();
            if CONDITIONALLY_PRUNED_DIRECTORIES.contains(&segment) {
                directories.insert(root.join(&relative[..end]));
            }
            end += 1;
        }
    }
    directories
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_conditional_segments_from_listing() {
        let listing = b"src/main.rs\0deploy/build/app.yaml\0vendor/a/b.go\0pkg/target/x/y.rs\0build\0\0";
        let found = conditional_directories_in(Path::new("/r"), listing);
        let expected: std::collections::HashSet<PathBuf> = ["/r/deploy/build", "/r/vendor", "/r/pkg/target"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn nested_conditional_segments_are_each_recorded() {
        let found = conditional_directories_in(Path::new("/r"), b"build/dist/f.txt\0");
        assert!(found.contains(Path::new("/r/build")));
        assert!(found.contains(Path::new("/r/build/dist")));
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn file_named_like_conditional_directory_is_not_recorded() {
        assert!(conditional_directories_in(Path::new("/r"), b"src/build\0dist\0").is_empty());
    }

    #[test]
    fn cache_hands_out_one_cell_per_root() {
        let cache = TrackedDirsCache::default();
        let first = cache.for_root(Path::new("/a"));
        assert!(Arc::ptr_eq(&first, &cache.for_root(Path::new("/a"))));
        assert!(!Arc::ptr_eq(&first, &cache.for_root(Path::new("/b"))));
    }

    /// The parallel scan resolves the evidence before its workers start; the cell is filled by
    /// `prepare`, so a walker that meets `build/` never runs git itself.
    #[test]
    fn prepare_resolves_the_tracked_set_before_the_walk() {
        let Some(root) = git_root_with_tracked_build() else {
            return;
        };
        let cache = TrackedDirsCache::default();
        let cell = cache.for_root(&root);
        assert!(cell.get().is_none(), "nothing resolved it yet");
        let policy = PrunePolicy::new(&root, &[], Arc::clone(&cell));
        policy.prepare();
        let tracked = cell.get().expect("prepare resolved the cell");
        let tracked = tracked.as_ref().expect("the fixture is a git repository");
        assert!(
            tracked.contains(&root.join("build")),
            "a tracked build directory is kept: {tracked:?}"
        );
        assert!(!tracked.contains(&root.join("dist")), "an untracked one is not");
    }

    /// A root with none of these directories pays no git process at all; the lazy path stays for
    /// a conditional directory that is only nested.
    #[test]
    fn prepare_leaves_a_root_without_conditional_directories_unresolved() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("src")).expect("mkdir");
        let cache = TrackedDirsCache::default();
        let policy = PrunePolicy::new(dir.path(), &[], cache.for_root(dir.path()));
        policy.prepare();
        assert!(
            policy.tracked.get().is_none(),
            "prepare spawned git for a root with no such directory"
        );
    }

    /// `root` in a fresh repository with a tracked `build/` and an untracked `dist/`; `None` when
    /// git cannot run here.
    fn git_root_with_tracked_build() -> Option<PathBuf> {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.keep();
        std::fs::create_dir_all(root.join("build")).expect("mkdir build");
        std::fs::create_dir_all(root.join("dist")).expect("mkdir dist");
        std::fs::write(root.join("build/kept.txt"), "x").expect("write");
        std::fs::write(root.join("dist/out.txt"), "x").expect("write");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .ok()
                .filter(|output| output.status.success())
        };
        git(&["init", "--quiet"])?;
        git(&["add", "build/kept.txt"])?;
        Some(root)
    }

    #[test]
    fn policy_uses_shared_cell_without_spawning_git() {
        let cache = TrackedDirsCache::default();
        let cell = cache.for_root(Path::new("/r"));
        let _ = cell.set(Some(std::iter::once(PathBuf::from("/r/vendor")).collect()));
        let policy = PrunePolicy::new(Path::new("/r"), &[], cache.for_root(Path::new("/r")));
        assert!(policy.keeps_directory("vendor".as_ref(), Path::new("/r/vendor")));
        assert!(!policy.keeps_directory("build".as_ref(), Path::new("/r/build")));
        assert!(!policy.keeps_directory("node_modules".as_ref(), Path::new("/r/node_modules")));
        assert!(policy.keeps_directory("src".as_ref(), Path::new("/r/src")));
    }
}
