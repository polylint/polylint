//! The check that stands between the pack's download cache and a grammar load (ADR 0098).
//!
//! A grammar is a native library loaded into the process, so nothing is fetched into or loaded
//! from the pack's cache until what the cache records about its archive is the archive this
//! release embeds the digest of. The pack verifies the archive against its manifest; this checks
//! the manifest against the release, which closes the loop.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tree_sitter_language_pack::DownloadManager;

use crate::trust::{GrammarDigests, ManifestView, Standing, platform_key};

/// Why the cache cannot be used for a grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GateError {
    /// What the cache records is not what the release embeds, or nothing verifiable is recorded
    /// and a download is not allowed. Permanent for the process.
    Untrusted(String),
    /// The manifest could not be fetched or the cache could not be located. Retried later.
    Unavailable(String),
}

/// Where the pack keeps its cache: `<version dir>/libs` holds the libraries, beside
/// `manifest.json` and `bundles/`.
pub(crate) struct Layout {
    pub(crate) libs: PathBuf,
}

impl Layout {
    /// The pack's effective cache, which honours a configured cache directory.
    pub(crate) fn locate() -> Result<Self, GateError> {
        let pack = crate::location::pack()
            .map_err(|error| GateError::Unavailable(format!("the grammar cache is unavailable: {error}")))?;
        pack.cache_dir()
            .map(|libs| Self {
                libs: PathBuf::from(libs),
            })
            .map_err(|error| GateError::Unavailable(format!("the grammar cache directory is unavailable: {error}")))
    }

    pub(crate) fn version_dir(&self) -> &Path {
        self.libs.parent().unwrap_or(&self.libs)
    }

    pub(crate) fn manifest(&self) -> PathBuf {
        self.version_dir().join("manifest.json")
    }

    pub(crate) fn marker(&self) -> PathBuf {
        self.version_dir().join("poly-verified.json")
    }
}

static TRUSTED: OnceLock<()> = OnceLock::new();

/// Require that the pack's cache holds, or will fetch, only the archive this release embeds.
///
/// `online` allows fetching the manifest when the cache records none. Settles for the process
/// once it passes.
pub(crate) fn ensure_trusted(online: bool) -> Result<(), GateError> {
    if TRUSTED.get().is_some() {
        return Ok(());
    }
    check(&Layout::locate()?, online, fetch_manifest)?;
    let _ = TRUSTED.set(());
    Ok(())
}

/// The gate over `layout`; `fetch` obtains the pack's manifest when the cache records none.
pub(crate) fn check(
    layout: &Layout,
    online: bool,
    fetch: impl FnOnce(&Layout, &GrammarDigests) -> Result<ManifestView, String>,
) -> Result<(), GateError> {
    let digests = GrammarDigests::embedded().map_err(|error| GateError::Untrusted(error.to_string()))?;
    let platform = platform_key();
    let manifest = fs::read_to_string(layout.manifest()).ok();
    let marker = fs::read_to_string(layout.marker()).ok();
    match digests.standing(&platform, manifest.as_deref(), marker.as_deref()) {
        Standing::Trusted => Ok(()),
        Standing::Untrusted(error) => Err(GateError::Untrusted(format!(
            "{error} (cached manifest: {})",
            layout.manifest().display()
        ))),
        Standing::Unrecorded if !online => Err(GateError::Untrusted(
            "the grammar cache records no archive digest to check, and poly is offline; run \
             `poly components sync` online once, or `poly components import` a grammar archive"
                .to_owned(),
        )),
        Standing::Unrecorded => {
            let view = fetch(layout, digests).map_err(GateError::Unavailable)?;
            digests.verify_manifest(&platform, &view).map_err(|error| {
                // The pack caches a manifest it fetches; one that failed must not outlive the check.
                let _ = fs::remove_file(layout.manifest());
                GateError::Untrusted(error.to_string())
            })
        }
    }
}

/// The pack's own manifest fetch, which caches the manifest on success.
fn fetch_manifest(layout: &Layout, digests: &GrammarDigests) -> Result<ManifestView, String> {
    let manager = DownloadManager::with_cache_dir(&digests.pack_version, layout.libs.clone());
    let manifest = manager.fetch_manifest().map_err(|error| error.to_string())?;
    let archives: HashMap<String, String> = manifest
        .platforms
        .iter()
        .map(|(platform, bundle)| (platform.clone(), bundle.sha256.clone()))
        .collect();
    Ok(ManifestView {
        version: manifest.version.clone(),
        archives,
    })
}

#[cfg(test)]
mod tests;
