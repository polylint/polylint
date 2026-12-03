//! The grammar digests a release embeds, and the decisions made against them (ADR 0098).
//!
//! `tree-sitter-language-pack` ships its grammars as one archive per platform and learns that
//! archive's SHA-256 from a manifest it downloads at run time, so the digest and the archive
//! come from the same server. A release therefore carries the digest of each platform's archive
//! for the pack version it was built with (`grammar-digests.json`, written by
//! `mise run grammars:digests`). Everything here is pure: reading the cache and the network is
//! [`crate::gate`]'s job.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// The digests this build was released with.
const EMBEDDED: &str = include_str!("../grammar-digests.json");

/// The only layout of `grammar-digests.json` this build reads.
const SCHEMA_VERSION: u32 = 1;

/// Why a grammar archive or manifest is not trusted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    /// The embedded digests cannot be read: a build defect, never a runtime condition.
    #[error("the grammar digests embedded in this build are unreadable: {0}")]
    Unreadable(String),
    /// The release carries no digest for the platform it runs on.
    #[error("this release embeds no grammar digest for platform '{0}'")]
    NoPlatform(String),
    /// The manifest was published for another version of the pack.
    #[error(
        "the grammar manifest is for tree-sitter-language-pack {actual}, this release embeds digests for {expected}"
    )]
    WrongVersion {
        /// The version the digests were taken from.
        expected: String,
        /// The version the manifest names.
        actual: String,
    },
    /// The manifest offers no archive for the platform.
    #[error("the grammar manifest lists no archive for platform '{0}'")]
    NotListed(String),
    /// The archive or the manifest's digest for it is not the embedded one.
    #[error("the grammar archive for {platform} has sha256 {actual}, but this release embeds {expected}")]
    Mismatch {
        /// The platform key.
        platform: String,
        /// The embedded digest.
        expected: String,
        /// The digest found.
        actual: String,
    },
    /// The cached manifest is not valid JSON of the pack's layout.
    #[error("the cached grammar manifest is unreadable: {0}")]
    BadManifest(String),
}

/// One platform's archive: its digest and size.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Bundle {
    /// Lower-case hex SHA-256 of the archive.
    pub sha256: String,
    /// The archive's size in bytes.
    pub size: u64,
}

/// The archive digests of one pack version, by platform key.
#[derive(Debug, Clone, Deserialize)]
pub struct GrammarDigests {
    schema_version: u32,
    /// The `tree-sitter-language-pack` version the digests belong to.
    pub pack_version: String,
    /// Per-platform archives.
    pub platforms: BTreeMap<String, Bundle>,
}

impl GrammarDigests {
    /// Parse a digests document.
    ///
    /// # Errors
    ///
    /// When the JSON is malformed or its schema version is not the one this build reads.
    pub fn parse(json: &str) -> Result<Self, TrustError> {
        let digests: Self = serde_json::from_str(json).map_err(|error| TrustError::Unreadable(error.to_string()))?;
        if digests.schema_version != SCHEMA_VERSION {
            return Err(TrustError::Unreadable(format!(
                "schema_version {} is not {SCHEMA_VERSION}",
                digests.schema_version
            )));
        }
        Ok(digests)
    }

    /// The digests embedded in this build.
    ///
    /// # Errors
    ///
    /// When they are unreadable, which a test of the embedded file rules out.
    pub fn embedded() -> Result<&'static Self, TrustError> {
        static DIGESTS: OnceLock<Result<GrammarDigests, TrustError>> = OnceLock::new();
        DIGESTS
            .get_or_init(|| Self::parse(EMBEDDED))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The archive embedded for `platform`.
    ///
    /// # Errors
    ///
    /// When the release carries none for it.
    pub fn bundle(&self, platform: &str) -> Result<&Bundle, TrustError> {
        self.platforms
            .get(platform)
            .ok_or_else(|| TrustError::NoPlatform(platform.to_owned()))
    }

    /// Whether `sha256` is the embedded digest of `platform`'s archive.
    ///
    /// # Errors
    ///
    /// [`TrustError::NoPlatform`] without a digest for it, [`TrustError::Mismatch`] for another one.
    pub fn verify_archive(&self, platform: &str, sha256: &str) -> Result<(), TrustError> {
        let expected = &self.bundle(platform)?.sha256;
        if expected.eq_ignore_ascii_case(sha256) {
            return Ok(());
        }
        Err(TrustError::Mismatch {
            platform: platform.to_owned(),
            expected: expected.clone(),
            actual: sha256.to_owned(),
        })
    }

    /// Whether `manifest` offers, for `platform`, the archive this release embeds.
    ///
    /// # Errors
    ///
    /// When the manifest is for another pack version, lists no archive for the platform, or lists
    /// another digest for it.
    pub fn verify_manifest(&self, platform: &str, manifest: &ManifestView) -> Result<(), TrustError> {
        if manifest.version != self.pack_version {
            return Err(TrustError::WrongVersion {
                expected: self.pack_version.clone(),
                actual: manifest.version.clone(),
            });
        }
        let listed = manifest
            .archives
            .get(platform)
            .ok_or_else(|| TrustError::NotListed(platform.to_owned()))?;
        self.verify_archive(platform, listed)
    }
}

/// The part of the pack's `manifest.json` trust depends on: its version and each platform's digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestView {
    /// The pack version the manifest was published for.
    pub version: String,
    /// Archive digest by platform key.
    pub archives: HashMap<String, String>,
}

impl ManifestView {
    /// Read the pack's manifest document.
    ///
    /// # Errors
    ///
    /// [`TrustError::BadManifest`] when it does not have the pack's layout.
    pub fn parse(json: &str) -> Result<Self, TrustError> {
        #[derive(Deserialize)]
        struct Raw {
            version: String,
            platforms: HashMap<String, RawArchive>,
        }
        #[derive(Deserialize)]
        struct RawArchive {
            sha256: String,
        }
        let raw: Raw = serde_json::from_str(json).map_err(|error| TrustError::BadManifest(error.to_string()))?;
        Ok(Self {
            version: raw.version,
            archives: raw.platforms.into_iter().map(|(key, a)| (key, a.sha256)).collect(),
        })
    }
}

/// What poly records after it installed an archive it verified itself, for a cache that has no
/// manifest (an air-gapped host that ran `poly components import`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// The platform key of the imported archive.
    pub platform: String,
    /// Its SHA-256.
    pub sha256: String,
}

/// How a cache stands against the embedded digests, from what is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// What is recorded in the cache matches the release.
    Trusted,
    /// What is recorded in the cache does not match the release.
    Untrusted(TrustError),
    /// Nothing is recorded: the manifest has to be fetched and checked.
    Unrecorded,
}

impl GrammarDigests {
    /// Judge a cache by its cached `manifest` text and its import `marker` text, in that order.
    /// A manifest that is present decides; the marker only counts when there is none.
    #[must_use]
    pub fn standing(&self, platform: &str, manifest: Option<&str>, marker: Option<&str>) -> Standing {
        if let Some(text) = manifest {
            return match ManifestView::parse(text).and_then(|view| self.verify_manifest(platform, &view)) {
                Ok(()) => Standing::Trusted,
                Err(error) => Standing::Untrusted(error),
            };
        }
        let Some(text) = marker else {
            return Standing::Unrecorded;
        };
        match serde_json::from_str::<Marker>(text) {
            Ok(marker) if marker.platform == platform => match self.verify_archive(platform, &marker.sha256) {
                Ok(()) => Standing::Trusted,
                Err(error) => Standing::Untrusted(error),
            },
            Ok(marker) => Standing::Untrusted(TrustError::Mismatch {
                platform: platform.to_owned(),
                expected: format!("an archive for {platform}"),
                actual: format!("an archive for {}", marker.platform),
            }),
            Err(error) => Standing::Untrusted(TrustError::BadManifest(format!("the import marker: {error}"))),
        }
    }
}

/// The key the pack files this host's archive under (`macos-arm64`, `linux-x86_64`, ...).
#[must_use]
pub fn platform_key() -> String {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        if cfg!(target_os = "macos") { "arm64" } else { "aarch64" }
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        std::env::consts::ARCH
    };
    format!("{os}-{arch}")
}

#[cfg(test)]
mod tests;
