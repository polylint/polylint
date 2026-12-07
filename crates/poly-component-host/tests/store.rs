//! Read-only stores: components pre-seeded by an installer and served to a run that cannot write
//! them. A store here is a real cache installed from a `file://` archive, then made read-only so
//! the process cannot write it, as an unprivileged user cannot write a root-owned image layer.
#![cfg(unix)]

mod archive;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use archive::{ID, host, lock_for, seed, tamper};
use poly_component_host::{Availability, CacheCheck, ComponentHost, ServingRoot, UnavailableKind};

/// Every path under `root` with its size and mtime, to show nothing was written.
fn snapshot(root: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    fn walk(path: &Path, out: &mut Vec<(PathBuf, u64, std::time::SystemTime)>) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        out.push((path.to_owned(), meta.len(), meta.modified().unwrap()));
        if meta.is_dir() {
            let mut children: Vec<_> = std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()).collect();
            children.sort();
            for child in children {
                walk(&child, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

fn set_modes(path: &Path, dir: u32, file: u32) {
    let meta = std::fs::symlink_metadata(path).unwrap();
    if meta.is_dir() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        for entry in std::fs::read_dir(path).unwrap() {
            set_modes(&entry.unwrap().path(), dir, file);
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(dir)).unwrap();
    } else {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(file)).unwrap();
    }
}

struct Fixture {
    lock: String,
    store: PathBuf,
    cache: PathBuf,
    base: tempfile::TempDir,
}

impl Fixture {
    /// A store installed from the archive and made read-only, and an absent writable cache. The
    /// directories sit under the target directory so no world-writable parent is on their path.
    fn new() -> Self {
        let base = tempfile::Builder::new()
            .prefix("store-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let lock = lock_for(base.path());
        let store = base.path().join("store");
        seed(&lock, &store);
        let fixture = Self {
            lock,
            store,
            cache: base.path().join("cache"),
            base,
        };
        fixture.freeze();
        fixture
    }

    fn freeze(&self) {
        set_modes(&self.store, 0o555, 0o444);
    }

    fn thaw(&self) {
        set_modes(&self.store, 0o755, 0o644);
    }

    fn host(&self, offline: bool) -> anyhow::Result<ComponentHost> {
        host(&self.lock, &self.cache, offline, std::slice::from_ref(&self.store))
    }

    fn canonical_store(&self) -> PathBuf {
        self.store.canonicalize().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.thaw();
        let _ = &self.base;
    }
}

#[test]
fn a_read_only_store_serves_a_run_with_no_cache_and_is_not_written() {
    let f = Fixture::new();
    let before = snapshot(&f.store);
    let host = f.host(true).unwrap();
    assert_eq!(host.ensure_frontend(ID, false), Availability::Present);
    assert_eq!(host.check_cache(ID).unwrap(), CacheCheck::Intact);
    assert_eq!(host.serving_root(ID), Some(ServingRoot::Store(f.canonical_store())));
    assert_eq!(host.store_roots(), vec![f.canonical_store()]);
    assert_eq!(snapshot(&f.store), before);
    let cache = std::fs::read_dir(&f.cache).map(|dir| dir.count()).unwrap_or(0);
    assert_eq!(cache, 0, "the writable cache stays empty");
}

/// A cold route resolved by several callers at once: one verification, one answer, and the store
/// is not written by any of them.
#[test]
fn concurrent_first_routes_all_reach_the_same_store() {
    let f = Fixture::new();
    let before = snapshot(&f.store);
    let host = Arc::new(f.host(true).unwrap());
    let barrier = Arc::new(Barrier::new(8));
    let roots: Vec<Option<ServingRoot>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let host = Arc::clone(&host);
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    host.serving_root(ID)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("router"))
            .collect()
    });
    assert!(
        roots
            .iter()
            .all(|root| root == &Some(ServingRoot::Store(f.canonical_store()))),
        "every caller routes to the store: {roots:?}"
    );
    assert_eq!(snapshot(&f.store), before, "routing never writes the store");
}

fn find_manifest(root: &Path) -> PathBuf {
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().is_some_and(|name| name == "component.json") {
                return path;
            }
        }
    }
    panic!("no component.json under {}", root.display());
}

#[test]
fn a_store_object_missing_its_manifest_is_unavailable_instead_of_absent() {
    let f = Fixture::new();
    f.thaw();
    std::fs::remove_file(find_manifest(&f.store)).expect("remove the store manifest");
    f.freeze();
    // A good copy in the writable cache makes a fallback observable: "absent" would serve it.
    seed(&f.lock, &f.cache);

    let host = f.host(true).unwrap();
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, false) else {
        panic!("a damaged store copy must not fall back to the cache");
    };
    assert_eq!(
        unavailable.kind,
        UnavailableKind::VerifyFailed,
        "{}",
        unavailable.detail
    );
    assert!(unavailable.detail.contains("component.json"), "{}", unavailable.detail);
}

#[test]
fn a_store_is_preferred_to_the_cache_and_the_cache_serves_what_the_store_lacks() {
    let f = Fixture::new();
    seed(&f.lock, &f.cache);
    let both = f.host(true).unwrap();
    assert_eq!(both.ensure_frontend(ID, false), Availability::Present);
    assert_eq!(both.serving_root(ID), Some(ServingRoot::Store(f.canonical_store())));

    let empty = f.base.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    std::fs::set_permissions(&empty, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cache_only = archive::host(&f.lock, &f.cache, true, &[empty]).unwrap();
    assert_eq!(cache_only.ensure_frontend(ID, false), Availability::Present);
    assert_eq!(
        cache_only.serving_root(ID),
        Some(ServingRoot::Cache(f.cache.canonicalize().unwrap()))
    );
}

#[test]
fn a_component_missing_everywhere_is_not_installed_into_the_store() {
    let f = Fixture::new();
    let empty = f.base.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    std::fs::set_permissions(&empty, std::fs::Permissions::from_mode(0o755)).unwrap();
    let host = archive::host(&f.lock, &f.cache, false, std::slice::from_ref(&empty)).unwrap();
    assert_eq!(host.ensure_frontend(ID, true), Availability::InstalledNow);
    assert_eq!(
        host.serving_root(ID),
        Some(ServingRoot::Cache(f.cache.canonicalize().unwrap()))
    );
    assert_eq!(
        std::fs::read_dir(&empty).unwrap().count(),
        0,
        "the store was not installed into"
    );
}

#[test]
fn a_tampered_library_in_a_store_is_rejected_by_verification() {
    let f = Fixture::new();
    f.thaw();
    tamper(&f.lock, &f.store);
    f.freeze();
    let host = f.host(false).unwrap();
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, true) else {
        panic!("a tampered component was used");
    };
    assert_eq!(unavailable.kind, UnavailableKind::VerifyFailed);
    assert!(
        unavailable.detail.contains("artifact digest mismatch"),
        "{}",
        unavailable.detail
    );
    assert!(unavailable.detail.contains("read-only store"), "{}", unavailable.detail);
    let CacheCheck::Corrupt(detail) = host.check_cache(ID).unwrap() else {
        panic!("not reported");
    };
    assert!(detail.contains("artifact digest mismatch"), "{detail}");
    assert_eq!(host.serving_root(ID), None);
    assert!(
        host.slot(ID, None).unwrap().connection().is_err(),
        "a rejected store copy is never loaded, nor replaced from the cache"
    );
}

#[test]
fn a_library_in_a_store_is_hashed_once_per_process() {
    let f = Fixture::new();
    let host = f.host(true).unwrap();
    assert_eq!(host.ensure_frontend(ID, false), Availability::Present);
    f.thaw();
    tamper(&f.lock, &f.store);
    f.freeze();
    assert_eq!(
        host.check_cache(ID).unwrap(),
        CacheCheck::Intact,
        "the verified answer is kept for the process"
    );
    let fresh = f.host(true).unwrap();
    assert!(matches!(fresh.check_cache(ID).unwrap(), CacheCheck::Corrupt(_)));
}

#[test]
fn a_store_others_can_write_is_refused_at_open() {
    let f = Fixture::new();
    for mode in [0o775, 0o777] {
        std::fs::set_permissions(&f.store, std::fs::Permissions::from_mode(mode)).unwrap();
        let message = format!("{:#}", f.host(true).err().expect("refused"));
        assert!(
            message.contains("is writable by group or others"),
            "{mode:o}: {message}"
        );
    }
}

#[test]
fn a_store_under_a_parent_others_can_write_is_refused_at_open() {
    let f = Fixture::new();
    let parent = f.base.path().join("shared");
    std::fs::create_dir(&parent).unwrap();
    let moved = parent.join("store");
    f.thaw();
    std::fs::rename(&f.store, &moved).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
    let result = host(&f.lock, &f.cache, true, std::slice::from_ref(&moved));
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&moved, &f.store).unwrap();
    let message = format!("{:#}", result.err().expect("refused"));
    assert!(message.contains("its parent"), "{message}");
}

#[test]
fn a_library_others_can_write_makes_the_copy_unusable() {
    let f = Fixture::new();
    let object = f.host(true).unwrap().object_path(ID).unwrap();
    std::fs::set_permissions(object.join("libdemo.so"), std::fs::Permissions::from_mode(0o666)).unwrap();
    let host = f.host(true).unwrap();
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, false) else {
        panic!("a replaceable library was used");
    };
    assert_eq!(unavailable.kind, UnavailableKind::VerifyFailed);
    assert!(unavailable.detail.contains("libdemo.so"), "{}", unavailable.detail);
    assert!(
        unavailable.detail.contains("is writable by group or others"),
        "{}",
        unavailable.detail
    );
}

/// A cache path below a regular file cannot be created, as any user and on any platform.
fn uncreatable_cache(base: &Path) -> PathBuf {
    let blocker = base.join("not-a-directory");
    std::fs::write(&blocker, b"").unwrap();
    blocker.join("cache")
}

/// An empty store directory to configure, so the host has a store to fall back on.
fn empty_store(base: &Path) -> PathBuf {
    let store = base.join("empty");
    std::fs::create_dir(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755)).unwrap();
    store
}

#[test]
fn a_read_only_store_serves_a_run_whose_cache_cannot_be_created() {
    let f = Fixture::new();
    let cache = uncreatable_cache(f.base.path());
    let host = archive::host(&f.lock, &cache, true, std::slice::from_ref(&f.store)).unwrap();
    assert_eq!(host.ensure_frontend(ID, false), Availability::Present);
    assert_eq!(host.serving_root(ID), Some(ServingRoot::Store(f.canonical_store())));
    assert!(host.manager().is_err(), "there is no cache to maintain");
}

#[test]
fn a_component_no_store_holds_stays_unavailable_without_a_cache() {
    let f = Fixture::new();
    let cache = uncreatable_cache(f.base.path());
    let store = empty_store(f.base.path());

    let offline = archive::host(&f.lock, &cache, true, std::slice::from_ref(&store)).unwrap();
    let Availability::Unavailable(unavailable) = offline.ensure_frontend(ID, true) else {
        panic!("a component no store holds was reported present");
    };
    assert_eq!(unavailable.kind, UnavailableKind::Offline);
    let message = format!("{:#}", offline.status(ID).expect_err("no cache to report from"));
    assert!(message.contains("component cache is unavailable"), "{message}");
    assert_eq!(offline.object_path(ID), None);
    assert_eq!(offline.serving_root(ID), None);

    let online = archive::host(&f.lock, &cache, false, std::slice::from_ref(&store)).unwrap();
    let Availability::Unavailable(unavailable) = online.ensure_frontend(ID, true) else {
        panic!("an install into an unusable cache was reported as installed");
    };
    assert_eq!(unavailable.kind, UnavailableKind::DownloadFailed);
    assert!(
        unavailable.detail.contains("component cache is unavailable"),
        "{}",
        unavailable.detail
    );
}

#[test]
fn an_uncreatable_cache_without_a_store_is_refused_at_open() {
    let f = Fixture::new();
    let cache = uncreatable_cache(f.base.path());
    let message = format!(
        "{:#}",
        archive::host(&f.lock, &cache, true, &[]).err().expect("refused")
    );
    assert!(message.contains("creating the component cache"), "{message}");
}

#[test]
fn a_refused_cache_still_lets_a_store_serve() {
    // `/usr` exists, is root-owned and is refused by the cache policy (only meaningful as non-root).
    if rustix::process::geteuid().is_root() || !Path::new("/usr").is_dir() {
        return;
    }
    let f = Fixture::new();
    let host = archive::host(&f.lock, Path::new("/usr"), true, std::slice::from_ref(&f.store)).unwrap();
    assert_eq!(host.ensure_frontend(ID, false), Availability::Present);
    assert!(host.manager().is_err());
}
