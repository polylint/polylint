//! [`ComponentHost`]: the manager, the connector and one slot per component.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use alef_component_abi::AlefHostApiV1;
use alef_component_runtime::{
    ArtifactCache, ComponentLock, ComponentManager, ComponentStatus, DownloadOptions, HostServices, ProgressCallback,
    target::host_target,
};
use anyhow::Context;
use poly_component_protocol::{Describe, WireEngineDesc};
use poly_config::network::{component_cache_dir, component_store_override, component_url};
use poly_config::run_control::RunControl;
use poly_config::v2::{ComponentIsolation, Isolation};

use crate::artifact_source::ArtifactSource;
use crate::engine::ComponentEngine;
use crate::ensure::Shared;
use crate::replay::SessionReplay;
use crate::slot::{ComponentSlot, InitParams, RetryPolicy};
use crate::store::{NO_INSTALL_URL, Route, StoreRoot, Stores};
use crate::transport::{AlefConnector, TransportConnector};

/// Digest used for the version of an engine whose component has no lock entry for this target.
const NO_LOCK_DIGEST: &str = "0000000000000000";

/// What [`ComponentHost::new`] needs.
pub struct HostOptions {
    /// The embedded component lock, as JSON.
    pub lock_json: String,
    /// Cache root for downloaded components; `POLY_COMPONENT_CACHE` overrides it.
    pub cache_root: PathBuf,
    /// Never touch the network: a component missing from the cache fails to load.
    pub offline: bool,
    /// Target triple to select lock entries for; `None` is the host's own
    /// ([`alef_component_runtime::target::host_target`]).
    pub target: Option<String>,
    /// Called with `(bytes_done, bytes_total)` while an archive downloads.
    pub progress: Option<ProgressCallback>,
    /// Settings sent to each component with `Init`.
    pub init: InitParams,
    /// Refuse to load a component [`ComponentHost::ensure`] did not report usable. The runner
    /// sets this so a worker thread can only load, never install.
    pub gate_loads: bool,
    /// What the components this host loads may call back into (the component ABI's host service
    /// table). `None` leaves the table empty, so a component sees every service as unsupported.
    pub services: Option<Arc<dyn HostServices>>,
    /// Components that are executables speaking alef's framed stdio protocol rather than dylibs
    /// (the index's `kind = "sidecar"`).
    pub sidecars: Vec<String>,
    /// Deadline for one call to a sidecar; `None` keeps alef's default of 30 seconds. A
    /// [`control`](Self::control) with a deadline caps it at the time left in the run.
    pub sidecar_timeout: Option<Duration>,
    /// How this host loads its components: in-process (the default) or as child processes, plus
    /// the per-component overrides and the sidecar respawn budget. A component with no executable
    /// form cannot be loaded under [`Isolation::Process`] and is reported through `on_missing`
    /// instead.
    pub isolation: ComponentIsolation,
    /// The run this host serves, so a blocked sidecar call returns when the run is cancelled or
    /// its deadline passes instead of waiting for `sidecar_timeout`.
    pub control: Option<RunControl>,
    /// Accept a lock with no public keys although it lists components (tests and tools that
    /// install unsigned archives). The unsigned development lock is accepted without this.
    pub allow_unsigned: bool,
    /// Read-only stores searched before the cache; `POLY_COMPONENT_STORE` replaces them. See
    /// [`HostOptions::with_stores`].
    pub stores: Vec<PathBuf>,
    /// Where archives to install come from. `None` keeps the manager's own HTTP(S) download,
    /// which honours `POLY_COMPONENT_MIRROR`; a source replaces it, and integrity is still
    /// checked against the lock.
    pub artifact_source: Option<Arc<dyn ArtifactSource>>,
    /// Extra load attempts after the first for a component that fails to load, including one
    /// that panics while loading. Zero, the default, attempts once and remembers the failure.
    pub retries: u32,
    /// How long to wait between two load attempts; zero retries immediately.
    pub retry_delay: Duration,
}

impl HostOptions {
    /// Options with defaults for everything but the lock and the cache root.
    #[must_use]
    pub fn new(lock_json: impl Into<String>, cache_root: impl Into<PathBuf>) -> Self {
        Self {
            lock_json: lock_json.into(),
            cache_root: cache_root.into(),
            offline: false,
            target: None,
            progress: None,
            init: InitParams::default(),
            gate_loads: false,
            services: None,
            sidecars: Vec::new(),
            sidecar_timeout: None,
            isolation: ComponentIsolation::default(),
            control: None,
            allow_unsigned: false,
            stores: Vec::new(),
            artifact_source: None,
            retries: 0,
            retry_delay: Duration::ZERO,
        }
    }

    /// Search the read-only `stores` (pre-seeded, possibly root-owned directories) before the
    /// writable cache, in order. A component found in one is verified against the lock on use and
    /// never installed over; nothing in a store is created, tightened or written.
    #[must_use]
    pub fn with_stores(mut self, stores: impl IntoIterator<Item = PathBuf>) -> Self {
        self.stores = stores.into_iter().collect();
        self
    }
}

/// Where a component is served from, as [`ComponentHost::serving_root`] reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServingRoot {
    /// A read-only store.
    Store(PathBuf),
    /// The writable component cache.
    Cache(PathBuf),
}

impl ServingRoot {
    /// The root directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Store(path) | Self::Cache(path) => path,
        }
    }

    /// `store` or `cache`.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Store(_) => "store",
            Self::Cache(_) => "cache",
        }
    }
}

/// The manager settings every root shares: what a loaded component may call and how a sidecar runs.
struct ManagerSettings {
    services: Option<Arc<dyn HostServices>>,
    sidecars: Vec<String>,
    sidecar_timeout: Option<Duration>,
    isolation: ComponentIsolation,
    replay: Arc<SessionReplay>,
    control: Option<RunControl>,
}

impl ManagerSettings {
    fn apply(&self, mut manager: ComponentManager) -> ComponentManager {
        if let Some(services) = &self.services {
            manager = manager.with_host_services(Arc::clone(services));
        }
        for id in &self.sidecars {
            manager = manager.with_stdio_component(id.clone());
        }
        // A respawn replays `Init` and the registered configs through alef's session seam; without
        // one a restarted child is not usable, which is why the budget defaulted to zero before
        // ADR 0111.
        manager = manager
            .with_sidecar_restart_budget(self.isolation.sidecar_restarts)
            .with_sidecar_session(self.replay.setup());
        let timeout = self.effective_timeout();
        if let Some(timeout) = timeout {
            manager = manager.with_sidecar_timeout(timeout);
        }
        manager
    }

    /// The per-call sidecar deadline: the configured one (alef's 30 s default when none is set),
    /// capped by the run's remaining time so a child still hung at the deadline is killed then
    /// rather than up to `sidecar_timeout` later.
    fn effective_timeout(&self) -> Option<Duration> {
        const DEFAULT: Duration = Duration::from_secs(30);
        let configured = self.sidecar_timeout.unwrap_or(DEFAULT);
        let remaining = self.control.as_ref().and_then(RunControl::deadline).map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1))
        });
        match remaining {
            Some(remaining) => Some(configured.min(remaining)),
            None => self.sidecar_timeout,
        }
    }
}

/// A manager over each store directory that only verifies and loads: offline, never trusting the
/// stamp, and unable to install (see [`NO_INSTALL_URL`]).
fn open_stores(
    lock: &ComponentLock,
    target: &str,
    dirs: &[PathBuf],
    settings: &ManagerSettings,
) -> anyhow::Result<Stores> {
    let mut roots = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let path = crate::store::vet_root(dir)?;
        let manager = ComponentManager::from_lock(lock.clone(), path.clone(), target, AlefHostApiV1::EMPTY)
            .context("the embedded component lock was rejected")?
            .offline(true)
            .with_url_override(|_| NO_INSTALL_URL.to_owned())
            .with_verified_stamp(false);
        roots.push(StoreRoot {
            path,
            manager: Arc::new(settings.apply(manager)),
        });
    }
    Ok(Stores::new(roots))
}

/// Loads components lazily and hands out their engines.
///
/// A component is loaded the first time one of its engines needs it, never unloaded, and a failed
/// load is remembered for the rest of the host's life unless [`ComponentHost::reset`] forgets it.
pub struct ComponentHost {
    pub(crate) manager: Arc<ComponentManager>,
    pub(crate) connector: Arc<dyn TransportConnector>,
    pub(crate) offline: bool,
    pub(crate) verifier: ArtifactCache,
    pub(crate) source: Option<Arc<dyn ArtifactSource>>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) stores: Arc<Stores>,
    /// Why the writable cache cannot be used, when read-only stores let the host run without it.
    /// Nothing served from the cache is then loaded: a store-only deployment must not read an
    /// unvetted root, and a missing component stays unavailable instead of reading as present.
    pub(crate) cache_unavailable: Option<String>,
    /// Whether alef's verified stamp is trusted under the cache root.
    pub(crate) stamp: bool,
    /// Digests of cached libraries already verified by [`ComponentHost::check_cache`] under a root
    /// that has no stamp, so each is hashed once per process.
    pub(crate) checked: Mutex<HashSet<String>>,
    sidecars: HashSet<String>,
    isolation: ComponentIsolation,
    control: Option<RunControl>,
    replay: Arc<SessionReplay>,
    init: InitParams,
    retry: RetryPolicy,
    slots: Mutex<HashMap<String, Arc<ComponentSlot>>>,
}

impl ComponentHost {
    /// A host over the embedded lock, connecting through alef ([`AlefConnector`]).
    ///
    /// Downloads honour `POLY_COMPONENT_MIRROR` (the origin of each lock URL is replaced, the
    /// path kept; integrity is still checked against the lock) and `POLY_COMPONENT_CACHE`.
    /// Installed libraries are trusted through their verified stamp, except under a
    /// `POLY_COMPONENT_CACHE` override or a cache directory others can write.
    ///
    /// # Errors
    ///
    /// When the lock is not valid JSON, has an unsupported schema or repeats an entry, lists
    /// components it embeds no signing key for, or when no target is given and the host has none;
    /// on unix, when the cache root is not owned by the current user and cannot be tightened to
    /// 0700, or when it cannot be created, and no store is configured. A host with a store starts
    /// even when the cache cannot be used: the stores then serve every component, and one they
    /// lack is unavailable rather than downloaded.
    pub fn new(options: HostOptions) -> anyhow::Result<Self> {
        let lock: ComponentLock =
            serde_json::from_str(&options.lock_json).context("the embedded component lock is not valid")?;
        let target = match options.target {
            Some(target) => target,
            None => host_target()
                .context("no components are published for this platform")?
                .to_owned(),
        };
        crate::trust::check_lock(&lock, options.allow_unsigned)?;
        let store_dirs = component_store_override().unwrap_or(options.stores);
        let cache_override = component_cache_dir();
        let requested_cache = cache_override.clone().unwrap_or_else(|| options.cache_root.clone());
        // A pre-seeded image runs with no writable home, so the cache may be impossible to create
        // or may belong to root. Stores serve such a run; only a host with nothing else is refused.
        let (cache_root, stamp, cache_unavailable) = match crate::cache_dir::resolve(options.cache_root, cache_override)
        {
            Ok(cache) => (cache.path, cache.stamp, None),
            Err(error) if store_dirs.is_empty() => return Err(error),
            Err(error) => (requested_cache, false, Some(format!("{error:#}"))),
        };
        let verifier = crate::integrity::verifier(&lock, cache_root.clone(), stamp);
        let mut downloads = DownloadOptions::default();
        if let Some(progress) = options.progress {
            downloads = downloads.with_progress(move |done, total| progress(done, total));
        }
        let replay = Arc::new(SessionReplay::default());
        let settings = ManagerSettings {
            services: options.services,
            sidecars: options.sidecars,
            sidecar_timeout: options.sidecar_timeout,
            isolation: options.isolation.clone(),
            replay: Arc::clone(&replay),
            control: options.control.clone(),
        };
        let stores = open_stores(&lock, &target, &store_dirs, &settings)?;
        let manager = ComponentManager::from_lock(lock, cache_root, target, AlefHostApiV1::EMPTY)
            .context("the embedded component lock was rejected")?
            .offline(options.offline)
            .with_download_options(downloads)
            .with_url_override(|entry| component_url(&entry.url))
            .with_verified_stamp(stamp);
        let manager = settings.apply(manager);
        Ok(Self {
            manager: Arc::new(manager),
            connector: Arc::new(
                AlefConnector::with_sidecars(settings.sidecars.iter().cloned()).with_control(options.control.clone()),
            ),
            sidecars: settings.sidecars.into_iter().collect(),
            isolation: options.isolation,
            control: options.control,
            replay,
            offline: options.offline,
            verifier,
            stores: Arc::new(stores),
            cache_unavailable,
            stamp,
            checked: Mutex::new(HashSet::new()),
            source: options.artifact_source,
            shared: Arc::new(Shared::new(options.gate_loads)),
            init: options.init,
            retry: RetryPolicy {
                retries: options.retries,
                delay: options.retry_delay,
            },
            slots: Mutex::new(HashMap::new()),
        })
    }

    /// Replace how loaded components are reached (tests, or the generated alef proxy).
    #[must_use]
    pub fn with_connector(mut self, connector: Arc<dyn TransportConnector>) -> Self {
        self.connector = connector;
        self
    }

    /// The underlying manager, for cache maintenance and status.
    ///
    /// # Errors
    ///
    /// When the host started without a usable cache, which a read-only store allows: there is no
    /// cache to maintain.
    pub fn manager(&self) -> anyhow::Result<&Arc<ComponentManager>> {
        self.cache_manager()
    }

    /// The cache's manager, or why nothing served from the cache can be used.
    pub(crate) fn cache_manager(&self) -> anyhow::Result<&Arc<ComponentManager>> {
        match &self.cache_unavailable {
            Some(reason) => Err(anyhow::anyhow!("the component cache is unavailable: {reason}")),
            None => Ok(&self.manager),
        }
    }

    /// Where `component_id` stands in the store that holds it, else in the cache, without loading
    /// it. A copy a store holds but cannot be verified or trusted reads as cached, so
    /// [`ComponentHost::check_cache`] can name what is wrong with it.
    ///
    /// # Errors
    ///
    /// When the lock has no entry for it on this target, or when the host has no usable cache and
    /// no store holds it.
    pub fn status(&self, component_id: &str) -> anyhow::Result<ComponentStatus> {
        Ok(match self.stores.route(component_id) {
            Route::Cache => self.cache_manager()?.status(component_id)?,
            Route::Store(root) => root.manager.status(component_id)?,
            Route::Rejected(_) => ComponentStatus::Cached,
        })
    }

    /// The manager that loads `component_id`: the store's when a store serves it, else the cache's.
    pub(crate) fn manager_for(&self, component_id: &str) -> anyhow::Result<Arc<ComponentManager>> {
        match self.stores.route(component_id) {
            Route::Store(root) => Ok(Arc::clone(&root.manager)),
            Route::Cache => self.cache_manager().map(Arc::clone),
            Route::Rejected(detail) => Err(anyhow::anyhow!(detail)),
        }
    }

    /// The read-only stores this host searches, in order.
    #[must_use]
    pub fn store_roots(&self) -> Vec<PathBuf> {
        self.stores.paths().into_iter().map(Path::to_path_buf).collect()
    }

    /// The root that serves `component_id`: the store holding a verified copy, else the cache
    /// root when it holds the component. `None` when nothing holds it, a store holds a copy
    /// that is not usable, or the host has no usable cache. Verifies a store's copy the first
    /// time it is asked about it.
    #[must_use]
    pub fn serving_root(&self, component_id: &str) -> Option<ServingRoot> {
        match self.stores.route(component_id) {
            Route::Store(root) => Some(ServingRoot::Store(root.path.clone())),
            Route::Rejected(_) => None,
            Route::Cache => match self.cache_manager().ok()?.status(component_id) {
                Ok(ComponentStatus::Ready | ComponentStatus::Cached) => {
                    Some(ServingRoot::Cache(self.manager.cache_root().to_path_buf()))
                }
                _ => None,
            },
        }
    }

    /// The directory holding the installed object of `component_id`, in the serving root.
    #[must_use]
    pub fn object_path(&self, component_id: &str) -> Option<PathBuf> {
        match self.stores.route(component_id) {
            Route::Store(root) => root.manager.cache_path(component_id).ok(),
            Route::Cache | Route::Rejected(_) => self
                .cache_manager()
                .ok()
                .and_then(|manager| manager.cache_path(component_id).ok()),
        }
    }

    /// The version `component_id` is locked at for this target, if the lock has an entry.
    #[must_use]
    pub fn locked_version(&self, component_id: &str) -> Option<String> {
        self.manager
            .lock_entry(component_id)
            .ok()
            .map(|entry| entry.identity.version.clone())
    }

    /// The lock digest of `component_id` for this target, if the lock has one.
    #[must_use]
    pub fn lock_sha256(&self, component_id: &str) -> Option<String> {
        self.manager
            .lock_entry(component_id)
            .ok()
            .map(|entry| entry.sha256.clone())
    }

    /// Whether `component_id` must run in a child process under this host's isolation settings.
    pub(crate) fn loads_out_of_process(&self, component_id: &str) -> bool {
        self.isolation.for_component(component_id) == Isolation::Process
    }

    /// Whether `component_id` has an executable form (its index entry is a sidecar), which is what
    /// a process-isolated component needs.
    pub(crate) fn has_executable_form(&self, component_id: &str) -> bool {
        self.sidecars.contains(component_id)
    }

    /// The component's slot, created on first request. `expected` (the index entry set) is used
    /// only by the call that creates the slot.
    ///
    /// # Errors
    ///
    /// When the lock has no entry for `component_id` on this target, or when the component is
    /// process-isolated and has no executable form to run.
    pub fn slot(&self, component_id: &str, expected: Option<Describe>) -> anyhow::Result<Arc<ComponentSlot>> {
        self.manager
            .lock_entry(component_id)
            .with_context(|| format!("component `{component_id}` is not in the lock"))?;
        if self.loads_out_of_process(component_id) && !self.has_executable_form(component_id) {
            anyhow::bail!(
                "component `{component_id}` has no executable form to run under `[components] isolation = \"process\"`; \
                 set `[components] isolation = \"in-process\"` (or an override for `{component_id}`), or use a build \
                 of the component with an executable form"
            );
        }
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = slots.get(component_id) {
            return Ok(Arc::clone(slot));
        }
        let cache = Arc::clone(&self.manager);
        let cache_unavailable = self.cache_unavailable.clone();
        let stores = Arc::clone(&self.stores);
        let connector = Arc::clone(&self.connector);
        let shared = Arc::clone(&self.shared);
        let id = component_id.to_owned();
        let slot = ComponentSlot::lazy(component_id, expected, self.init.clone(), self.retry, move || {
            let transport = match shared.take_connected(&id) {
                Some(transport) => transport,
                None => {
                    anyhow::ensure!(
                        shared.may_load(&id),
                        "component `{id}` was not made available before the run was planned; loading never installs"
                    );
                    let manager = match stores.route(&id) {
                        Route::Store(root) => Arc::clone(&root.manager),
                        Route::Rejected(detail) => return Err(anyhow::anyhow!(detail)),
                        Route::Cache => match &cache_unavailable {
                            Some(reason) => {
                                return Err(anyhow::anyhow!("the component cache is unavailable: {reason}"));
                            }
                            None => Arc::clone(&cache),
                        },
                    };
                    connector.connect(&manager, &id)?
                }
            };
            crate::loaded::record(&id);
            Ok(transport)
        })
        .with_run(self.control.clone(), Some(Arc::clone(&self.replay)));
        slots.insert(component_id.to_owned(), Arc::clone(&slot));
        Ok(slot)
    }

    /// Return a failed component to unloaded, so its next use loads it again.
    ///
    /// Only a failed slot is reset: a ready one holds a live connection the engines of the host
    /// may be using, and forgetting it would load a second copy, not unload the component. A
    /// component with no slot, or one that never failed, changes nothing. Returns whether this
    /// call reset a slot.
    ///
    /// This forgets the slot's load failure only. A host built with [`HostOptions::gate_loads`]
    /// still refuses a component [`ComponentHost::ensure`] did not report usable, and `ensure`
    /// remembers its own answer.
    ///
    /// A host that started without a usable cache (a store-only run) resets nothing there: no
    /// cache was opened, so that is a no-op rather than an error, and a reset slot's next load
    /// fails with the same unavailable-cache message.
    pub fn reset(&self, component_id: &str) -> bool {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.get(component_id).is_some_and(|slot| slot.reset())
    }

    /// [`ComponentHost::reset`] for every component; returns how many failed slots were reset. A
    /// host without a usable cache has no cache state to reset, so this only touches slots and is
    /// never an error.
    pub fn reset_all(&self) -> usize {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.values().filter(|slot| slot.reset()).count()
    }

    /// The proxy for one engine of `component_id`; its component loads on first use.
    ///
    /// # Errors
    ///
    /// When the component is not in the lock or `desc` is malformed.
    pub fn engine(
        &self,
        component_id: &str,
        desc: &WireEngineDesc,
        expected: Option<Describe>,
    ) -> anyhow::Result<ComponentEngine> {
        let slot = self.slot(component_id, expected)?;
        let sha = self.lock_sha256(component_id).context("component has no lock entry")?;
        let engine = ComponentEngine::new(component_id, desc, &sha, slot)?;
        Ok(if self.sidecars.contains(component_id) {
            engine
                .with_max_file_bytes(poly_component_protocol::sidecar::MAX_FILE_BYTES)
                .with_lf_output()
        } else {
            engine
        })
    }

    /// The stand-in for an engine whose component cannot be used; see
    /// [`ComponentEngine::unavailable`]. A component with no lock entry on this target reports
    /// an all-zero digest in its version.
    ///
    /// # Errors
    ///
    /// When `desc` is malformed.
    pub fn unavailable_engine(
        &self,
        component_id: &str,
        desc: &WireEngineDesc,
        reason: impl Into<String>,
    ) -> anyhow::Result<ComponentEngine> {
        let sha = self
            .lock_sha256(component_id)
            .unwrap_or_else(|| NO_LOCK_DIGEST.to_owned());
        ComponentEngine::unavailable(component_id, desc, &sha, reason)
    }

    /// Like [`ComponentHost::unavailable_engine`], but the engine fails each file instead of
    /// declining it (see [`ComponentEngine::unavailable_failing`]).
    ///
    /// # Errors
    ///
    /// When `desc` is malformed.
    pub fn unavailable_failing_engine(
        &self,
        component_id: &str,
        desc: &WireEngineDesc,
        reason: impl Into<String>,
    ) -> anyhow::Result<ComponentEngine> {
        let sha = self
            .lock_sha256(component_id)
            .unwrap_or_else(|| NO_LOCK_DIGEST.to_owned());
        ComponentEngine::unavailable_failing(component_id, desc, &sha, reason)
    }

    /// Like [`ComponentHost::unavailable_engine`], but the engine only declines
    /// (see [`ComponentEngine::unavailable_declining`]).
    ///
    /// # Errors
    ///
    /// When `desc` is malformed.
    pub fn unavailable_declining_engine(
        &self,
        component_id: &str,
        desc: &WireEngineDesc,
        reason: impl Into<String>,
    ) -> anyhow::Result<ComponentEngine> {
        let sha = self
            .lock_sha256(component_id)
            .unwrap_or_else(|| NO_LOCK_DIGEST.to_owned());
        ComponentEngine::unavailable_declining(component_id, desc, &sha, reason)
    }
}
