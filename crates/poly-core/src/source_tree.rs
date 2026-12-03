//! The three things a run needs from the world — enumerate, read, stat — behind
//! one trait, so a run can lint sources that exist only in memory (ADR 0102).
//!
//! [`FsTree`] is the filesystem as every run has always read it. [`MemTree`] holds
//! paths and bytes in a [`BTreeMap`], for an editor buffer or a set of files that
//! was never written to a checkout. A mem tree has no stat identity, so the stat
//! and presence fast paths are off for it and its cache keys come from content
//! hashes alone.
//!
//! The tree travels as a thread-local, like the run root (ADR 0073) and the run
//! context (ADR 0083): [`RunOptions::source_tree`](crate::runner::RunOptions::source_tree)
//! carries it into the run, and the run's own worker pool pins it on every worker.
//! A thread with nothing pinned answers [`FsTree`], so a run that names no tree
//! behaves exactly as before.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Context;
use poly_cache::FileStat;

use crate::discover::{DiscoveredFile, discover};
use crate::resolve::ConfigSet;

thread_local! {
    static CURRENT: RefCell<Option<Arc<dyn SourceTree>>> = const { RefCell::new(None) };
}

/// A source of files for one run: the filesystem by default, or a set of paths
/// held in memory.
///
/// `list` answers what a run over `roots` would examine, `read` answers a file's
/// bytes, and `stat` answers the identity the fast path keys on. A tree may
/// answer `None` from `stat` when it has no stable identity, which disables the
/// fast path for it rather than inventing one.
pub trait SourceTree: fmt::Debug + Send + Sync {
    /// The files a run over `roots` would examine, tagged with a detected
    /// language and with config id `0` (the caller assigns the governing config,
    /// which is the run's business, not the tree's).
    fn list(&self, roots: &[PathBuf]) -> anyhow::Result<Vec<DiscoveredFile>>;

    /// The bytes of `path`.
    ///
    /// # Errors
    ///
    /// When `path` is not a file of this tree, or cannot be read.
    fn read(&self, path: &Path) -> anyhow::Result<Arc<[u8]>>;

    /// The stat identity of `path`, or `None` when this tree has none to offer.
    fn stat(&self, path: &Path) -> Option<FileStat>;

    /// Whether `path` names a file of this tree. The config cascade asks before
    /// reading a `poly.toml`, `poly.local.toml` or `extends` base.
    fn is_file(&self, path: &Path) -> bool;

    /// Whether these paths can be handed to another process — a subprocess
    /// engine, a recipe tool, or a project check that runs in the tree.
    fn has_filesystem(&self) -> bool {
        true
    }
}

/// The filesystem, exactly as every run read it before ADR 0102.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsTree;

impl SourceTree for FsTree {
    fn list(&self, roots: &[PathBuf]) -> anyhow::Result<Vec<DiscoveredFile>> {
        // The plain walk: `.gitignore`, the built-in pruned directories and
        // language detection. Excludes and config ids are layered on by the
        // run's discovery, which owns the configs the tree does not.
        Ok(discover(roots, &ConfigSet::single(crate::Config::default()), &[]))
    }

    fn read(&self, path: &Path) -> anyhow::Result<Arc<[u8]>> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Ok(Arc::from(bytes))
    }

    fn stat(&self, path: &Path) -> Option<FileStat> {
        FileStat::of(path).ok()
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
}

/// A tree held in memory: paths to their bytes, in sorted order so a run over it
/// is deterministic.
#[derive(Debug, Clone, Default)]
pub struct MemTree {
    files: BTreeMap<PathBuf, Arc<[u8]>>,
}

impl MemTree {
    /// An empty tree.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `path` with `content`, replacing whatever the path held.
    pub fn insert(&mut self, path: impl Into<PathBuf>, content: impl Into<Vec<u8>>) {
        self.files.insert(path.into(), Arc::from(content.into()));
    }

    /// [`insert`](Self::insert), returning the tree so a caller can chain.
    #[must_use]
    pub fn with(mut self, path: impl Into<PathBuf>, content: impl Into<Vec<u8>>) -> Self {
        self.insert(path, content);
        self
    }

    /// The paths in the tree, sorted.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files.keys().map(PathBuf::as_path)
    }

    /// How many files the tree holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether the tree holds no file at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

impl SourceTree for MemTree {
    fn list(&self, roots: &[PathBuf]) -> anyhow::Result<Vec<DiscoveredFile>> {
        let mut out = Vec::new();
        for path in self.files.keys() {
            let under_root = roots.is_empty()
                || roots
                    .iter()
                    .any(|root| path == root || path.starts_with(root) || root == Path::new("."));
            if !under_root {
                continue;
            }
            if let Some(language) = crate::discover::detect(path) {
                out.push(DiscoveredFile {
                    path: path.clone(),
                    language,
                    config_id: 0,
                });
            }
        }
        Ok(out)
    }

    fn read(&self, path: &Path) -> anyhow::Result<Arc<[u8]>> {
        self.files
            .get(path)
            .cloned()
            .with_context(|| format!("reading {} from an in-memory tree", path.display()))
    }

    fn stat(&self, _path: &Path) -> Option<FileStat> {
        // A mem tree has no stable identity: a later insert can replace the
        // bytes under a path without changing anything a stat could observe.
        None
    }

    fn is_file(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    fn has_filesystem(&self) -> bool {
        false
    }
}

/// `tree` as a [`SourceTree`] the rest of the run can reach.
#[must_use]
pub fn erase(tree: impl SourceTree + 'static) -> Arc<dyn SourceTree> {
    Arc::new(tree)
}

/// Pin `tree` on the calling thread for the rest of its life, as a worker of a
/// run's dedicated pool does.
pub fn pin(tree: Arc<dyn SourceTree>) {
    CURRENT.with(|slot| *slot.borrow_mut() = Some(tree));
}

/// Pin `tree` on the calling thread until the guard is dropped, restoring the
/// previous tree on drop.
pub fn enter(tree: Arc<dyn SourceTree>) -> Entered {
    Entered::new(CURRENT.with(|slot| slot.replace(Some(tree))))
}

/// Clear whatever tree is pinned on the calling thread until the guard is
/// dropped, so reads there answer the filesystem.
pub fn leave() -> Entered {
    Entered::new(CURRENT.with(|slot| slot.take()))
}

/// Call `f` with the tree pinned on the calling thread, or [`FsTree`] when none
/// is.
pub fn with_current<R>(f: impl FnOnce(&dyn SourceTree) -> R) -> R {
    CURRENT.with(|slot| match slot.borrow().as_deref() {
        Some(tree) => f(tree),
        None => f(&FS_TREE),
    })
}

/// Whether the run's tree can hand its paths to another process. `true` for a
/// thread with no tree pinned.
#[must_use]
pub fn has_filesystem() -> bool {
    with_current(|tree| tree.has_filesystem())
}

/// The bytes of `path` from the run's tree.
///
/// The filesystem path reads straight into a `Vec` so a run over disk pays the
/// same one allocation it always did; a mem tree hands back a shared `Arc` and
/// this copies it once, which is the price of owning the bytes for the engine.
pub(crate) fn read_bytes(path: &Path) -> anyhow::Result<Vec<u8>> {
    if has_filesystem() {
        return std::fs::read(path).with_context(|| format!("reading {}", path.display()));
    }
    with_current(|tree| tree.read(path)).map(|bytes| bytes.to_vec())
}

/// Restores the previously pinned tree when dropped; see [`enter`].
#[must_use = "the tree is left as soon as the guard is dropped"]
pub struct Entered {
    previous: Option<Arc<dyn SourceTree>>,
    // `Rc` is `!Send`, so the guard cannot leave the thread whose slot it restores.
    _not_send: PhantomData<Rc<()>>,
}

impl Entered {
    fn new(previous: Option<Arc<dyn SourceTree>>) -> Self {
        Self {
            previous,
            _not_send: PhantomData,
        }
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// The tree a thread with nothing pinned answers.
static FS_TREE: FsTree = FsTree;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mem_tree_lists_and_reads_its_files_with_no_stat_identity() {
        let tree = MemTree::new()
            .with("a.py", "x = 1\n")
            .with("nested/b.rs", "fn b() {}\n")
            .with("notes.txt", "prose\n");
        let listed = tree.list(&[]).unwrap();
        let paths: Vec<_> = listed.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(
            paths,
            vec![Path::new("a.py"), Path::new("nested/b.rs"), Path::new("notes.txt")]
        );
        assert_eq!(listed[0].language, crate::language::Language::Python);
        assert_eq!(&*tree.read(Path::new("a.py")).unwrap(), b"x = 1\n");
        assert!(
            tree.stat(Path::new("a.py")).is_none(),
            "a mem tree has no stat identity"
        );
        assert!(!tree.has_filesystem());
        assert!(tree.read(Path::new("missing.py")).is_err());
    }

    #[test]
    fn a_mem_tree_honours_the_roots_it_is_given() {
        let tree = MemTree::new().with("pkg/a.py", "x = 1\n").with("other/b.py", "y = 2\n");
        let listed = tree.list(&[PathBuf::from("pkg")]).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, Path::new("pkg/a.py"));
    }

    #[test]
    fn a_thread_with_nothing_pinned_answers_the_filesystem() {
        assert!(has_filesystem());
        let tree = MemTree::new().with("a.py", "x = 1\n");
        let entered = enter(erase(tree));
        assert!(!has_filesystem());
        drop(entered);
        assert!(has_filesystem(), "dropping the guard restores the previous tree");
    }
}
