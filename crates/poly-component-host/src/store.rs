//! Read-only component stores: pre-seeded roots searched before the writable cache.
//!
//! An image build installs components as root and the service then runs as another user, so the
//! stores are not owned by the current user and cannot be written by it. They are trusted for
//! what they hold, never for where they are: a component found in a store is verified against the
//! lock (size, SHA-256, signature) before it is used, the verified stamp is off for them, and
//! nothing in a store is created, tightened or written by this module. A store is also required to
//! be out of reach of every other user, so the verification cannot be raced: its directory, every
//! parent of it and every file and directory inside a component's object are owned by the current
//! user or root and are not writable by group or others.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use alef_component_runtime::ComponentManager;
use anyhow::Context;

/// A URL no install can use: a store manager never downloads, and a `file://` lock URL would
/// otherwise let a damaged object be reinstalled over the read-only store.
pub(crate) const NO_INSTALL_URL: &str = "poly-store:read-only";

/// One read-only store: its vetted path and a manager that only verifies and loads from it.
pub(crate) struct StoreRoot {
    pub(crate) path: PathBuf,
    pub(crate) manager: Arc<ComponentManager>,
}

/// Where a component is served from.
#[derive(Clone)]
pub(crate) enum Route {
    /// No store holds it: the writable cache serves it (and installs it when missing).
    Cache,
    /// A store holds a verified copy.
    Store(Arc<StoreRoot>),
    /// A store holds a copy that is unsafe or fails verification; it is never used and the
    /// component is not looked up elsewhere.
    Rejected(String),
}

/// The stores of a host, in search order, and the answer for each component.
///
/// The answer is computed once per component, so a library in a store is hashed once per process.
#[derive(Default)]
pub(crate) struct Stores {
    roots: Vec<Arc<StoreRoot>>,
    routes: Mutex<HashMap<String, Arc<OnceLock<Route>>>>,
}

impl Stores {
    pub(crate) fn new(roots: Vec<StoreRoot>) -> Self {
        Self {
            roots: roots.into_iter().map(Arc::new).collect(),
            routes: Mutex::new(HashMap::new()),
        }
    }

    /// The store directories, in search order.
    pub(crate) fn paths(&self) -> Vec<&Path> {
        self.roots.iter().map(|root| root.path.as_path()).collect()
    }

    /// Where `component_id` is served from.
    pub(crate) fn route(&self, component_id: &str) -> Route {
        if self.roots.is_empty() {
            return Route::Cache;
        }
        let cell = {
            let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(routes.entry(component_id.to_owned()).or_default())
        };
        cell.get_or_init(|| self.resolve(component_id)).clone()
    }

    /// The manager that loads `component_id`: the serving store's, else `cache`.
    ///
    /// # Errors
    ///
    /// When a store holds a copy that is unsafe or fails verification: it is not loaded and the
    /// cache is not consulted instead.
    pub(crate) fn manager_for(
        &self,
        component_id: &str,
        cache: &Arc<ComponentManager>,
    ) -> anyhow::Result<Arc<ComponentManager>> {
        match self.route(component_id) {
            Route::Store(root) => Ok(Arc::clone(&root.manager)),
            Route::Cache => Ok(Arc::clone(cache)),
            Route::Rejected(detail) => Err(anyhow::anyhow!(detail)),
        }
    }

    fn resolve(&self, component_id: &str) -> Route {
        for root in &self.roots {
            match root.serve(component_id) {
                Ok(false) => {}
                Ok(true) => return Route::Store(Arc::clone(root)),
                Err(error) => return Route::Rejected(format!("{error:#}")),
            }
        }
        Route::Cache
    }
}

impl StoreRoot {
    /// Whether this store holds `component_id`, after vetting and verifying the copy.
    ///
    /// # Errors
    ///
    /// When the store holds a copy that another user could replace or that fails verification.
    fn serve(&self, component_id: &str) -> anyhow::Result<bool> {
        let Ok(object) = self.manager.cache_path(component_id) else {
            return Ok(false);
        };
        // The object directory decides presence: a copy that exists but lost its manifest is
        // damaged, not absent, and must not fall back to the cache or a download.
        match std::fs::symlink_metadata(&object) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(anyhow::anyhow!(
                    "component `{component_id}` in the read-only store {} is not a directory",
                    self.path.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot inspect component `{component_id}` in the read-only store {}",
                        self.path.display()
                    )
                });
            }
        }
        match std::fs::symlink_metadata(object.join("component.json")) {
            Ok(_) => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "component `{component_id}` in the read-only store {} has no component.json; \
                         rebuild the store or remove it from POLY_COMPONENT_STORE",
                        self.path.display()
                    )
                });
            }
        }
        vet_object(&self.path, &object)?;
        self.manager.prefetch(&[component_id]).with_context(|| {
            format!(
                "the copy of component `{component_id}` in the read-only store {} failed verification; \
                 rebuild the store or remove it from POLY_COMPONENT_STORE",
                self.path.display()
            )
        })?;
        Ok(true)
    }
}

/// Resolve and vet a store directory.
///
/// # Errors
///
/// When it does not exist or is not a directory, or (on unix) it or one of its parents is owned
/// by a user other than the current one and root, or is writable by group or others.
pub(crate) fn vet_root(path: &Path) -> anyhow::Result<PathBuf> {
    let root = path
        .canonicalize()
        .with_context(|| format!("resolving the read-only component store {}", path.display()))?;
    anyhow::ensure!(
        root.is_dir(),
        "the read-only component store {} is not a directory",
        root.display()
    );
    imp::vet_directories(&root)?;
    Ok(root)
}

/// Vet the object of a component: the store's `sha256` directory and everything inside `object`.
fn vet_object(root: &Path, object: &Path) -> anyhow::Result<()> {
    imp::vet_object(root, object)
}

#[cfg(unix)]
mod imp {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use anyhow::Context;

    /// Why a path inside a store could be replaced by someone other than the current user or root.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Unsafe {
        ForeignOwner,
        SharedWrite,
    }

    impl Unsafe {
        fn describe(self) -> &'static str {
            match self {
                Self::ForeignOwner => "is owned by a user other than the current user and root",
                Self::SharedWrite => "is writable by group or others",
            }
        }
    }

    /// Why an entry with this `mode` and `owner` is not out of reach of other users, if it is not.
    pub(super) fn unsafe_entry(mode: u32, owner: u32, user: u32) -> Option<Unsafe> {
        if owner != user && owner != 0 {
            Some(Unsafe::ForeignOwner)
        } else if mode & 0o022 != 0 {
            Some(Unsafe::SharedWrite)
        } else {
            None
        }
    }

    fn refuse(path: &Path, what: &str, reason: &str) -> anyhow::Error {
        anyhow::anyhow!(
            "refusing the read-only component store: {what} {} {reason}, so another user could replace a stored \
             component. Use a store only root or you can write",
            path.display()
        )
    }

    fn check(path: &Path, what: &str, meta: &std::fs::Metadata) -> anyhow::Result<()> {
        let user = rustix::process::geteuid().as_raw();
        match unsafe_entry(meta.mode(), meta.uid(), user) {
            None => Ok(()),
            Some(reason) => Err(refuse(path, what, reason.describe())),
        }
    }

    /// The store directory and each of its parents.
    pub(super) fn vet_directories(root: &Path) -> anyhow::Result<()> {
        for (index, directory) in root.ancestors().enumerate() {
            let meta = std::fs::metadata(directory)
                .with_context(|| format!("inspecting the read-only component store path {}", directory.display()))?;
            check(
                directory,
                if index == 0 { "the directory" } else { "its parent" },
                &meta,
            )?;
        }
        Ok(())
    }

    pub(super) fn vet_object(root: &Path, object: &Path) -> anyhow::Result<()> {
        let objects = root.join("sha256");
        let meta = std::fs::symlink_metadata(&objects)
            .with_context(|| format!("inspecting the read-only component store path {}", objects.display()))?;
        check(&objects, "the directory", &meta)?;
        vet_tree(object)
    }

    fn vet_tree(path: &Path) -> anyhow::Result<()> {
        let meta = std::fs::symlink_metadata(path)
            .with_context(|| format!("inspecting the read-only component store path {}", path.display()))?;
        let kind = meta.file_type();
        if kind.is_symlink() || !(kind.is_dir() || kind.is_file()) {
            return Err(refuse(path, "the entry", "is neither a regular file nor a directory"));
        }
        check(path, "the entry", &meta)?;
        if kind.is_dir() {
            let entries = std::fs::read_dir(path)
                .with_context(|| format!("reading the read-only component store path {}", path.display()))?;
            for entry in entries {
                vet_tree(&entry?.path())?;
            }
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod imp {
    use std::path::Path;

    pub(super) fn vet_directories(_root: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    pub(super) fn vet_object(_root: &Path, _object: &Path) -> anyhow::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::imp::{Unsafe, unsafe_entry};
    use super::*;

    /// A directory under the crate, so no world-writable parent (such as `/tmp`) is on its path.
    fn dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(".store-test-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .unwrap()
    }

    fn mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn root_and_current_user_entries_are_safe_unless_others_can_write() {
        assert_eq!(unsafe_entry(0o755, 0, 1000), None);
        assert_eq!(unsafe_entry(0o755, 1000, 1000), None);
        assert_eq!(unsafe_entry(0o700, 1000, 1000), None);
        assert_eq!(unsafe_entry(0o555, 0, 1000), None);
        assert_eq!(unsafe_entry(0o755, 1001, 1000), Some(Unsafe::ForeignOwner));
        assert_eq!(unsafe_entry(0o700, 1001, 1000), Some(Unsafe::ForeignOwner));
        assert_eq!(unsafe_entry(0o775, 0, 1000), Some(Unsafe::SharedWrite));
        assert_eq!(unsafe_entry(0o757, 1000, 1000), Some(Unsafe::SharedWrite));
        assert_eq!(unsafe_entry(0o1777, 0, 1000), Some(Unsafe::SharedWrite));
    }

    #[test]
    fn a_readable_store_that_others_cannot_write_is_accepted() {
        let parent = dir();
        let store = parent.path().join("store");
        std::fs::create_dir(&store).unwrap();
        mode(&store, 0o755);
        assert_eq!(vet_root(&store).unwrap(), store.canonicalize().unwrap());
    }

    #[test]
    fn a_store_others_can_write_is_refused() {
        let parent = dir();
        for bad in [0o775, 0o777] {
            let store = parent.path().join(format!("store{bad:o}"));
            std::fs::create_dir(&store).unwrap();
            mode(&store, bad);
            let message = format!("{:#}", vet_root(&store).unwrap_err());
            assert!(message.contains("is writable by group or others"), "{message}");
            assert!(message.contains("the directory"), "{message}");
        }
    }

    #[test]
    fn a_store_under_a_parent_others_can_write_is_refused() {
        let parent = dir();
        let shared = parent.path().join("shared");
        let store = shared.join("store");
        std::fs::create_dir_all(&store).unwrap();
        mode(&store, 0o755);
        mode(&shared, 0o777);
        let message = format!("{:#}", vet_root(&store).unwrap_err());
        assert!(message.contains("its parent"), "{message}");
        assert!(message.contains("shared"), "{message}");
        mode(&shared, 0o755);
    }

    #[test]
    fn a_missing_store_and_a_file_are_refused() {
        let parent = dir();
        assert!(vet_root(&parent.path().join("absent")).is_err());
        let file = parent.path().join("file");
        std::fs::write(&file, b"").unwrap();
        let message = format!("{:#}", vet_root(&file).unwrap_err());
        assert!(message.contains("not a directory"), "{message}");
    }

    #[test]
    fn a_shared_or_linked_entry_inside_an_object_is_refused() {
        let parent = dir();
        let root = parent.path().join("store");
        let object = root.join("sha256").join("abc");
        std::fs::create_dir_all(&object).unwrap();
        let library = object.join("lib.so");
        std::fs::write(&library, b"x").unwrap();
        mode(&library, 0o644);
        vet_object(&root, &object).unwrap();

        mode(&library, 0o666);
        let message = format!("{:#}", vet_object(&root, &object).unwrap_err());
        assert!(message.contains("lib.so"), "{message}");
        assert!(message.contains("is writable by group or others"), "{message}");

        std::fs::remove_file(&library).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", &library).unwrap();
        let message = format!("{:#}", vet_object(&root, &object).unwrap_err());
        assert!(message.contains("neither a regular file nor a directory"), "{message}");
    }
}
