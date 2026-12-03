//! The state and policy of one run, held by the run instead of the process.
//!
//! Trust mode, offline mode and `--set` overrides are process-wide statics for the CLI, which
//! makes one run per process. A process that starts many runs (`poly mcp`, an editor integration,
//! concurrent hook runs) needs each run to carry its own. A [`RunContext`] is that carrier: build
//! one with [`RunContext::builder`], hand it to the run, and every read below the runner answers
//! it instead of the statics. The context also carries the worker budget its pools share
//! ([`RunContextBuilder::workers`], ADR 0084).
//!
//! The context travels as a thread-local, like the run root (ADR 0073), because the engine
//! methods carry no run context. The runner pins it on every worker of a pool it dedicates to the
//! run ([`pin`]); a caller that loads a config for the run enters it on its own thread
//! ([`RunContext::enter`]). Where nothing is pinned every reader answers the process statics, so a
//! run without a context behaves exactly as before.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use crate::merge::merge_tables;
use crate::trust::TrustMode;
use crate::worker_budget::WorkerBudget;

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
    worker_budget: Option<Arc<WorkerBudget>>,
}

impl RunContext {
    /// A context for a library caller. `trust` is required so the caller always states whether a
    /// repository's exec-capable keys are honoured. Offline mode is off and no overrides apply
    /// until the builder says otherwise; the process flags are not consulted. The environment is
    /// not either, with one exception: `POLY_JOBS` caps the worker budget of a builder that never
    /// calls [`RunContextBuilder::workers`], so a host can bound every run without touching code.
    #[must_use]
    pub fn builder(trust: TrustMode) -> RunContextBuilder {
        RunContextBuilder {
            trust,
            offline: false,
            layers: Vec::new(),
            workers: None,
        }
    }

    /// A snapshot of the process-level state as it is now: the trust mode set by
    /// [`trust::set_mode`](crate::trust::set_mode), offline mode from `--offline` and
    /// `POLY_OFFLINE`, the `--set` overrides, and the budget `POLY_JOBS` asks for. What the CLI
    /// runs with.
    #[must_use]
    pub fn from_process() -> Self {
        Self {
            trust: crate::trust::process_mode(),
            offline: crate::network::process_offline(),
            overrides: crate::overrides::process_overrides(),
            worker_budget: crate::worker_budget::env_budget(),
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

    /// The process-wide worker budget this run's pools share, if the context (or `POLY_JOBS`)
    /// asked for one.
    #[must_use]
    pub fn worker_budget(&self) -> Option<Arc<WorkerBudget>> {
        self.worker_budget.clone()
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
    workers: Option<usize>,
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

    /// Bound the worker pools of the runs carrying this context with a process-wide budget of
    /// `workers` slots. A run reserves the slots its pool will use before building it, so
    /// concurrent pools together never exceed the budget, and a run that cannot get them waits.
    /// `POLY_JOBS` caps the budget, and zero asks for no budget.
    ///
    /// The process has one budget, created by the first context (or run) that asks for workers; a
    /// later, smaller request lowers it for every run after that.
    #[must_use]
    pub fn workers(mut self, workers: usize) -> Self {
        self.workers = Some(workers);
        self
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
            worker_budget: crate::worker_budget::effective_capacity(self.workers)
                .map(crate::worker_budget::process_budget),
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
