//! The long-lived handle and its builder.

use std::path::PathBuf;
use std::sync::Arc;

use poly_cache::CacheStore;
use poly_config::RunContext;
use poly_config::trust::TrustMode;
use poly_core::components::ComponentServices;
use poly_core::{FormatRun, LintRun};
use poly_engine_api::tool_executor::{RunContextToolsExt, ToolExecutor};

use crate::error::Error;
use crate::inventory::FileInventory;
use crate::request::{FormatRequest, LintRequest, RunSpec};
use crate::run;

/// Builds a [`Linter`]; see [`Linter::builder`].
///
/// Every seam is optional: a linter with none behaves as a fresh `poly` child does, building its
/// component host and cache per run.
#[derive(Debug, Clone)]
pub struct LinterBuilder {
    trust: TrustMode,
    offline: bool,
    cache: Option<Arc<dyn CacheStore>>,
    components: ComponentServices,
    component_lock: Option<PathBuf>,
    executor: Option<Arc<dyn ToolExecutor>>,
    workers: Option<usize>,
}

impl LinterBuilder {
    /// Use `store` for every run's results, in place of the on-disk cache the config selects.
    ///
    /// The store is the caller's to configure and is shared by every run the linter starts.
    #[must_use]
    pub fn cache(mut self, store: Arc<dyn CacheStore>) -> Self {
        self.cache = Some(store);
        self
    }

    /// Load downloadable engine components through `services` — a host kept warm across runs, a
    /// replacement index, or both (ADR 0106).
    #[must_use]
    pub fn components(mut self, services: ComponentServices) -> Self {
        self.components = services;
        self
    }

    /// Build the component host of every run from the component lock at `path`.
    ///
    /// A build embeds its component lock at compile time, which an embedder that depends on this
    /// crate as a source dependency cannot set; without one, a run that needs a downloadable
    /// component (the `web` component serves JavaScript, TypeScript, JSON, CSS, HTML, Markdown,
    /// TOML and YAML) fails with [`Error::Component`] as `incompatible`. Pass the
    /// `poly-components.lock.json` asset of the polylint release whose version matches this crate
    /// instead. The file is read when a run first needs a component, and a path that cannot be read
    /// makes that run's components incompatible. A component built against a different contract
    /// than this crate is also incompatible, and is never downloaded.
    ///
    /// A host given through [`components`](Self::components) takes precedence over this lock, and
    /// this lock replaces one those services name, whichever call comes first.
    #[must_use]
    pub fn component_lock(mut self, path: impl Into<PathBuf>) -> Self {
        self.component_lock = Some(path.into());
        self
    }

    /// Start every tool a run invokes through `executor` instead of the local process.
    ///
    /// The executor is shared by every run, so a host can gate, trace or sandbox tool calls in one
    /// place (ADR 0099).
    #[must_use]
    pub fn tool_executor(mut self, executor: Arc<dyn ToolExecutor>) -> Self {
        self.executor = Some(executor);
        self
    }

    /// Bound the worker pools every run of this linter builds with a process-wide budget of
    /// `workers` slots (ADR 0103). Unset leaves the budget to `POLY_JOBS` and the run's `jobs`.
    ///
    /// The budget is the process's, shared with every other run in it — other linters, the
    /// in-process hooks — and it only ever shrinks: the first caller to ask sets the capacity, and
    /// a later smaller request lowers it for everyone. It never grows back.
    ///
    /// A call that cannot get its slots blocks until another run releases them. It blocks the
    /// calling thread, so a caller that runs one linter call from inside another's callback (an
    /// executor, a component callback) can deadlock once both need more slots than the budget
    /// holds; run the two on separate threads instead.
    #[must_use]
    pub fn workers(mut self, workers: usize) -> Self {
        self.workers = Some(workers);
        self
    }

    /// Forbid every run from touching the network, as `--offline` does: a component that is not
    /// already installed is unavailable rather than downloaded.
    #[must_use]
    pub fn offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    /// The linter.
    #[must_use]
    pub fn build(self) -> Linter {
        let components = match self.component_lock {
            Some(path) => self.components.with_lock_file(path),
            None => self.components,
        };
        Linter {
            inner: Arc::new(Inner {
                trust: self.trust,
                offline: self.offline,
                cache: self.cache,
                components,
                executor: self.executor,
                workers: self.workers,
            }),
        }
    }
}

/// The long-lived embedding handle: `Send + Sync` and cheap to clone.
///
/// It owns the parts that are expensive to build and safe to keep — the cache store, the component
/// host, the tool executor and the worker-budget size — and creates the rest per call. Each
/// [`lint`](Self::lint) or [`format`](Self::format) builds a fresh
/// [`RunContext`](poly_config::RunContext) (ADR 0083), runs on its own worker pool, and forgets the
/// per-run memos afterwards, so sequential and concurrent calls on one `Linter` behave like
/// separate `poly` invocations.
#[derive(Debug, Clone)]
pub struct Linter {
    inner: Arc<Inner>,
}

#[derive(Debug)]
pub(crate) struct Inner {
    trust: TrustMode,
    offline: bool,
    cache: Option<Arc<dyn CacheStore>>,
    components: ComponentServices,
    executor: Option<Arc<dyn ToolExecutor>>,
    workers: Option<usize>,
}

impl Linter {
    /// A builder whose runs default to `trust`.
    ///
    /// The trust mode is required, as it is on [`RunContext::builder`], so an embedder always
    /// states whether a repository's exec-capable keys are honoured (ADR 0059).
    #[must_use]
    pub fn builder(trust: TrustMode) -> LinterBuilder {
        LinterBuilder {
            trust,
            offline: false,
            cache: None,
            components: ComponentServices::new(),
            component_lock: None,
            executor: None,
            workers: None,
        }
    }

    /// Lint what `request` names, returning the whole run: the findings, the files the run failed
    /// on, and the files it declined.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] when the request sets both `only` and `skip`,
    /// [`Error::Config`] when a config does not parse or merge, [`Error::Paths`] when a named path
    /// (or the explicit config file) does not exist, [`Error::OutsideRoot`] when a named path
    /// resolves outside the request's root, [`Error::Io`] when a file cannot be read,
    /// [`Error::Component`] when a needed component is unavailable, [`Error::Engine`] when the
    /// requested engine selection is invalid, [`Error::Stopped`] when a
    /// [`RunControl`](poly_config::RunControl) stopped the run, and [`Error::Run`] for anything
    /// else the run failed on before checking its files.
    ///
    /// Findings are not errors: a run that checked its files returns `Ok` however many findings it
    /// reports, and a file an engine failed on is in [`LintRun::errors`].
    pub fn lint(&self, request: LintRequest) -> Result<LintRun, Error> {
        let (spec, fix, debug) = request.into_parts();
        run::lint(&self.inner, &spec, fix, debug)
    }

    /// [`lint`](Self::lint), plus the list of every file the run discovered and what became of it.
    ///
    /// The run's results name only files with something to report; the inventory also names the
    /// clean ones. `limit` bounds how many paths it holds: past it the first ones by path are kept,
    /// the rest are counted in [`FileInventory::omitted`], and
    /// [`FileInventory::is_complete`] is false. The run itself is the one `lint` returns.
    ///
    /// # Errors
    ///
    /// As [`lint`](Self::lint).
    pub fn lint_with_inventory(&self, request: LintRequest, limit: usize) -> Result<(LintRun, FileInventory), Error> {
        let (spec, fix, debug) = request.into_parts();
        run::lint_with_inventory(&self.inner, &spec, fix, debug, limit)
    }

    /// Format what `request` names; a dry run unless
    /// [`FormatRequest::write`](crate::FormatRequest::write) is set.
    ///
    /// # Errors
    ///
    /// As [`lint`](Self::lint).
    pub fn format(&self, request: FormatRequest) -> Result<FormatRun, Error> {
        let (spec, write, debug) = request.into_parts();
        run::format(&self.inner, &spec, write, debug)
    }

    /// The trust mode runs use when their request names none.
    #[must_use]
    pub fn trust(&self) -> TrustMode {
        self.inner.trust
    }

    /// Whether every run of this linter refuses network access.
    #[must_use]
    pub fn offline(&self) -> bool {
        self.inner.offline
    }
}

impl Inner {
    /// The per-run context this linter builds for `spec`, with its per-call policy and the
    /// long-lived services attached.
    pub(crate) fn context(&self, spec: &RunSpec) -> Result<RunContext, Error> {
        let layers = spec
            .overrides
            .iter()
            .map(|entry| poly_config::parse_set(entry).map_err(Error::config))
            .collect::<Result<Vec<_>, _>>()?;
        let mut builder = RunContext::builder(spec.trust.unwrap_or(self.trust))
            .offline(self.offline)
            .overrides(layers)
            .service(Arc::new(self.components.clone()));
        if let Some(control) = &spec.control {
            builder = builder.control(control.clone());
        }
        if let Some(workers) = self.workers {
            builder = builder.workers(workers);
        }
        if let Some(executor) = &self.executor {
            builder = builder.tool_executor(Arc::clone(executor));
        }
        Ok(builder.build())
    }

    pub(crate) fn cache(&self) -> Option<Arc<dyn CacheStore>> {
        self.cache.clone()
    }
}
