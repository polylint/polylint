//! The state and policy of one run, held by the run instead of the process.
//!
//! Trust mode, offline mode and `--set` overrides are process-wide statics for the CLI, which
//! makes one run per process. A process that starts many runs (`poly mcp`, an editor integration,
//! concurrent hook runs) needs each run to carry its own. A [`RunContext`] is that carrier: build
//! one with [`RunContext::builder`], hand it to the run, and every read below the runner answers
//! it instead of the statics. The context also carries the worker budget its pools share
//! ([`RunContextBuilder::workers`], ADR 0103).
//!
//! The context travels as a thread-local, like the run root (ADR 0073), because the engine
//! methods carry no run context. The runner pins it on every worker of a pool it dedicates to the
//! run ([`pin`]); a caller that loads a config for the run enters it on its own thread
//! ([`RunContext::enter`]). Where nothing is pinned every reader answers the process statics, so a
//! run without a context behaves exactly as before.
//!
//! The context also carries per-run state a layer above this one attaches by type, one value per
//! type: an **extension**, composed with [`RunContextBuilder::extension_with`] and read back with
//! [`RunContext::extension`], or a **service** attached whole with [`RunContextBuilder::service`]
//! and read back with [`RunContext::service`]. Both are how a crate above this one injects run
//! state without a process-wide static: `poly-engine-api`'s `EngineSources` is one, and it is the
//! supported path for adding engines to a run (ADR 0104).

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use crate::merge::merge_tables;
use crate::rule_packs::{RulePack, RulePackSource};
use crate::run_control::{RunControl, Stopped};
use crate::trust::TrustMode;
use crate::v2::ComponentIsolation;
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
    rule_pack_source: Option<Arc<dyn RulePackSource>>,
    // The source's answer, evaluated once per context and shared by clones. The
    // error is stored as text because a context is cloneable and `anyhow::Error`
    // is not.
    rule_packs: Arc<OnceLock<Result<Vec<RulePack>, String>>>,
    worker_budget: Option<Arc<WorkerBudget>>,
    control: RunControl,
    component_isolation: Option<ComponentIsolation>,
    extensions: Extensions,
}

/// Typed values that crates above `poly-config` attach to a [`RunContext`], one per type.
///
/// `poly-config` is the lowest crate that every layer reads, so a seam whose type lives higher up
/// (the tool executor of `poly-engine-api`, a host's engine sources) cannot be a named field here.
/// It is stored by its `TypeId` instead and read back with [`RunContext::extension`] or
/// [`RunContext::service`].
#[derive(Clone, Default)]
struct Extensions(HashMap<TypeId, Arc<dyn Any + Send + Sync>>);

impl std::fmt::Debug for Extensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Extensions({})", self.0.len())
    }
}

impl Extensions {
    fn get<T: Any>(&self) -> Option<&T> {
        self.0.get(&TypeId::of::<T>())?.downcast_ref()
    }

    fn insert<T: Any + Send + Sync>(&mut self, value: Arc<T>) {
        self.0.insert(TypeId::of::<T>(), value);
    }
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
            rule_pack_source: None,
            workers: None,
            control: RunControl::default(),
            component_isolation: None,
            extensions: Extensions::default(),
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
            rule_pack_source: None,
            rule_packs: Arc::new(OnceLock::new()),
            worker_budget: crate::worker_budget::env_budget(),
            control: RunControl::default(),
            component_isolation: None,
            extensions: Extensions::default(),
        }
    }

    /// This context with different component-isolation settings.
    ///
    /// A run that builds its own component host applies these (ADR 0111); a host the caller
    /// passed in keeps the settings it was built with.
    #[must_use]
    pub fn with_component_isolation(mut self, isolation: ComponentIsolation) -> Self {
        self.component_isolation = Some(isolation);
        self
    }

    /// How this run loads components, when the caller set it; `None` leaves a run that builds its
    /// own host to its config's `[components]` settings.
    #[must_use]
    pub fn component_isolation(&self) -> Option<&ComponentIsolation> {
        self.component_isolation.as_ref()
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

    /// The handle that stops this run; see [`RunControl`]. A context that was given none holds one
    /// that never stops.
    #[must_use]
    pub fn control(&self) -> &RunControl {
        &self.control
    }

    /// This context with `control` in place of whatever stop handle it carried.
    ///
    /// For a host that wants the process snapshot of [`from_process`](Self::from_process) — trust,
    /// offline mode, overrides, worker budget — and still needs to hand the run a stop handle of
    /// its own, which the builder cannot add to an already-built context.
    #[must_use]
    pub fn with_control(&self, control: RunControl) -> Self {
        let mut context = self.clone();
        context.control = control;
        context
    }

    /// The value of type `T` a higher layer attached with [`RunContextBuilder::extension_with`].
    #[must_use]
    pub fn extension<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// The context pinned on the calling thread, if any: what [`enter`](Self::enter) or a run's
    /// worker pool put there.
    #[must_use]
    pub fn current() -> Option<Arc<Self>> {
        PINNED.with(|slot| slot.borrow().clone())
    }

    pub(crate) fn overrides_shared(&self) -> Option<Arc<toml::Table>> {
        self.overrides.clone()
    }

    /// The rule-pack source this run carries, if the host supplied one.
    #[must_use]
    pub fn rule_pack_source(&self) -> Option<&dyn RulePackSource> {
        self.rule_pack_source.as_deref()
    }

    /// The packs this run's [`RulePackSource`] yields, or an empty slice when the host supplied
    /// none.
    ///
    /// The answer is evaluated once per context and cached, so a run that asks from every
    /// language's config building reads the host once.
    ///
    /// # Errors
    ///
    /// When the source itself fails; the run reports it rather than linting with no packs.
    pub fn rule_packs(&self) -> anyhow::Result<&[RulePack]> {
        let cached = self.rule_packs.get_or_init(|| match &self.rule_pack_source {
            None => Ok(Vec::new()),
            Some(source) => source.packs().map_err(|error| format!("{error:#}")),
        });
        match cached {
            Ok(packs) => Ok(packs),
            Err(error) => Err(anyhow::anyhow!("{error}")),
        }
    }

    /// The process-wide worker budget this run's pools share, if the context (or `POLY_JOBS`)
    /// asked for one.
    #[must_use]
    pub fn worker_budget(&self) -> Option<Arc<WorkerBudget>> {
        self.worker_budget.clone()
    }

    /// The per-run service of type `T` the host attached, if any.
    ///
    /// Services are how a crate above this one injects run state without a process-wide static:
    /// the crate defines the service type, attaches it with [`RunContextBuilder::service`], and
    /// reads it back here. A service lives in the same one-per-type slot as an extension, so
    /// `poly-engine-api`'s `EngineSources` can be read either way; [`RunContext::extension`] is the
    /// composing form a layer uses when it owns the type.
    #[must_use]
    pub fn service<T: Any>(&self) -> Option<&T> {
        self.extensions.get()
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
    rule_pack_source: Option<Arc<dyn RulePackSource>>,
    workers: Option<usize>,
    control: RunControl,
    component_isolation: Option<ComponentIsolation>,
    extensions: Extensions,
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

    /// Supply the ast-grep rule packs this run layers beneath `[rules] dirs` (ADR 0105).
    ///
    /// The source is host code, never config: no `poly.toml` key can name one.
    #[must_use]
    pub fn rule_pack_source(mut self, source: Arc<dyn RulePackSource>) -> Self {
        self.rule_pack_source = Some(source);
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

    /// Let the host stop the run through `control` (and give it a deadline); see [`RunControl`].
    #[must_use]
    pub fn control(mut self, control: RunControl) -> Self {
        self.control = control;
        self
    }

    /// How this run loads downloadable components: in-process (the default) or as child
    /// processes; see [`ComponentIsolation`]. The CLI maps `[components]` here, and a run that
    /// builds its own component host applies it there.
    #[must_use]
    pub fn component_isolation(mut self, isolation: ComponentIsolation) -> Self {
        self.component_isolation = Some(isolation);
        self
    }

    /// Attach a value of type `T`, one per type, for a layer above this crate to read back with
    /// [`RunContext::extension`]. `change` receives the value attached so far, or `T::default()`,
    /// so several builder methods of that layer compose into one value.
    #[must_use]
    pub fn extension_with<T: Any + Clone + Default + Send + Sync>(mut self, change: impl FnOnce(&mut T)) -> Self {
        let mut value = self.extensions.get::<T>().cloned().unwrap_or_default();
        change(&mut value);
        self.extensions.insert(Arc::new(value));
        self
    }

    /// Attach a per-run service of type `T`, replacing any service of that type attached before.
    ///
    /// The run reads it back with [`RunContext::service`]. A crate above this one defines the
    /// service and, where a host should not have to name the type, an extension trait that builds
    /// it (see `poly_engine_api::EngineSourceBuilder`).
    #[must_use]
    pub fn service<T: Any + Send + Sync>(mut self, service: Arc<T>) -> Self {
        self.extensions.insert(service);
        self
    }

    /// The service of type `T` attached to this builder so far, if any.
    ///
    /// Lets an extension trait add to a service that accumulates (a list of engine sources) rather
    /// than replace it.
    #[must_use]
    pub fn attached<T: Any>(&self) -> Option<&T> {
        self.extensions.get()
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
            rule_pack_source: self.rule_pack_source,
            rule_packs: Arc::new(OnceLock::new()),
            worker_budget: crate::worker_budget::effective_capacity(self.workers)
                .map(crate::worker_budget::process_budget),
            control: self.control,
            component_isolation: self.component_isolation,
            extensions: self.extensions,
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

/// Whether the run executing on the calling thread should stop. A thread with no context pinned
/// belongs to a run that cannot be stopped and always answers `Ok`.
///
/// # Errors
///
/// The [`Stopped`] reason of the pinned context's [`RunControl`].
pub fn check_stopped() -> Result<(), Stopped> {
    with_pinned(|context| context.control.check()).unwrap_or(Ok(()))
}

/// The [`RunControl`] of the context pinned on the calling thread, if any.
#[must_use]
pub fn pinned_control() -> Option<RunControl> {
    with_pinned(|context| context.control.clone())
}

/// Call `read` with the context pinned on the calling thread, if any.
pub(crate) fn with_pinned<R>(read: impl FnOnce(&RunContext) -> R) -> Option<R> {
    PINNED.with(|slot| slot.borrow().as_deref().map(read))
}

#[cfg(test)]
mod tests;
