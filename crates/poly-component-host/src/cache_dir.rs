//! Choosing and vetting the directory components are cached and loaded from.
//!
//! A cached library is verified and later opened by path, and alef's verified stamp trusts a
//! library whose file identity (device, inode, times) is unchanged. Every root, default or
//! overridden, passes [`poly_cache::private_root::vet_private_root`]; only an override also drops
//! the stamp.

use std::path::PathBuf;

/// The cache root a host uses and whether alef's verified stamp may be trusted under it.
pub(crate) struct CacheRoot {
    pub(crate) path: PathBuf,
    pub(crate) stamp: bool,
}

/// Resolve the cache root: `override_root` (from `POLY_COMPONENT_CACHE`) when given, else
/// `default_root`. Both get the same policy; only the override runs without the verified stamp.
///
/// # Errors
///
/// On unix, when the root is not owned by the current user, cannot be created or resolved, or is
/// writable by group or others and cannot be tightened to 0700.
pub(crate) fn resolve(default_root: PathBuf, override_root: Option<PathBuf>) -> anyhow::Result<CacheRoot> {
    let (path, stamp) = match override_root {
        Some(path) => (path, false),
        None => (default_root, true),
    };
    let path = poly_cache::private_root::vet_private_root(&path, "component cache", "a cached component")?;
    Ok(CacheRoot { path, stamp })
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use std::path::Path;

    use super::*;

    fn dir_with_mode(mode: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    #[test]
    fn a_foreign_owned_override_is_refused() {
        // Root-owned and not writable by us: only meaningful when not running as root.
        if rustix::process::geteuid().is_root() || !Path::new("/usr").is_dir() {
            return;
        }
        let error = resolve(PathBuf::from("/unused"), Some(PathBuf::from("/usr")))
            .err()
            .expect("refused");
        let message = format!("{error:#}");
        assert!(message.contains("not owned"), "{message}");
        assert!(message.contains("chmod 700"), "{message}");
    }

    #[test]
    fn an_own_world_writable_override_is_tightened_and_used() {
        let dir = dir_with_mode(0o777);
        let root = resolve(PathBuf::from("/unused"), Some(dir.path().to_owned())).unwrap();
        assert!(!root.stamp);
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o022, 0, "{mode:o}");
    }

    #[test]
    fn an_own_group_writable_override_is_tightened_and_used() {
        let dir = dir_with_mode(0o775);
        resolve(PathBuf::from("/unused"), Some(dir.path().to_owned())).unwrap();
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o022, 0, "{mode:o}");
    }

    #[test]
    fn a_symlinked_override_resolves_to_its_target() {
        let parent = dir_with_mode(0o700);
        let target = parent.path().join("real");
        std::fs::create_dir(&target).unwrap();
        let link = parent.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let root = resolve(PathBuf::from("/unused"), Some(link)).unwrap();
        assert_eq!(root.path, target.canonicalize().unwrap());
    }

    #[test]
    fn a_private_override_is_accepted_without_the_stamp() {
        let dir = dir_with_mode(0o700);
        let root = resolve(PathBuf::from("/unused"), Some(dir.path().to_owned())).unwrap();
        assert_eq!(root.path, dir.path().canonicalize().unwrap());
        assert!(!root.stamp);
    }

    #[test]
    fn a_missing_override_is_created_private() {
        let parent = dir_with_mode(0o700);
        let path = parent.path().join("a").join("cache");
        resolve(PathBuf::from("/unused"), Some(path.clone())).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }

    #[test]
    fn a_missing_default_root_is_created_private_and_keeps_the_stamp() {
        let parent = dir_with_mode(0o700);
        let path = parent.path().join("components");
        let root = resolve(path.clone(), None).unwrap();
        assert!(root.stamp);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }

    #[test]
    fn a_shared_default_root_is_tightened_and_keeps_the_stamp() {
        let dir = dir_with_mode(0o777);
        let root = resolve(dir.path().to_owned(), None).unwrap();
        assert!(root.stamp);
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o022, 0, "{mode:o}");
    }

    #[test]
    fn a_foreign_owned_default_root_is_refused() {
        if rustix::process::geteuid().is_root() || !Path::new("/usr").is_dir() {
            return;
        }
        let error = resolve(PathBuf::from("/usr"), None).err().expect("refused");
        assert!(format!("{error:#}").contains("not owned"), "{error:#}");
    }

    #[test]
    fn an_untightenable_shared_root_is_refused() {
        // Not owned by us, so chmod cannot succeed and the foreign-owner policy applies.
        if rustix::process::geteuid().is_root() || !Path::new("/tmp").is_dir() {
            return;
        }
        let error = resolve(PathBuf::from("/tmp"), None).err().expect("refused");
        assert!(
            format!("{error:#}").contains("refusing the component cache"),
            "{error:#}"
        );
    }
}
