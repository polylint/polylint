//! Vetting a directory poly loads native code from.
//!
//! A cached library is verified and later opened by path, so anyone who can write the directory can swap it for one
//! of their own. Every such root, default or overridden, is refused when it belongs to someone else and tightened to
//! 0700 when it is the user's own; a root that cannot be tightened is refused too. The component cache and the
//! grammar cache share this policy.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// Create `path` private to the current user, resolve it to its canonical form, and refuse it when another user could
/// replace what is cached there.
///
/// `what` names the directory in messages (`component cache`) and `risk` what could be replaced (`a cached
/// component`). On Windows only creation and resolution apply.
///
/// # Errors
///
/// On unix, when the directory is not owned by the current user, cannot be created or resolved, or is writable by
/// group or others and cannot be tightened to 0700.
pub fn vet_private_root(path: &Path, what: &str, risk: &str) -> anyhow::Result<PathBuf> {
    create_private(path).with_context(|| format!("creating the {what} {}", path.display()))?;
    // A symlinked root is resolved once, so the directory vetted here is the one used.
    let path = path
        .canonicalize()
        .with_context(|| format!("resolving the {what} {}", path.display()))?;
    require_private(&path, what, risk)?;
    Ok(path)
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Why a cache directory is not private to the current user.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Violation {
    ForeignOwner,
    SharedWrite,
}

#[cfg(unix)]
impl Violation {
    fn describe(self) -> &'static str {
        match self {
            Self::ForeignOwner => "is not owned by the current user",
            Self::SharedWrite => "is writable by group or others",
        }
    }
}

/// Why a directory with this `mode` and `owner` is not private to `user`, if it is not.
#[cfg(unix)]
fn violation(mode: u32, owner: u32, user: u32) -> Option<Violation> {
    if owner != user {
        Some(Violation::ForeignOwner)
    } else if mode & 0o022 != 0 {
        Some(Violation::SharedWrite)
    } else {
        None
    }
}

#[cfg(unix)]
fn check(path: &Path, what: &str) -> anyhow::Result<Option<Violation>> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).with_context(|| format!("inspecting the {what} {}", path.display()))?;
    Ok(violation(meta.mode(), meta.uid(), rustix::process::geteuid().as_raw()))
}

#[cfg(unix)]
fn require_private(path: &Path, what: &str, risk: &str) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let refuse = |reason: &str| {
        anyhow::anyhow!(
            "refusing the {what} {}: it {reason}, so another user could replace {risk}. \
             Use a directory only you can write (`chmod 700 {}`)",
            path.display(),
            path.display()
        )
    };
    match check(path, what)? {
        None => Ok(()),
        Some(Violation::ForeignOwner) => Err(refuse(Violation::ForeignOwner.describe())),
        Some(Violation::SharedWrite) => {
            // Our own directory that is merely shared (a 0775 CI mount): tighten it, and refuse it if
            // that fails, since anything cached there could be replaced by another user.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
                refuse(Violation::SharedWrite.describe()).context(format!("tightening failed: {error}"))
            })?;
            match check(path, what)? {
                None => Ok(()),
                Some(left) => Err(refuse(left.describe())),
            }
        }
    }
}

#[cfg(not(unix))]
fn require_private(_path: &Path, _what: &str, _risk: &str) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn dir_with_mode(mode: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    fn vet(path: &Path) -> anyhow::Result<PathBuf> {
        vet_private_root(path, "grammar cache", "a cached grammar")
    }

    #[test]
    fn violation_names_foreign_owner_and_shared_write() {
        assert_eq!(violation(0o700, 1000, 1000), None);
        assert_eq!(violation(0o755, 1000, 1000), None);
        assert_eq!(violation(0o700, 0, 1000), Some(Violation::ForeignOwner));
        assert_eq!(violation(0o770, 1000, 1000), Some(Violation::SharedWrite));
        assert_eq!(violation(0o707, 1000, 1000), Some(Violation::SharedWrite));
    }

    #[test]
    fn a_foreign_owned_root_is_refused_in_the_callers_words() {
        if rustix::process::geteuid().is_root() || !Path::new("/usr").is_dir() {
            return;
        }
        let message = format!("{:#}", vet(Path::new("/usr")).unwrap_err());
        assert!(message.contains("refusing the grammar cache /usr"), "{message}");
        assert!(message.contains("replace a cached grammar"), "{message}");
        assert!(message.contains("chmod 700"), "{message}");
    }

    #[test]
    fn a_shared_root_of_our_own_is_tightened() {
        let dir = dir_with_mode(0o777);
        vet(dir.path()).unwrap();
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o022, 0, "{mode:o}");
    }

    #[test]
    fn a_missing_root_is_created_private_and_a_symlink_resolved() {
        let parent = dir_with_mode(0o700);
        let real = parent.path().join("a").join("cache");
        assert_eq!(vet(&real).unwrap(), real.canonicalize().unwrap());
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o077, 0);
        let link = parent.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(vet(&link).unwrap(), real.canonicalize().unwrap());
    }
}
