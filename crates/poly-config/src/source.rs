//! Loading a configuration from an in-memory table or string.
//!
//! [`PolyConfig::load_file`](crate::PolyConfig::load_file) needs a file on disk, which forces a
//! caller holding configuration in memory — an editor setting, a test fixture, a request body —
//! to write a temporary file or to build the typed config by hand and lose validation, v1
//! detection and `extends`. The constructors here are that entry point, and they are *the same*
//! implementation: a parsed table enters the pipeline at the point the file loader would have
//! produced it, so both paths run one copy of "what is a valid config".
//!
//! `base_dir` replaces the config file's parent directory. Relative paths in the config — its
//! `extends` bases, `[rules] dirs`, `[cache] dir` and the sibling `poly.local.toml` — anchor
//! there and nowhere else, so an explicit base directory makes the result independent of the
//! process working directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::extends::{self, BaseConfigResolver};
use crate::merge::merge_layer;
use crate::{LOCAL_OVERRIDE_NAME, PolyConfig};

/// Where a config resolution reads its files from.
///
/// `poly.toml`, its sibling [`LOCAL_OVERRIDE_NAME`], the local `extends` bases they name and the
/// ancestor chain are all read through this, so a caller holding a whole tree in memory — an editor
/// buffer, a test fixture, a request body — gets the same cascade as one on disk (ADR 0102). The
/// default is the filesystem.
pub trait ConfigSource: std::fmt::Debug {
    /// The text of `path`, or `None` when it is not a file of this source.
    ///
    /// # Errors
    ///
    /// When the file exists but cannot be read.
    fn read(&self, path: &Path) -> anyhow::Result<Option<String>>;

    /// Whether `path` names a file of this source.
    fn is_file(&self, path: &Path) -> bool;

    /// Whether `dir` is the root of a git repository, which bounds the config cascade.
    fn has_git(&self, dir: &Path) -> bool;
}

/// The filesystem, as config resolution has always read it.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsConfigSource;

impl ConfigSource for FsConfigSource {
    fn read(&self, path: &Path) -> anyhow::Result<Option<String>> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("reading config {}", path.display())),
        }
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn has_git(&self, dir: &Path) -> bool {
        dir.join(".git").exists()
    }
}

/// The filesystem source shared by every entry point that names none.
pub(crate) static FS_CONFIG_SOURCE: FsConfigSource = FsConfigSource;

impl PolyConfig {
    /// Validate and resolve a config given as an already-parsed TOML table.
    ///
    /// Runs the same pipeline as [`load_file`](PolyConfig::load_file): the table's `extends`
    /// bases are resolved through `resolver` and deep-merged beneath it (ADR 0020), a sibling
    /// [`LOCAL_OVERRIDE_NAME`] in `base_dir` is layered on top, and the merged table then goes
    /// through the shared validation, v1/v2 detection and normalization. Relative paths are
    /// taken against `base_dir`, never the process working directory.
    ///
    /// # Errors
    ///
    /// When the table is not a valid config, when an `extends` base cannot be resolved or parsed,
    /// or when the version requirements it states are not met.
    pub fn from_table(
        table: toml::Table,
        base_dir: &Path,
        resolver: &dyn BaseConfigResolver,
    ) -> anyhow::Result<PolyConfig> {
        Self::from_table_from(table, base_dir, resolver, &FS_CONFIG_SOURCE)
    }

    /// [`from_table`](PolyConfig::from_table), reading `extends` bases and the sibling
    /// `poly.local.toml` through `source` instead of the filesystem.
    ///
    /// # Errors
    ///
    /// As [`from_table`](PolyConfig::from_table).
    pub fn from_table_from(
        table: toml::Table,
        base_dir: &Path,
        resolver: &dyn BaseConfigResolver,
        source: &dyn ConfigSource,
    ) -> anyhow::Result<PolyConfig> {
        from_source(table, base_dir, "config table", resolver, source)
    }

    /// [`from_table`](PolyConfig::from_table) for a TOML document string.
    ///
    /// # Errors
    ///
    /// When `src` is not valid TOML, or for any reason [`from_table`](PolyConfig::from_table)
    /// fails.
    pub fn from_toml_str(src: &str, base_dir: &Path, resolver: &dyn BaseConfigResolver) -> anyhow::Result<PolyConfig> {
        Self::from_toml_str_from(src, base_dir, resolver, &FS_CONFIG_SOURCE)
    }

    /// [`from_toml_str`](PolyConfig::from_toml_str), reading `extends` bases and the sibling
    /// `poly.local.toml` through `source` instead of the filesystem.
    ///
    /// # Errors
    ///
    /// As [`from_toml_str`](PolyConfig::from_toml_str).
    pub fn from_toml_str_from(
        src: &str,
        base_dir: &Path,
        resolver: &dyn BaseConfigResolver,
        source: &dyn ConfigSource,
    ) -> anyhow::Result<PolyConfig> {
        let table: toml::Table = toml::from_str(src).context("parsing config from string")?;
        from_source(table, base_dir, "config string", resolver, source)
    }

    /// The fully-merged **effective config table** an in-memory config resolves to — the raw
    /// [`toml::Table`] [`from_table`](PolyConfig::from_table) deserializes.
    ///
    /// This is the in-memory counterpart of
    /// [`effective_file_table_with`](PolyConfig::effective_file_table_with): `extends` bases and
    /// a sibling [`LOCAL_OVERRIDE_NAME`] in `base_dir` are applied, merge directives are stripped,
    /// and `[discovery] exclude` is folded into `[hooks.builtin]`. Two configs with the same
    /// content and base directory therefore produce the same table, and therefore the same
    /// `ConfigFingerprint` hash (in `poly-core`), which is a digest of that table.
    ///
    /// # Errors
    ///
    /// When an `extends` base cannot be resolved or parsed, or a merge directive is malformed.
    pub fn effective_table_from_table(
        table: toml::Table,
        base_dir: &Path,
        resolver: &dyn BaseConfigResolver,
    ) -> anyhow::Result<toml::Table> {
        let mut table = resolved_table(table, base_dir, "config table", resolver, &FS_CONFIG_SOURCE)?;
        crate::normalize_effective_table(&mut table);
        Ok(table)
    }
}

impl PolyConfig {
    /// [`resolve_for_dir_with`](PolyConfig::resolve_for_dir_with), reading every config file of the
    /// cascade through `source` instead of the filesystem (ADR 0102).
    ///
    /// # Errors
    ///
    /// As [`resolve_for_dir_with`](PolyConfig::resolve_for_dir_with).
    pub fn resolve_for_dir_from(
        dir: &Path,
        resolver: &dyn BaseConfigResolver,
        source: &dyn ConfigSource,
    ) -> anyhow::Result<PolyConfig> {
        let Some((merged, nearest_dir, root_dir)) = crate::cascade_table(dir, resolver, source)? else {
            if crate::overrides::run_overrides().is_some() {
                return crate::finalize(toml::Table::new(), dir, dir);
            }
            let mut config = PolyConfig {
                typos_native: crate::resolve_typos_native(dir),
                oxfmt_native: crate::resolve_oxfmt_native(dir),
                oxlint_native: crate::resolve_oxlint_native(dir),
                ..PolyConfig::default()
            };
            config.rules.resolve_relative_to(dir);
            return Ok(config);
        };
        crate::finalize(merged, &nearest_dir, &root_dir)
    }
}

/// The shared entry point for both in-memory constructors: validate the merge directives, resolve
/// `extends` bases beneath the table, then layer the sibling local override on top — the same
/// stages [`read_config_table`](crate::read_config_table) runs for a file.
fn from_source(
    table: toml::Table,
    base_dir: &Path,
    label: &str,
    resolver: &dyn BaseConfigResolver,
    source: &dyn ConfigSource,
) -> anyhow::Result<PolyConfig> {
    let table = resolved_table(table, base_dir, label, resolver, source)?;
    // An in-memory config has no file to anchor a `--set`-supplied relative path at, so its base
    // directory is the one place relative paths mean anything.
    crate::finalize_with(table, base_dir, base_dir, Some(base_dir))
}

/// Validate a raw table and resolve everything that is read from `base_dir`: its `extends` bases
/// and its sibling [`LOCAL_OVERRIDE_NAME`]. Does not apply the `[cache]` / `--set` anchoring or
/// the typed deserialization of [`finalize`](crate::finalize).
fn resolved_table(
    table: toml::Table,
    base_dir: &Path,
    label: &str,
    resolver: &dyn BaseConfigResolver,
    source: &dyn ConfigSource,
) -> anyhow::Result<toml::Table> {
    crate::merge::validate_directives(&table).with_context(|| format!("parsing {label}"))?;
    let mut visited = Vec::new();
    let mut memo = BTreeMap::new();
    let table = merge_extends(table, base_dir, label, resolver, &mut visited, &mut memo, source)?;
    apply_local_override(table, base_dir, source)
}

/// Take `table`'s `extends` list and deep-merge every base beneath it, resolving each entry
/// against `declaring_dir` (the directory of the file that declared it, or the supplied base
/// directory for an in-memory config).
///
/// Shared by the file loader ([`build_extends_table`](crate::build_extends_table)) and the
/// in-memory constructors so both accept exactly the same `extends` vocabulary and cycle rules.
// poly: allow[too-many-parameters] each argument is a distinct input of the recursive merge
pub(crate) fn merge_extends(
    mut table: toml::Table,
    declaring_dir: &Path,
    declared_by: &str,
    resolver: &dyn BaseConfigResolver,
    visited: &mut Vec<PathBuf>,
    memo: &mut BTreeMap<PathBuf, toml::Table>,
    source: &dyn ConfigSource,
) -> anyhow::Result<toml::Table> {
    let sources = extends::take_extends(&mut table).with_context(|| format!("parsing `extends` in {declared_by}"))?;
    if sources.is_empty() {
        return Ok(table);
    }
    let mut merged = toml::Table::new();
    for entry in &sources {
        // A remote base would fetch over the network, which a sandboxed run must not do.
        if crate::sandbox::enabled() && entry.git.is_some() {
            bail!(
                "sandbox mode: refusing remote `extends` base {:?} of {declared_by}",
                entry.display_id()
            );
        }
        let base_path = resolver
            .resolve(entry, declaring_dir)
            .with_context(|| format!("resolving `extends` base {:?} of {declared_by}", entry.display_id()))?;
        if entry.path.is_some() && !crate::trust::admit_local_base(&base_path, declaring_dir) {
            continue;
        }
        let base_table = crate::resolve_config_with_extends(&base_path, resolver, visited, memo, source)?;
        merge_layer(&mut merged, base_table);
    }
    // The declaring config overrides its bases — adding to, not replacing, their `exclude` lists
    // (see [`crate::merge`]).
    merge_layer(&mut merged, table);
    Ok(merged)
}

/// Deep-merge the [`LOCAL_OVERRIDE_NAME`] file in `dir` over `table`, when it exists.
///
/// A machine-local override may not declare `extends`, because it is layered above a config that
/// has already resolved its own; rejecting the key here keeps that rule true for the in-memory
/// path exactly as for a file.
pub(crate) fn apply_local_override(
    mut table: toml::Table,
    dir: &Path,
    source: &dyn ConfigSource,
) -> anyhow::Result<toml::Table> {
    let override_path = dir.join(LOCAL_OVERRIDE_NAME);
    if !source.is_file(&override_path) {
        return Ok(table);
    }
    let mut override_table = crate::parse_config_file(&override_path, source)?;
    let local_extends = extends::take_extends(&mut override_table)
        .with_context(|| format!("parsing `extends` in {}", override_path.display()))?;
    if !local_extends.is_empty() {
        bail!(
            "{} must not declare `extends` (it is a machine-local override)",
            override_path.display()
        );
    }
    merge_layer(&mut table, override_table);
    Ok(table)
}
