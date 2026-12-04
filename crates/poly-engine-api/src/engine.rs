//! The [`Engine`] trait every backend implements, plus the normalized diagnostic
//! and format-output types backends produce.

use std::borrow::Cow;

pub use poly_component_protocol::WireSelection;

use crate::config::EngineConfig;
use crate::language::Language;

mod facets;
mod fix;
mod options;
mod types;

pub use facets::{Batching, CatalogTakeover, PlanPolicy, ProjectAnalysis, RuleCatalog, RuleDescriptor};
pub use fix::{Applicability, Fix};
pub use options::{
    ALWAYS_OPTION_KEYS, DerivedOptionKeys, DerivedProbe, ENABLED_OPTION_KEY, OptionKeys, OptionTable, OptionType,
    RULE_SELECTION_KEYS, UNIVERSAL_OPTION_KEYS,
};
pub use types::{
    BaselineState, BatchSupport, Capabilities, Diagnostic, Edit, FormatOutput, Severity, SourceFile, Span,
};

pub use crate::project::{
    EngineCache, ProjectDirs, ProjectEnvironment, ProjectFile, ProjectInputs, ProjectReport, ProjectRequest,
    ProjectSideFile, PythonEnvironment,
};

/// A linter/formatter backend. Backends are pure functions of
/// `(source, config)` so results can be content-hash cached.
///
/// # Shape
///
/// `Engine` is the per-file contract the runner calls for every file: identity and declarations
/// (`name` … `overridden_hooks`), the cache inputs (`host_hook`, `run_context`, `file_context`, the
/// salts, `format_config`), `skip_reason`, and the work itself (`lint`, `format`). Everything the
/// runner consults outside the per-file loop is an optional **facet** a backend implements only
/// when it has that concern, reached through an accessor that defaults to `None`:
///
/// - [`Batching`] ([`Engine::batching`]): one call over many files.
/// - [`ProjectAnalysis`] ([`Engine::project_analysis`]): whole-project analysis.
/// - [`PlanPolicy`] ([`Engine::plan_policy`]): coverage claims and planner policy.
/// - [`RuleCatalog`] ([`Engine::rule_catalog`]): listing every rule without linting a file.
/// - [`CatalogTakeover`] ([`Engine::catalog_takeover`]): a catalog backend displacing or joining
///   the tier-one formatter.
///
/// Callers holding a `dyn Engine` ask the facet's questions through the inherent methods on
/// `dyn Engine` (`engine.batch_support(cfg)`, `engine.project_check(req)`, …), which answer the
/// facet's default when the backend has none, so the defaults live in one place (ADR 0072).
///
/// # Stability
///
/// An engine may be implemented outside this crate and supplied to **one run** through an
/// [`EngineSource`](crate::engine_source::EngineSource) attached to that run's
/// [`RunContext`](poly_config::RunContext) (ADR 0104). That supported subset is exactly:
///
/// - [`Engine::name`], [`Engine::version`] and [`Engine::capabilities`] — the engine's identity and
///   what it declares it can do;
/// - [`Engine::lint`] and [`Engine::format`] — the work.
///
/// Changing one of those five in a breaking way is a breaking change for a host engine. Everything
/// else on this trait is **internal**: the cache-input methods, [`Engine::skip_reason`], and the
/// planner facets ([`Batching`], [`ProjectAnalysis`], [`PlanPolicy`], [`CatalogTakeover`]) are
/// poly's planner policy, whose defaults and signatures may change without notice. A host engine
/// that needs a facet's behaviour should ask for that capability to be promoted rather than
/// depend on it.
///
/// The data types an engine returns ([`Diagnostic`], [`Edit`], [`Span`]) are `#[non_exhaustive]`;
/// a compatibility promise for them is not made yet, so a later field does not break the first
/// external implementor.
pub trait Engine: Send + Sync {
    /// Stable id of the **tool** this backend wraps (e.g. `"taplo"`, `"oxc"`),
    /// used as the `[<kind>.<lang>.<engine>]` config key, the `engine` field of
    /// every [`Diagnostic`] it emits, and the id component of its cache key.
    ///
    /// It names the tool, not the Rust type: a backend is named for what a user
    /// configures and reads in a report. `NixFmtEngine` is therefore
    /// `"alejandra"` — the formatter it actually wraps — and two backends that
    /// wrap two analyzers of one tool share that tool's name (`BiomeCssEngine`
    /// and `BiomeGraphqlEngine` are both `"biome"`, matching `[lint.css.biome]`
    /// and `[lint.graphql.biome]`).
    ///
    /// **Names are unique per language, not globally.** Every surface keyed by
    /// the name is resolved per language first — config tables are
    /// `[<kind>.<lang>.<engine>]`, severity remaps are compiled per engine plan,
    /// and the cache key folds in [`Engine::version`] alongside the name — so two
    /// backends may share a name only while they never serve the same language.
    /// `registry::tests::registered_engine_names_are_unique_per_language` asserts
    /// that, and `tests/engine_identity.rs` pins the rest for the `"biome"` pair.
    /// Two backends that *do* need to serve one language must take distinct names
    /// (and bump both `version()` strings so stale cache entries are invalidated).
    fn name(&self) -> &'static str;

    /// Tier-1 languages this backend explicitly handles. The generic tier may
    /// return an empty slice and rely on registry routing.
    fn languages(&self) -> &'static [Language];

    /// What this backend can do (lint/format/fix).
    fn capabilities(&self) -> Capabilities;

    /// The option keys this backend reads from `table`.
    ///
    /// The declaration `poly.toml`'s unknown-key warning checks against (ADR
    /// 0016, amendment §4). Defaults to [`OptionKeys::UNCHECKED`] so an engine
    /// outside the registry — a test stub, the catalog tier — is simply not
    /// checked; every registry backend overrides it, which
    /// `engines::config_keys::tests::every_registry_engine_declares_its_option_keys`
    /// enforces.
    ///
    /// Declaring a key the backend does not read is as much a defect as reading
    /// one it does not declare: the first invents a warning, the second hides
    /// the dead key the warning exists to expose. Both directions are asserted
    /// against the backends' own sources in `engines::config_keys::tests`.
    fn option_keys(&self, _table: OptionTable) -> OptionKeys {
        OptionKeys::UNCHECKED
    }

    /// The per-file hook methods this backend overrides, as a bit set of
    /// [`poly_component_protocol::hooks`].
    ///
    /// Recorded in the component index so the host answers every undeclared hook with the trait
    /// default instead of loading the component to ask. Declaring too many bits only costs a
    /// load; declaring too few makes the host return a default where the engine would have
    /// answered otherwise, so an engine that overrides one of [`Engine::run_context`],
    /// [`Engine::file_context`], [`PlanPolicy::provides_language_lint`] /
    /// [`PlanPolicy::provides_language_format`], [`Engine::skip_reason`], [`Engine::lint_input_salt`],
    /// [`Engine::format_input_salt`], [`Engine::lint_cache_salt`] or [`Batching::batch_support`]
    /// must set its bit. Methods answered by [`Engine::host_hook`] count as not overridden.
    /// Defaults to every bit, the safe answer for an engine that does not say.
    ///
    /// The runner reads it too: a lint run asks [`Engine::lint_cache_salt`] of an engine that sets
    /// that bit, which reads every file it lints even when the file's `stat` is unchanged. An engine
    /// on many files narrows the default so it does not pay that read.
    /// `tests/component_hooks.rs` in `poly-core` fails an engine that overrides an undeclared hook.
    fn overridden_hooks(&self) -> u32 {
        crate::desc::ALL_HOOKS
    }

    /// Version of the wrapped tool/crate; folded into the cache key so a tool
    /// upgrade invalidates stale cached results.
    fn version(&self) -> &str;

    /// Inputs this backend's **lint** output depends on that are shared by
    /// every file in a run and live outside the file and `cfg` — e.g. a
    /// directory listing the rules consult. Computed once per run; folded into
    /// the cache key and the stat-index plan key, so a change here invalidates
    /// results instead of serving stale ones. Empty (the default) means the
    /// output is a function of the file's bytes, its path and `cfg` alone.
    fn run_context(&self, cfg: &EngineConfig) -> String {
        crate::host_hooks::run_context(self.host_hook(), cfg)
    }

    /// Inputs this backend's **lint** output depends on that are specific to
    /// one file and live outside it — e.g. the sibling `__init__.py` files that
    /// decide a Python file's package root. Called per file, so it must be
    /// cheap (a few `stat`s), and consulted even when the file's own stat is
    /// unchanged. `None` (the default) means the file's bytes, path and `cfg`
    /// are the whole input.
    fn file_context(&self, path: &std::path::Path, cfg: &EngineConfig) -> Option<String> {
        crate::host_hooks::file_context(self.host_hook(), path, cfg)
    }

    /// Which host-side cache-path inputs this backend's results depend on.
    ///
    /// The default [`Engine::run_context`], [`Engine::file_context`], [`Engine::lint_input_salt`],
    /// [`Engine::format_input_salt`] and [`Engine::format_config`] are computed from this by
    /// [`crate::host_hooks`], so an engine hosted in a component (whose implementation the host
    /// cannot call during a cache lookup) gets byte-identical cache keys from the same code.
    /// `HostHook::None` (the default) means the file, its path and `cfg` are the whole input.
    fn host_hook(&self) -> crate::host_hooks::HostHook {
        crate::host_hooks::HostHook::None
    }

    /// Why this backend declines to process `src`, if it does.
    ///
    /// Some content is routed to a backend that cannot safely handle it — YAML
    /// carrying Go/Helm template actions is not valid YAML, and a Jinja template
    /// rendering Go is not markup. Formatting either corrupts it, so the backend
    /// declines.
    ///
    /// Declining is correct; doing it *invisibly* was the bug. A skipped file
    /// used to be counted as scanned and reported identically to one that was
    /// checked and found clean, so `All formatted.` could not distinguish "I
    /// verified everything" from "I declined to look". Returning the reason here
    /// — rather than bailing out inside [`Engine::lint`] / [`Engine::format`] —
    /// lets the runner count skips and the report surface them.
    ///
    /// Returns a `Cow` so a component proxy can hand back an owned reason; native
    /// backends return `Cow::Borrowed` of a constant.
    ///
    /// Defaults to `None`: the backend handles everything routed to it.
    fn skip_reason(&self, _src: &SourceFile) -> Option<Cow<'static, str>> {
        None
    }

    /// Whether this backend needs a real filesystem path — to start a subprocess in, to rewrite a
    /// file in place, or to answer a whole-project question about siblings (ADR 0102).
    ///
    /// A run over a source tree that is not the filesystem drops such an engine from the plan
    /// before any file is read, and reports each file it alone would have covered as skipped with
    /// `needs_filesystem` — never as clean. The in-process backends that receive
    /// [`SourceFile`](crate::engine::SourceFile) answer `false` and run unchanged.
    ///
    /// Defaults to `false`: an engine that reads only the content it was given works over any tree.
    fn needs_filesystem(&self) -> bool {
        false
    }

    /// Extra input this engine's *lint* result depends on besides the file's path and bytes, folded
    /// into the cache key. A backend whose config can differ per directory (oxlint's nearest
    /// `.oxlintrc.json`) returns a digest of the config governing `path`; `None` means the
    /// options table already says everything.
    fn lint_input_salt(&self, path: &std::path::Path, cfg: &EngineConfig) -> Option<String> {
        crate::host_hooks::lint_input_salt(self.host_hook(), path, cfg)
    }

    /// The config to format `src` with, when it differs from the language-wide `cfg`: a backend
    /// whose project config is scoped by path (oxfmt's `overrides` and nested configs) lays the
    /// options that apply to this file over `cfg`. Defaults to `cfg` itself.
    fn format_config<'a>(&self, src: &SourceFile, cfg: &'a EngineConfig) -> std::borrow::Cow<'a, EngineConfig> {
        crate::host_hooks::format_config(self.host_hook(), self.name(), src, cfg)
    }

    /// Extra input this engine's *format* result depends on besides the file's bytes and the
    /// options table, folded into the cache key: the digest of the path-scoped config governing
    /// `path`. `None` (the default) means the table already says everything.
    fn format_input_salt(&self, path: &std::path::Path, cfg: &EngineConfig) -> Option<String> {
        crate::host_hooks::format_input_salt(self.host_hook(), path, cfg)
    }

    /// Lint a file, returning normalized diagnostics. Defaults to no findings.
    fn lint(&self, _src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
        Ok(Vec::new())
    }

    /// Format a file. Defaults to [`FormatOutput::Unchanged`].
    fn format(&self, _src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<FormatOutput> {
        Ok(FormatOutput::Unchanged)
    }

    /// Bytes, beyond the file's own, that decide this backend's lint answer for
    /// `src`, folded into the file's result-cache key.
    ///
    /// The cache key is `(engine, version, args, path + content)`. That is
    /// complete for a backend that judges a file alone and wrong for one that
    /// judges it in context: `helm lint` of one template is a function of the
    /// whole chart, and a buf lint of one proto of every proto it imports. Such a
    /// backend answers here with a digest of that context, so editing a sibling
    /// invalidates the cached verdict of the files that depend on it.
    ///
    /// Asked on every lint run, stat hits included, and only of an engine whose
    /// [`Engine::overridden_hooks`] sets the `LINT_CACHE_SALT` bit, which an engine that answers here
    /// must set.
    ///
    /// Defaults to `None`: the file alone decides.
    fn lint_cache_salt(&self, _src: &SourceFile) -> Option<String> {
        None
    }

    /// The version string to key `src`'s lint result under: [`Engine::version`],
    /// extended with [`Engine::lint_cache_salt`] when the backend has one.
    fn lint_cache_version(&self, src: &SourceFile) -> std::borrow::Cow<'_, str> {
        match self.lint_cache_salt(src) {
            Some(salt) => std::borrow::Cow::Owned(format!("{}+{salt}", self.version())),
            None => std::borrow::Cow::Borrowed(self.version()),
        }
    }

    /// This engine's [`Batching`] facet: one call over a whole batch of files. `None` (the default)
    /// keeps every file on the per-file path, and every batching question gets [`Batching`]'s
    /// default answer.
    fn batching(&self) -> Option<&dyn Batching> {
        None
    }

    /// This engine's [`ProjectAnalysis`] facet: whole-project analysis behind
    /// [`Capabilities::project`]. `None` (the default) answers [`ProjectAnalysis`]'s defaults: no
    /// findings, no inputs, no selection.
    fn project_analysis(&self) -> Option<&dyn ProjectAnalysis> {
        None
    }

    /// This engine's [`PlanPolicy`] facet: how the run planner counts, enables and orders it.
    /// `None` (the default) answers [`PlanPolicy`]'s defaults, derived from
    /// [`Engine::languages`] and [`Engine::capabilities`].
    fn plan_policy(&self) -> Option<&dyn PlanPolicy> {
        None
    }

    /// This engine's [`CatalogTakeover`] facet: how a catalog backend displaces or joins the
    /// language's tier-one formatter. `None` (the default) for every engine outside the catalog tier.
    fn catalog_takeover(&self) -> Option<&dyn CatalogTakeover> {
        None
    }

    /// This engine's [`RuleCatalog`] facet: its rules, listed without linting a file. `None` (the
    /// default) for an engine that cannot enumerate them in process.
    fn rule_catalog(&self) -> Option<&dyn RuleCatalog> {
        None
    }
}

#[cfg(test)]
mod api_tests {
    use super::*;

    #[test]
    fn option_type_bits_round_trip_and_match_the_wire_layout() {
        assert_eq!(OptionType::BOOLEAN.bits(), 1);
        assert_eq!(OptionType::INTEGER.bits(), 2);
        assert_eq!(OptionType::FLOAT.bits(), 4);
        assert_eq!(OptionType::STRING.bits(), 8);
        assert_eq!(OptionType::ARRAY.bits(), 16);
        assert_eq!(OptionType::TABLE.bits(), 32);
        for bits in 1u8..=127 {
            assert_eq!(OptionType::from_bits(bits).map(OptionType::bits), Some(bits));
        }
        let widened = OptionType::INTEGER.or(OptionType::STRING);
        assert_eq!(OptionType::from_bits(widened.bits()), Some(widened));
        assert!(OptionType::from_bits(0).is_none());
        assert!(OptionType::from_bits(128).is_none());
    }

    fn probe(_: &toml::Table) -> Option<Vec<String>> {
        Some(vec!["known".to_string()])
    }

    #[test]
    fn local_probe_filters_keys_and_component_probe_accepts_all() {
        let table = toml::Table::new();
        let local = OptionKeys::declared(&[]).with_derived(probe);
        assert!(local.accepts("known", &table, false));
        assert!(!local.accepts("other", &table, false));
        let remote = OptionKeys::declared(&[]).with_component_derived("poly-engine-x", "x");
        assert!(matches!(
            remote.derived_probe(),
            Some(DerivedProbe::Component {
                component: "poly-engine-x",
                engine: "x"
            })
        ));
        assert!(remote.accepts("anything", &table, false));
    }
}
