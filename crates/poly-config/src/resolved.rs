//! The raw table a [`PolyConfig`](crate::PolyConfig) was built from, kept so its identity can be
//! reported after the file it came from is out of reach.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The merged config table behind a loaded config, and the directory its relative paths belong to.
///
/// The table is what [`effective_file_table_with`](crate::PolyConfig::effective_file_table_with)
/// returns for the same file, with the run's `--set` overrides applied. Keys that trust withheld
/// are still in it: [`trust`](crate::PolyConfig::trust) names those.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTable {
    /// The merged, normalized table.
    pub table: toml::Table,
    /// The config file's directory as an absolute path, or the base directory of an in-memory config.
    pub dir: PathBuf,
}

/// Capture `table` before the loader gates it on trust and anchors `[cache] dir` at an absolute path.
pub(crate) fn capture(table: &toml::Table, dir: &Path) -> Arc<ResolvedTable> {
    let mut table = table.clone();
    crate::overrides::apply_run_overrides(&mut table);
    crate::normalize_effective_table(&mut table);
    // Absolute, so the identity does not depend on how the config path was spelled. The `.` stands
    // in for the empty parent of a bare file name, which `absolute` refuses.
    let dir = std::path::absolute(dir.join(".")).unwrap_or_else(|_| dir.to_path_buf());
    Arc::new(ResolvedTable { table, dir })
}
