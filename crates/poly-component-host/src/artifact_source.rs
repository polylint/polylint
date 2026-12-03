//! Where a component archive's bytes come from.
//!
//! [`ComponentHost::ensure`](crate::ComponentHost::ensure) installs a component that is not cached.
//! By default alef's `ComponentManager` downloads the lock's URL (rewritten by
//! `POLY_COMPONENT_MIRROR`). A host that holds archives somewhere else (a pre-seeded directory, an
//! object store, a transport with its own authentication) sets
//! [`HostOptions::artifact_source`](crate::HostOptions::artifact_source) to an [`ArtifactSource`].
//!
//! A source only supplies bytes. The host streams them into the verified install path, so the lock's
//! size and SHA-256, the signature and the manifest are checked after the stream is fully received
//! and before anything is installed; a source can neither widen nor bypass what is trusted.

use std::fmt::Debug;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::PathBuf;

use alef_component_runtime::{ComponentError, ComponentLockEntry};
use anyhow::Context;

/// What a source is asked for: one component archive, as the lock describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArtifactRequest {
    /// The component id (`identity.component` in the lock).
    pub component: String,
    /// The locked version.
    pub version: String,
    /// The lock's URL for the archive, before any `POLY_COMPONENT_MIRROR` rewrite.
    pub url: String,
    /// The lock's lowercase hex SHA-256 of the archive.
    pub sha256: String,
    /// The lock's archive size in bytes.
    pub size: u64,
}

impl ArtifactRequest {
    pub(crate) fn from_entry(entry: &ComponentLockEntry) -> Self {
        Self {
            component: entry.identity.component.clone(),
            version: entry.identity.version.clone(),
            url: entry.url.clone(),
            sha256: entry.sha256.clone(),
            size: entry.size,
        }
    }
}

/// Where an artifact's bytes come from. Integrity (size, SHA-256, signature) stays in the host.
///
/// A source is called only when the host is about to install: never under `offline`, never when
/// installs are forbidden, and never for a component that is already cached and intact. It is
/// called at most once per component per run, from the thread that runs
/// [`ensure`](crate::ComponentHost::ensure).
pub trait ArtifactSource: Debug + Send + Sync {
    /// Open the archive for `request`.
    ///
    /// # Errors
    ///
    /// When the bytes are unavailable. Return a [`ComponentError::Offline`] (wrapped in the
    /// error) to have the component reported as not installed because the source is offline.
    fn fetch(&self, request: &ArtifactRequest) -> anyhow::Result<Box<dyn Read + Send>>;
}

/// Serves archives from a directory, by the file name the lock's URL ends in.
///
/// `https://example.com/releases/demo-1.2.3.tar.gz` is read from `<dir>/demo-1.2.3.tar.gz`. A query
/// string or fragment on the URL is ignored. Nothing else in the URL is used.
#[derive(Debug, Clone)]
pub struct DirSource {
    dir: PathBuf,
}

impl DirSource {
    /// A source over `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory archives are read from.
    #[must_use]
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

/// The file name a URL ends in, or `None` when it has none or one that could leave the directory.
fn archive_name(url: &str) -> Option<&str> {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let name = url[..end].rsplit('/').next()?;
    let safe = !name.is_empty() && name != "." && name != ".." && !name.contains(['\\', '\0']) && !name.contains(':');
    safe.then_some(name)
}

impl ArtifactSource for DirSource {
    fn fetch(&self, request: &ArtifactRequest) -> anyhow::Result<Box<dyn Read + Send>> {
        let name = archive_name(&request.url).with_context(|| {
            format!(
                "the lock URL `{}` of component `{}` names no archive file",
                request.url, request.component
            )
        })?;
        let path = self.dir.join(name);
        let file = File::open(&path).with_context(|| {
            format!(
                "no archive for component `{}` {} at {}",
                request.component,
                request.version,
                path.display()
            )
        })?;
        Ok(Box::new(BufReader::new(file)))
    }
}

/// A source that never fetches: every request fails as offline. Use it to make a host refuse every
/// install while leaving the offline switch alone.
#[derive(Debug, Clone, Copy, Default)]
pub struct OfflineSource;

impl ArtifactSource for OfflineSource {
    fn fetch(&self, request: &ArtifactRequest) -> anyhow::Result<Box<dyn Read + Send>> {
        Err(ComponentError::Offline {
            component: request.component.clone(),
            url: request.url.clone(),
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_name_takes_the_last_segment_without_query_or_fragment() {
        let cases = [
            ("https://example.com/r/demo-1.tar.gz", Some("demo-1.tar.gz")),
            (
                "https://example.com/r/demo-1.tar.gz?sig=x/y#frag",
                Some("demo-1.tar.gz"),
            ),
            ("file:///tmp/c/demo.tar.gz", Some("demo.tar.gz")),
            ("demo.tar.gz", Some("demo.tar.gz")),
            ("https://example.com/r/", None),
            ("https://example.com/r/..", None),
            ("https://example.com/r/.", None),
            ("", None),
            ("https://example.com/r/..\\x.tar.gz", None),
            ("C:", None),
        ];
        for (url, expected) in cases {
            assert_eq!(archive_name(url), expected, "{url}");
        }
    }

    fn request(url: &str) -> ArtifactRequest {
        ArtifactRequest {
            component: "demo".into(),
            version: "1.0.0".into(),
            url: url.into(),
            sha256: "ab".repeat(32),
            size: 3,
        }
    }

    #[test]
    fn dir_source_reads_the_named_archive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("demo.tar.gz"), b"abc").unwrap();
        let mut bytes = Vec::new();
        DirSource::new(dir.path())
            .fetch(&request("https://example.invalid/x/demo.tar.gz?token=1"))
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn dir_source_reports_a_missing_archive_and_an_unusable_url() {
        let dir = tempfile::tempdir().unwrap();
        let source = DirSource::new(dir.path());
        let missing = source
            .fetch(&request("https://example.invalid/demo.tar.gz"))
            .err()
            .unwrap();
        assert!(
            format!("{missing:#}").contains("no archive for component `demo` 1.0.0"),
            "{missing:#}"
        );
        let unusable = source.fetch(&request("https://example.invalid/")).err().unwrap();
        assert!(
            format!("{unusable:#}").contains("names no archive file"),
            "{unusable:#}"
        );
    }

    #[test]
    fn offline_source_fails_as_offline() {
        let error = OfflineSource
            .fetch(&request("https://example.invalid/demo.tar.gz"))
            .err()
            .unwrap();
        assert!(matches!(
            error.downcast_ref::<ComponentError>(),
            Some(ComponentError::Offline { component, .. }) if component == "demo"
        ));
    }
}
