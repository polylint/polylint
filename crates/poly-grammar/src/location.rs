//! Where tree-sitter grammars are cached and where they are fetched from.
//!
//! `tree-sitter-language-pack` keeps grammars in a platform cache directory of its own and fetches a manifest from
//! GitHub. [`prepare`] takes both over, once per process and before the pack's first lookup:
//!
//! - the cache is `POLY_GRAMMAR_CACHE`, else `grammars/` in poly's cache home (`POLY_CACHE_HOME`, else the per-user
//!   cache directory). It is created private and vetted like the component cache, and handed to the pack
//!   explicitly, so no grammar is written anywhere else;
//! - `POLY_GRAMMAR_MIRROR` points the pack's manifest fetch at a mirror (the origin of the upstream URL is replaced,
//!   its path kept). The manifest names the archives to download, so a mirror serves a manifest that names itself.
//!
//! Offline, the cache is still configured, so a pre-seeded cache serves a run, but the manifest URL is left alone:
//! nothing is fetched.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tree_sitter_language_pack::{Pack, PackConfig};

/// The pack's environment variable naming the manifest URL.
const MANIFEST_URL_ENV: &str = "TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL";
/// The pack's environment variable naming the base cache directory.
const CACHE_DIR_ENV: &str = "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR";
/// Where the pack publishes the manifest of a version: its release layout, which a mirror reproduces.
const UPSTREAM_MANIFEST: &str = "https://github.com/xberg-io/tree-sitter-language-pack/releases/download";
/// Subdirectory of poly's cache home holding the grammar cache.
const CACHE_SUBDIR: &str = "grammars";

/// Why the grammar location could not be set up. Permanent for the process.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("grammar cache unavailable: {0}")]
pub struct PrepareError(pub(crate) String);

static PACK: OnceLock<Result<Pack, PrepareError>> = OnceLock::new();

/// Configure the pack's cache directory and manifest URL from poly's settings. Idempotent: the first call does the
/// work and every later call returns its outcome.
///
/// Call it before any other thread reads the environment (the lint and format planning pass does): the cache is
/// configured through the pack's environment variables so `Pack::new()` (used by its query cache) and our explicit
/// pack agree, and a mirror is applied through its manifest-URL variable, the only way the pack accepts one.
///
/// # Errors
///
/// When the cache directory cannot be created, resolved or made private to the current user.
pub fn prepare() -> Result<(), PrepareError> {
    pack().map(|_| ())
}

/// The process-wide configured pack, built once from poly's settings.
pub(crate) fn pack() -> Result<&'static Pack, PrepareError> {
    PACK.get_or_init(apply).as_ref().map_err(Clone::clone)
}

fn apply() -> Result<Pack, PrepareError> {
    let fail = |error: anyhow::Error| PrepareError(format!("{error:#}"));
    let default_base = || poly_cache::cache_home().map(|home| home.join(CACHE_SUBDIR));
    let base = resolve_base(poly_config::network::grammar_cache_dir(), default_base).map_err(fail)?;
    let base = poly_cache::private_root::vet_private_root(&base, "grammar cache", "a cached grammar").map_err(fail)?;
    set_cache_dir(&base);
    let pack = Pack::with_config(PackConfig {
        cache_dir: Some(base),
        languages: None,
        groups: None,
    })
    .map_err(|error| PrepareError(error.to_string()))?;
    let mirror = (!poly_config::network::offline())
        .then(poly_config::network::grammar_mirror)
        .flatten();
    if let Some(mirror) = mirror {
        let libs = pack.cache_dir().map_err(|error| PrepareError(error.to_string()))?;
        let version = pack_version(Path::new(&libs))
            .ok_or_else(|| PrepareError(format!("cannot read the pack version from {libs}")))?;
        let url = manifest_url(version, &mirror);
        // The pack reads a cached manifest before it looks at the URL variable, so a manifest
        // fetched from a previous source would keep naming that source's archives. Key the
        // cached manifest to the URL that produced it and drop it when the mirror changes.
        let version_dir = Path::new(&libs)
            .parent()
            .ok_or_else(|| PrepareError(format!("cannot locate the pack cache above {libs}")))?;
        source_key_manifest(version_dir, &url)
            .map_err(|error| PrepareError(format!("cannot key the grammar manifest: {error}")))?;
        set_manifest_url(&url);
    }
    Ok(pack)
}

fn resolve_base(
    configured: Option<PathBuf>,
    default_base: impl FnOnce() -> anyhow::Result<PathBuf>,
) -> anyhow::Result<PathBuf> {
    configured.map_or_else(default_base, Ok)
}

/// The pack version in a libs directory `<base>/tree-sitter-language-pack/v<version>/libs`.
fn pack_version(libs_dir: &Path) -> Option<&str> {
    libs_dir.parent()?.file_name()?.to_str()?.strip_prefix('v')
}

/// The manifest URL of `version` on `mirror`.
fn manifest_url(version: &str, mirror: &str) -> String {
    poly_config::network::mirrored_url(&format!("{UPSTREAM_MANIFEST}/v{version}/parsers.json"), mirror)
}

/// Drop a cached manifest that was fetched from another source, and record `url` as this
/// cache's source. A manifest from the same source is kept.
fn source_key_manifest(version_dir: &Path, url: &str) -> std::io::Result<()> {
    let marker = version_dir.join("manifest.mirror");
    let previous = std::fs::read_to_string(&marker).ok();
    if previous.as_deref() != Some(url) {
        match std::fs::remove_file(version_dir.join("manifest.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // A cache that has never been used has no version directory yet; the marker is what
        // creates it, so the first mirrored run can record its source before the pack fetches.
        std::fs::create_dir_all(version_dir)?;
        std::fs::write(&marker, url)?;
    }
    Ok(())
}

#[allow(unsafe_code)]
fn set_manifest_url(url: &str) {
    // SAFETY: `prepare` runs once. The `poly` binary calls it in `cli::main` after parsing the
    // flags and before any worker pool exists; a library embedder must call `poly_grammar::prepare()`
    // before starting threads for the same reason. The pack reads this variable only when it
    // fetches the manifest.
    unsafe { std::env::set_var(MANIFEST_URL_ENV, url) };
}

#[allow(unsafe_code)]
fn set_cache_dir(base: &Path) {
    // SAFETY: see `set_manifest_url`: this runs once before any threads read the variable. Pointing
    // the pack's own default cache root at poly's base keeps any `Pack::new()` inside the pack (its
    // query cache) on poly's cache, and makes the sidecar anchor match our explicitly configured pack.
    unsafe { std::env::set_var(CACHE_DIR_ENV, base) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_cache_wins_over_the_cache_home_default() {
        let base = resolve_base(Some(PathBuf::from("/seeded")), || panic!("default is not consulted")).unwrap();
        assert_eq!(base, PathBuf::from("/seeded"));
        let base = resolve_base(None, || Ok(PathBuf::from("/home/poly/grammars"))).unwrap();
        assert_eq!(base, PathBuf::from("/home/poly/grammars"));
        assert!(resolve_base(None, || anyhow::bail!("no cache dir")).is_err());
    }

    #[test]
    fn the_pack_version_is_read_from_its_libs_directory() {
        assert_eq!(
            pack_version(Path::new("/c/tree-sitter-language-pack/v1.28.0/libs")),
            Some("1.28.0")
        );
        assert_eq!(pack_version(Path::new("/c/libs")), None);
    }

    #[test]
    fn a_changed_mirror_drops_the_manifest_it_did_not_fetch() {
        let dir = tempfile::tempdir().expect("dir");
        let manifest = dir.path().join("manifest.json");
        std::fs::write(&manifest, "{\"version\":\"1\"}").expect("manifest");

        source_key_manifest(dir.path(), "https://mirror/a").expect("first source");
        std::fs::write(&manifest, "{\"version\":\"1\"}").expect("manifest again");
        source_key_manifest(dir.path(), "https://mirror/a").expect("same source");
        assert!(manifest.exists(), "the same source keeps its manifest");

        source_key_manifest(dir.path(), "https://mirror/b").expect("new source");
        assert!(!manifest.exists(), "a different source drops the cached manifest");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("manifest.mirror")).expect("marker"),
            "https://mirror/b"
        );
    }

    #[test]
    fn the_mirrored_manifest_keeps_the_upstream_release_path() {
        assert_eq!(
            manifest_url("1.28.0", "https://mirror.corp/grammars"),
            "https://mirror.corp/grammars/xberg-io/tree-sitter-language-pack/releases/download/v1.28.0/parsers.json"
        );
    }
}
