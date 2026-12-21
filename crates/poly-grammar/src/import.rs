//! Installing a grammar archive from disk, for hosts that cannot reach the pack's release
//! server (ADR 0098).
//!
//! The archive is the one the pack publishes for the host's platform
//! (`parsers-<platform>.tar.zst`). It is installed only when its SHA-256 is the digest this
//! release embeds, so a tampered or foreign archive never reaches the cache.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::gate::{GateError, Layout};
use crate::trust::{GrammarDigests, Marker, Standing, TrustError, platform_key};

/// What an import installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The platform key of the archive.
    pub platform: String,
    /// How many grammar libraries were installed.
    pub libraries: usize,
}

/// Why an archive was not installed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// The archive is not the one this release embeds for the host.
    #[error("{0}")]
    Untrusted(#[from] TrustError),
    /// The archive could not be read as a zstd-compressed tar.
    #[error("the archive is not a readable .tar.zst: {0}")]
    Archive(String),
    /// The archive holds no grammar libraries.
    #[error("the archive holds no grammar libraries")]
    Empty,
    /// The cache could not be written.
    #[error("cannot write the grammar cache: {0}")]
    Cache(String),
}

/// Whether `bytes` is the archive this release embeds for the host's platform. Cheap enough to
/// ask before choosing which installer an archive belongs to.
#[must_use]
pub fn is_locked_archive(bytes: &[u8]) -> bool {
    GrammarDigests::embedded().is_ok_and(|digests| digests.verify_archive(&platform_key(), &sha256_hex(bytes)).is_ok())
}

/// Install the archive in `bytes` into the pack's cache.
///
/// # Errors
///
/// When the archive's digest is not the embedded one, it cannot be read, or the cache cannot be
/// written. Nothing is installed in the first case.
pub fn import_archive(bytes: &[u8]) -> Result<Imported, ImportError> {
    let layout = Layout::locate().map_err(|error| match error {
        GateError::Untrusted(reason) | GateError::Unavailable(reason) => ImportError::Cache(reason),
    })?;
    import_into(&layout, GrammarDigests::embedded()?, &platform_key(), bytes)
}

/// [`import_archive`] over an explicit cache, digests and platform.
pub(crate) fn import_into(
    layout: &Layout,
    digests: &GrammarDigests,
    platform: &str,
    bytes: &[u8],
) -> Result<Imported, ImportError> {
    let sha256 = sha256_hex(bytes);
    digests.verify_archive(platform, &sha256)?;

    create_private_dir(&layout.libs).map_err(cache_error)?;
    let libraries = extract_libraries(bytes, &layout.libs)?;
    if libraries == 0 {
        return Err(ImportError::Empty);
    }
    let marker = serde_json::to_string(&Marker {
        platform: platform.to_owned(),
        sha256,
    })
    .map_err(|error| ImportError::Cache(error.to_string()))?;
    write_atomic(&layout.marker(), marker.as_bytes()).map_err(cache_error)?;
    drop_refused_manifest(layout, digests, platform);
    Ok(Imported {
        platform: platform.to_owned(),
        libraries,
    })
}

/// A cached manifest that disagrees with the release would outvote the marker just written, so it goes.
fn drop_refused_manifest(layout: &Layout, digests: &GrammarDigests, platform: &str) {
    let Ok(text) = fs::read_to_string(layout.manifest()) else {
        return;
    };
    if matches!(digests.standing(platform, Some(&text), None), Standing::Untrusted(_)) {
        let _ = fs::remove_file(layout.manifest());
    }
}

/// Write the grammar libraries of the archive into `libs`, returning how many.
fn extract_libraries(bytes: &[u8], libs: &Path) -> Result<usize, ImportError> {
    let decoder = zstd::Decoder::new(bytes).map_err(|error| ImportError::Archive(error.to_string()))?;
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| ImportError::Archive(error.to_string()))?;
    let mut installed = 0;
    for entry in entries {
        let mut entry = entry.map_err(|error| ImportError::Archive(error.to_string()))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let Some(name) = entry
            .path()
            .ok()
            .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
            .filter(|name| is_grammar_library(name))
        else {
            continue;
        };
        let mut content = Vec::new();
        entry
            .read_to_end(&mut content)
            .map_err(|error| ImportError::Archive(error.to_string()))?;
        write_atomic(&libs.join(&name), &content).map_err(cache_error)?;
        write_atomic(
            &libs.join(format!("{name}.sha256")),
            format!("{}\n", sha256_hex(&content)).as_bytes(),
        )
        .map_err(cache_error)?;
        installed += 1;
    }
    Ok(installed)
}

/// `lib?tree_sitter_<name>.<so|dylib|dll>`, the file names the pack loads.
fn is_grammar_library(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(extension, "so" | "dylib" | "dll") && stem.trim_start_matches("lib").starts_with("tree_sitter_")
}

fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    let file_name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let staging = path.with_file_name(format!(".{file_name}.poly-import"));
    fs::write(&staging, content)?;
    fs::rename(&staging, path)
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn cache_error(error: io::Error) -> ImportError {
    ImportError::Cache(error.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            use std::fmt::Write;
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
mod tests;
