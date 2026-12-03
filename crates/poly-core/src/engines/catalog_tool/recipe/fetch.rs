//! Planning and fetching the locked releases of recipe tools without running them.
//!
//! `poly fetch` asks for the artifact a `poly.lock` entry names on a platform, where it
//! lands in the tool cache, and to put it there; the digest check, origin check and stamp
//! are the ones a lazy first run applies.

use std::path::PathBuf;

use anyhow::Context;
use poly_catalog::{Asset, Catalog, Release, ReleaseKind, Source, Tool};
use poly_config::tool_lock::LockedTool;

use super::{install, launch, origin};

/// One locked tool release for one platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolArtifact {
    /// Catalog name.
    pub name: String,
    /// Locked release version.
    pub version: String,
    /// The catalog platform key the asset serves (`linux-x86_64`, or `any`).
    pub platform: String,
    /// Download URL.
    pub url: String,
    /// Lower-case hex SHA-256 of the download.
    pub sha256: String,
    /// Where the installed tool lands in the tool cache.
    pub dest: PathBuf,
    asset: Asset,
    kind: ReleaseKind,
}

impl ToolArtifact {
    /// Whether the release is already installed and verified.
    #[must_use]
    pub fn is_installed(&self) -> bool {
        install::is_installed(&self.dest, &self.asset)
    }

    /// Download and verify the release into the tool cache unless it is installed. Never
    /// reaches the network under `--offline`.
    ///
    /// # Errors
    ///
    /// On a network failure, a digest mismatch, an unwritable cache or offline mode with the
    /// release missing.
    pub fn install(&self) -> anyhow::Result<()> {
        install::ensure(&self.dest, &self.asset, self.kind)
            .with_context(|| format!("installing {} {}", self.name, self.version))
    }
}

/// The release `locked` pins for `platform`, with the asset that serves it.
///
/// The lock is repository content a pull request can change alone, so its URL is
/// accepted only on an origin the catalog names for this tool.
pub(super) fn pin_locked(
    tool: &Tool,
    locked: &LockedTool,
    platform: &str,
    kind: ReleaseKind,
    source: Option<&Source>,
    seeds: Option<&std::collections::BTreeMap<String, Release>>,
) -> Result<launch::Pinned, String> {
    let Some(asset) = locked.asset(platform) else {
        return Err(format!(
            "poly.lock pins tool `{}` {} but has no download for {platform}; run `poly lock` on a supported \
             platform, or install it yourself and set `bin`",
            tool.name, locked.version
        ));
    };
    origin::check_locked_url(&tool.name, &asset.url, &locked.version, source, seeds)?;
    Ok(launch::Pinned {
        version: locked.version.clone(),
        asset: Asset {
            url: asset.url.clone(),
            sha256: asset.sha256.clone(),
            member: asset.member.clone(),
        },
        kind,
    })
}

/// The artifact `locked` pins on the target triple `triple`, or the host when `None`.
///
/// Reads the catalog and the lock only; nothing is resolved over the network.
///
/// # Errors
///
/// When the tool is not in the catalog or has no recipe to download from, the lock has no asset
/// for the platform, the lock's URL is not on an origin the catalog names, or the triple names
/// no known platform.
pub fn plan_locked_tool(locked: &LockedTool, triple: Option<&str>) -> Result<ToolArtifact, String> {
    let platform = match triple {
        Some(triple) => install::platform_of_triple(triple)
            .ok_or_else(|| format!("no tool platform is known for the target `{triple}`"))?,
        None => install::platform(),
    };
    let tool = Catalog::get()
        .tool(&locked.name)
        .ok_or_else(|| format!("`{}` is not in the tool catalog", locked.name))?;
    let recipe = tool
        .recipe
        .as_ref()
        .ok_or_else(|| format!("catalog tool `{}` has no recipe to download from", locked.name))?;
    let release = recipe.install.as_ref();
    let source = release.and_then(|install| install.source.as_ref());
    let kind = if recipe.main_class.is_some() {
        ReleaseKind::Dist
    } else if recipe.java {
        ReleaseKind::Jar
    } else {
        ReleaseKind::Binary
    };
    let pin = pin_locked(
        tool,
        locked,
        &platform,
        source.map_or(kind, |source| source.kind),
        source,
        release.map(|install| &install.releases),
    )?;
    let dest = install::destination(&tool.name, &pin.version, &pin.asset, pin.kind)
        .map_err(|error| format!("locating poly's tool cache failed: {error:#}"))?;
    let served = locked.asset(&platform).map_or(platform, |asset| asset.platform.clone());
    Ok(ToolArtifact {
        name: tool.name.clone(),
        version: pin.version,
        platform: served,
        url: pin.asset.url.clone(),
        sha256: pin.asset.sha256.clone(),
        dest,
        asset: pin.asset,
        kind: pin.kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triples_map_to_catalog_platforms() {
        for (triple, expected) in [
            ("x86_64-unknown-linux-gnu", Some("linux-x86_64")),
            ("aarch64-unknown-linux-musl", Some("linux-aarch64")),
            ("aarch64-apple-darwin", Some("darwin-aarch64")),
            ("x86_64-pc-windows-msvc", Some("windows-x86_64")),
            ("wasm32-unknown-unknown", None),
            ("", None),
        ] {
            assert_eq!(install::platform_of_triple(triple).as_deref(), expected, "{triple}");
        }
    }

    #[test]
    fn an_unknown_target_is_refused_before_the_catalog_is_read() {
        let locked = LockedTool {
            name: "tflint".into(),
            version: "0.1.0".into(),
            assets: Vec::new(),
        };
        let error = plan_locked_tool(&locked, Some("wasm32-unknown-unknown")).unwrap_err();
        assert!(error.contains("wasm32-unknown-unknown"), "{error}");
    }

    #[test]
    fn a_tool_outside_the_catalog_is_refused() {
        let locked = LockedTool {
            name: "no-such-tool".into(),
            version: "1.0.0".into(),
            assets: Vec::new(),
        };
        let error = plan_locked_tool(&locked, None).unwrap_err();
        assert!(error.contains("not in the tool catalog"), "{error}");
    }
}
