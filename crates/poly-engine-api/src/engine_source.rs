//! Per-run engine sources: how a host that embeds poly adds its own [`Engine`]s to a run.
//!
//! Engines have always been registered either by being compiled into `poly-core`'s registry or
//! through the process-wide `register_engine_provider` slot a bundled binary sets once at startup.
//! Neither suits a host that starts many runs in one process and wants a different set of engines
//! in each: a provider is a function pointer with no state, and its registration is global and
//! first-wins.
//!
//! A [`EngineSource`] is the supported path instead. It is attached to one run through
//! [`poly_config::RunContext`] (see [`EngineSourceBuilder`]), carries whatever state the host
//! needs, and is layered over the built-in registry for that run only. Two runs in one process
//! therefore see their own engines and nothing else (ADR 0104).
//!
//! # What a source may do
//!
//! A source adds engines; it never replaces one. An engine whose [`Engine::name`] is already
//! planned for the same language — a built-in's, a component's, or another source's — is refused
//! at plan time with [`EngineSourceError`], because everything keyed by the name (the
//! `[<kind>.<lang>.<engine>]` config table, the severity remap, the cache id) would otherwise
//! silently describe two backends at once.
//!
//! An unknown name is not configurable from `poly.toml`: `poly.toml` is a repository's file, and a
//! repository may not switch on code the host linked (ADR 0059). The engine is reachable from the
//! host's own code, which is exactly who supplied it.
//!
//! An engine supplied this way runs **in process, with the host's own privileges** — the same trust
//! as any other code the host links. That is why attaching one needs no trust decision, and why
//! `poly_config` never names an engine: the host makes the choice in its code.

use std::fmt::Debug;
use std::sync::Arc;

use poly_config::RunContextBuilder;

use crate::config::EngineConfig;
use crate::engine::{
    Batching, Capabilities, CatalogTakeover, Diagnostic, Engine, FormatOutput, OptionKeys, OptionTable, PlanPolicy,
    ProjectAnalysis, SourceFile,
};
use crate::host_hooks::HostHook;
use crate::language::Language;

/// A per-run supply of [`Engine`]s, layered over the built-in registry for one run.
///
/// Implement it on the host's own type — which may carry state, unlike the
/// `register_engine_provider` slot — and attach it to a run with
/// [`EngineSourceBuilder::engine_source`].
///
/// # Cache identity
///
/// [`EngineSource::identity`] is folded into the cache key of every engine the source returns, on
/// top of the engine's own name and [`Engine::version`]. Two sources that return an engine of the
/// same name and version but behave differently therefore never share cache entries; bump the
/// identity whenever the engines' output could change for a reason `version` does not already say.
///
/// # Examples
///
/// ```ignore
/// struct Checks;
///
/// impl EngineSource for Checks {
///     fn identity(&self) -> &str { "my-host/1" }
///     fn engines_for(&self, language: &Language) -> Vec<Arc<dyn Engine>> {
///         (language == &Language::Python).then(|| Arc::new(MyCheck) as Arc<dyn Engine>).into_iter().collect()
///     }
/// }
///
/// let context = RunContext::builder(TrustMode::Unenforced)
///     .engine_source(Arc::new(Checks))
///     .build();
/// ```
pub trait EngineSource: Debug + Send + Sync {
    /// Changes whenever the engines this source returns would behave differently.
    ///
    /// Folded into the cache key of every engine the source contributes, so a source that changes
    /// its engines' output must change this too or a run serves the previous answer.
    fn identity(&self) -> &str;

    /// The engines this source contributes for `language`; empty for a language it does not serve.
    fn engines_for(&self, language: &Language) -> Vec<Arc<dyn Engine>>;
}

/// The engine sources attached to one run, in the order the host added them.
///
/// Stored on a [`poly_config::RunContext`] and read by the run's planner; a host builds one through
/// [`EngineSourceBuilder`] rather than naming this type.
#[derive(Debug, Clone, Default)]
pub struct EngineSources {
    sources: Vec<Arc<dyn EngineSource>>,
}

impl EngineSources {
    /// A source set from `sources`, in the order given.
    pub fn new(sources: impl IntoIterator<Item = Arc<dyn EngineSource>>) -> Self {
        Self {
            sources: sources.into_iter().collect(),
        }
    }

    /// Add `source` after the ones already attached.
    pub fn push(&mut self, source: Arc<dyn EngineSource>) {
        self.sources.push(source);
    }

    /// Whether the run has no engine source at all.
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    /// How many sources the run has.
    pub fn len(&self) -> usize {
        self.sources.len()
    }

    /// Every engine the sources contribute for `language`, each paired with the source that
    /// returned it (whose [`EngineSource::identity`] salts the engine's cache key).
    pub fn engines_for(&self, language: &Language) -> Vec<(&dyn EngineSource, Arc<dyn Engine>)> {
        self.sources
            .iter()
            .flat_map(|source| {
                source
                    .engines_for(language)
                    .into_iter()
                    .map(move |engine| (source.as_ref(), engine))
            })
            .collect()
    }
}

/// Why a run refused its engine sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineSourceError {
    /// A source contributed an engine whose name is already planned for the same language.
    Collision {
        /// The [`Engine::name`] both engines answer.
        engine: String,
        /// The language they both serve, by [`Language::id`].
        language: String,
        /// The [`EngineSource::identity`] of the source that contributed it.
        source: String,
        /// What already holds the name for that language.
        origin: CollisionOrigin,
    },
}

/// What already answers the name a source collided with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollisionOrigin {
    /// An engine this build registers for the language.
    BuiltIn,
    /// An engine another source returned; the identity of that source.
    Source(String),
}

impl std::fmt::Display for EngineSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Collision {
                engine,
                language,
                source,
                origin,
            } => {
                let holder = match origin {
                    CollisionOrigin::BuiltIn => "a built-in engine of that name".to_owned(),
                    CollisionOrigin::Source(other) => format!("an engine the source `{other}` returned"),
                };
                write!(
                    f,
                    "engine source `{source}` supplied an engine named `{engine}` for {language}, which collides \
                     with {holder}; a source may add engines, never replace one"
                )
            }
        }
    }
}

impl std::error::Error for EngineSourceError {}

/// An engine a [`EngineSource`] owns, borrowed into a run's `Box<dyn Engine>` engine list.
///
/// Every method forwards to the shared engine, facets included, so a host engine behaves in the
/// plan exactly as it would have if the registry had built it.
#[derive(Clone)]
pub struct SharedEngine(Arc<dyn Engine>);

impl std::fmt::Debug for SharedEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedEngine")
            .field("name", &self.0.name())
            .field("version", &self.0.version())
            .finish()
    }
}

impl SharedEngine {
    /// Borrow `engine` into a run.
    pub fn new(engine: Arc<dyn Engine>) -> Self {
        Self(engine)
    }

    /// The engine this borrows.
    pub fn engine(&self) -> &Arc<dyn Engine> {
        &self.0
    }
}

impl From<Arc<dyn Engine>> for SharedEngine {
    fn from(engine: Arc<dyn Engine>) -> Self {
        Self(engine)
    }
}

impl Engine for SharedEngine {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn languages(&self) -> &'static [Language] {
        self.0.languages()
    }

    fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }

    fn option_keys(&self, table: OptionTable) -> OptionKeys {
        self.0.option_keys(table)
    }

    fn overridden_hooks(&self) -> u32 {
        self.0.overridden_hooks()
    }

    fn version(&self) -> &str {
        self.0.version()
    }

    fn run_context(&self, cfg: &EngineConfig) -> String {
        self.0.run_context(cfg)
    }

    fn file_context(&self, path: &std::path::Path, cfg: &EngineConfig) -> Option<String> {
        self.0.file_context(path, cfg)
    }

    fn host_hook(&self) -> HostHook {
        self.0.host_hook()
    }

    fn skip_reason(&self, src: &SourceFile) -> Option<std::borrow::Cow<'static, str>> {
        self.0.skip_reason(src)
    }

    fn lint_input_salt(&self, path: &std::path::Path, cfg: &EngineConfig) -> Option<String> {
        self.0.lint_input_salt(path, cfg)
    }

    fn format_config<'a>(&self, src: &SourceFile, cfg: &'a EngineConfig) -> std::borrow::Cow<'a, EngineConfig> {
        self.0.format_config(src, cfg)
    }

    fn format_input_salt(&self, path: &std::path::Path, cfg: &EngineConfig) -> Option<String> {
        self.0.format_input_salt(path, cfg)
    }

    fn lint(&self, src: &SourceFile, cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
        self.0.lint(src, cfg)
    }

    fn format(&self, src: &SourceFile, cfg: &EngineConfig) -> anyhow::Result<FormatOutput> {
        self.0.format(src, cfg)
    }

    fn lint_cache_salt(&self, src: &SourceFile) -> Option<String> {
        self.0.lint_cache_salt(src)
    }

    fn lint_cache_version(&self, src: &SourceFile) -> std::borrow::Cow<'_, str> {
        self.0.lint_cache_version(src)
    }

    fn batching(&self) -> Option<&dyn Batching> {
        self.0.batching()
    }

    fn project_analysis(&self) -> Option<&dyn ProjectAnalysis> {
        self.0.project_analysis()
    }

    fn plan_policy(&self) -> Option<&dyn PlanPolicy> {
        self.0.plan_policy()
    }

    fn catalog_takeover(&self) -> Option<&dyn CatalogTakeover> {
        self.0.catalog_takeover()
    }
}

/// The ergonomic way to attach engine sources to a [`poly_config::RunContext`].
///
/// [`poly_config`] cannot name [`EngineSource`] — it sits below this crate — so the engine-specific
/// builder methods live here, on the context builder they extend. Bring the trait into scope (or
/// use the `poly_core` re-export) and chain it like any other builder method:
///
/// ```ignore
/// let context = RunContext::builder(TrustMode::Unenforced)
///     .engine_source(Arc::new(MyChecks))
///     .build();
/// ```
pub trait EngineSourceBuilder {
    /// Add `source` after any already attached.
    #[must_use]
    fn engine_source(self, source: Arc<dyn EngineSource>) -> Self;

    /// Add every source in `sources`, in order, after any already attached.
    #[must_use]
    fn engine_sources(self, sources: impl IntoIterator<Item = Arc<dyn EngineSource>>) -> Self;
}

impl EngineSourceBuilder for RunContextBuilder {
    fn engine_source(self, source: Arc<dyn EngineSource>) -> Self {
        self.engine_sources([source])
    }

    fn engine_sources(self, sources: impl IntoIterator<Item = Arc<dyn EngineSource>>) -> Self {
        let mut attached = self.attached::<EngineSources>().cloned().unwrap_or_default();
        for source in sources {
            attached.push(source);
        }
        self.service(Arc::new(attached))
    }
}
