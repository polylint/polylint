//! The state and policy of one run, held by the run instead of the process.
//!
//! Trust mode, offline mode and `--set` overrides are process-wide statics for the CLI, which
//! makes one run per process. A process that starts many runs (`poly mcp`, an editor integration,
//! concurrent hook runs) needs each run to carry its own. A [`RunContext`] is that carrier: build
//! one with [`RunContext::builder`], hand it to the run, and every read below the runner answers
//! it instead of the statics.
//!
//! The context travels as a thread-local, like the run root (ADR 0073), because the engine
//! methods carry no run context. The runner pins it on every worker of a pool it dedicates to the
//! run ([`pin`]); a caller that loads a config for the run enters it on its own thread
//! ([`RunContext::enter`]). Where nothing is pinned every reader answers the process statics, so a
//! run without a context behaves exactly as before.
//!
//! The context also carries **services** the embedding host attaches by type
//! ([`RunContextBuilder::service`] / [`RunContext::service`]). They are how a crate above this one
//! injects run state without a process-wide static: `poly-engine-api`'s `EngineSources` is one,
//! and it is the supported path for adding engines to a run (ADR 0104).

use std::any::Any;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use crate::merge::merge_tables;
use crate::trust::TrustMode;

thread_local! {
    static PINNED: RefCell<Option<Arc<RunContext>>> = const { RefCell::new(None) };
}

/// The per-run state and policy that replace the process-wide statics.
///
/// Cheap to clone. New per-run state is added as private fields with a builder method each, so
/// adding one is not a breaking change.
///
/// # Examples
///
/// A context states its trust mode up front; a builder without one does not compile:
///
/// ```compile_fail,E0061
/// let _ = poly_config::RunContext::builder();
/// ```
///
/// The type cannot be built by a struct literal outside this crate:
///
/// ```compile_fail,E0451
/// let _ = poly_config::RunContext { trust: poly_config::trust::TrustMode::Enforce };
/// ```
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct RunContext {
    trust: TrustMode,
    offline: bool,
    overrides: Option<Arc<toml::Table>>,
    /// Per-run services the host attached, addressed by their concrete type.
    services: Services,
}

/// The per-run services a host attached, stored type-erased.
///
/// `poly-config` sits below the crates that define a service (the engine contract, the cache
/// store), so it cannot name one. A service is therefore stored as [`Any`] and read back by the
/// type that put it there: `poly-engine-api`'s `EngineSources` is the one such service today.
/// One slot per type, so attaching a second service of a type replaces the first.
#[derive(Clone, Default)]
struct Services(Vec<Arc<dyn Any + Send + Sync>>);

impl std::fmt::Debug for Services {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A service is opaque here: its name would say more than its contents ever could.
        f.debug_struct("Services").field("attached", &self.0.len()).finish()
    }
}

impl Services {
    fn get<T: Any>(&self) -> Option<&T> {
        self.0.iter().find_map(|service| service.downcast_ref::<T>())
    }

    fn set<T: Any + Send + Sync>(&mut self, service: Arc<T>) {
        self.0.retain(|existing| !(**existing).is::<T>());
        self.0.push(service);
    }
}

impl RunContext {
    /// A context for a library caller. `trust` is required so the caller always states whether a
    /// repository's exec-capable keys are honoured. Offline mode is off and no overrides apply
    /// until the builder says otherwise; the process flags and environment are not consulted.
    #[must_use]
    pub fn builder(trust: TrustMode) -> RunContextBuilder {
        RunContextBuilder {
            trust,
            offline: false,
            layers: Vec::new(),
            services: Services::default(),
        }
    }

    /// A snapshot of the process-level state as it is now: the trust mode set by
    /// [`trust::set_mode`](crate::trust::set_mode), offline mode from `--offline` and
    /// `POLY_OFFLINE`, and the `--set` overrides. What the CLI runs with.
    #[must_use]
    pub fn from_process() -> Self {
        Self {
            trust: crate::trust::process_mode(),
            offline: crate::network::process_offline(),
            overrides: crate::overrides::process_overrides(),
            services: Services::default(),
        }
    }

    /// How a repository's exec-capable config keys are treated in this run.
    #[must_use]
    pub fn trust(&self) -> TrustMode {
        self.trust
    }

    /// Whether this run must not touch the network.
    #[must_use]
    pub fn offline(&self) -> bool {
        self.offline
    }

    /// The `--set` overrides of this run, merged, if any.
    #[must_use]
    pub fn overrides(&self) -> Option<&toml::Table> {
        self.overrides.as_deref()
    }

    pub(crate) fn overrides_shared(&self) -> Option<Arc<toml::Table>> {
        self.overrides.clone()
    }

    /// The per-run service of type `T` the host attached, if any.
    ///
    /// Services are how a crate above this one injects run state without a process-wide static:
    /// the crate defines the service type, attaches it with [`RunContextBuilder::service`], and
    /// reads it back here.
    #[must_use]
    pub fn service<T: Any>(&self) -> Option<&T> {
        self.services.get()
    }

    /// Pin this context on the calling thread until the returned guard is dropped, so a config
    /// loaded or a run started there reads this context. Restores the previous one on drop.
    pub fn enter(self: &Arc<Self>) -> Entered {
        let previous = PINNED.with(|slot| slot.replace(Some(Arc::clone(self))));
        Entered::new(previous)
    }

    /// Clear whatever context is pinned on the calling thread until the returned guard is dropped,
    /// so reads there answer the process statics, as a worker of a run without a context does.
    pub fn leave() -> Entered {
        Entered::new(PINNED.with(|slot| slot.take()))
    }
}

impl Default for RunContext {
    /// The same as [`RunContext::from_process`].
    fn default() -> Self {
        Self::from_process()
    }
}

/// Builds a [`RunContext`]; see [`RunContext::builder`].
#[derive(Debug, Clone)]
pub struct RunContextBuilder {
    trust: TrustMode,
    offline: bool,
    layers: Vec<toml::Table>,
    services: Services,
}

impl RunContextBuilder {
    /// Forbid network access for the run.
    #[must_use]
    pub fn offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    /// Add `--set`-style override layers, merged in order over any added before: a later layer
    /// wins. See [`parse_set`](crate::parse_set).
    #[must_use]
    pub fn overrides(mut self, layers: impl IntoIterator<Item = toml::Table>) -> Self {
        self.layers.extend(layers);
        self
    }

    /// Attach a per-run service of type `T`, replacing any service of that type attached before.
    ///
    /// The run reads it back with [`RunContext::service`]. A crate above this one defines the
    /// service and, where a host should not have to name the type, an extension trait that builds
    /// it (see `poly_engine_api::EngineSourceBuilder`).
    #[must_use]
    pub fn service<T: Any + Send + Sync>(mut self, service: Arc<T>) -> Self {
        self.services.set(service);
        self
    }

    /// The service of type `T` attached to this builder so far, if any.
    ///
    /// Lets an extension trait add to a service that accumulates (a list of engine sources) rather
    /// than replace it.
    #[must_use]
    pub fn attached<T: Any>(&self) -> Option<&T> {
        self.services.get()
    }

    /// The finished context.
    #[must_use]
    pub fn build(self) -> RunContext {
        let mut merged = toml::Table::new();
        for layer in self.layers {
            merge_tables(&mut merged, layer);
        }
        RunContext {
            trust: self.trust,
            offline: self.offline,
            overrides: (!merged.is_empty()).then(|| Arc::new(merged)),
            services: self.services,
        }
    }
}

/// Restores the previously pinned context when dropped; see [`RunContext::enter`].
///
/// It restores the slot of the thread that made it, so it cannot be sent to another:
///
/// ```compile_fail,E0277
/// fn needs_send<T: Send>(_: T) {}
/// let context = std::sync::Arc::new(
///     poly_config::RunContext::builder(poly_config::trust::TrustMode::Enforce).build(),
/// );
/// needs_send(context.enter());
/// ```
#[must_use = "the context is left as soon as the guard is dropped"]
pub struct Entered {
    previous: Option<Arc<RunContext>>,
    // `Rc` is `!Send`, so the guard cannot leave the thread whose slot it restores.
    _not_send: PhantomData<Rc<()>>,
}

impl Entered {
    fn new(previous: Option<Arc<RunContext>>) -> Self {
        Self {
            previous,
            _not_send: PhantomData,
        }
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        let previous = self.previous.take();
        PINNED.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Pin `context` on the calling thread for the rest of its life: for the start handler of a pool
/// that runs nothing but one run.
pub fn pin(context: Arc<RunContext>) {
    PINNED.with(|slot| *slot.borrow_mut() = Some(context));
}

/// Call `read` with the context pinned on the calling thread, if any.
pub(crate) fn with_pinned<R>(read: impl FnOnce(&RunContext) -> R) -> Option<R> {
    PINNED.with(|slot| slot.borrow().as_deref().map(read))
}

#[cfg(test)]
mod tests;
