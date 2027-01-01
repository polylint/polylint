//! Provisioning: downloading a pinned, checksummed release of a tool into poly's
//! cache.
//!
//! Only ever reached when the config sets `install = "auto"`; poly does not
//! fetch executables on its own initiative. Which release and digest to install
//! is decided by [`super::resolve`], the lock, or the config's own `url`.
//! The download is verified against a SHA-256 digest before it is made
//! executable and renamed into place, so a truncated or substituted file is never
//! left where a later run would trust it. An asset that names a `member` is a
//! `.tar.gz` / `.tgz` / `.zip`: the digest covers the archive as downloaded, and
//! only that member is installed.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use poly_catalog::{Asset, Release, ReleaseKind};
use tempfile::NamedTempFile;

use super::archive::{self, Format};
use super::net::Http;
use super::resolve::FileLock;

/// Platform key of the running host in the catalog's asset tables.
pub(super) fn platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

/// The catalog's platform key for a Rust target triple (`aarch64-apple-darwin` is `darwin-aarch64`), or
/// `None` for an operating system the catalog has no key for.
pub(super) fn platform_of_triple(triple: &str) -> Option<String> {
    let arch = triple.split('-').next().filter(|arch| !arch.is_empty())?;
    let os = ["darwin", "linux", "windows"]
        .into_iter()
        .find(|os| triple.split('-').skip(1).any(|part| part == *os))?;
    Some(format!("{os}-{arch}"))
}

/// The asset of `release` for this host, falling back to the platform-neutral
/// `any` entry.
pub(super) fn asset_for(release: &Release) -> Option<&Asset> {
    release.assets.get(&platform()).or_else(|| release.assets.get("any"))
}

/// The directory under a version's directory that a [`ReleaseKind::Dist`] archive is extracted into.
const DIST_DIR: &str = "dist";

/// Where a release of `tool` is stored: `<cache>/tools/<tool>/<version>/<file>`,
/// where `<file>` is the archive member's name, or the download's own name. A
/// [`ReleaseKind::Dist`] release keeps the archive's own layout, so the member
/// is at `<cache>/tools/<tool>/<version>/dist/<member>`.
pub(super) fn destination(tool: &str, version: &str, asset: &Asset, kind: ReleaseKind) -> Result<PathBuf> {
    if !super::resolve::valid_version(version) {
        bail!("`{version}` is not a version");
    }
    if kind == ReleaseKind::Dist {
        let member = asset
            .member
            .as_deref()
            .with_context(|| format!("{} is a distribution archive and needs a `member` to launch", asset.url))?;
        let member = archive::member_path(member)?;
        return Ok(poly_cache::cache_home()?
            .join("tools")
            .join(tool)
            .join(version)
            .join(DIST_DIR)
            .join(member));
    }
    let named = match &asset.member {
        Some(member) => Path::new(member).file_name().and_then(|name| name.to_str()),
        None => asset.url.rsplit('/').next(),
    };
    let file = named
        .filter(|name| !matches!(*name, "" | "." | ".."))
        .with_context(|| format!("{} does not name a file to install", asset.url))?;
    Ok(poly_cache::cache_home()?
        .join("tools")
        .join(tool)
        .join(version)
        .join(file))
}

/// Whether `path` is a complete, verified install of `asset`.
///
/// A stamp beside the file records the digest the download was verified against
/// together with the file's size and mtime, so later runs compare a short stamp
/// instead of hashing 90 MB, yet a file swapped after verification no longer
/// matches it. The directory must also be private to the current user: anyone who
/// can write there could replace the binary and its stamp together.
pub(super) fn is_installed(path: &Path, asset: &Asset) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file()
        && path.parent().is_some_and(dir_is_private)
        && std::fs::read_to_string(stamp(path)).is_ok_and(|text| text == stamp_text(&asset.sha256, &meta))
}

fn stamp(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".sha256");
    PathBuf::from(name)
}

fn stamp_text(sha256: &str, meta: &std::fs::Metadata) -> String {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("sha256={sha256}\nsize={}\nmtime_ns={mtime_ns}\n", meta.len())
}

fn record_stamp(path: &Path, sha256: &str) -> Result<()> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    std::fs::write(stamp(path), stamp_text(sha256, &meta)).context("recording the install digest")
}

/// Whether `directory` is owned by the current user and writable by nobody else.
#[cfg(unix)]
fn dir_is_private(directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(directory)
        .is_ok_and(|meta| meta.is_dir() && meta.uid() == current_uid() && meta.mode() & 0o022 == 0)
}

// Windows has no mode bits to check here, so trust in an install rests on the stamp's size, mtime and
// digest alone.
#[cfg(not(unix))]
fn dir_is_private(_directory: &Path) -> bool {
    true
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Create `directory` (mode 0700 where new) and make sure only the current user
/// can write to it. Returns whether an existing directory had to be tightened,
/// in which case nothing already inside it can be trusted.
///
/// # Errors
///
/// Returns `Err` when the directory cannot be created, is a symlink, or belongs
/// to another user.
#[cfg(unix)]
fn secure_dir(directory: &Path) -> Result<bool> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("creating {}", directory.display()))?;
    let meta = std::fs::symlink_metadata(directory).with_context(|| format!("reading {}", directory.display()))?;
    if !meta.is_dir() || meta.uid() != current_uid() {
        bail!(
            "{} is not a directory owned by the current user; refusing to install a tool into it",
            directory.display()
        );
    }
    if meta.mode() & 0o022 == 0 {
        return Ok(false);
    }
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restricting {}", directory.display()))?;
    Ok(true)
}

#[cfg(not(unix))]
fn secure_dir(directory: &Path) -> Result<bool> {
    std::fs::create_dir_all(directory).with_context(|| format!("creating {}", directory.display()))?;
    Ok(false)
}

/// Download `asset` to `path` unless it is already installed, verifying the
/// digest. Returns the installed path.
///
/// Parallel poly processes installing the same file serialize on a lock beside
/// it, so the second finds the first's result instead of downloading again.
///
/// # Errors
///
/// Returns `Err` on a network failure, a digest mismatch, or an unwritable
/// cache directory.
pub(super) fn ensure(path: &Path, asset: &Asset, kind: ReleaseKind) -> Result<()> {
    ensure_when(poly_config::network::offline(), path, asset, kind)
}

/// [`ensure`] with the offline decision passed in, so it can be tested without
/// flipping the process-wide switch.
fn ensure_when(offline: bool, path: &Path, asset: &Asset, kind: ReleaseKind) -> Result<()> {
    ensure_with(&Http::production(), offline, path, asset, kind)
}

/// Accept an existing file whose content is exactly the pinned digest but whose stamp is missing,
/// in an older format, or whose directory is group- or world-writable.
///
/// The digest is the trust root, so a file that hashes to it is the right one whatever its stamp
/// says: the directory is tightened first, the file hashed once, and the stamp rewritten in the
/// current format. Nothing is downloaded; a different hash, or a directory owned by someone else,
/// leaves the install to the normal path.
///
/// It holds the install lock: a file another process has just put in place has no stamp yet, and a
/// stamp rewritten outside the lock reads as truncated to the process that holds it, which would
/// then download the tool again.
fn adopt_existing(path: &Path, asset: &Asset, kind: ReleaseKind) -> bool {
    let Some(directory) = path.parent() else {
        return false;
    };
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) || !owned_dir(directory) {
        return false;
    }
    let was_private = dir_is_private(directory);
    #[cfg(unix)]
    if !was_private {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).is_err() {
            return false;
        }
    }
    let Ok(_held) = version_dir(path, asset, kind).and_then(|directory| lock_install(&directory)) else {
        return false;
    };
    // The process that held the lock may have finished this install. Its stamp vouches for the file,
    // whose own digest is not the pinned one when it came out of an archive.
    if was_private && is_installed(path, asset) {
        return true;
    }
    if file_digest(path).is_some_and(|digest| digest == asset.sha256) {
        return record_stamp(path, &asset.sha256).is_ok();
    }
    // The directory was writable by others, so a stamp found in it vouches for nothing: drop it, or
    // the tightened directory would make it trusted for a file that does not hash to the pin.
    let _ = std::fs::remove_file(stamp(path));
    false
}

/// Wait for the lock that serializes installs into `directory`.
fn lock_install(directory: &Path) -> Result<FileLock> {
    FileLock::acquire(&directory.join(".install.lock"))
}

fn file_digest(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(super::net::hex(&hasher.finalize()))
}

#[cfg(unix)]
fn owned_dir(directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(directory).is_ok_and(|meta| meta.is_dir() && meta.uid() == current_uid())
}

#[cfg(not(unix))]
fn owned_dir(directory: &Path) -> bool {
    directory.is_dir()
}

fn ensure_with(http: &Http, offline: bool, path: &Path, asset: &Asset, kind: ReleaseKind) -> Result<()> {
    if is_installed(path, asset) || adopt_existing(path, asset, kind) {
        return Ok(());
    }
    if offline {
        bail!(
            "{}",
            poly_config::network::offline_message(&format!("download {}", asset.url))
        );
    }
    let directory = version_dir(path, asset, kind)?;
    let directory = directory.as_path();
    let tightened = secure_dir(directory)?;
    let _held = lock_install(directory)?;
    if !tightened && is_installed(path, asset) {
        return Ok(());
    }
    let partial = tempfile::Builder::new()
        .prefix(".download-")
        .tempfile_in(directory)
        .with_context(|| format!("creating a download file in {}", directory.display()))?;
    let digest = http
        .download(&asset.url, partial.as_file())
        .map_err(|error| anyhow::anyhow!("downloading {}: {error}", asset.url))?;
    if digest != asset.sha256 {
        bail!(
            "downloaded {} has sha256 {digest}, expected {}; refusing to install it and discarding the file. \
             The asset may have been re-published upstream; if you trust the new file, update the pinned digest \
             (`poly lock --upgrade`, or `sha256` in [tools])",
            asset.url,
            asset.sha256
        );
    }
    if kind == ReleaseKind::Dist {
        install_tree(&partial, asset, directory)?;
        return record_stamp(path, &asset.sha256);
    }
    let staged = match &asset.member {
        Some(member) => unpack(&partial, &asset.url, member, directory)?,
        None => partial,
    };
    #[cfg(unix)]
    if kind == ReleaseKind::Binary {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(staged.path(), std::fs::Permissions::from_mode(0o755))
            .context("marking the download executable")?;
    }
    let _ = kind;
    staged
        .persist(path)
        .with_context(|| format!("installing to {}", path.display()))?;
    record_stamp(path, &asset.sha256)
}

/// The directory a release is installed into: the file's own directory, or for
/// a distribution the version directory that holds `dist/`.
fn version_dir(path: &Path, asset: &Asset, kind: ReleaseKind) -> Result<PathBuf> {
    let depth = if kind == ReleaseKind::Dist {
        let member = asset
            .member
            .as_deref()
            .context("a distribution archive needs a `member`")?;
        archive::member_path(member)?.components().count()
    } else {
        0
    };
    path.ancestors()
        .nth(depth + 1)
        .map(Path::to_path_buf)
        .context("install path has no parent directory")
}

/// Extract the whole verified `download` into a scratch directory beside the
/// final one, check the launcher `path` is a regular file in it, and swap it
/// into `<directory>/dist`. A half-extracted tree is never visible there.
fn install_tree(download: &NamedTempFile, asset: &Asset, directory: &Path) -> Result<()> {
    let format =
        Format::of(&asset.url).with_context(|| format!("{} is not a .tar.gz, .tgz or .zip archive", asset.url))?;
    let member = asset
        .member
        .as_deref()
        .context("a distribution archive needs a `member`")?;
    let scratch = tempfile::Builder::new()
        .prefix(".extract-")
        .tempdir_in(directory)
        .with_context(|| format!("creating an extraction directory in {}", directory.display()))?;
    let source = download.reopen().context("reopening the download")?;
    archive::extract_tree(source, format, scratch.path()).with_context(|| format!("extracting {}", asset.url))?;
    let launcher = scratch.path().join(archive::member_path(member)?);
    if !std::fs::symlink_metadata(&launcher).is_ok_and(|meta| meta.is_file()) {
        bail!("the archive has no file `{member}` to launch the tool from");
    }
    let final_dir = directory.join(DIST_DIR);
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir).with_context(|| format!("replacing {}", final_dir.display()))?;
    }
    std::fs::rename(scratch.path(), &final_dir).with_context(|| format!("installing to {}", final_dir.display()))?;
    // The directory was renamed away; dropping the guard must not try to remove it.
    let _ = scratch.keep();
    Ok(())
}

/// Extract `member` from the verified `archive` download into a fresh file
/// beside it, so the final rename stays on one filesystem.
fn unpack(download: &NamedTempFile, url: &str, member: &str, directory: &Path) -> Result<NamedTempFile> {
    let format = Format::of(url).with_context(|| format!("{url} is not a .tar.gz, .tgz or .zip archive"))?;
    let source = download.reopen().context("reopening the download")?;
    let mut extracted = tempfile::Builder::new()
        .prefix(".extract-")
        .tempfile_in(directory)
        .with_context(|| format!("creating an extraction file in {}", directory.display()))?;
    archive::extract_member(source, format, member, extracted.as_file_mut())
        .with_context(|| format!("extracting `{member}` from {url}"))?;
    Ok(extracted)
}

#[cfg(test)]
mod tests;
