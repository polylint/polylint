//! The config cascade over a run's [`SourceTree`](crate::source_tree::SourceTree) instead of the
//! filesystem (ADR 0102).
//!
//! Split from [`super`] so the resolution pipeline keeps to its own concern: the filesystem is
//! still the default, and everything here is the adapter that lets a caller holding a whole tree in
//! memory — a nested `poly.toml`, its `poly.local.toml`, its local `extends` bases — resolve the
//! same way it would on disk.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::dir_of_root;

/// The directories holding a `poly.toml` in `tree`: the configs found among the files below
/// `roots`, plus every ancestor of a root that holds one, so a run inside a sub-project resolves
/// the same chain a whole-repo run would.
pub(super) fn config_dirs_in_tree(roots: &[PathBuf], tree: &dyn crate::source_tree::SourceTree) -> Vec<PathBuf> {
    let mut dirs = BTreeSet::new();
    if let Ok(files) = tree.list(roots) {
        for file in files {
            let is_config = file
                .path
                .file_name()
                .is_some_and(|name| poly_config::CONFIG_FILE_NAMES.iter().any(|config| name == *config));
            if is_config && let Some(parent) = file.path.parent() {
                dirs.insert(parent.to_path_buf());
            }
        }
    }
    for root in roots {
        let mut current = Some(dir_of_root(root));
        while let Some(dir) = current {
            if poly_config::CONFIG_FILE_NAMES
                .iter()
                .any(|name| tree.is_file(&dir.join(name)))
            {
                dirs.insert(dir.clone());
            }
            current = dir.parent().map(Path::to_path_buf);
        }
    }
    dirs.into_iter().collect()
}

/// A [`poly_config::ConfigSource`] over a run's tree, so the config cascade reads the tree rather
/// than the filesystem.
#[derive(Debug)]
pub(super) struct TreeConfigSource<'a> {
    pub(super) tree: &'a dyn crate::source_tree::SourceTree,
}

impl poly_config::ConfigSource for TreeConfigSource<'_> {
    fn read(&self, path: &Path) -> anyhow::Result<Option<String>> {
        if !self.tree.is_file(path) {
            return Ok(None);
        }
        let bytes = self.tree.read(path)?;
        String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|error| anyhow::anyhow!("config {} is not UTF-8: {error}", path.display()))
    }

    fn is_file(&self, path: &Path) -> bool {
        self.tree.is_file(path)
    }

    fn has_git(&self, dir: &Path) -> bool {
        // A `.git` entry in a mem tree would be a directory, and `is_file` answers files only.
        self.tree.is_file(&dir.join(".git"))
    }
}

/// A [`poly_config::BaseConfigResolver`] that resolves a local `extends` base against the run's
/// tree, so a base config held in memory resolves like one on disk. Remote sources are the inner
/// resolver's, unchanged.
#[derive(Debug)]
pub(super) struct TreeResolver<'a> {
    pub(super) inner: &'a dyn poly_config::BaseConfigResolver,
    pub(super) tree: &'a dyn crate::source_tree::SourceTree,
}

impl poly_config::BaseConfigResolver for TreeResolver<'_> {
    fn resolve(&self, source: &poly_config::ExtendsSource, relative_to: &Path) -> anyhow::Result<PathBuf> {
        let Some(path) = &source.path else {
            return self.inner.resolve(source, relative_to);
        };
        let base = if path.is_absolute() {
            path.clone()
        } else {
            relative_to.join(path)
        };
        let resolved = if self.tree.is_file(&base) || base.extension().is_some_and(|ext| ext == "toml") {
            base
        } else {
            base.join(source.file_or_default())
        };
        if !self.tree.is_file(&resolved) {
            anyhow::bail!(
                "extends base config not found in the run's tree: {}",
                resolved.display()
            );
        }
        Ok(resolved)
    }

    fn resolved_oid(&self, source: &poly_config::ExtendsSource) -> Option<String> {
        self.inner.resolved_oid(source)
    }
}
