//! Making components available before a run plans, and keeping every later load offline.
//!
//! [`ComponentHost::ensure`] is the only place a component is installed. A host built with
//! [`HostOptions::gate_loads`](crate::HostOptions::gate_loads) refuses to load any component
//! `ensure` did not report present, so the per-file workers, which only ever load, cannot reach
//! the network: an unensured component fails with a message instead.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use alef_component_runtime::{ComponentDeliveryMode, ComponentError, ComponentProvidedContract, ComponentStatus};
use anyhow::Context;

use crate::artifact_source::ArtifactRequest;
use crate::components_gen::{POLY_CONTRACT_HASH_HEX, POLY_FRONTEND_CONTRACT_HASH_HEX};
use crate::frontend::FRONTEND_CONTRACT;
use crate::host::ComponentHost;
use crate::integrity::CacheCheck;
use crate::store::Route;
use crate::transport::ComponentTransport;

/// Why a component cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableKind {
    /// Not installed, and the run is offline.
    Offline,
    /// Not installed, and `[components] install = "never"`.
    InstallNever,
    /// The download failed.
    DownloadFailed,
    /// The archive arrived but failed size, digest, signature or manifest verification.
    VerifyFailed,
    /// No artifact for this target, or its contract or ABI does not match this poly.
    Incompatible,
    /// `[components] isolation = "process"` asks for a child process, but this component has no
    /// executable form (its index entry is a dylib). It is never loaded in-process.
    NoExecutableForm,
}

impl UnavailableKind {
    /// The stable word reports use: `offline`, `install_never`, `download_failed`,
    /// `verify_failed`, `incompatible` or `no_executable_form`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::InstallNever => "install_never",
            Self::DownloadFailed => "download_failed",
            Self::VerifyFailed => "verify_failed",
            Self::Incompatible => "incompatible",
            Self::NoExecutableForm => "no_executable_form",
        }
    }

    /// Whether the component was never attempted because policy forbade it
    /// ([`Offline`](Self::Offline), [`InstallNever`](Self::InstallNever)): the cases
    /// `on_missing = "skip"` may turn into skips. An attempted install that failed is an error
    /// whatever `on_missing` says.
    #[must_use]
    pub const fn is_not_installed(self) -> bool {
        matches!(self, Self::Offline | Self::InstallNever)
    }

    /// Whether `on_missing = "skip"` may turn this into a skip. Besides the two policy kinds, a
    /// component that has no executable form cannot run in the mode the user asked for, and
    /// skipping it is the same explicit choice as skipping an uninstalled one (ADR 0111).
    #[must_use]
    pub const fn allows_skip(self) -> bool {
        matches!(self, Self::Offline | Self::InstallNever | Self::NoExecutableForm)
    }
}

/// A component that cannot be used, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    /// The category.
    pub kind: UnavailableKind,
    /// The underlying message; empty for the two policy kinds.
    pub detail: String,
}

impl Unavailable {
    /// The reason a report quotes: `component not installed: <name> (offline)` for a policy
    /// kind, `<kind>: <name>: <detail>` for a failure.
    #[must_use]
    pub fn reason(&self, component: &str) -> String {
        if self.kind.is_not_installed() {
            format!("component not installed: {component} ({})", self.kind.label())
        } else {
            format!("{}: {component}: {}", self.kind.label(), self.detail)
        }
    }
}

/// The outcome of [`ComponentHost::ensure`] for one component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// Already on disk and verified, or bundled: loads without the network.
    Present,
    /// Downloaded and verified by this run.
    InstalledNow,
    /// Cannot be used.
    Unavailable(Unavailable),
}

impl Availability {
    /// Whether the component can be loaded.
    #[must_use]
    pub const fn is_usable(&self) -> bool {
        matches!(self, Self::Present | Self::InstalledNow)
    }
}

/// State shared between a host and the loaders of its slots.
pub(crate) struct Shared {
    pub(crate) gate: bool,
    sealed: AtomicBool,
    ensured: Mutex<HashMap<String, Availability>>,
    repaired: Mutex<HashSet<String>>,
    connected: Mutex<HashMap<String, Arc<dyn ComponentTransport>>>,
}

impl Shared {
    pub(crate) fn new(gate: bool) -> Self {
        Self {
            gate,
            sealed: AtomicBool::new(false),
            ensured: Mutex::new(HashMap::new()),
            repaired: Mutex::new(HashSet::new()),
            connected: Mutex::new(HashMap::new()),
        }
    }

    fn recorded(&self, id: &str) -> Option<Availability> {
        self.ensured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    fn record(&self, id: &str, availability: Availability) -> Availability {
        self.ensured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), availability.clone());
        availability
    }

    fn mark_repaired(&self, id: &str) {
        self.repaired
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned());
    }

    fn was_repaired(&self, id: &str) -> bool {
        self.repaired
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(id)
    }

    /// The transport `ensure` already connected, handed over once.
    pub(crate) fn take_connected(&self, id: &str) -> Option<Arc<dyn ComponentTransport>> {
        self.connected.lock().unwrap_or_else(PoisonError::into_inner).remove(id)
    }

    /// Whether a slot may call the connector for `id`: always on an ungated host, otherwise only
    /// for a component `ensure` reported usable.
    pub(crate) fn may_load(&self, id: &str) -> bool {
        !self.gate || self.recorded(id).is_some_and(|a| a.is_usable())
    }
}

/// Classify an alef error by its stable kind. An error that is no [`ComponentError`] is a
/// download failure unless the archive is `installed`: then the connector got past the download
/// and failed its contract, `Init` or `describe` check.
fn classify(error: &anyhow::Error, installed: bool) -> Unavailable {
    let kind = match error.chain().find_map(|cause| cause.downcast_ref::<ComponentError>()) {
        Some(ComponentError::Offline { .. }) => UnavailableKind::Offline,
        Some(ComponentError::Download { .. } | ComponentError::Cancelled | ComponentError::Io(_)) => {
            UnavailableKind::DownloadFailed
        }
        None if installed => UnavailableKind::Incompatible,
        None => UnavailableKind::DownloadFailed,
        Some(
            ComponentError::ArtifactNotFound { .. }
            | ComponentError::ComponentsNotLocked { .. }
            | ComponentError::BundledComponentNotLoadable { .. }
            | ComponentError::ContractNotProvided { .. }
            | ComponentError::ContractHashMismatch
            | ComponentError::FeatureSetHashMismatch
            | ComponentError::IdentityMismatch { .. }
            | ComponentError::IncompatibleAbi { .. }
            | ComponentError::UnsupportedManifest
            | ComponentError::UnsupportedLockSchema(_)
            | ComponentError::SidecarProtocol(_)
            | ComponentError::SidecarStopped
            | ComponentError::SidecarTimeout
            | ComponentError::SidecarCall { .. }
            | ComponentError::UnsupportedTransport(_)
            | ComponentError::LibraryLoad { .. }
            | ComponentError::MissingEntrypoint(_)
            | ComponentError::InvalidDescriptor(_),
        ) => UnavailableKind::Incompatible,
        Some(_) => UnavailableKind::VerifyFailed,
    };
    Unavailable {
        kind,
        detail: format!("{error:#}"),
    }
}

/// The contracts this host speaks, by the name the lock records them under, with their hashes.
const HOST_CONTRACTS: [(&str, &str); 2] = [
    (poly_component_protocol::sidecar::CONTRACT, POLY_CONTRACT_HASH_HEX),
    (FRONTEND_CONTRACT, POLY_FRONTEND_CONTRACT_HASH_HEX),
];

/// Why a lock entry's `provides` disagree with the contracts this host speaks, or `None` when
/// every contract the host knows by name carries the hash it expects. A contract the host does not
/// know is left to the loader.
fn contract_mismatch(component_id: &str, provides: &[ComponentProvidedContract]) -> Option<String> {
    provides.iter().find_map(|provided| {
        let (_, expected) = HOST_CONTRACTS.iter().find(|(name, _)| *name == provided.contract)?;
        (!provided.contract_hash.eq_ignore_ascii_case(expected)).then(|| {
            format!(
                "component `{component_id}` was built against a different `{}` contract (lock {}, this build {expected}); \
                 use a component lock from the same release as this build",
                provided.contract, provided.contract_hash
            )
        })
    })
}

fn unavailable(kind: UnavailableKind, detail: impl Into<String>) -> Availability {
    Availability::Unavailable(Unavailable {
        kind,
        detail: detail.into(),
    })
}

/// Why `component_id` cannot be loaded under `[components] isolation = "process"`, and how to get
/// out. Shared by the pre-plan refusal and the slot so both name the same fix.
pub(crate) fn no_executable_form(component_id: &str) -> String {
    format!(
        "component `{component_id}` has no executable form to run under `[components] isolation = \"process\"`; \
         set `[components] isolation = \"in-process\"` (or an override for `{component_id}`), or use a build of the \
         component with an executable form"
    )
}

/// Which half of [`ensure_now`](ComponentHost::ensure) a source install failed in, so each keeps
/// its own classification: a source that cannot supply the bytes is a download failure, while
/// bytes that arrive and fail verification are `VerifyFailed` and an unusable lock stays
/// `Incompatible`.
enum FetchSourceError {
    Fetch(anyhow::Error),
    Install(anyhow::Error),
}

/// Classify a failure to obtain a component from the configured artifact source.
///
/// The source replaces the network fetch, so anything it cannot supply is a download failure; the
/// generic [`classify`] would read a typed [`ComponentError::ArtifactNotFound`] from the source as
/// `incompatible`, which describes a corrupt or unsupported component rather than a missing one.
/// The one exception is [`ComponentError::Offline`], which keeps its own kind.
fn fetch_source_unavailable(error: &anyhow::Error) -> Unavailable {
    let kind = if error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ComponentError>(),
            Some(ComponentError::Offline { .. })
        )
    }) {
        UnavailableKind::Offline
    } else {
        UnavailableKind::DownloadFailed
    };
    Unavailable {
        kind,
        detail: format!("{error:#}"),
    }
}

/// How [`ComponentHost::ensure`] installs a component that is not cached.
#[derive(Clone, Copy)]
enum Install {
    /// Download, verify, load and connect an engine component (the `poly` contract), keeping the
    /// connection for the slot that will use it.
    Connect,
    /// Download and verify only: a frontend is loaded, once, by [`ComponentHost::run_frontend`].
    Fetch,
}

impl Install {
    /// The stable word a telemetry event carries for the operation.
    fn label(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Fetch => "fetch",
        }
    }
}

impl ComponentHost {
    /// Make `component_id` usable: report it present, or install it.
    ///
    /// Present means the verified archive is already cached (or the component is bundled), so
    /// nothing is fetched and nothing is loaded. Otherwise, offline fails with
    /// [`UnavailableKind::Offline`], `allow_install = false` with
    /// [`UnavailableKind::InstallNever`], and anything else installs through the connector,
    /// classifying a failure. A connector that installs and then cannot connect (contract, `Init` or
    /// `describe` mismatch) is [`UnavailableKind::Incompatible`], not installed.
    ///
    /// The answer is remembered: a second call never fetches. After [`ComponentHost::seal`] a
    /// component not yet ensured is refused, so the call cannot be made late by accident.
    pub fn ensure(&self, component_id: &str, allow_install: bool) -> Availability {
        self.ensure_as(component_id, allow_install, Install::Connect)
    }

    /// [`ComponentHost::ensure`] for a frontend component (one providing the `poly_frontend`
    /// contract): the same present, offline, install-never and failure answers, but an install
    /// only downloads and verifies the archive. [`ComponentHost::run_frontend`] loads it.
    pub fn ensure_frontend(&self, component_id: &str, allow_install: bool) -> Availability {
        self.ensure_as(component_id, allow_install, Install::Fetch)
    }

    fn ensure_as(&self, component_id: &str, allow_install: bool, install: Install) -> Availability {
        if let Some(done) = self.shared.recorded(component_id) {
            return done;
        }
        if self.shared.sealed.load(Ordering::Acquire) {
            return unavailable(
                UnavailableKind::DownloadFailed,
                "components are installed only before a run is planned",
            );
        }
        let started = std::time::Instant::now();
        let availability = self.ensure_now(component_id, allow_install, install);
        let (operation, outcome) = match (install, &availability) {
            (Install::Connect, Availability::Present) => ("connect", "present"),
            (Install::Connect, Availability::InstalledNow) => ("connect", "installed"),
            (Install::Fetch, Availability::Present) => ("fetch", "present"),
            (Install::Fetch, Availability::InstalledNow) => ("fetch", "installed"),
            (_, Availability::Unavailable(unavailable)) => (install.label(), unavailable.kind.label()),
        };
        tracing::debug!(
            target: "poly.telemetry",
            metric = "component",
            component = component_id,
            operation,
            outcome,
            duration_ms = started.elapsed().as_secs_f64() * 1000.0,
            "component operation"
        );
        self.shared.record(component_id, availability)
    }

    // poly: allow[function-too-long, cyclomatic-complexity] one ordered ladder of availability checks with early returns
    fn ensure_now(&self, component_id: &str, allow_install: bool, install: Install) -> Availability {
        let entry = match self.manager.lock_entry(component_id) {
            Ok(entry) => entry,
            Err(error) => {
                return unavailable(
                    UnavailableKind::Incompatible,
                    format!("no artifact for this target: {error}"),
                );
            }
        };
        // A component with only a library form cannot satisfy a process-isolation request. Refuse
        // it before any download or store lookup, so it is reported through `on_missing` and never
        // silently loaded in-process.
        if self.loads_out_of_process(component_id) && !self.has_executable_form(component_id) {
            return unavailable(UnavailableKind::NoExecutableForm, no_executable_form(component_id));
        }
        // The lock records the contract each artifact was built against, so a mismatch is known
        // before anything is downloaded: the component is incompatible, not installed and then
        // broken. A sidecar is an executable that speaks the protocol over stdio and has no Rust
        // contract table to hash, so the hash its lock entry carries is not this host's to compare.
        if !self.has_executable_form(component_id)
            && let Some(detail) = contract_mismatch(component_id, &entry.provides)
        {
            return unavailable(UnavailableKind::Incompatible, detail);
        }
        match self.stores.route(component_id) {
            Route::Store(_) => return Availability::Present,
            Route::Rejected(detail) => return unavailable(UnavailableKind::VerifyFailed, detail),
            Route::Cache => {}
        }
        // Nothing served from a cache the host refused is usable, so a component the stores lack
        // stays unavailable instead of reading as present. One delivered bundled needs no cache.
        if let Err(reason) = self.cache_manager() {
            let bundled = self
                .manager
                .lock_entry(component_id)
                .is_ok_and(|entry| entry.mode == ComponentDeliveryMode::Bundled);
            if bundled {
                return Availability::Present;
            }
            if self.offline {
                return unavailable(UnavailableKind::Offline, "");
            }
            if !allow_install {
                return unavailable(UnavailableKind::InstallNever, "");
            }
            return unavailable(UnavailableKind::DownloadFailed, format!("{reason:#}"));
        }
        let mut repairing = false;
        match self.manager.status(component_id) {
            Ok(ComponentStatus::Ready | ComponentStatus::Bundled) => return Availability::Present,
            Ok(ComponentStatus::Cached) => match self.check_cache(component_id) {
                Ok(CacheCheck::Intact) => return Availability::Present,
                Ok(CacheCheck::Corrupt(detail)) => {
                    if let Some(refusal) = self.refuse_repair(component_id, allow_install, &detail) {
                        return refusal;
                    }
                    repairing = true;
                    tracing::warn!(component = component_id, "{detail}; downloading it again");
                }
                Ok(CacheCheck::NotCached) => {}
                Err(error) => return Availability::Unavailable(classify(&error, false)),
            },
            Ok(ComponentStatus::Unsupported { reason }) => return unavailable(UnavailableKind::Incompatible, reason),
            Ok(ComponentStatus::NotDownloaded) => {}
            Err(error) => return Availability::Unavailable(classify(&anyhow::Error::new(error), false)),
        }
        if self.offline {
            return unavailable(UnavailableKind::Offline, "");
        }
        if !allow_install {
            return unavailable(UnavailableKind::InstallNever, "");
        }
        if let Err(error) = self.fetch_from_source(component_id) {
            return Availability::Unavailable(match error {
                FetchSourceError::Fetch(error) => fetch_source_unavailable(&error),
                FetchSourceError::Install(error) => classify(&error, false),
            });
        }
        let installed = match install {
            Install::Connect => self.connector.connect(&self.manager, component_id).map(Some),
            Install::Fetch => self
                .manager
                .prefetch(&[component_id])
                .map(|_| None)
                .map_err(anyhow::Error::new),
        };
        match installed {
            Ok(transport) => {
                if let Some(transport) = transport {
                    crate::loaded::record(component_id);
                    self.shared
                        .connected
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(component_id.to_owned(), transport);
                }
                if repairing {
                    self.shared.mark_repaired(component_id);
                }
                Availability::InstalledNow
            }
            // `connect` installs and loads (`ensure_contract`), so a component that downloaded but
            // fails its contract check is unusable, not installed.
            Err(error) => {
                let installed = matches!(
                    self.manager.status(component_id),
                    Ok(ComponentStatus::Cached | ComponentStatus::Ready)
                );
                Availability::Unavailable(classify(&error, installed))
            }
        }
    }

    /// Install `component_id` from the configured [`ArtifactSource`](crate::ArtifactSource), if
    /// any. The stream goes through the same verified install the manager's own download ends in
    /// (size, SHA-256, signature, manifest), so a source cannot change what is accepted; the
    /// connector or prefetch that follows then finds the component cached and fetches nothing.
    fn fetch_from_source(&self, component_id: &str) -> Result<(), FetchSourceError> {
        let Some(source) = &self.source else {
            return Ok(());
        };
        let entry = self
            .manager
            .lock_entry(component_id)
            .map_err(|error| FetchSourceError::Install(error.into()))?;
        let reader = source
            .fetch(&ArtifactRequest::from_entry(entry))
            .with_context(|| format!("the artifact source could not supply component `{component_id}`"))
            .map_err(FetchSourceError::Fetch)?;
        self.verifier
            .install_from_reader(entry, reader)
            .map_err(|error| FetchSourceError::Install(error.into()))?;
        Ok(())
    }

    /// Why a corrupt cached copy cannot be re-downloaded now, or `None` when it can.
    fn refuse_repair(&self, component_id: &str, allow_install: bool, detail: &str) -> Option<Availability> {
        let remedy = if self.offline {
            format!("run `poly components install {component_id}` without --offline to repair it")
        } else if !allow_install {
            format!(
                "run `poly components install {component_id}` to repair it (`[components] install = \"never\"` forbids doing so during a run)"
            )
        } else {
            return None;
        };
        Some(unavailable(
            UnavailableKind::VerifyFailed,
            format!("{detail}; {remedy}"),
        ))
    }

    /// Whether this host found the cached copy of `component_id` corrupt and downloaded it again
    /// during [`ComponentHost::ensure`].
    #[must_use]
    pub fn was_repaired(&self, component_id: &str) -> bool {
        self.shared.was_repaired(component_id)
    }

    /// Refuse every later install: components are ensured before planning and never again.
    pub fn seal(&self) {
        self.shared.sealed.store(true, Ordering::Release);
    }

    /// What [`ComponentHost::ensure`] reported for `component_id`, if it has run.
    #[must_use]
    pub fn availability(&self, component_id: &str) -> Option<Availability> {
        self.shared.recorded(component_id)
    }
}
