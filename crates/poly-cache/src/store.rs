//! The storage seam of the result cache.
//!
//! [`CacheStore`] is the key-value part a run needs for results: `get` and `put` of opaque bytes
//! under a [`Namespace`] and a [`CacheKey`]. Key derivation is not part of the trait
//! ([`LocalDirStore::key`] and friends stay free of any store), so a correctness fix to the key
//! space applies to every backend alike.
//!
//! Two stores ship:
//!
//! - [`LocalDirStore`] — the on-disk cache `poly` has always used, with its stat fast path.
//! - [`MemoryStore`] — a bounded in-process map for tests and short-lived hosts; it writes nothing
//!   to disk and has no stat fast path.
//!
//! # Trust
//!
//! A store shared between machines or users is a trust boundary. A cached lint verdict or format
//! result is replayed as if the run had computed it, and `--fix` applies cached edits to the
//! working tree. poly does not authenticate what a store returns. The host that supplies a store
//! owns that boundary: it must only serve entries written by a poly of the same build identity
//! from inputs it trusts.
//!
//! # Errors
//!
//! A `get` miss is a miss, and a store that cannot answer reports a miss. A failed `put` is not
//! fatal to a run: the runner logs it once per store and goes on, so a store that always fails
//! degrades to "no cache".
//!
//! `get` and `put` are synchronous: the runner calls them per file from rayon workers. A store
//! that wants timeouts, retries or request coalescing implements them on its own side.
//!
//! [`LocalDirStore::key`]: crate::LocalDirStore::key

use std::collections::{HashMap, VecDeque};
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::checkout::{self, Checkout};
use crate::stat_index::{FileStat, PathKey, StatIndex};
use crate::{CacheKey, Namespace};

/// Where a run keeps its results.
///
/// See the [module documentation](self) for the error and trust contract.
pub trait CacheStore: Debug + Send + Sync {
    /// The bytes stored under `key` in `ns`, or `None` on a miss or when the store cannot answer.
    fn get(&self, ns: Namespace, key: &CacheKey) -> Option<Vec<u8>>;

    /// Store `bytes` under `key` in `ns`, replacing what was there.
    ///
    /// # Errors
    ///
    /// When the entry could not be stored. The runner treats this as a miss that cannot be
    /// filled, never as a failed run.
    fn put(&self, ns: Namespace, key: &CacheKey, bytes: &[u8]) -> anyhow::Result<()>;

    /// The local stat fast path. A store that cannot provide one returns `None` and the runner
    /// keys results by content hash only.
    fn local(&self) -> Option<&LocalFastPath>;

    /// Whether the store keeps anything. A store that is off answers every `get` with a miss and
    /// drops every `put`, so the runner skips the hashing that would only feed it.
    fn enabled(&self) -> bool {
        true
    }
}

impl<S: CacheStore + ?Sized> CacheStore for Arc<S> {
    fn get(&self, ns: Namespace, key: &CacheKey) -> Option<Vec<u8>> {
        (**self).get(ns, key)
    }

    fn put(&self, ns: Namespace, key: &CacheKey, bytes: &[u8]) -> anyhow::Result<()> {
        (**self).put(ns, key, bytes)
    }

    fn local(&self) -> Option<&LocalFastPath> {
        (**self).local()
    }

    fn enabled(&self) -> bool {
        (**self).enabled()
    }
}

/// What is specific to a store that lives on the local file system: the stat-validated verdict
/// index, the checkout-relative path keys it uses, and the directory engines keep their own
/// data in.
#[derive(Debug, Clone)]
pub struct LocalFastPath {
    pub(crate) root: PathBuf,
    pub(crate) enabled: bool,
    pub(crate) stat_indexes: Arc<[OnceLock<StatIndex>; Namespace::ALL.len()]>,
    /// The checkout the run's files live in, when the store was opened from one: stat-index
    /// records are then keyed by checkout-relative path, so another worktree of the repository
    /// can reuse them. `None` keys by absolute path.
    pub(crate) checkout: Option<Arc<Checkout>>,
}

impl LocalFastPath {
    pub(crate) fn new(root: PathBuf, enabled: bool) -> Self {
        Self {
            root,
            enabled,
            stat_indexes: Arc::new(std::array::from_fn(|_| OnceLock::new())),
            checkout: None,
        }
    }

    /// The directory of the store; the home of the stat indexes and of the engines' own data.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the stat-validated verdict index for `namespace` lives.
    /// One per checkout; a store opened without one keeps the top-level file.
    pub(crate) fn stat_index_path(&self, namespace: Namespace) -> PathBuf {
        let index = self.root.join("index");
        let index = match &self.checkout {
            Some(checkout) => index.join(checkout.index_dir_name()),
            None => index,
        };
        index.join(checkout::index_file_name(namespace))
    }

    /// The stat-validated verdict index for `namespace`, loaded on first use.
    /// A disabled store hands back an index that never hits and never records.
    pub fn stat_index(&self, namespace: Namespace) -> &StatIndex {
        self.stat_indexes[namespace.slot()].get_or_init(|| {
            if self.enabled {
                let own = self.stat_index_path(namespace);
                let seed = self
                    .checkout
                    .as_ref()
                    .and_then(|_| checkout::newest_sibling_index(&own, namespace));
                StatIndex::load_seeded(own, seed.as_deref())
            } else {
                StatIndex::disabled()
            }
        })
    }

    /// The [`StatIndex`] key for `path`: checkout-relative inside the checkout this store was
    /// opened from, so another worktree finds it; absolute otherwise.
    pub fn path_key(&self, path: &Path) -> PathKey {
        PathKey::within(path, self.checkout.as_deref())
    }

    /// `stat` `path` for a [`StatIndex`] record, tagged with this store's checkout so a seeded
    /// record from another worktree is reused only after its digest is checked, never on size
    /// and mtime alone (no inode numbers on Windows).
    pub fn file_stat(&self, path: &Path) -> std::io::Result<FileStat> {
        let stat = FileStat::of(path)?;
        Ok(match &self.checkout {
            Some(checkout) => stat.in_checkout(checkout.id()),
            None => stat,
        })
    }

    /// Persist every verdict recorded this run. Call once, after the run.
    pub fn flush_stat_indexes(&self) -> anyhow::Result<()> {
        for namespace in Namespace::ALL {
            if let Some(index) = self.stat_indexes[namespace.slot()].get() {
                index.flush()?;
            }
        }
        Ok(())
    }
}

/// A bounded in-process store, for tests and hosts whose runs are short-lived.
///
/// It holds at most `capacity` entries and evicts the oldest written first. Nothing reaches the
/// disk, and there is no stat fast path: every file is keyed by content hash.
#[derive(Debug)]
pub struct MemoryStore {
    capacity: usize,
    entries: Mutex<MemoryEntries>,
}

#[derive(Debug, Default)]
struct MemoryEntries {
    bytes: HashMap<(Namespace, String), Vec<u8>>,
    order: VecDeque<(Namespace, String)>,
}

impl MemoryStore {
    /// The default bound, in entries.
    pub const DEFAULT_CAPACITY: usize = 65_536;

    /// An empty store holding at most `capacity` entries (at least one).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Mutex::default(),
        }
    }

    /// How many entries the store holds now.
    pub fn len(&self) -> usize {
        self.lock().bytes.len()
    }

    /// Whether the store holds nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryEntries> {
        // A panic while the lock was held cannot leave the map half-updated in a way a reader
        // could misuse: every mutation below is a plain insert or remove.
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

impl CacheStore for MemoryStore {
    fn get(&self, ns: Namespace, key: &CacheKey) -> Option<Vec<u8>> {
        self.lock().bytes.get(&(ns, key.as_str().to_owned())).cloned()
    }

    fn put(&self, ns: Namespace, key: &CacheKey, bytes: &[u8]) -> anyhow::Result<()> {
        let id = (ns, key.as_str().to_owned());
        let mut entries = self.lock();
        if entries.bytes.insert(id.clone(), bytes.to_vec()).is_none() {
            entries.order.push_back(id);
            while entries.bytes.len() > self.capacity {
                let Some(oldest) = entries.order.pop_front() else { break };
                entries.bytes.remove(&oldest);
            }
        }
        Ok(())
    }

    fn local(&self) -> Option<&LocalFastPath> {
        None
    }
}

/// A store whose failed `put`s are reported once instead of once per file.
///
/// Wraps the store a host supplies: the first failed `put` is logged at warn level and every
/// failure, that one included, is then reported to the caller as success, because a run treats a
/// store that cannot be written as a cache that is off. A `get` passes through untouched.
#[derive(Debug)]
pub struct LogOnceStore {
    inner: Arc<dyn CacheStore>,
    reported: AtomicBool,
}

impl LogOnceStore {
    /// Wrap `inner`.
    pub fn new(inner: Arc<dyn CacheStore>) -> Self {
        Self {
            inner,
            reported: AtomicBool::new(false),
        }
    }
}

impl CacheStore for LogOnceStore {
    fn get(&self, ns: Namespace, key: &CacheKey) -> Option<Vec<u8>> {
        self.inner.get(ns, key)
    }

    fn put(&self, ns: Namespace, key: &CacheKey, bytes: &[u8]) -> anyhow::Result<()> {
        if let Err(error) = self.inner.put(ns, key, bytes)
            && !self.reported.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                "the result cache store failed to write an entry; further failures are not logged: {error:#}"
            );
        }
        Ok(())
    }

    fn local(&self) -> Option<&LocalFastPath> {
        self.inner.local()
    }

    fn enabled(&self) -> bool {
        self.inner.enabled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalDirStore;
    use crate::{ContentDigest, PlanKey, Record, Verdict};

    fn key(input: &str) -> CacheKey {
        LocalDirStore::key(
            Namespace::Fmt,
            "engine",
            "1",
            &toml::Table::new(),
            &LocalDirStore::single_file_digest(input),
        )
    }

    /// A store whose every `put` fails, counting the attempts.
    #[derive(Debug, Default)]
    struct Failing(std::sync::atomic::AtomicUsize);

    impl CacheStore for Failing {
        fn get(&self, _ns: Namespace, _key: &CacheKey) -> Option<Vec<u8>> {
            None
        }

        fn put(&self, _ns: Namespace, _key: &CacheKey, _bytes: &[u8]) -> anyhow::Result<()> {
            self.0.fetch_add(1, Ordering::Relaxed);
            anyhow::bail!("unreachable")
        }

        fn local(&self) -> Option<&LocalFastPath> {
            None
        }
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn a_memory_store_returns_what_was_put_per_namespace() {
        let store = MemoryStore::default();
        let key = key("a");
        assert_eq!(store.get(Namespace::Fmt, &key), None);
        store.put(Namespace::Fmt, &key, b"one").unwrap();
        store.put(Namespace::Lint, &key, b"two").unwrap();
        assert_eq!(store.get(Namespace::Fmt, &key).as_deref(), Some(&b"one"[..]));
        assert_eq!(store.get(Namespace::Lint, &key).as_deref(), Some(&b"two"[..]));
        assert_eq!(store.get(Namespace::Hook, &key), None);
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn a_memory_store_replaces_an_entry_without_growing() {
        let store = MemoryStore::new(2);
        let key = key("a");
        store.put(Namespace::Fmt, &key, b"old").unwrap();
        store.put(Namespace::Fmt, &key, b"new").unwrap();
        assert_eq!(store.get(Namespace::Fmt, &key).as_deref(), Some(&b"new"[..]));
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn a_memory_store_evicts_the_oldest_entry_past_its_bound() {
        let store = MemoryStore::new(2);
        let (a, b, c) = (key("a"), key("b"), key("c"));
        for (key, bytes) in [(&a, b"a"), (&b, b"b"), (&c, b"c")] {
            store.put(Namespace::Fmt, key, bytes).unwrap();
        }
        assert_eq!(store.len(), 2);
        assert_eq!(store.get(Namespace::Fmt, &a), None, "the oldest entry went first");
        assert_eq!(store.get(Namespace::Fmt, &b).as_deref(), Some(&b"b"[..]));
        assert_eq!(store.get(Namespace::Fmt, &c).as_deref(), Some(&b"c"[..]));
    }

    #[test]
    fn a_memory_store_has_no_local_fast_path_and_counts_as_enabled() {
        let store = MemoryStore::default();
        assert!(store.local().is_none());
        assert!(store.enabled());
        assert!(store.is_empty());
    }

    #[test]
    fn a_log_once_store_reports_a_failing_put_as_success_and_logs_it_once() {
        let failing = Arc::new(Failing::default());
        let store = LogOnceStore::new(failing.clone());
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            for input in ["a", "b", "c"] {
                store
                    .put(Namespace::Fmt, &key(input), b"x")
                    .expect("a failed put is not fatal");
            }
        });
        assert_eq!(
            failing.0.load(Ordering::Relaxed),
            3,
            "every put still reaches the store"
        );
        let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert_eq!(log.matches("WARN").count(), 1, "one report, not one per entry: {log}");
        assert!(log.contains("unreachable"), "the report names the cause: {log}");
    }

    #[test]
    fn a_log_once_store_passes_a_store_through() {
        let store = LogOnceStore::new(Arc::new(MemoryStore::default()));
        let key = key("a");
        store.put(Namespace::Fmt, &key, b"kept").unwrap();
        assert_eq!(store.get(Namespace::Fmt, &key).as_deref(), Some(&b"kept"[..]));
        assert!(store.local().is_none());
        assert!(store.enabled());
    }

    #[test]
    fn the_local_store_offers_a_fast_path_and_is_a_store_like_any_other() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cache");
        let store: Arc<dyn CacheStore> = Arc::new(LocalDirStore::open(root.clone(), true).unwrap());
        let key = key("a");
        store.put(Namespace::Fmt, &key, b"kept").unwrap();
        assert_eq!(store.get(Namespace::Fmt, &key).as_deref(), Some(&b"kept"[..]));
        assert_eq!(store.local().map(LocalFastPath::root), Some(root.as_path()));
        assert!(store.enabled());
    }

    #[test]
    fn a_disabled_local_store_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalDirStore::open(dir.path().join("cache"), false).unwrap();
        assert!(!CacheStore::enabled(&store));
        let key = key("a");
        store.put(Namespace::Fmt, &key, b"dropped").unwrap();
        assert_eq!(CacheStore::get(&store, Namespace::Fmt, &key), None);
    }

    /// A store supplied to several runs keeps one stat index per namespace. What an earlier run
    /// flushed must answer a later run, or every reused store re-reads the file and misses.
    #[test]
    fn a_reused_local_store_finds_records_an_earlier_run_flushed() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalDirStore::open(dir.path().join("cache"), true).unwrap();
        let path = PathKey::of(Path::new("a.py"));
        let record = Record {
            stat: FileStat::synthetic(3, 1, 1, 1),
            scope: PlanKey::builder(Namespace::Lint).finish(),
            confirmed: Vec::new(),
            digest: ContentDigest::of(b"abc"),
            verdict: Verdict::Clean,
            replayable: true,
            segments: Vec::new(),
            lines: Default::default(),
        };
        store.stat_index(Namespace::Lint).put(path, record.clone());
        store.flush_stat_indexes().unwrap();
        assert_eq!(
            store.stat_index(Namespace::Lint).get(&path).as_deref(),
            Some(&record),
            "a run on the reused store answers from what the earlier one flushed"
        );
    }
}
